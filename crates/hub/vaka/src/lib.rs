//! Vaka: the hub's watch over itself, which works while the hub's runtime does not. The control thread with its own socket,
//! the watchdog and the forced end ([`control`]), and the dump of the hub's state ([`stacks`]). It names no service of the
//! hub: what it says of the runners queue and of the stores' readers comes through a port that the server fills
//! ([`stacks::set_queue`], [`stacks::set_readers`]).

pub mod control;
pub mod stacks;
