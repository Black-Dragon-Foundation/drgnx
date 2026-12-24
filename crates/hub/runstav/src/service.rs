//! The services that the hub keeps as processes of their own, and the lines of the link between the hub and each
//! (docs/develop/hub.md, "Services"). The link is one end of a socket pair at fd 3 of the service; it carries
//! [`crate::wire`]'s answers and events, and [`LinkRequest`]s both ways. No client sees these lines.

use crate::registry::Class;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The calls in flight on one link, each way. The next one gets `unavailable` at once.
pub const IN_FLIGHT: usize = 256;

/// The method of a service's first line: its build and which service it is. The hub ends a service of another build.
pub const HELLO: &str = "link/hello";

/// A service the hub starts as a process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Service {
    Runners,
    Index,
    Sessions,
}

impl Service {
    pub fn name(self) -> &'static str {
        match self {
            Service::Runners => "runners",
            Service::Index => "index",
            Service::Sessions => "sessions",
        }
    }
}

/// A service's state as a client reads it: the name of the state of the hub's supervisor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkRequest {
    pub id: u64,
    pub method: String,
    pub params: Value,
    /// Who made a call the hub forwards; none for a call of a service into the hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<LinkCaller>,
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
        for service in [Service::Runners, Service::Index, Service::Sessions] {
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
