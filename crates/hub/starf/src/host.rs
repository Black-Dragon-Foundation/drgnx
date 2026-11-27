//! What starf's code reaches of the hub: [`stjorn::host::Host`] and starf's own parts of it.  `ratatoskr::Front`
//! implements it.

use std::sync::{Arc, Weak};

/// The hub as the work facts and the timeline see it.
pub trait Host: stjorn::host::Host {
    /// The timeline's snapshots (`timeline()` is stjorn's port to it).
    fn timelines(&self) -> &crate::timeline::Timeline;
    fn machines(&self) -> &crate::work::machines::Machines;
    fn asks(&self) -> &crate::work::asks::Asks;
    fn stamps(&self) -> &Arc<crate::work::conclusions::Stamps>;
    fn presence(&self) -> &Arc<crate::work::presence::Live>;
    fn traces(&self) -> &Arc<crate::work::trace::Traces>;
    /// This hub, held weakly (a session's trace keeps it; none before the hub serves).
    fn me(&self) -> Weak<dyn Host>;
}

impl<H: Host + ?Sized> Host for Arc<H> {
    fn timelines(&self) -> &crate::timeline::Timeline {
        (**self).timelines()
    }
    fn machines(&self) -> &crate::work::machines::Machines {
        (**self).machines()
    }
    fn asks(&self) -> &crate::work::asks::Asks {
        (**self).asks()
    }
    fn stamps(&self) -> &Arc<crate::work::conclusions::Stamps> {
        (**self).stamps()
    }
    fn presence(&self) -> &Arc<crate::work::presence::Live> {
        (**self).presence()
    }
    fn traces(&self) -> &Arc<crate::work::trace::Traces> {
        (**self).traces()
    }
    fn me(&self) -> Weak<dyn Host> {
        (**self).me()
    }
}
