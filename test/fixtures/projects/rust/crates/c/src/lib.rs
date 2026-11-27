pub fn three() -> u32 {
    3
}

#[cfg(test)]
mod tests {
    #[test]
    fn three_is_three() {
        assert_eq!(super::three(), fixture_b::two() + 1);
    }

    /// Red when the run sets `FIXTURE_RED=1`.
    #[test]
    fn red_on_request() {
        assert!(std::env::var_os("FIXTURE_RED").is_none());
    }
}
