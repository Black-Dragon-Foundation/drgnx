//! What crosses the socket, one JSON object per line: requests `{id, method, params}`, answers `{id, result,
//! ignored?, truncated?}` or `{id, error: {code, message, path?}}`, and events `{event, data, truncated?}`.  A request
//! without `id` is a notification.  Not JSON-RPC: there is no `jsonrpc` key and error codes are strings.

use crate::cap::Truncated;
use crate::service::{Service, ServiceState};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A request's id: a number or a string, answered as it came.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    Num(u64),
    Str(String),
}

/// A request; `params` is `{}` when absent, `id` absent makes it a notification.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Id>,
    pub method: String,
    #[serde(default = "empty_object")]
    pub params: Value,
}

fn empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

/// A successful answer; `ignored` (the params' keys the method dropped, as dotted paths) is left out when empty.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub id: Id,
    pub result: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
    /// The lists of `result` that were cut to their caps ([`crate::cap`]); left out when none was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncated: Vec<Truncated>,
}

/// A refused or failed request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorAnswer {
    pub id: Id,
    pub error: Error,
}

/// What went wrong; `path` (where in the params) and `data` (what a client can act on, as JSON-RPC 2.0's error `data`
/// member) are left out when there is none.  Make one with [`Error::new`], then [`Error::with_path`] and
/// [`Error::with_data`]: no site builds the struct by hand, so a new member costs no edit at them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Boxed: an error is the `Err` of nearly every check, and a value inline would make each of them large.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Box<Value>>,
}

impl Error {
    /// An error with CODE and MESSAGE, no path and no data.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Error {
        Error {
            code,
            message: message.into(),
            path: None,
            data: None,
        }
    }

    /// This error at PATH in the params (`a.b[0]`).
    #[must_use]
    pub fn with_path(mut self, path: impl Into<String>) -> Error {
        self.path = Some(path.into());
        self
    }

    /// This error at PATH, when there is one.
    #[must_use]
    pub fn with_path_opt(mut self, path: Option<String>) -> Error {
        self.path = path;
        self
    }

    /// This error with DATA.
    #[must_use]
    pub fn with_data(mut self, data: Value) -> Error {
        self.data = Some(Box::new(data));
        self
    }
}

/// The contract's error codes, in the dispatcher's order (design 4.3), and `internal` for a handler's failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorCode {
    NoMethod,
    NotAllowed,
    Proto,
    InvalidParams,
    Internal,
    /// The answer (or a line of the client's) is over a limit; the error's `data` is [`TooLargeData`].
    TooLarge,
    /// What serves the method cannot answer now; the error's `data` is [`UnavailableData`].
    Unavailable,
    /// A newer call of the same kind came before this one ended: only the newer one is answered.
    Replaced,
}

/// The `data` of an `unavailable` error: what cannot answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum UnavailableData {
    /// The service of the method does not run, has [`crate::service::IN_FLIGHT`] calls in flight, or its link ended
    /// with the call in flight.
    Service {
        service: Service,
        state: ServiceState,
        /// False: the call did not reach the service. True: the link ended with the call in flight, so its outcome is
        /// not known.
        sent: bool,
    },
}

/// The `data` of a `too-large` error: what was too large and how to ask for less.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TooLargeData {
    /// The method whose answer it was, when the sender knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// The answer's size; at least this many bytes where the sender refused it from a lower bound, before it wrote it.
    pub bytes: u64,
    pub limit: u64,
    /// The params of the method that make an answer smaller (a page's `limit` and `cursor`, a byte range's
    /// `max_bytes`, a filter).
    pub narrow: Vec<String>,
}

impl Error {
    /// The error of a call that SERVICE, in STATE, cannot answer. SENT: the call reached it and the link ended, so its
    /// outcome is not known; SHOWS then names the read that shows it. Its `data` is [`UnavailableData`].
    pub fn unavailable(
        service: Service,
        state: ServiceState,
        sent: bool,
        shows: Option<&str>,
    ) -> Error {
        let name = service.name();
        let message = match (sent, state) {
            (true, _) => {
                let shows = shows.map_or(String::new(), |read| format!(" `{read}` shows it."));
                format!(
                    "The link to the {name} service ended with this call in flight: its outcome is not known.{shows}"
                )
            }
            // a running service refuses a call only for the calls it already has
            (false, ServiceState::Running) => format!(
                "The {name} service has {} calls in flight. The call did not reach it: send it again.",
                crate::service::IN_FLIGHT
            ),
            // nothing starts it but its user
            (false, ServiceState::Down) => format!(
                "The {name} service is down. The call did not reach it: `drgnx services restart {name}` starts it again."
            ),
            (false, state) => {
                let is = match state {
                    ServiceState::Backoff => "in backoff",
                    other => other.name(),
                };
                format!(
                    "The {name} service is {is}. The call did not reach it: send it again when it runs."
                )
            }
        };
        let data = UnavailableData::Service {
            service,
            state,
            sent,
        };
        let data = serde_json::json!(data);
        Error::new(ErrorCode::Unavailable, message).with_data(data)
    }

