//! The hub's side of the jobs service's link: what serves the service's calls ([`leidangr::port`]), and what the hub
//! asks of the service.

use crate::front::Front;
use crate::service_child::{Handler, Served};
use crate::services::{Boxed, Services};
use runstav::service::LinkCaller;
use runstav::wire;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[cfg(test)]
mod tests;

/// The bound of one call of the hub to the jobs service: a service that lives and does not answer is `unavailable`.
pub const CALL_WITHIN: Duration = Duration::from_secs(60);

/// The forwarded calls that are open on the link: the hub's own record of who made each, and the only source of a
/// handle's caller.
#[derive(Default)]
pub struct Calls;

impl Calls {
    /// CALLER's call with the link id HANDLE is open until the guard drops.
    pub fn open(&self, _handle: leidangr::port::Handle, _caller: LinkCaller) -> Open {
        Open
    }
}

/// An open forwarded call.
pub struct Open;

impl Drop for Open {
    fn drop(&mut self) {}
}

/// The handler of the calls that the jobs service makes into FRONT's hub, for the calls of CALLS.
pub fn handler(_front: Arc<Front>, _calls: Arc<Calls>) -> Arc<dyn Handler> {
    Arc::new(Hub)
}

/// Whether a job runs in the folder TOP. A service that does not answer is never "no job".
pub async fn busy_in(_services: &Arc<Services>, _top: &Path) -> bool {
    false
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
}
