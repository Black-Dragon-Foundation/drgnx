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
    vec![method!(
        "services/list", ServicesList(Empty) -> ServicesList,
        size: Small,
        classes: [User], writes: false,
        doc: "the processes the hub runs for itself, each with its state",
    )]
}
