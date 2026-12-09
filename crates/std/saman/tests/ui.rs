//! The blocking token's compile rules (`trybuild`): the token is not `Send`, so a spawned future cannot hold it across an
//! `.await`. (The other rule, that a blocking helper cannot be called without it, is `draugr`'s own `tests/ui.rs`: the
//! helpers live there.)

#[test]
fn a_token_cannot_be_held_across_an_await_in_a_spawned_future() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/token_across_await.rs");
}
