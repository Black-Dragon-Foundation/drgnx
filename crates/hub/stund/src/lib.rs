//! stund: the time source the runtime's timers read, and the one conversion between dates and text.
//!
//! A timer in a crate (a kill's grace, a deadline, a debounce) waits through [`sleep`] and [`timeout`], not through tokio
//! or `std::thread` directly.  With nothing installed they are tokio's own, and cost one atomic read more.  A test
//! installs a [`Provider`] (the hub's virtual clock, or [`Manual`] with the `test-hooks` feature) and the timer then waits
//! on virtual time: the test chooses when it fires, and no assertion depends on how fast the machine is.
//!
//! A window for something outside the process ([`within`], [`Budget`]) is spent by the time the waiter ran, not by the time
//! that passed: a host that freezes the process does not end the wait (docs/develop/standards/time.md).
//!
//! What a virtual clock cannot do is wait for something outside it (a child's exit, a socket): that is an event wait, and
//! it stays real (docs/develop/runtime.md, "Virtual clocks").
//!
//! The calendar (epoch seconds and RFC 3339, the duration syntax) is pure and needs no runtime: a crate that only parses
//! and prints dates depends on stund with `default-features = false`, and the clock (feature `runtime`, on by default)
//! and tokio are not built for it.

mod calendar;
pub use calendar::{
    Local, civil_from_days, day, days_from_civil, format_duration, local, parse_duration,
    parse_rfc3339, rfc3339, span_hm, span_hours, span_short,
};

#[cfg(feature = "runtime")]
mod runtime;
#[cfg(feature = "runtime")]
pub use runtime::*;

#[cfg(feature = "runtime")]
mod lap;
#[cfg(feature = "runtime")]
pub use lap::Lap;

#[cfg(feature = "runtime")]
mod lease;
#[cfg(feature = "runtime")]
pub use lease::{Expired, Lease, Schedule};

#[cfg(feature = "runtime")]
mod budget;
#[cfg(feature = "runtime")]
pub use budget::{Budget, Over, within};

#[cfg(feature = "runtime")]
mod stamp;
#[cfg(feature = "runtime")]
pub use stamp::{Deadline, Pace};

#[cfg(feature = "test-hooks")]
mod manual;
#[cfg(feature = "test-hooks")]
pub use manual::Manual;
