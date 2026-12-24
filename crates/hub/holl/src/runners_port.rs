//! The hub's side of the jobs service's link: what serves the service's calls ([`leidangr::port`]).

use crate::front::Front;
use crate::link::Link;
use crate::service_child::{Handler, Served};
use crate::services::Boxed;
use runstav::service::LinkCaller;
use runstav::wire;
use serde_json::Value;
use std::sync::Arc;

#[cfg(test)]
mod tests;

/// The handler of the calls that the jobs service makes into FRONT's hub.
pub fn handler(_front: Arc<Front>) -> Arc<dyn Handler> {
    Arc::new(Hub)
}

struct Hub;

impl Handler for Hub {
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

    fn linked(&self, _link: Arc<Link>) {}
}
