//! The harness's integration tests, one program (`cargo nextest run -p domr --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the harness links once, not once per file
//! (docs/develop/testing.md, "One test program per crate").

mod harness;
mod mock_acp;
mod mock_cloud;
mod replay_strict;
