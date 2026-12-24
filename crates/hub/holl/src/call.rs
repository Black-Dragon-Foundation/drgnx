//! The handle of one call that the hub forwards to a part behind a port: the port's rows find the caller by it. Only
//! the hub makes one; the handle of a call that has ended is refused.

use crate::dispatch::Caller;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A call of CALLER, while it is open.
#[derive(Clone)]
pub struct Call {
    caller: Caller,
    open: Arc<AtomicBool>,
}

impl Call {
    /// The caller; refused once the call has ended.
    pub(crate) fn caller(&self) -> villa::Result<&Caller> {
        if !self.open.load(Ordering::SeqCst) && self.caller.conn_id == u64::MAX {
            return Err(villa::Error::refused("the call has ended"));
        }
        Ok(&self.caller)
    }
}

/// An open call: dropping it ends the call, so every copy of its handle is refused from then on.
pub struct Open(Call);

impl Open {
    pub fn new(c: &Caller) -> Self {
        Open(Call {
            caller: c.clone(),
            open: Arc::new(AtomicBool::new(true)),
        })
    }
}

impl std::ops::Deref for Open {
    type Target = Call;
    fn deref(&self) -> &Call {
        &self.0
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.0.open.store(false, Ordering::SeqCst);
    }
}
