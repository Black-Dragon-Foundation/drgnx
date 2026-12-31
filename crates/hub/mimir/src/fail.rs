//! [`Fail`], the one form of a tool's error: a [`Code`] that says what the agent does next, the argument it is about,
//! and the message. It goes to the client as the result's text and in `_meta["dev.drgnx/error"]`.

use std::fmt;

use runstav::wire::{ErrorCode, UnavailableData};
use serde_json::{Value, json};

use crate::tool::ArgsError;

/// What the agent does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// Repair the arguments, then call again.
    InvalidArguments,
    /// What the call names does not exist: look it up again.
    NotFound,
    /// It changed meanwhile: read it again, then decide.
    Conflict,
    /// The user must do something that the message names.
    NeedsUser,
    /// Call again, after what the message names.
    Retry,
    /// A rule forbids it: do not repeat the call; the message says what to do instead.
    Refused,
    /// A fault of the hub: nothing the agent does repairs it.
    Failed,
}

impl Code {
    /// Every code.
    pub const ALL: [Code; 7] = [
        Code::InvalidArguments,
        Code::NotFound,
        Code::Conflict,
        Code::NeedsUser,
        Code::Retry,
        Code::Refused,
        Code::Failed,
    ];

    /// The code's word on the wire.
    pub fn word(self) -> &'static str {
        match self {
            Code::InvalidArguments => "invalid-arguments",
            Code::NotFound => "not-found",
            Code::Conflict => "conflict",
            Code::NeedsUser => "needs-user",
            Code::Retry => "retry",
            Code::Refused => "refused",
            Code::Failed => "failed",
        }
    }
}

/// A tool call's error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fail {
    pub code: Code,
    /// The argument the error is about (`items[2].name`; `arguments` for the whole).
    pub path: Option<String>,
    pub message: String,
}

macro_rules! constructors {
    ($($(#[$doc:meta])* $name:ident => $code:ident),* $(,)?) => {$(
        $(#[$doc])*
        pub fn $name(message: impl Into<String>) -> Fail {
            Fail { code: Code::$code, path: None, message: message.into() }
        }
    )*};
}

impl Fail {
    constructors! {
        /// The arguments are wrong.
        args => InvalidArguments,
        /// What the call names does not exist.
        not_found => NotFound,
        /// It changed meanwhile.
        conflict => Conflict,
        /// The user must act: MESSAGE names what to do.
        needs_user => NeedsUser,
        /// Call again: MESSAGE names the event or the time after which that makes sense.
        retry => Retry,
        /// A rule forbids it: MESSAGE says what to do instead.
        refused => Refused,
    }

    /// A fault of the hub, which writes its line to the log.
    pub fn failed(message: impl Into<String>) -> Fail {
        let message = message.into();
        tracing::error!(error = %message, "a tool call failed in the hub");
        Fail {
            code: Code::Failed,
            path: None,
            message,
        }
    }

    /// The `_meta` value: `{code, path, message}` (no `path` when it is about no argument).
    pub fn meta(&self) -> Value {
        match &self.path {
            Some(path) => {
                json!({"code": self.code.word(), "path": path, "message": self.message})
            }
            None => json!({"code": self.code.word(), "message": self.message}),
        }
    }
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{path}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl From<ArgsError> for Fail {
    fn from(e: ArgsError) -> Fail {
        Fail {
            code: Code::InvalidArguments,
            message: e.message,
            path: Some(e.path),
        }
    }
}

impl From<villa::Error> for Fail {
    fn from(e: villa::Error) -> Fail {
        use villa::Kind;
        let message = e.to_string();
        match e.kind() {
            Kind::NotFound => Fail::not_found(message),
            Kind::Conflict => Fail::conflict(message),
            Kind::Unavailable | Kind::Timeout | Kind::Cancelled => Fail::retry(message),
            Kind::Refused => Fail::refused(message),
            Kind::Invalid => Fail::args(message),
            Kind::Io | Kind::Internal => Fail::failed(message),
        }
    }
}

/// The one table from the codes of the hub's wire to the codes of a tool's error. DATA is the error's: a service that
/// is down starts again only when the user says so.
pub fn of_wire(code: ErrorCode, data: Option<&Value>) -> Code {
    match code {
        ErrorCode::InvalidParams | ErrorCode::TooLarge => Code::InvalidArguments,
        ErrorCode::NoMethod | ErrorCode::NotAllowed => Code::Refused,
        ErrorCode::Unavailable => match data.map(|d| serde_json::from_value(d.clone())) {
            Some(Ok(UnavailableData::Service {
                state: runstav::service::ServiceState::Down,
                sent: false,
                ..
            })) => Code::NeedsUser,
            _ => Code::Retry,
        },
        ErrorCode::Replaced => Code::Retry,
        // a client and a hub that do not speak the same protocol are a fault of the installation
        ErrorCode::Proto | ErrorCode::Internal => Code::Failed,
    }
}

impl From<runstav::wire::Error> for Fail {
    fn from(e: runstav::wire::Error) -> Fail {
        let code = of_wire(e.code, e.data.as_deref());
        if code == Code::Failed {
            return Fail::failed(e.message);
        }
        Fail {
            code,
            path: e.path,
            message: e.message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each code of the hub's wire has one entry in [`of_wire`]. Neither match here or there has a default arm, so a
    /// new wire code does not compile until it has one.
    #[test]
    fn every_wire_code_has_its_tool_code() {
        let want = |code| match code {
            ErrorCode::InvalidParams | ErrorCode::TooLarge => Code::InvalidArguments,
            ErrorCode::NoMethod | ErrorCode::NotAllowed => Code::Refused,
            ErrorCode::Unavailable | ErrorCode::Replaced => Code::Retry,
            ErrorCode::Proto | ErrorCode::Internal => Code::Failed,
        };
        for code in [
            ErrorCode::NoMethod,
            ErrorCode::NotAllowed,
            ErrorCode::Proto,
            ErrorCode::InvalidParams,
            ErrorCode::Internal,
            ErrorCode::TooLarge,
            ErrorCode::Unavailable,
        ] {
            assert_eq!(of_wire(code, None), want(code), "{code:?}");
        }
    }
}
