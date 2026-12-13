//! The store thread's call rule (`trybuild`), test-pattern: D (pure, the compiler's answer): a closure given to a
//! store's `read` or `write` runs on the store's one thread, so it cannot hold the blocking token (the token is not
//! `Send`, and the closure is `'static`). A blocking step goes before the read, its result passed in as a value, or
//! after it.
//!
//! One test, one `TestCases`: `trybuild` makes one project folder for the crate (`target/tests/trybuild/urdr`) and writes
//! its manifest for the cases of the run. Two tests are two processes under nextest, run together, and each rewrote the
//! manifest of the other's run: a case then "succeeded" because its file was not in the project that was checked.

#[test]
fn a_closure_given_to_a_store_cannot_hold_the_blocking_token() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/no_blocking_in_read.rs");
    cases.compile_fail("tests/ui/no_blocking_in_write.rs");
}
