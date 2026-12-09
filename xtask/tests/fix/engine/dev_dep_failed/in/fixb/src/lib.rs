// the library compiles: only its test build needs `fixa`, which does not compile
pub fn total() -> u32 {
    1
}

#[cfg(test)]
mod tests {
    // a site of the rule in test code that rustc never reaches
    #[test]
    fn adds() {
        let foo = fixa::count();
        assert_eq!(foo + super::total(), 1);
    }
}
