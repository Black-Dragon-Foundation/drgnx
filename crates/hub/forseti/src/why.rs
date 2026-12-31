//! The sizing lines of `jobs why` (job-sizing design §10): the key's estimate, the need its grant reserves, the settle
//! rule of a key with no rows (allocator design 5.2), the warm mode, and the `oom` attempts. Pure text of the facts the
//! caller gives; nothing here reads a store. The estimate is the one an offer carries ([`crate::estimate::of`]), so the
//! lines and the grant never disagree (the manager's call, 2026-12-21).

use crate::estimate::{KeyEstimate, RunMode, UsualFrom};
use crate::grant::reserve_mib;
use crate::rerun::{OomEnd, OomGrant};
use crate::warm::WarmMode;

/// The part of an output key that makes a unit miss: the first that differs between the parts of the last record (OLD)
/// and the parts now (NEW), in the order a user can act on them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MissPart {
    /// The machine facts, the stage or the toolchain (the fixed part), or the key rules (the scheme).
    Fixed,
    /// What the unit's view shows of the tree (its entries and their files).
    View,
    /// These output files differ, by path (changed, added or gone).
    Programs(Vec<String>),
    /// The parts are the same: the miss is not the key's (a record that aged out, `--fresh`).
    Same,
}

/// What differs between the parts of the last record of a unit (OLD) and its parts now (NEW).
pub fn miss_part(old: &crate::unitkey::KeyParts, new: &crate::unitkey::KeyParts) -> MissPart {
    if old.fixed != new.fixed || old.scheme != new.scheme {
        return MissPart::Fixed;
    }
    if old.view != new.view {
        return MissPart::View;
    }
    let mut paths: Vec<String> = vec![];
    for (p, d) in &new.programs {
        if !old.programs.iter().any(|(op, od)| op == p && od == d) {
            paths.push(p.clone());
        }
    }
    for (p, _) in &old.programs {
        if !new.programs.iter().any(|(np, _)| np == p) && !paths.contains(p) {
            paths.push(p.clone());
        }
    }
    if paths.is_empty() {
        MissPart::Same
    } else {
        paths.sort();
        MissPart::Programs(paths)
    }
}

/// How many MiB, in words: `4096 MiB`.
fn mib(n: u64) -> String {
    format!("{n} MiB")
}

/// `1 job` or `N jobs`.
fn jobs(n: u32) -> String {
    if n == 1 {
        "1 job".into()
    } else {
        format!("{n} jobs")
    }
}

/// The key's estimate for a run in MODE: its usual memory, its memory p95, wall p95 and parallelism, or that no run says anything of its
/// memory yet.
pub fn estimate_line(e: &KeyEstimate, mode: RunMode) -> String {
    let runs = match mode {
        RunMode::Warm => "warm",
        RunMode::Cold => "cold",
    };
    let Some(m) = e.mem_p95_mib else {
        return "estimate: unknown (no run of this key says anything of memory yet)".into();
    };
    let mut s = format!("estimate for a {runs} run: memory ");
    if let Some(u) = e.mem_usual_mib.filter(|u| *u < m) {
        s.push_str(&format!("usually {}, ", mib(u)));
    }
    s.push_str(&format!("p95 {}", mib(m)));
    if let Some(w) = e.wall_p95_s {
        s.push_str(&format!(", wall p95 {w:.0} s"));
    }
    if let Some(p) = e.par_peak {
        s.push_str(&format!(", parallelism {p}"));
    }
    if e.protected {
        s.push_str(", protected (shed `evict-max` times)");
    }
    s
}

/// The estimate line of a key with no run, whose memory figure MEM_MIB is the one of the stages that do the same work.
pub fn alike_line(mem_mib: u64) -> String {
    format!(
        "estimate: no run of this key yet; memory {}, the largest p95 of the stages of its preset and toolchain in this project",
        mib(mem_mib)
    )
}

