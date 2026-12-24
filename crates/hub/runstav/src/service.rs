//! The services that the hub keeps as processes of their own, and the lines of the link between the hub and each
//! (docs/develop/hub.md, "Services"). The link is one end of a socket pair at fd 3 of the service; it carries
//! [`crate::wire`]'s answers and events, and [`LinkRequest`]s both ways. No client sees these lines.

use crate::registry::Class;
use crate::wire;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The calls in flight on one link, each way. The next one gets `unavailable` at once.
pub const IN_FLIGHT: usize = 256;

/// The method of a service's first line: its build and which service it is. The hub ends a service of another build.
pub const HELLO: &str = "link/hello";

/// A service says that it owns a bus store: which, its instance and its version.
pub const REGISTER: &str = "link/register";

/// The hub gives a service the settings it runs on.
pub const SETTINGS: &str = "link/settings";

/// The hub waits no longer for the calls it names (`ids`): the client that made them is gone.
pub const GONE: &str = "link/gone";

/// The events of the bus that cross a link: a change of a store, and a subscriber's resync.
pub const CHANGE: &str = "bus/change";
pub const RESYNC: &str = "bus/resync";

/// The hub asks a service to finish what it must before the link ends; it answers when it has.
pub const PREPARE_STOP: &str = "link/prepare-stop";

/// A service names the process groups of its own children ([`LinkGroups`]), at each change.
pub const GROUPS: &str = "link/groups";

/// The hub gives a service the secrets that it declares, by name.
pub const SECRETS: &str = "link/secrets";

/// The process groups of a service's children, for the hub to record and to end after the service. A job's process is
/// never one of them: it outlives the service on purpose.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkGroups {
    pub groups: Vec<LinkGroup>,
}

/// One process group, by its leader.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkGroup {
    pub pid: i32,
    pub start_time: u64,
    pub boot_id: String,
}

/// The calls that each service makes into the hub over its link. The hub refuses every other method, but those of the
/// service's own port (`muninn::far` for the search).
pub const INTO_HUB: &[&str] = &[HELLO, REGISTER];

/// The calls the hub makes into each service that are no method of the registry (those cross with their own name). A
/// service's own port adds its calls.
pub const INTO_SERVICE: &[&str] = &[SETTINGS, SECRETS, PREPARE_STOP];

/// A service the hub starts as a process.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum Service {
    Runners,
    Index,
}

impl Service {
    /// The registry: each service there is.
    pub const ALL: [Service; 2] = [Service::Runners, Service::Index];

    pub fn name(self) -> &'static str {
        match self {
            Service::Runners => "runners",
            Service::Index => "index",
        }
    }
}

/// A service's state as a client reads it: the name of the state of the hub's supervisor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceState {
    Starting,
    Running,
    Backoff,
    Down,
}

impl ServiceState {
    pub fn name(self) -> &'static str {
        match self {
            ServiceState::Starting => "starting",
            ServiceState::Running => "running",
            ServiceState::Backoff => "backoff",
            ServiceState::Down => "down",
        }
    }
}

/// The params of [`HELLO`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub build: String,
    pub service: Service,
    /// The hub's bus stores whose changes the hub sends to this service.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub follows: Vec<String>,
}

/// Who made a call that the hub forwards: the connection's class, its session and job, and the connection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkCaller {
    pub class: Class,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    pub conn_id: u64,
}

/// One call on a link: the method and the client's params as they came (the service decodes them), and who made it.
/// `id` is the link's, not the client's.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkRequest {
    pub id: u64,
    pub method: String,
    pub params: Value,
    /// Who made a call the hub forwards; none for a call of a service into the hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<LinkCaller>,
}

/// The params of [`REGISTER`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Register {
    pub store: straumr::StoreId,
    pub instance_id: String,
    pub version: u64,
}

/// A call's result on a link.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkAnswer {
    pub id: u64,
    pub result: Value,
    /// As [`wire::Answer::ignored`], for a call the hub forwards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
    /// The generation of the followed state that the answer saw (0: it speaks of none). The hub waits for it before it
    /// gives the answer on (`leidangr::port::live`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generation: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A call's failure on a link.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkFailure {
    pub id: u64,
    pub error: wire::Error,
}

