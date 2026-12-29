//! The text-tree benchmark's rows at a small size: each runs, repeats as often as its sizes say, and the search over
//! pieces counts what the search over flat text counts. No time is judged.
//!
//! test-pattern: property (P) and pure (D). The files are written in a temporary folder.

#[path = "../benches/text_tree/rows.rs"]
mod rows;

use proptest::prelude::*;
use rows::{Line, Sizes};

/// Small enough for a test: it checks that each row runs and counts right, not how long it takes.
const SMALL: Sizes = Sizes {
    memory_text: 200_000,
    memory_edits: 2_000,
    far_file: 1 << 20,
    far_edits: 20,
    far_runs: 2,
    open_runs: 2,
    index_runs: 2,
    regex_file: 1 << 20,
    regex_edits: 20,
    regex_runs: 2,
    merge_runs: 1,
    writer_events: 200,
    display_lines: 2_000,
    display_keys: 5,
    display_fulls: 1,
};

fn named<'a>(lines: &'a [Line], name: &str) -> &'a Line {
    lines
        .iter()
        .find(|l| l.name == name)
        .unwrap_or_else(|| panic!("a line `{name}`"))
}

#[test]
fn a_line_gives_the_spread_of_its_samples() {
    let l = Line::of("x", "ms", (1..=200).rev().map(f64::from).collect());
    assert_eq!(
        (l.n, l.min, l.p50, l.p99, l.max),
        (200, 1.0, 100.0, 198.0, 200.0)
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn the_search_over_pieces_counts_as_the_search_over_flat_text(
        // sizes on both sides of the size from which a piece is searched in place
        cuts in proptest::collection::vec(
            prop_oneof![1usize..40, 1000usize..30_000, 60_000usize..200_000],
            1..40,
        ),
    ) {
        let re = regex::bytes::Regex::new(r"fn\s+\w+_test").expect("a pattern");
        let text = "fn a_test\nsome other words\nfn\n  split_test fn x_test\n".repeat(30_000).into_bytes();
        let mut rest = text.as_slice();
        let mut pieces = Vec::new();
        for n in cuts.iter().cycle() {
            if rest.is_empty() {
                break;
            }
            let (a, b) = rest.split_at((*n).min(rest.len()));
            pieces.push(a);
            rest = b;
        }
        prop_assert_eq!(rows::count_matches(pieces, &re), re.find_iter(&text).count() as u64);
    }
}

#[test]
fn every_row_runs_at_a_small_size() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().expect("a folder");
        let s = SMALL;
        let memory = rows::memory(&s).expect("memory");
        assert_eq!(memory.len(), 4);
        let grow = rows::memory_grow(&s).expect("memory grow");
        assert_eq!(grow.len(), 2);
        let far = rows::far_edit(b, dir.path(), &s).expect("far edit");
        let all = named(&far, "far edit: one insert near the end, all inserts");
        assert_eq!(all.n, s.far_edits * s.far_runs);
        let open = rows::open_and_index(b, dir.path(), &s).expect("open");
        assert_eq!(
            named(&open, "open: map to the first paint (200 lines read)").n,
            s.open_runs
        );
        let regex = rows::regex(b, dir.path(), &s).expect("regex");
        assert!(named(&regex, "regex: matches").min > 0.0);
        let merge = rows::merge(&s).expect("merge");
        assert_eq!(merge.len(), 3);
        let same = rows::merge_same(&s).expect("merge at one place");
        assert_eq!(same.len(), 2);
        let display = rows::display(&s).expect("display");
        assert_eq!(
            named(&display, "display: sync after one typed char").n,
            s.display_keys
        );
        for lines in [memory, grow, far, open, regex, merge, same, display] {
            for l in lines {
                assert!(l.p50.is_finite(), "{}", l.text());
            }
        }
    })
    .expect("the blocking token");
}
