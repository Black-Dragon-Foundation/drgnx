//! The jobs service's side of its link (`ratatoskr service runners`): the rows of `exec/*`, `jobs/*` and `runners/*`
//! that the hub forwards, with the hub behind the link ([`leidangr::port`]).

use crate::link::Link;
use crate::service_child::{Handler, Served};
use crate::services::Boxed;
use runstav::service::LinkCaller;
use runstav::wire;
use serde_json::Value;
use std::sync::Arc;

/// The handler of the jobs service, whose hub is at the other end of HUB.
pub fn handler(_hub: Arc<Link>) -> Arc<dyn Handler> {
    Arc::new(Service)
}

struct Service;

impl Handler for Service {
    fn call(
        self: Arc<Self>,
        _method: String,
        _params: Value,
        _caller: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, wire::Error>> {
        Box::pin(async {
            Ok(Served {
                result: Value::Null,
                ignored: Vec::new(),
            })
        })
    }
}
