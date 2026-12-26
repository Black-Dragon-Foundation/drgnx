//! What a maker of a handle costs.

/// A line that counts how often it is compared.
struct Line<'a>(u8, &'a std::cell::Cell<usize>);

impl PartialEq for Line<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.1.set(self.1.get() + 1);
        self.0 == other.0
    }
}

/// The search for the other places of a range costs the length of the file, also for a range of half of a file of equal
/// lines.
#[test]
fn the_search_for_equal_places_grows_with_the_file_and_not_with_its_square() {
    let cost = |n: usize| {
        let count = std::cell::Cell::new(0);
        let lines: Vec<Line> = (0..n).map(|_| Line(0, &count)).collect();
        assert_eq!(crate::handle::twins(&lines, 0, n / 2).len(), n / 2);
        count.get()
    };
    let (small, large) = (cost(1_000), cost(8_000));
    assert!(small <= 4_000 && large <= 8 * small + 8, "{small} {large}");
}
