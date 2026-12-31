//! The services the hub runs as processes of their own (docs/develop/hub.md, "Services"). A change of the list is a
//! `bus/change` of the store `services` (docs/develop/bus.md); `services/list` is the read.

use super::{Empty, method};
use crate::registry::Method;
use crate::service::{Service, ServiceState};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use straumr::Cursor;

/// One service.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceEntry {
    pub service: Service,
    pub state: ServiceState,
    /// The process of a running one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Why one that does not run does not: its last end, or why it is down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The step of the start of one that is `starting`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<StartStep>,
    /// When that step began, RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 40))]
    pub since: Option<String>,
}

/// What a `starting` service is at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum StartStep {
    /// Its process is started and has not said hello.
    Hello,
    /// It said hello, and the lines that come before `running` are not all answered.
    FirstLines,
}

/// `services/restart`'s params.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RestartParams {
    pub service: Service,
}

/// `services/list`'s answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServicesList {
    /// One for each service that the hub keeps.
    #[schemars(length(max = 8))]
    pub services: Vec<ServiceEntry>,
    /// The `services` store's place on the change bus, read before the rows.
    pub cursor: Option<Cursor>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "services/list", ServicesList(Empty) -> ServicesList,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the processes the hub runs for itself, each with its state",
        ),
        method!(
            "services/restart", ServicesRestart(RestartParams) -> bool,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "start a service's process again, from any state; its count of ends starts new",
        ),
    ]
}
