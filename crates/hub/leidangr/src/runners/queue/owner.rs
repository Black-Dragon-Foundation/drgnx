//! The queue's owner thread. STUB: the red run's wrong values; the real code follows.

use super::*;

/// What a batch gives the job layer.
pub struct Out {
    pub fx: Ticked,
}

impl Queue {
    pub fn take_out(&self) -> Option<mpsc::UnboundedReceiver<Out>> {
        None
    }

    pub fn tick_soon(&self) {}

    pub async fn send_link(&self, _ev: LinkEvent) {}

    pub async fn submit_owned(
        self: &Arc<Self>,
        _s: Submit,
    ) -> villa::Result<Result<Option<Slot>, String>> {
        Err(villa::Error::cancelled("stub"))
    }

    pub async fn restore_owned(
        &self,
        _kept: Kept,
        _alive: std::collections::HashSet<String>,
    ) -> villa::Result<()> {
        Ok(())
    }

    pub async fn ask_owner<R: Send + 'static>(
        &self,
        _f: impl FnOnce(&Queue) -> R + Send + 'static,
    ) -> villa::Result<R> {
        Err(villa::Error::cancelled("stub"))
    }

    #[cfg(test)]
    pub(super) fn owner_depth(&self) -> usize {
        0
    }

    #[cfg(test)]
    pub(super) fn owner_held(&self) -> usize {
        0
    }
}
