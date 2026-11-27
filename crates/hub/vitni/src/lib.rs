//! Vitni, the hub's witness: its log (JSON lines under `<state>/hub/log`, the stderr layer), `runtime.db` (the
//! schema as data and its opener) and the key-value calls on it (`kv`), and the hub's writer of work.db (`coord`: what
//! a write wakes and the `tx` row it gets).  It sits on `eykt` and `stofn`.

pub use eykt::clock;
pub use stofn::{fsio, soft};

pub mod coord;
pub mod kv;
pub mod log;
pub mod runtime_db;
