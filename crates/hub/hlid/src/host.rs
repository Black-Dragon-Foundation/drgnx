//! What the model gateway asks of the hub ([`Host`]).  The hub implements it on its front; the gateway never names the
//! front or the sessions.

use hattr::host::Boxed;
use runstav::wire::Error;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::UnixListener;
use tokio_util::sync::CancellationToken;

/// What serves a session's `gateway.sock`: it gets the bound listener and a token that ends with the session.
pub type Serve = Box<dyn FnOnce(UnixListener, CancellationToken) -> Boxed<'static, ()> + Send>;

/// What the gateway asks of the hub.
pub trait Host: hattr::host::Base {
    /// The gateway of this hub.
    fn gate(&self) -> &crate::gateway::Gate;
    /// Whether the hub holds session SID.
    fn is_live(&self, sid: &str) -> bool;
    /// Session SID's `gateway.sock`: bound and handed to SERVE as a task of the session, the first time; its path every
    /// time.  No such session is `invalid-params`.
    fn session_socket<'a>(
        &'a self,
        sid: &'a str,
        serve: Serve,
    ) -> Boxed<'a, Result<PathBuf, Error>>;
    /// The provider cleared old tool results out of the context of session SID.
    fn tool_results_cleared<'a>(&'a self, sid: &'a str) -> Boxed<'a, ()>;
    /// The provider counted TOKENS of input in session SID, which starts to clear at TRIGGER.
    fn context_input(&self, sid: &str, tokens: u64, trigger: u32);
}

impl<H: Host + ?Sized> Host for Arc<H> {
    fn gate(&self) -> &crate::gateway::Gate {
        (**self).gate()
    }
    fn is_live(&self, sid: &str) -> bool {
        (**self).is_live(sid)
    }
    fn session_socket<'a>(
        &'a self,
        sid: &'a str,
        serve: Serve,
    ) -> Boxed<'a, Result<PathBuf, Error>> {
        (**self).session_socket(sid, serve)
    }
    fn tool_results_cleared<'a>(&'a self, sid: &'a str) -> Boxed<'a, ()> {
        (**self).tool_results_cleared(sid)
    }
    fn context_input(&self, sid: &str, tokens: u64, trigger: u32) {
        (**self).context_input(sid, tokens, trigger);
    }
}
