pub fn two() -> u32 {
    fixture_a::one() + 1
}

#[cfg(test)]
mod tests {
    #[test]
    fn two_is_two() {
        assert_eq!(super::two(), 2);
    }
}
