//! The base of each connection between the hub and a crate of the hub (`docs/develop/hub.md`, "Crates of the hub"):
//! [`Base`], which the `Host` trait of a part of the hub's process extends, [`Reader`], which the `Host` of a part that can
//! also run in a service extends, and [`Boxed`], the future of a `Host` or a port.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

use crate::reads::Reads;

/// A port's future: owned, sent across threads.
pub type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What each part reads of the hub, in the hub's process or in a service.
pub trait Reader: Send + Sync {
    /// The settings as they are now, by name.
    fn reads(&self) -> Arc<dyn Reads>;
    /// The change bus.
    fn bus(&self) -> &straumr::Bus;
    /// EVENT with DATA to every editor.
    fn broadcast(&self, event: &str, data: Value);
}

/// What a part has that lives in the hub's process only.
pub trait Base: Reader {
    /// The hub's settings.
    fn settings(&self) -> &Arc<crate::Settings>;
}

/// A shared hub is the hub.
impl<H: Reader + ?Sized> Reader for Arc<H> {
    fn reads(&self) -> Arc<dyn Reads> {
        (**self).reads()
    }
    fn bus(&self) -> &straumr::Bus {
        (**self).bus()
    }
    fn broadcast(&self, event: &str, data: Value) {
        (**self).broadcast(event, data);
    }
}

impl<H: Base + ?Sized> Base for Arc<H> {
    fn settings(&self) -> &Arc<crate::Settings> {
        (**self).settings()
    }
}
