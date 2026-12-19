//! Which rows a `--shard K/N` run takes. With the times of an earlier run (`--timings FILE`) the shards are balanced by
//! them: the rows go, the longest first, each to the shard with the least time so far. With no time for any selected row
//! the Kth of every N rows in path order is the shard, as before. A timings file is a balance hint and nothing else: a
//! missing, stale or unreadable one changes which shard runs a row, never whether a row runs (every row is in exactly one
//! of the N shards, for any times).

use std::collections::{BTreeMap, BTreeSet};

/// The measured milliseconds of each case, by name.
pub type Times = BTreeMap<String, f64>;

/// The case times of TEXT, a `--perf` file (`"cases": [{"name": …, "ms": …}]`). Text that is not such a file gives none.
pub fn parse_times(text: &str) -> Times {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return Times::new();
    };
    v["cases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some((c["name"].as_str()?.to_string(), c["ms"].as_f64()?.max(0.0))))
        .collect()
}

/// The indexes (into NAMES, the rows the other filters selected, in path order) that shard K of N runs (1 <= K <= N).
pub fn rows_of(names: &[&str], times: &Times, k: usize, n: usize) -> BTreeSet<usize> {
    let mut known: Vec<f64> = names
        .iter()
        .filter_map(|name| times.get(*name).copied())
        .collect();
    if known.is_empty() {
        return (0..names.len()).filter(|i| i % n == k - 1).collect();
    }
    known.sort_by(f64::total_cmp);
    let median = known[known.len() / 2];
    let weight = |i: usize| times.get(names[i]).copied().unwrap_or(median);
    let mut order: Vec<usize> = (0..names.len()).collect();
    order.sort_by(|a, b| weight(*b).total_cmp(&weight(*a)).then(a.cmp(b)));
    let mut load = vec![0.0f64; n];
    let mut mine = BTreeSet::new();
    for i in order {
        let lightest = (0..n)
            .min_by(|a, b| load[*a].total_cmp(&load[*b]).then(a.cmp(b)))
            .unwrap_or(0);
        load[lightest] += weight(i);
        if lightest == k - 1 {
            mine.insert(i);
        }
    }
    mine
}

#[cfg(test)]
mod tests {
    use super::*;

    fn times(rows: &[(&str, f64)]) -> Times {
        rows.iter().map(|(n, ms)| (n.to_string(), *ms)).collect()
    }

    /// [D] With no time for a row the shards are the old ones: the Kth of every N, in path order.
    #[test]
    fn no_times_is_the_kth_of_every_n() {
        let names = ["a", "b", "c", "d", "e"];
        let k1: Vec<usize> = rows_of(&names, &Times::new(), 1, 2).into_iter().collect();
        let k2: Vec<usize> = rows_of(&names, &Times::new(), 2, 2).into_iter().collect();
        assert_eq!(k1, [0, 2, 4]);
        assert_eq!(k2, [1, 3]);
    }

    /// [D] Whatever the times, every row is in exactly one shard: a stale file never drops or doubles a row.
    #[test]
    fn every_row_is_in_exactly_one_shard_for_any_times() {
        let names = ["a", "b", "c", "d", "e", "f", "g"];
        let known = times(&[("a", 9000.0), ("c", 10.0), ("d", 0.0), ("zz-gone", 5.0)]);
        for n in 1..=9 {
            let mut seen = vec![0usize; names.len()];
            for k in 1..=n {
                for i in rows_of(&names, &known, k, n) {
                    seen[i] += 1;
                }
            }
            assert!(seen.iter().all(|c| *c == 1), "n={n}: {seen:?}");
        }
    }

    /// [D] The longest rows are spread: one 9 s row and nine 1 s rows in two shards are 9 s and 9 s, not 9+4 and 5.
    #[test]
    fn the_shards_are_balanced_by_time() {
        let names = ["big", "a", "b", "c", "d", "e", "f", "g", "h", "i"];
        let t = times(&[
            ("big", 9000.0),
            ("a", 1000.0),
            ("b", 1000.0),
            ("c", 1000.0),
            ("d", 1000.0),
            ("e", 1000.0),
            ("f", 1000.0),
            ("g", 1000.0),
            ("h", 1000.0),
            ("i", 1000.0),
        ]);
        let load = |k| -> f64 {
            rows_of(&names, &t, k, 2)
                .into_iter()
                .map(|i| t[names[i]])
                .sum()
        };
        assert_eq!((load(1), load(2)), (9000.0, 9000.0));
    }

    /// [D] A row with no time weighs the median of the known ones, so a new case is not run as if it were free.
    #[test]
    fn a_row_with_no_time_weighs_the_median() {
        // known: a 1000 ms, b 100 ms; the median (the upper one of two) is 1000 ms, so `new` weighs as `a` does
        let names = ["b", "a", "new"];
        let t = times(&[("a", 1000.0), ("b", 100.0)]);
        let first: Vec<usize> = rows_of(&names, &t, 1, 2).into_iter().collect();
        // a to shard 1, new to shard 2, b to the shard with less (a tie: 1)
        assert_eq!(first, [0, 1]);
    }

    /// [D] A `--perf` file's cases are the times; text that is no such file gives none.
    #[test]
    fn parse_times_reads_the_cases_of_a_perf_file() {
        let t = parse_times(
            r#"{"measurements": [], "cases": [{"name": "a/b", "ms": 1500.5}, {"name": "c", "ms": 20}]}"#,
        );
        assert_eq!(t.get("a/b"), Some(&1500.5));
        assert_eq!(t.get("c"), Some(&20.0));
        assert!(parse_times("not json").is_empty());
        assert!(parse_times(r#"{"measurements": []}"#).is_empty());
    }
}
