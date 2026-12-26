//! What the handles of a search answer cost.

use hefill::handle::counted_work;

/// The handles of 200 hits of one file cost a few passes over the file, not one for each hit.
#[test]
fn the_handles_of_200_hits_of_a_file_cost_a_few_passes_over_it() {
    let lines = 2_000;
    let text: String = (0..lines).map(|i| format!("let v{i} = {i};\n")).collect();
    let ranges: Vec<(String, u32, u32)> = (0..200)
        .map(|i| ("a.rs".to_owned(), i * 9 + 1, i * 9 + 1))
        .collect();
    let before = counted_work();
    let got = super::proofs("a.rs", &text, &ranges);
    let work = counted_work() - before;
    assert_eq!(got.len(), 200);
    assert!(work <= 6 * lines, "{work}");
}
