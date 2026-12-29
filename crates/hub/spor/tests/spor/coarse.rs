//! Task 9: coarse merges by lines above `merge.coarse-above`, bounded by the hub's budget.

use std::sync::Arc;

use super::common::{Author, bus, on, open, take, text_of, writer};
use skipan::{Kind, Level, Settings};
use skra::{DocId, StreamId, TaskId};
use spor::{
    COARSE_ABOVE_DEFAULT, CoarseWhy, HUB_MERGE_BUDGET, MERGE_MEM_FACTOR, MergeBudget, MergeMode,
    Store, line_conflicts, merge_mode,
};

const MIB: usize = 1 << 20;

/// The settings with `merge.coarse-above` at `above` for the stream `s` (the stream level; nothing is written to a file).
fn settings(b: &saman::Blocking, above: Option<u64>, s: StreamId) -> Arc<skipan::SettingsSnapshot> {
    let set = Settings::new();
    set.define(
        "merge.coarse-above",
        Kind::Int,
        serde_json::json!(COARSE_ABOVE_DEFAULT),
    )
    .expect("defined");
    if let Some(v) = above {
        set.set_scoped(
            b,
            "merge.coarse-above",
            serde_json::json!(v),
            Level::Stream,
            &s.0.to_string(),
        )
        .expect("set");
    }
    set.snapshot()
}

#[test]
fn coarse_above_defaults_to_8_mib() {
    assert_eq!(COARSE_ABOVE_DEFAULT, 8_388_608);
    let defaults = include_str!("../../../../../settings/defaults.toml");
    assert!(
        defaults
            .lines()
            .any(|l| l.split_once('=').is_some_and(|(k, v)| {
                k.trim() == "coarse-above" && v.trim().replace('_', "") == "8388608"
            })),
        "settings/defaults.toml has merge.coarse-above = 8388608"
    );
    assert_eq!(
        merge_mode(
            8 * MIB as u64,
            COARSE_ABOVE_DEFAULT,
            &MergeBudget::default()
        ),
        MergeMode::Chars,
        "8 MiB is not above the setting, and the budget holds it"
    );
    assert_eq!(
        merge_mode(13 * MIB as u64, 1 << 30, &MergeBudget::default()),
        MergeMode::Lines(CoarseWhy::AboveBudget {
            allowed: HUB_MERGE_BUDGET / MERGE_MEM_FACTOR
        }),
        "13 MiB is above what the budget holds (12.5 MiB)"
    );
    assert_eq!(
        merge_mode(
            8 * MIB as u64 + 1,
            COARSE_ABOVE_DEFAULT,
            &MergeBudget::default()
        ),
        MergeMode::Lines(CoarseWhy::AboveSetting {
            setting: COARSE_ABOVE_DEFAULT
        })
    );
    assert_eq!(
        merge_mode(1024, COARSE_ABOVE_DEFAULT, &MergeBudget::default()),
        MergeMode::Chars
    );
}

/// A trunk with one file of `bytes` bytes (lines of 16 bytes), a fork, and both edited at distant places. Returns the
/// store, the streams and the merge's report.
struct Big {
    st: Store,
    trunk: StreamId,
    fork: StreamId,
    doc: DocId,
    a: Author,
    b: Author,
    _dir: tempfile::TempDir,
}

fn big(b2: &saman::Blocking, bytes: usize) -> Big {
    let dir = tempfile::tempdir().expect("a folder");
    let mut st = open(b2, dir.path(), &bus());
    let trunk = st.trunk(&on("main")).expect("a trunk");
    let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
    let mut a = Author::new(wa);
    let text = "0123456789abcde\n".repeat(bytes / 16);
    let (doc, evs) = a.create("big.txt", &text);
    take(b2, &mut st, trunk, &evs);
    let fork = st.fork(b2, trunk, TaskId(1)).expect("a fork");
    let mut b = Author::new(wb);
    b.see(&evs);
    Big {
        st,
        trunk,
        fork,
        doc,
        a,
        b,
        _dir: dir,
    }
}

