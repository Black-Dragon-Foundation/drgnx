//! The blocking token's call rule for the crate root (`trybuild`), test-pattern: D (pure, the compiler's answer): a read,
//! an open, a write and a status call of eitri cannot be called without the `&saman::Blocking` token.

#[test]
fn a_read_cannot_be_called_without_the_token() {
    trybuild::TestCases::new().compile_fail("tests/ui/no_token_read.rs");
}

#[test]
fn an_open_cannot_be_called_without_the_token() {
    trybuild::TestCases::new().compile_fail("tests/ui/no_token_open.rs");
}

#[test]
fn a_write_cannot_be_called_without_the_token() {
    trybuild::TestCases::new().compile_fail("tests/ui/no_token_write.rs");
}

#[test]
fn a_status_call_cannot_be_called_without_the_token() {
    trybuild::TestCases::new().compile_fail("tests/ui/no_token_stat.rs");
}
