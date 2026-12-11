//! The store thread's call rule (`trybuild`), test-pattern: D (pure, the compiler's answer): a closure given to a
//! store's `read` or `write` runs on the store's one thread, so it cannot hold the blocking token (the token is not
//! `Send`, and the closure is `'static`). A blocking step goes before the read, its result passed in as a value, or
//! after it.

#[test]
fn a_read_closure_cannot_hold_the_blocking_token() {
    trybuild::TestCases::new().compile_fail("tests/ui/no_blocking_in_read.rs");
}

#[test]
fn a_write_closure_cannot_hold_the_blocking_token() {
    trybuild::TestCases::new().compile_fail("tests/ui/no_blocking_in_write.rs");
}
