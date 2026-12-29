//! straumr ("stream"): the hub's change bus (data-flow design `docs/specs/drgnx/2026-11-29-data-flow-design.md` §3, §8).
//!
//! Every store owner publishes one versioned [`Change`] per commit, from its `transition`, after the commit. Subscribers
//! (the UI, the mirror writer, Hrafn, agents over MCP, runners) follow stores by [`Cursor`] `(store, instance_id,
//! version)`: they get every change after it in commit order, resume from their cursor after a disconnect, and get one
//! typed [`Resync`] when the bus can no longer serve the cursor.
//!
//! - [`Bus`]: a bounded ring per store (by count and by bytes), changes joined per entity before any is dropped, lag and
//!   resync metrics. An owner never waits for a subscriber.
//! - [`Subscription`]: the cursors of one subscriber; `try_next`, and `next` that waits on the bus's wake-up (no timer).
//!   A change with a [`Cause`] waits until the subscriber has applied the cause, and resyncs on overflow.
//! - The restart story: rings are memory, versions are the owners' (durable). An owner `register`s at start with the
//!   instance and version it read from its file; a cursor at that place resumes, any other gets one `Resync`.
//!
//! The state this crate holds is the rings and the cursors; their property test is `tests/props.rs`.

mod bus;
mod ring;
mod types;
mod volatile;

pub use bus::{Bus, Metrics, Subscription};
pub use ring::{Limits, Pushed};
pub use types::{
    Cause, Change, Cursor, Delivery, Delta, HeldRead, PROJECTS, Reason, Resync, STREAMS, StoreId,
};
pub use volatile::Volatile;
