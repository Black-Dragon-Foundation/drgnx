//! Vitni, the hub's witness: its log (JSON lines under `<state>/hub/log`, the stderr layer), `runtime.db` (the
//! schema as data and its opener) and the key-value calls on it (`kv`).  It sits on `eykt` and `stofn`.

pub use eykt::clock;
pub use stofn::{fsio, soft};

pub mod kv;
pub mod log;
pub mod runtime_db;
