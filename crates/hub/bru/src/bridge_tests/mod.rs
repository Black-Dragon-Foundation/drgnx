//! The git bridge's tests: `out` (snapshot and mirror) and `ingest` (files and commits in, materialise). They are a
//! module of the library, so they call what only tests can call.

mod common;
mod ingest;
mod out;