// A link line carries a client's params and results, and those can hold a key. The `Debug` of each shows which line it
// is and its size, never the payload.

/// The size of VALUE as it crosses.
fn size(value: &impl Serialize) -> usize {
    serde_json::to_string(value).map_or(0, |text| text.len())
}

impl std::fmt::Debug for LinkRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkRequest")
            .field("id", &self.id)
            .field("method", &self.method)
            .field("bytes", &size(&self.params))
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for LinkAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkAnswer")
            .field("id", &self.id)
            .field("bytes", &size(&self.result))
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for LinkFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkFailure")
            .field("id", &self.id)
            .field("code", &self.error.code)
            .field("bytes", &size(&self.error))
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for LinkEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkEvent")
            .field("event", &self.event)
            .field("bytes", &size(&self.data))
            .finish()
    }
}

/// What one side of a link tells the other with no answer.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkEvent {
    pub event: String,
    pub data: Value,
}

/// One line of a link.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum LinkLine {
    Request(LinkRequest),
    Answer(LinkAnswer),
    Failure(LinkFailure),
    Event(LinkEvent),
}

/// A line that is no link line: its size and where its reading failed. It never holds a part of the line, which may hold
/// a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadLine {
    pub bytes: usize,
    pub column: usize,
    /// `syntax`, `data` or `end`.
    pub what: &'static str,
}

impl std::fmt::Display for BadLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a line of {} bytes that is no link line ({} at column {})",
            self.bytes, self.what, self.column
        )
    }
}

/// LINE as the link line it is.
pub fn decode(line: &str) -> Result<LinkLine, BadLine> {
    let bad = |e: serde_json::Error| BadLine {
        bytes: line.len(),
        column: e.column(),
        what: match e.classify() {
            serde_json::error::Category::Syntax => "syntax",
            serde_json::error::Category::Eof => "end",
            serde_json::error::Category::Data | serde_json::error::Category::Io => "data",
        },
    };
    let value: Value = serde_json::from_str(line).map_err(bad)?;
    // the member that only one kind of line has says which it is
    let has = |key| value.get(key).is_some();
    if has("method") {
        serde_json::from_value(value).map(LinkLine::Request)
    } else if has("error") {
        serde_json::from_value(value).map(LinkLine::Failure)
    } else if has("event") {
        serde_json::from_value(value).map(LinkLine::Event)
    } else {
        serde_json::from_value(value).map(LinkLine::Answer)
    }
    .map_err(bad)
}

