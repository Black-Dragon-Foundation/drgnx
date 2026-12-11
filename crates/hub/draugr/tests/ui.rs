//! The blocking token's call rule (`trybuild`), test-pattern: D (pure, the compiler's answer): a blocking helper cannot
//! be called without the `&saman::Blocking` token. (The rule that a spawned future cannot hold the token across an
//! `.await` is saman's own `tests/ui.rs`.)

#[test]
fn a_blocking_helper_cannot_be_called_without_the_token() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/no_token.rs");
}
