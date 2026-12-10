//! Vitni, the hub's witness: `runtime.db` (the schema as data and its opener) and the key-value calls on it (`kv`),
//! and the hub's writer of work.db (`coord`: what a write wakes and the `tx` row it gets).  The hub's log is
//! `annall::daily`.  It sits on `eykt` and `stofn`.

pub use eykt::clock;

pub mod coord;
pub mod decisions_db;
pub mod jobs_db;
pub mod kv;
pub mod retention;
pub mod runtime_db;
