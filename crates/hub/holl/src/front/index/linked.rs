//! The two ports of the search over the link of its service ([`muninn::far`]): the link as each side uses it, and what the
//! hub does with the lines that the search sends.

use crate::link::Link;
use crate::service_child::{Handler, NoCalls};
use muninn::far::{Reply, Wire};
use runstav::wire::{Error, ErrorCode};
use serde_json::Value;
use std::sync::Arc;

use super::Front;

/// The link as the process of the search has it.
pub(crate) struct Line(pub(crate) Arc<Link>);

impl Wire for Line {
    fn call(&self, _method: &'static str, _params: Value) -> Result<Reply, Error> {
        Err(Error::new(ErrorCode::Unavailable, "STUB".to_owned()))
    }

    fn tell(&self, event: &'static str, data: Value) -> bool {
        self.0.event(event, data)
    }
}

/// What serves the calls and the events of the search's process in the hub of FRONT.
pub(crate) fn hub_side(_front: &Arc<Front>) -> Arc<dyn Handler> {
    Arc::new(NoCalls)
}