/// The memory the job's grant reserves ([`reserve_mib`]) on a machine where a freeze may push PAUSE_SWAP_MIB to swap: the
/// key's usual need, with the runs that it was read from (FROM), or its memory p95, and at least the MIN_MIB it declares.
pub fn need_line(e: &KeyEstimate, from: UsualFrom, min_mib: u64, pause_swap_mib: u64) -> String {
    let need = reserve_mib(e, min_mib, pause_swap_mib);
    let runs = match from {
        _ if e.mem_usual_mib.is_some_and(|u| u < need) => "its declared minimum",
        UsualFrom::Own => "three of four runs of its key stay under it",
        UsualFrom::Near => {
            "three of four runs of this stage stay under it, on trees of this size and of near sizes"
        }
        UsualFrom::Half => {
            "half of the runs of its key stay under it; on trees of near sizes this stage needs less"
        }
        UsualFrom::Other => {
            "three of four runs of this stage stay under it, on another tree size or selection"
        }
        UsualFrom::Alike => "that estimate",
    };
    match e.mem_p95_mib {
        Some(p95) if need == p95 && from == UsualFrom::Alike => {
            format!("need: {} ({runs})", mib(need))
        }
        Some(p95) if need < p95 => {
            format!("need: about {} ({runs}), up to {}", mib(need), mib(p95))
        }
        Some(p95) if need > p95 => format!("need: {} (its declared minimum)", mib(need)),
        Some(_) => format!("need: {} (the memory p95 of its key)", mib(need)),
        None => format!(
            "need: {} (its declared minimum; no estimate yet)",
            mib(need)
        ),
    }
}

/// The line of a key with no estimate (allocator design 5.2, 5.3.3).
pub const NO_ROWS_LINE: &str = "no rows: away or dedicated, it waits for the settle of the last start of a key with no rows (one per window); present, its estimate is half the machine's ceiling";

/// [`NO_ROWS_LINE`] for a key with no memory estimate (the controller's rule for it, [`crate::control::est_mib`]);
/// None for any other.
pub fn no_rows_line(e: &KeyEstimate) -> Option<&'static str> {
    e.mem_p95_mib.is_none().then_some(NO_ROWS_LINE)
}

/// The warm mode of the key: earned, or how many of its newest runs in a row were warm.
pub fn warm_lines(mode: &WarmMode) -> Vec<String> {
    vec![match mode {
        WarmMode::Warm => "warm mode: earned (its newest runs were all warm)".to_string(),
        WarmMode::Cold { hits, needed } => {
            format!("warm mode: not earned ({hits} of {needed} warm runs in a row)")
        }
    }]
}

