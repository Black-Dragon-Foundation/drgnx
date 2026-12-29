//! The crate's integration tests, one program (`cargo nextest run -p forseti --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the crate links once, not once per file
//! (docs/develop/testing.md, "One test program per crate").

mod alloc;
mod attempt_props;
mod auto_mem;
mod ceiling;
mod control_props;
mod estimate;
mod evening;
mod fetch_keep;
mod lock_blobs;
mod mem_basis;
mod props;
mod room_props;
mod sizing;