    /// The error for an answer of METHOD (when known) that was BYTES long where LIMIT is the most; NARROW names the
    /// params that ask for less.  Its `data` is [`TooLargeData`].
    pub fn too_large(method: Option<&str>, bytes: u64, limit: u64, narrow: Vec<String>) -> Error {
        let what = method.map_or("The answer".to_string(), |m| format!("The answer of {m}"));
        let how = if narrow.is_empty() {
            "This method has no param that asks for less.".to_string()
        } else {
            format!(
                "Ask for less: {}.",
                narrow
                    .iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let data = TooLargeData {
            method: method.map(str::to_string),
            bytes,
            limit,
            narrow,
        };
        Error::new(
            ErrorCode::TooLarge,
            format!("{what} is {bytes} bytes. The limit is {limit} bytes. {how}"),
        )
        .with_data(serde_json::to_value(data).expect("plain data serializes"))
    }
}

/// The event that stands for an event over the limit: NAME is the event's (when known), BYTES its size. A subscriber
/// reads again what the event announced (the bus: from the version it has).
pub fn too_large_event(name: Option<&str>, bytes: u64, limit: u64) -> Event {
    Event {
        event: "too-large".into(),
        data: serde_json::json!({"event": name, "bytes": bytes, "limit": limit}),
        truncated: Vec::new(),
    }
}

/// Something the hub tells a client unasked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub event: String,
    pub data: Value,
    /// The lists of `data` that were cut to their caps ([`crate::cap`]); left out when none was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncated: Vec<Truncated>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_params_default_to_an_empty_object() {
        let r: Request = serde_json::from_value(json!({"id": 1, "method": "ping"})).unwrap();
        assert_eq!(r.id, Some(Id::Num(1)));
        assert_eq!(r.params, json!({}));
        let n: Request =
            serde_json::from_value(json!({"method": "x", "params": {"a": 1}})).unwrap();
        assert_eq!(n.id, None);
        let s: Request = serde_json::from_value(json!({"id": "a7", "method": "x"})).unwrap();
        assert_eq!(s.id, Some(Id::Str("a7".into())));
    }

    #[test]
    fn answers_and_errors_have_the_contract_shape() {
        let a = Answer {
            id: Id::Num(3),
            result: json!(true),
            ignored: vec![],
            truncated: vec![],
        };
        assert_eq!(
            serde_json::to_value(&a).unwrap(),
            json!({"id": 3, "result": true})
        );
        let a = Answer {
            ignored: vec!["env[0].x".into()],
            ..a
        };
        assert_eq!(
            serde_json::to_value(&a).unwrap(),
            json!({"id": 3, "result": true, "ignored": ["env[0].x"]})
        );
        let e = ErrorAnswer {
            id: Id::Str("q".into()),
            error: Error::new(ErrorCode::InvalidParams, "m"),
        };
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            json!({"id": "q", "error": {"code": "invalid-params", "message": "m"}})
        );
        // `path` and `data` are members of the one error shape, left out when there are none
        let with = ErrorAnswer {
            id: Id::Num(1),
            error: Error::new(ErrorCode::InvalidParams, "m")
                .with_path("a.b")
                .with_data(json!({"x": 1})),
        };
        assert_eq!(
            serde_json::to_value(&with).unwrap(),
            json!({"id": 1, "error": {"code": "invalid-params", "message": "m", "path": "a.b", "data": {"x": 1}}})
        );
        let codes: Vec<Value> = [
            ErrorCode::NoMethod,
            ErrorCode::NotAllowed,
            ErrorCode::Proto,
            ErrorCode::InvalidParams,
            ErrorCode::Internal,
        ]
        .iter()
        .map(|c| serde_json::to_value(c).unwrap())
        .collect();
        assert_eq!(
            codes,
            vec![
                json!("no-method"),
                json!("not-allowed"),
                json!("proto"),
                json!("invalid-params"),
                json!("internal")
            ]
        );
        let ev = Event {
            event: "challenge".into(),
            data: json!({"nonce": "00"}),
            truncated: vec![],
        };
        assert_eq!(
            serde_json::to_value(&ev).unwrap(),
            json!({"event": "challenge", "data": {"nonce": "00"}})
        );
    }
}