/// The `oom` attempts of a job: each grant it ran with, and how it ended when it did.
pub fn oom_lines(grants: &[OomGrant], end: Option<&OomEnd>) -> Vec<String> {
    let mut out: Vec<String> = grants
        .iter()
        .enumerate()
        .map(|(i, g)| {
            format!(
                "oom re-run {}: it ended `oom` at cap {} with {}",
                i + 1,
                mib(g.cap_mib),
                jobs(g.jobs)
            )
        })
        .collect();
    match end {
        Some(OomEnd::NeedsMoreThanTheMachine {
            need_mib,
            ceiling_mib,
            jobs: n,
            ..
        }) => out.push(format!(
            "oom end: it needs {} at {}, and the ceiling is {}",
            mib(*need_mib),
            jobs(*n),
            mib(*ceiling_mib)
        )),
        Some(OomEnd::OomRerunsUsed { attempts }) => out.push(format!(
            "oom end: {attempts} attempts used, the setting allows no more re-runs"
        )),
        None => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: the miss names the first part that differs: fixed, then the view, then the programs by path
    #[test]
    fn a_miss_names_the_part_that_differs() {
        use crate::unitkey::KeyParts;
        let old = KeyParts {
            fixed: "f".into(),
            scheme: "s".into(),
            view: "v".into(),
            programs: vec![("a".into(), "1".into()), ("b".into(), "2".into())],
            key: "k".into(),
        };
        assert_eq!(miss_part(&old, &old.clone()), MissPart::Same);
        let fixed = KeyParts {
            fixed: "f2".into(),
            view: "v2".into(),
            ..old.clone()
        };
        assert_eq!(miss_part(&old, &fixed), MissPart::Fixed);
        let view = KeyParts {
            view: "v2".into(),
            ..old.clone()
        };
        assert_eq!(miss_part(&old, &view), MissPart::View);
        let programs = KeyParts {
            programs: vec![("a".into(), "9".into()), ("c".into(), "3".into())],
            ..old.clone()
        };
        assert_eq!(
            miss_part(&old, &programs),
            MissPart::Programs(vec!["a".into(), "b".into(), "c".into()])
        );
    }

    fn known() -> KeyEstimate {
        KeyEstimate {
            mem_p95_mib: Some(17_000),
            wall_p95_s: Some(600.0),
            par_peak: Some(6),
            ..Default::default()
        }
    }

    // [D] pure (design §10): the estimate in words, known or not
    #[test]
    fn the_estimate_line_names_the_figures_of_the_one_estimate() {
        assert_eq!(
            estimate_line(&KeyEstimate::default(), RunMode::Cold),
            "estimate: unknown (no run of this key says anything of memory yet)"
        );
        assert_eq!(
            estimate_line(&known(), RunMode::Cold),
            "estimate for a cold run: memory p95 17000 MiB, wall p95 600 s, parallelism 6"
        );
        assert!(estimate_line(&known(), RunMode::Warm).starts_with("estimate for a warm run:"));
    }

    // [D] pure (the one estimator): the need is the grant's reserve, from the same estimate
    #[test]
    fn the_need_line_names_the_grants_reserve() {
        let own = UsualFrom::Own;
        assert_eq!(
            need_line(&known(), own, 512, 0),
            "need: 17000 MiB (the memory p95 of its key)"
        );
        assert_eq!(reserve_mib(&known(), 512, 0), 17_000);
        assert_eq!(
            need_line(&KeyEstimate::default(), own, 512, 0),
            "need: 512 MiB (its declared minimum; no estimate yet)"
        );
    }

    // [D] pure (allocator design 5.2.1): where the usual need counts, the line names it, the runs that it was read from and
    // how far the job may go
    #[test]
    fn the_need_line_names_the_usual_need_where_it_counts() {
        let e = KeyEstimate {
            mem_usual_mib: Some(15_000),
            mem_p95_mib: Some(21_000),
            ..Default::default()
        };
        for (from, runs) in [
            (
                UsualFrom::Own,
                "three of four runs of its key stay under it",
            ),
            (
                UsualFrom::Near,
                "three of four runs of this stage stay under it, on trees of this size and of near sizes",
            ),
            (
                UsualFrom::Half,
                "half of the runs of its key stay under it; on trees of near sizes this stage needs less",
            ),
            (
                UsualFrom::Other,
                "three of four runs of this stage stay under it, on another tree size or selection",
            ),
        ] {
            assert_eq!(
                need_line(&e, from, 512, 6000),
                format!("need: about 15000 MiB ({runs}), up to 21000 MiB")
            );
            assert_eq!(
                need_line(&e, from, 512, 0),
                "need: 21000 MiB (the memory p95 of its key)",
                "a machine that pauses no job"
            );
        }
        assert_eq!(
            need_line(&e, UsualFrom::Near, 18_000, 6000),
            "need: about 18000 MiB (its declared minimum), up to 21000 MiB"
        );
        assert_eq!(
            estimate_line(&e, RunMode::Cold),
            "estimate for a cold run: memory usually 15000 MiB, p95 21000 MiB"
        );
    }

    // [D] pure (allocator design 5.2): only a key with no estimate gets the settle line
    #[test]
    fn the_no_rows_line_is_for_a_key_with_no_estimate_only() {
        assert_eq!(no_rows_line(&KeyEstimate::default()), Some(NO_ROWS_LINE));
        assert_eq!(no_rows_line(&known()), None);
    }

    // [D] pure (design §10): the warm mode, and how far it is from earned
    #[test]
    fn the_warm_lines_give_the_mode() {
        assert_eq!(
            warm_lines(&WarmMode::Cold { hits: 1, needed: 5 }),
            ["warm mode: not earned (1 of 5 warm runs in a row)"]
        );
        assert_eq!(
            warm_lines(&WarmMode::Warm),
            ["warm mode: earned (its newest runs were all warm)"]
        );
    }

    // [D] pure (design §10): each `oom` attempt with its cap and `{jobs}`, and the end when the machine cannot give more
    #[test]
    fn the_oom_lines_list_each_attempt_and_the_end() {
        let grants = [
            OomGrant {
                cap_mib: 4096,
                jobs: 8,
            },
            OomGrant {
                cap_mib: 5200,
                jobs: 8,
            },
        ];
        assert_eq!(
            oom_lines(&grants, None),
            [
                "oom re-run 1: it ended `oom` at cap 4096 MiB with 8 jobs",
                "oom re-run 2: it ended `oom` at cap 5200 MiB with 8 jobs",
            ]
        );
        let end = OomEnd::NeedsMoreThanTheMachine {
            need_mib: 30_000,
            ceiling_mib: 22_528,
            jobs: 1,
            peak_mib: None,
        };
        assert_eq!(
            oom_lines(&grants[..1], Some(&end))
                .last()
                .map(String::as_str),
            Some("oom end: it needs 30000 MiB at 1 job, and the ceiling is 22528 MiB")
        );
        assert_eq!(
            oom_lines(&[], Some(&OomEnd::OomRerunsUsed { attempts: 3 })),
            ["oom end: 3 attempts used, the setting allows no more re-runs"]
        );
    }
}