fn edit_both(b: &saman::Blocking, g: &mut Big) {
    let e = g.a.insert(g.doc, 0, "TRUNK ");
    take(b, &mut g.st, g.trunk, &[e]);
    let at =
        g.st.text(b, g.fork, std::path::Path::new("big.txt"))
            .expect("text")
            .map_or(0, |t| t.len());
    let e = g.b.insert(g.doc, at - 1, " FORK");
    take(b, &mut g.st, g.fork, &[e]);
}

fn modes_of(b: &saman::Blocking, bytes: usize, above: Option<u64>) -> Vec<(DocId, MergeMode)> {
    let mut g = big(b, bytes);
    let snap = settings(b, above, g.trunk);
    g.st.set_settings(snap);
    edit_both(b, &mut g);
    g.st.merge(b, g.trunk, g.fork).expect("a merge").modes
}

#[test]
fn changing_coarse_above_changes_the_merge_a_file_gets() {
    saman::entry(|b| {
        let doc_mode = |m: Vec<(DocId, MergeMode)>| m.first().map(|x| x.1).expect("one document");
        assert_eq!(doc_mode(modes_of(b, 4 * MIB, None)), MergeMode::Chars);
        assert_eq!(
            doc_mode(modes_of(b, 4 * MIB, Some(2 * MIB as u64))),
            MergeMode::Lines(CoarseWhy::AboveSetting {
                setting: 2 * MIB as u64
            })
        );
        assert_eq!(
            doc_mode(modes_of(b, 9 * MIB, Some(16 * MIB as u64))),
            MergeMode::Chars
        );
    })
    .unwrap();
}

#[test]
fn a_coarse_above_past_the_budget_falls_back_with_a_reason() {
    saman::entry(|b| {
        // the setting is 1 GiB. The budget here is scaled to the test (the file is 4 MiB, the budget 16 MiB, a factor of 8):
        // the largest file it holds is 2 MiB. At the hub's 100 MiB, a 64 MiB file is the same case.
        let mut g = big(b, 4 * MIB);
        let snap = settings(b, Some(1 << 30), g.trunk);
        g.st.set_settings(snap);
        g.st.set_budget(MergeBudget {
            bytes: 16 << 20,
            factor: 8,
        });
        edit_both(b, &mut g);
        let r = g.st.merge(b, g.trunk, g.fork).expect("a merge");
        assert_eq!(
            r.modes,
            vec![(
                g.doc,
                MergeMode::Lines(CoarseWhy::AboveBudget { allowed: 2 << 20 })
            )]
        );
        let notices: Vec<_> =
            g.st.effects()
                .expect("effects")
                .into_iter()
                .filter(|e| e.kind == "notice" && e.payload.contains("coarse-budget"))
                .collect();
        assert_eq!(notices.len(), 1, "one notice");
        let t = text_of(b, &mut g.st, g.trunk, "big.txt");
        assert!(
            t.starts_with("TRUNK 0123") && t.trim_end().ends_with("FORK"),
            "both edits are in"
        );
    })
    .unwrap();
}

fn ten_lines_big(n_lines: usize) -> String {
    (0..n_lines)
        .map(|i| format!("line number {i:04}\n"))
        .collect()
}

#[test]
fn coarse_merge_conflicts_only_overlapping_lines() {
    saman::entry(|b2| {
        for (trunk_line, fork_line, conflicts) in [(2usize, 4usize, 0usize), (5, 5, 1)] {
            let dir = tempfile::tempdir().expect("a folder");
            let mut st = open(b2, dir.path(), &bus());
            let trunk = st.trunk(&on("main")).expect("a trunk");
            st.set_settings(settings(b2, Some(16), trunk)); // everything over 16 bytes is merged by lines
            let (wa, wb) = (writer(&mut st, "a"), writer(&mut st, "b"));
            let mut a = Author::new(wa);
            let text = ten_lines_big(10);
            let (doc, evs) = a.create("c.txt", &text);
            take(b2, &mut st, trunk, &evs);
            let fork = st.fork(b2, trunk, TaskId(1)).expect("a fork");
            let mut b = Author::new(wb);
            b.see(&evs);
            let line = |n: usize| n * 17; // "line number 0000\n" is 17 chars
            let e = a.insert(doc, line(trunk_line), "T-");
            take(b2, &mut st, trunk, &[e]);
            let e = b.insert(doc, line(fork_line), "F-");
            take(b2, &mut st, fork, &[e]);
            let r = st.merge(b2, trunk, fork).expect("a merge");
            assert!(matches!(r.modes[0].1, MergeMode::Lines(_)));
            assert_eq!(
                r.conflicts.len(),
                conflicts,
                "lines {trunk_line} and {fork_line}"
            );
            let t = text_of(b2, &mut st, trunk, "c.txt");
            assert!(t.contains("T-") && t.contains("F-"), "both sides are kept");
        }
    })
    .unwrap();
}