/// LINE as the text that crosses, with no newline.
pub fn encode(line: &LinkLine) -> String {
    serde_json::to_string(line).expect("a link line is plain data")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{Error, ErrorCode};
    use serde_json::json;

    /// The lines of the link are these bytes: the two sides are one build, and a service of another build is refused at
    /// its hello.
    #[test]
    fn the_lines_of_a_link_are_these() {
        let hello = Hello {
            build: "b1".into(),
            service: Service::Runners,
            follows: Vec::new(),
        };
        let text = serde_json::to_string(&hello).expect("a hello encodes");
        assert_eq!(text, r#"{"build":"b1","service":"runners"}"#);
        // the change that tells a client which services to read again
        let delta = straumr::Delta::Services {
            names: ["runners".to_string()].into(),
        };
        assert_eq!(
            serde_json::to_string(&delta).expect("a delta encodes"),
            r#"{"kind":"services","names":["runners"]}"#
        );
        let call = LinkRequest {
            id: 7,
            method: "exec/list".into(),
            params: json!({"all": true}),
            caller: Some(LinkCaller {
                class: Class::Agent,
                sid: Some("s1".into()),
                job: None,
                conn_id: 3,
            }),
        };
        assert_eq!(
            serde_json::to_string(&call).expect("a call encodes"),
            r#"{"id":7,"method":"exec/list","params":{"all":true},"caller":{"class":"agent","sid":"s1","conn_id":3}}"#
        );
        for service in [Service::Runners, Service::Index] {
            let wire = serde_json::to_value(service).expect("a name");
            assert_eq!(wire, json!(service.name()));
        }
        for state in [
            ServiceState::Starting,
            ServiceState::Running,
            ServiceState::Backoff,
            ServiceState::Down,
        ] {
            let wire = serde_json::to_value(state).expect("a name");
            assert_eq!(wire, json!(state.name()));
        }
    }

    fn request(params: Value) -> LinkLine {
        LinkLine::Request(LinkRequest {
            id: 7,
            method: "env/set".into(),
            params,
            caller: None,
        })
    }

    /// Each kind of line is read back as it was written.
    #[test]
    fn a_link_line_is_read_back_as_its_kind() {
        let lines = [
            request(json!({"a": 1})),
            LinkLine::Answer(LinkAnswer {
                id: 7,
                result: json!(null),
                ignored: vec!["x".into()],
                generation: 0,
            }),
            LinkLine::Failure(LinkFailure {
                id: 8,
                error: wire::Error::new(wire::ErrorCode::Internal, "no"),
            }),
            LinkLine::Event(LinkEvent {
                event: "bus/change".into(),
                data: json!({}),
            }),
        ];
        for line in lines {
            assert_eq!(decode(&encode(&line)), Ok(line));
        }
    }

    /// No debug text of a link line holds what the line carries: params and results hold keys.
    #[test]
    fn the_debug_text_of_a_link_line_holds_no_payload() {
        const KEY: &str = "sk-canary-9a8b7c";
        let lines = [
            request(json!({"vars": {"KEY": KEY}})),
            LinkLine::Answer(LinkAnswer {
                id: 7,
                result: json!({"secret": KEY}),
                ignored: vec![KEY.into()],
                generation: 0,
            }),
            LinkLine::Failure(LinkFailure {
                id: 7,
                error: wire::Error::new(wire::ErrorCode::InvalidParams, KEY)
                    .with_data(json!({"got": KEY})),
            }),
            LinkLine::Event(LinkEvent {
                event: "e".into(),
                data: json!([KEY]),
            }),
        ];
        for line in lines {
            let text = format!("{line:?}");
            assert!(!text.contains("canary"), "{text}");
            assert!(text.contains("bytes"), "the size is named: {text}");
        }
        let text = format!("{:?}", request(json!({"k": KEY})));
        assert!(text.contains('7') && text.contains("env/set"), "{text}");
    }

    /// A line that does not decode makes an error with no part of the line in it.
    #[test]
    fn a_bad_link_line_quotes_nothing_of_itself() {
        const KEY: &str = "sk-canary-9a8b7c";
        for line in [
            format!(r#"{{"id":"{KEY}","method":"env/set","params":{{}}}}"#),
            format!(r#"{{"id":1,"method":"env/set","params":{{}},"{KEY}":1}}"#),
            format!(r#"{{"id":1,"result":"{KEY}""#),
            format!(r#""{KEY}""#),
        ] {
            let bad = decode(&line).expect_err("no link line");
            for text in [bad.to_string(), format!("{bad:?}")] {
                assert!(!text.contains("canary"), "{text}");
            }
            assert_eq!(bad.bytes, line.len());
        }
    }

    /// A call that did not reach the service says that it may be sent again; one that did says that its outcome is not
    /// known, and which read shows it.
    #[test]
    fn an_unavailable_call_says_whether_its_outcome_is_known() {
        let e = Error::unavailable(Service::Runners, ServiceState::Backoff, false, None);
        assert_eq!(e.code, ErrorCode::Unavailable);
        assert_eq!(
            e.message,
            "The runners service is in backoff. The call did not reach it: send it again when it runs."
        );
        assert_eq!(
            e.data.as_deref(),
            Some(
                &json!({"kind": "service", "service": "runners", "state": "backoff", "sent": false})
            )
        );
        let e = Error::unavailable(Service::Index, ServiceState::Running, false, None);
        assert_eq!(
            e.message,
            "The index service has 256 calls in flight. The call did not reach it: send it again."
        );
        let e = Error::unavailable(
            Service::Runners,
            ServiceState::Down,
            true,
            Some("ratatoskr jobs"),
        );
        assert_eq!(
            e.message,
            "The link to the runners service ended with this call in flight: its outcome is not known. `ratatoskr jobs` shows it."
        );
        assert_eq!(e.data.as_deref().map(|d| &d["sent"]), Some(&json!(true)));
    }
}
