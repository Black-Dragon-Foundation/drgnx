//! Vaka: the hub's watch over itself, which works while the hub's runtime does not. The control thread with its own socket,
//! the watchdog and the forced end ([`control`]), and the dump of the hub's state ([`stacks`]). It names no service of the
//! hub: what it says of the runners queue comes through a port ([`host::QueueDump`]), and the stores' readers through a
//! closure; the server gives both at the start ([`stacks::set_queue`], [`stacks::set_readers`]).

pub mod control;
pub mod host;
mod platform;
pub mod stacks;
