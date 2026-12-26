//! What the handles of one file cost, by the lines that are hashed or passed over.

use std::collections::BTreeMap;

use crate::apply::{Change, Outcome, Target, apply, apply_as};
use crate::handle::{Found, Index, MAX_K, counted_work};

/// The work of RUN.
fn work(run: impl FnOnce()) -> u64 {
    let before = counted_work();
    run();
    counted_work() - before
}

fn distinct(n: u64) -> String {
    (0..n).map(|i| format!("let v{i} = {i};\n")).collect()
}

const LINES: u64 = 2_000;

/// 200 places of one file, made and found, cost a few passes over it.
#[test]
fn the_handles_of_200_places_cost_a_few_passes_over_the_file() {
    let file = distinct(LINES);
    let cost = work(|| {
        let index = Index::new(&file);
        for n in (0..200).map(|i| i * 9 + 1) {
            let h = index.handle("a.rs", None, n, n);
            assert_eq!(index.find(n, n, &h.hash), Found::At(n));
        }
    });
    assert!(cost <= 6 * LINES, "{cost}");
}

/// A call with 200 changes reads the file as it was once and the file as it becomes once; with no handles to show, the
/// file as it becomes is not read.
#[test]
fn a_call_with_200_changes_reads_the_file_a_few_times() {
    let file = distinct(LINES);
    let index = Index::new(&file);
    let changes: Vec<Change> = (0..200)
        .map(|i| Change {
            at: Target::Handle(index.handle("a.rs", None, i * 9 + 1, i * 9 + 1)),
            new: format!("let w{i} = 0;\n"),
        })
        .collect();
    let went = |out: Vec<Outcome>| assert!(out.iter().all(|o| matches!(o, Outcome::In { .. })));
    let texts = || BTreeMap::from([("a.rs".to_owned(), file.clone())]);
    let shown = work(|| went(apply(&mut texts(), &changes, &|_| None)));
    let dropped = work(|| went(apply_as(&mut texts(), &changes, &|_| None, false)));
    assert!(shown <= 8 * LINES, "{shown}");
    assert!(dropped <= 4 * LINES && dropped < shown, "{dropped} {shown}");
}

/// A line deep in a run of equal lines costs at most one pass for each size of window, also when it is asked often.
#[test]
fn a_line_in_a_run_of_equal_lines_costs_each_window_size_once() {
    let file = "x\n".repeat(LINES as usize);
    let cost = work(|| {
        let index = Index::new(&file);
        for n in 900..1_100 {
            assert!(index.handle("a.rs", None, n, n).hash.ends_with(".0"));
        }
    });
    assert!(cost <= (MAX_K as u64 + 2) * LINES, "{cost}");
}

/// What a call keeps of a file is a few entries for each line, however many lines a window needs to be one.
#[test]
fn the_index_keeps_a_few_entries_for_each_line() {
    let file = format!("{}{}", distinct(60_000), "x\n".repeat(130));
    let index = Index::new(&file);
    for n in [100, 60_002, 60_040, 60_065, 60_129] {
        index.handle("a.rs", None, n, n);
    }
    let h = index.handle("a.rs", None, 60_040, 60_040);
    assert_eq!(index.find(60_040, 60_040, &h.hash), Found::At(60_040));
    let lines = 60_130;
    assert!(
        index.kept_entries() <= 2 * lines,
        "{}",
        index.kept_entries()
    );
}

/// The same when the places of a call have many lengths.
#[test]
fn places_of_many_lengths_keep_no_more_entries() {
    let lines = 6_000;
    let file = distinct(lines);
    let index = Index::new(&file);
    for len in 0..200 {
        let h = index.handle("a.rs", None, 10, 10 + len);
        assert_eq!(index.find(10, 10 + len, &h.hash), Found::At(10));
    }
    assert!(
        index.kept_entries() <= 2 * lines as usize,
        "{}",
        index.kept_entries()
    );
}
