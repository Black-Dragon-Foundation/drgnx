//! The blocking token's call rule for the crate root (`trybuild`), test-pattern: D (pure, the compiler's answer): a read,
//! an open, a write and a status call of eitri cannot be called without the `&saman::Blocking` token, nor the
//! `std::fs`-shaped calls of `eitri::fs` (the blocking-IO lint: one case for each group).
//!
//! All the cases are in ONE test: `trybuild` shares one project folder, one manifest and one bin name for every
//! `TestCases` of a crate, and orders processes by a lock that goes stale after 1.5 s of wall time. One test for each
//! case runs one process for each, and under load two of them hold the lock at once and one reads "no message" as
//! "it compiled". One test is one process, one lock, one `cargo check --bins`.

#[test]
fn every_blocking_call_cannot_be_called_without_the_token() {
    let cases = trybuild::TestCases::new();
    for case in [
        "no_token_read",
        "no_token_open",
        "no_token_write",
        "no_token_stat",
        "no_token_fs_remove",
        "no_token_fs_stat",
        "no_token_fs_open",
        "no_token_fs_dir",
    ] {
        cases.compile_fail(format!("tests/ui/{case}.rs"));
    }
}
