//! The two ports of the search over the link of its service ([`muninn::far`]): the link as each side uses it, what the hub does
//! with the lines that the search sends, and the task that has the search open its projects again.

use super::Front;
use crate::link::{Link, NotSent};
use crate::projects::Event;
use crate::service_child::{Handler, Served};
use crate::services::{Boxed, Services};
use muninn::far::{FarIndex, Reply, Wire, answer_host, tell_host};
use muninn::host::Host;
use runstav::service::{LinkCaller, Service};
use runstav::wire::{Error, ErrorCode};
use serde_json::Value;
use std::sync::{Arc, Weak};

/// The link as the process of the search has it.
pub(crate) struct Line(pub(crate) Arc<Link>);

impl Wire for Line {
    fn call(&self, method: &'static str, params: Value) -> Result<Reply, Error> {
        let answer = self.0.call(method, params, None).map_err(|why| {
            let (code, why) = match why {
                NotSent::Ended => (ErrorCode::Unavailable, "the hub has ended"),
                NotSent::Full => (
                    ErrorCode::Unavailable,
                    "too many questions wait for the hub",
                ),
                NotSent::TooLong => (ErrorCode::TooLarge, "the question is over the line limit"),
            };
            Error::new(code, format!("`{method}`: {why}"))
        })?;
        Ok(Box::pin(async move {
            match answer.await {
                Ok(reply) => reply.map(|answer| answer.result),
                Err(_) => Err(Error::new(
                    ErrorCode::Unavailable,
                    format!("`{method}`: the hub ended before it answered"),
                )),
            }
        }))
    }

    fn tell(&self, event: &'static str, data: Value) -> bool {
        self.0.event(event, data)
    }
}

/// The link as the hub has it: the one of the process that runs now.
pub(super) struct ToSearch(pub(super) Arc<Services>);

impl Wire for ToSearch {
    fn call(&self, method: &'static str, params: Value) -> Result<Reply, Error> {
        // sent now, so the calls cross in their order; a search that does not run is an answer
        let answer = self.0.call(Service::Index, method, params, None);
        Ok(Box::pin(async move { Ok(answer.await?.result) }))
    }

    /// The port of the hub has questions only. What the search hears with no question are the feeds and the bus.
    fn tell(&self, event: &'static str, _: Value) -> bool {
        tracing::warn!(event, "the hub tells its search no such event");
        false
    }
}

/// What serves the calls and the events of the search's process in the hub of FRONT.
pub(crate) fn hub_side(front: &Arc<Front>) -> Arc<dyn Handler> {
    Arc::new(HubSide {
        front: Arc::downgrade(front),
        far: front.search.far.clone(),
    })
}

struct HubSide {
    front: Weak<Front>,
    far: Arc<FarIndex>,
}

impl Handler for HubSide {
    /// A step of a project is done when this returns, and not when its answer is awaited: the calls of the link count in the
    /// order of their lines.
    fn call(
        self: Arc<Self>,
        method: String,
        params: Value,
        _: Option<LinkCaller>,
    ) -> Boxed<'static, Result<Served, Error>> {
        let reply = if FarIndex::answers(&method) {
            self.far.answer(&method, params)
        } else {
            let host = self.front.upgrade().map(|front| front as Arc<dyn Host>);
            host.and_then(|host| answer_host(host, &method, params))
        };
        Box::pin(async move {
            let Some(reply) = reply else {
                return Err(Error::new(
                    ErrorCode::NoMethod,
                    format!("the hub takes no such call from its search: {method}"),
                ));
            };
            Ok(Served {
                result: reply.await?,
                ignored: Vec::new(),
            })
        })
    }

    fn event(&self, event: &str, data: Value) {
        if FarIndex::answers(event) {
            self.far.told(event, data);
            return;
        }
        let Some(front) = self.front.upgrade() else {
            return;
        };
        if !tell_host(&*front, event, data) {
            tracing::warn!(
                event,
                "the search tells an event that the hub does not take"
            );
        }
    }

    /// The process has ended, after its last line: who follows a project hears the end, and each project is to be opened
    /// again by the next process.
    fn ended(&self) {
        self.far.ended();
        if let Some(front) = self.front.upgrade() {
            annall::done(
                front.opens.apply(Event::IndexEnded),
                "the end of the search's process",
            );
        }
    }
}

/// Follows the state of the search's process and the list of the projects.
pub(crate) async fn follow(_front: Weak<Front>) {
    // stub of the red run
}