#[test]
fn live_edits_of_a_coarse_file_still_apply_by_char() {
    saman::entry(|b| {
        let mut g = big(b, MIB / 4);
        let snap = settings(b, Some(16), g.trunk);
        g.st.set_settings(snap);
        edit_both(b, &mut g);
        g.st.merge(b, g.trunk, g.fork).expect("a coarse merge");
        let e = g.a.insert(g.doc, 3, "!");
        take(b, &mut g.st, g.trunk, &[e]);
        let t = text_of(b, &mut g.st, g.trunk, "big.txt");
        assert!(t.starts_with("TRU!NK 0123"), "{:?}", &t[..16]);
    })
    .unwrap();
}

#[test]
fn line_conflicts_counts_like_git_merge_file() {
    let base = "a\nb\nc\nd\ne\n";
    // both change the same line differently: one conflict
    assert_eq!(
        line_conflicts(base, "a\nB1\nc\nd\ne\n", "a\nB2\nc\nd\ne\n"),
        1
    );
    // distinct lines with one line between: none
    assert_eq!(
        line_conflicts(base, "A\nb\nc\nd\ne\n", "a\nb\nc\nD\ne\n"),
        0
    );
    // adjacent lines touch: git conflicts
    assert_eq!(
        line_conflicts(base, "a\nB\nc\nd\ne\n", "a\nb\nC\nd\ne\n"),
        1
    );
    // the same change on both sides: none
    assert_eq!(
        line_conflicts(base, "a\nX\nc\nd\ne\n", "a\nX\nc\nd\ne\n"),
        0
    );
    // two separate overlaps: two
    assert_eq!(
        line_conflicts(base, "A1\nb\nc\nd\nE1\n", "A2\nb\nc\nd\nE2\n"),
        2
    );
    // one side deletes a line the other changes: one
    assert_eq!(line_conflicts(base, "a\nc\nd\ne\n", "a\nBB\nc\nd\ne\n"), 1);
}

/// Measures the bytes of memory a merge by chars takes for each byte of file, at 1, 8, 16 and 32 MiB (a run of the perf
/// island). The ledger proposes a new `MERGE_MEM_FACTOR` when the measure is below it.
#[test]
#[ignore = "K-perf: a memory measure"]
fn lean_merge_memory_per_mib() {
    saman::entry(|b| {
    fn peak_kib(b: &saman::Blocking) -> u64 {
        let s = eitri::fs::read_to_string(b, "/proc/self/status").expect("status");
        s.lines()
            .find_map(|l| l.strip_prefix("VmHWM:"))
            .and_then(|v| v.trim().trim_end_matches(" kB").trim().parse().ok())
            .expect("VmHWM")
    }
    let mut worst = 0u64;
    for mib in [1usize, 8, 16, 32] {
        let before = peak_kib(b);
        let mut g = big(b, mib * MIB);
        let snap = settings(b, Some(1 << 40), g.trunk);
        g.st.set_settings(snap);
        g.st.set_budget(MergeBudget {
            bytes: u64::MAX / 16,
            factor: 1,
        });
        edit_both(b, &mut g);
        g.st.merge(b, g.trunk, g.fork).expect("a merge");
        let grown = (peak_kib(b).saturating_sub(before)) * 1024;
        worst = worst.max(grown / (mib * MIB) as u64);
    }
    assert!(
        worst <= MERGE_MEM_FACTOR,
        "a byte of file cost {worst} bytes of merge state; MERGE_MEM_FACTOR is {MERGE_MEM_FACTOR}"
    );
}).unwrap();
}
