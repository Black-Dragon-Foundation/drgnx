//! The base of each connection between the hub and a crate of the hub (`docs/develop/hub.md`, "Crates of the hub"):
//! [`Base`], which each `Host` trait extends, and [`Boxed`], the future of a `Host` or a port.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

/// A port's future: owned, sent across threads.
pub type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What each part reads of the hub.
pub trait Base: Send + Sync {
    /// The hub's settings.
    fn settings(&self) -> &Arc<crate::Settings>;
    /// The change bus.
    fn bus(&self) -> &straumr::Bus;
    /// EVENT with DATA to every editor.
    fn broadcast(&self, event: &str, data: Value);
}

/// A shared hub is the hub.
impl<H: Base + ?Sized> Base for Arc<H> {
    fn settings(&self) -> &Arc<crate::Settings> {
        (**self).settings()
    }
    fn bus(&self) -> &straumr::Bus {
        (**self).bus()
    }
    fn broadcast(&self, event: &str, data: Value) {
        (**self).broadcast(event, data);
    }
}
