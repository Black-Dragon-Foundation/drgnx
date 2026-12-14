//! The sizing lines of `jobs why` (job-sizing design §10): what a key's estimate is and where it came from, the need,
//! the grant and why, the probe slot, the warm mode with its record, the ladder's trigger and last step, and the `oom`
//! attempts. Pure text of the facts the caller gives; nothing here reads a store.

use crate::estimate::{Estimate, PartialWhy, Source, UnknownWhy};
use crate::grant::{SizeWhy, Sized, need};
use crate::ladder::{Ladder, Step, StepOut};
use crate::rerun::{OomEnd, OomGrant};
use crate::safety::Level;
use crate::warm::{Prediction, WarmMode};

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

/// What the key's estimate is, and where its cold window came from.
pub fn estimate_line(e: &Estimate) -> String {
    match e {
        Estimate::Unknown {
            why: UnknownWhy::NoRows,
        } => "estimate: unknown (no run of this key yet)".into(),
        Estimate::Unknown {
            why: UnknownWhy::OnlyDisturbed,
        } => "estimate: unknown (its runs say nothing of memory)".into(),
        Estimate::Partial {
            why: PartialWhy::NoColdRow,
            warm_mib,
        } => format!(
            "estimate: partial (warm runs only, their p95 is {}; no cold run yet)",
            mib(*warm_mib)
        ),
        Estimate::Known {
            cold,
            envelope_mib,
            warm_mib,
            parallel,
            source,
            ..
        } => {
            let from = match source {
                Source::Here => "this machine".to_string(),
                Source::OtherMachine(m) => format!("machine {m}"),
                Source::NeighbourKey(b) => format!("the key of tree-size bucket {b}"),
            };
            let mut s = format!(
                "estimate: known from {from}: envelope {} over the last {} cold runs",
                mib(*envelope_mib),
                cold.len()
            );
            if let Some(w) = warm_mib {
                s.push_str(&format!(", warm p95 {}", mib(*w)));
            }
            if let Some(p) = parallel {
                s.push_str(&format!(", parallelism {p:.1}"));
            }
            s
        }
    }
}

/// The need of a cold run at one job, and at JOBS jobs when that is more (`{jobs}`).
pub fn need_line(e: &Estimate, jobs_n: u32, unit_mib: u64) -> String {
    let one = need(e, 1, unit_mib);
    if jobs_n > 1 {
        format!(
            "need: {} at 1 job, {} at {}",
            mib(one),
            mib(need(e, jobs_n, unit_mib)),
            jobs(jobs_n)
        )
    } else {
        format!("need: {} at 1 job", mib(one))
    }
}

/// The grant a runner gave, `{jobs}` and why.
pub fn grant_line(s: &Sized) -> String {
    let why = match &s.why {
        SizeWhy::Probe => "a probe: no cold run, so it reserves its whole cap".to_string(),
        SizeWhy::Light => "a light job with no cold run: it reserves its maximum".to_string(),
        SizeWhy::Need { need_mib } => format!("the need at {} is {}", jobs(s.jobs), mib(*need_mib)),
        SizeWhy::Warm { warm_mib, need_mib } => format!(
            "a warm run: the warm figure {} (a cold need is {})",
            mib(*warm_mib),
            mib(*need_mib)
        ),
    };
    format!(
        "grant: cap {}, reserve {}, {{jobs}} = {}: {why}",
        mib(s.grant.mem_cap_mib),
        mib(s.grant.reserve_mib),
        s.jobs
    )
}

/// The probe slot: a heavy job whose key has no cold run reserves its whole cap and runs with at most PROBES such jobs
/// on a machine. None for a job that is no probe.
pub fn probe_line(e: &Estimate, heavy: bool, probes: u32) -> Option<String> {
    let no_cold = matches!(
        e,
        Estimate::Unknown { .. }
            | Estimate::Partial {
                why: PartialWhy::NoColdRow,
                ..
            }
    );
    (heavy && no_cold).then(|| {
        format!(
            "probe: no cold run of this key yet, so it reserves its whole cap and shares {} on a machine with other probes",
            if probes == 1 {
                "its slot (1 probe at a time)".to_string()
            } else {
                format!("{probes} slots")
            }
        )
    })
}

/// The warm mode of the key and its record: each warm prediction, newest first, as a hit or a miss.
pub fn warm_lines(mode: &WarmMode, record: &[Prediction]) -> Vec<String> {
    let head = match mode {
        WarmMode::Warm => "warm mode: earned (its last warm predictions were all hits)".to_string(),
        WarmMode::Cold { hits, needed } => {
            format!("warm mode: not earned ({hits} of {needed} hits in a row)")
        }
    };
    std::iter::once(head)
        .chain(record.iter().map(|p| {
            format!(
                "  warm run at {}: figure {}, peak {}: {}",
                p.at,
                mib(p.figure_mib),
                mib(p.peak_mib),
                if p.hit { "hit" } else { "miss" }
            )
        }))
        .collect()
}

fn level_word(l: Level) -> &'static str {
    match l {
        Level::Normal => "normal",
        Level::Tight => "tight",
        Level::Pressure => "pressure",
        Level::Danger => "danger",
    }
}

/// The ladder's trigger now (OUT's cause) and its last step (STATE's, at NOW). None when it is normal and has done
/// nothing.
pub fn ladder_line(out: &StepOut, state: &Ladder, now: u64) -> Option<String> {
    let mut parts = vec![];
    if out.level != Level::Normal {
        // the signal with the numbers it read, never the level alone
        let by = match (&out.detail, out.cause) {
            (Some(d), _) => format!(" by {}", d.text()),
            (None, Some(s)) => format!(" by {}", s.name()),
            (None, None) => String::new(),
        };
        parts.push(format!("{}{by}", level_word(out.level)));
    }
    if let Some((step, at, wait)) = state.settling {
        let step = match step {
            Step::Pause => "paused a build",
            Step::Evict => "evicted a job",
            Step::Kill => "killed a job",
            Step::Restart => "started (it settles once)",
        };
        parts.push(format!(
            "last step: {step} {} s ago, settling for {wait} s",
            now.saturating_sub(at)
        ));
    }
    (!parts.is_empty()).then(|| format!("ladder: {}", parts.join("; ")))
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
    use crate::estimate::ColdSample;
    use crate::model::Grant;
    use crate::safety::Level;
    use crate::trigger::Signal;

    fn known(source: Source) -> Estimate {
        Estimate::Known {
            cold: vec![
                ColdSample {
                    sample_mib: 17_000,
                    jobs: 4,
                    censored: false,
                    at: 10,
                },
                ColdSample {
                    sample_mib: 9_000,
                    jobs: 4,
                    censored: false,
                    at: 5,
                },
            ],
            envelope_mib: 17_000,
            warm_mib: Some(3_000),
            units: vec![("ratatoskr".into(), 4_000), ("leidangr".into(), 2_000)],
            heavy: vec![],
            parallel: Some(5.5),
            source,
        }
    }

    // [D] pure (design §10): the estimate's state and source, in words, for each of its four states and three sources
    #[test]
    fn the_estimate_line_names_its_state_and_source() {
        assert_eq!(
            estimate_line(&Estimate::Unknown {
                why: UnknownWhy::NoRows
            }),
            "estimate: unknown (no run of this key yet)"
        );
        assert_eq!(
            estimate_line(&Estimate::Unknown {
                why: UnknownWhy::OnlyDisturbed
            }),
            "estimate: unknown (its runs say nothing of memory)"
        );
        assert_eq!(
            estimate_line(&Estimate::Partial {
                why: PartialWhy::NoColdRow,
                warm_mib: 300
            }),
            "estimate: partial (warm runs only, their p95 is 300 MiB; no cold run yet)"
        );
        assert_eq!(
            estimate_line(&known(Source::Here)),
            "estimate: known from this machine: envelope 17000 MiB over the last 2 cold runs, warm p95 3000 MiB, parallelism 5.5"
        );
        assert!(
            estimate_line(&known(Source::OtherMachine("desktop".into())))
                .starts_with("estimate: known from machine desktop:")
        );
        assert!(
            estimate_line(&known(Source::NeighbourKey(2)))
                .starts_with("estimate: known from the key of tree-size bucket 2:")
        );
    }

    // [D] pure (design §10): the need at one job and at the `{jobs}` the run had
    #[test]
    fn the_need_line_gives_the_need_at_one_job_and_at_n() {
        let e = known(Source::Here);
        let one = need(&e, 1, 2048);
        let four = need(&e, 4, 2048);
        assert_eq!(
            need_line(&e, 4, 2048),
            format!("need: {one} MiB at 1 job, {four} MiB at 4 jobs")
        );
        assert_eq!(need_line(&e, 1, 2048), format!("need: {one} MiB at 1 job"));
    }

    // [D] pure (design §10): the grant's cap, reserve, `{jobs}` and the reason for each kind of grant
    #[test]
    fn the_grant_line_says_why_for_each_kind() {
        let grant = Grant {
            cores: 4,
            mem_cap_mib: 12_000,
            reserve_mib: 10_000,
        };
        let line = |why| {
            grant_line(&Sized {
                grant,
                jobs: 4,
                probe: false,
                why,
            })
        };
        assert_eq!(
            line(SizeWhy::Need { need_mib: 10_000 }),
            "grant: cap 12000 MiB, reserve 10000 MiB, {jobs} = 4: the need at 4 jobs is 10000 MiB"
        );
        assert!(
            line(SizeWhy::Probe).ends_with("a probe: no cold run, so it reserves its whole cap")
        );
        assert!(line(SizeWhy::Light).contains("a light job"));
        assert!(
            line(SizeWhy::Warm {
                warm_mib: 3000,
                need_mib: 10_000
            })
            .ends_with("a warm run: the warm figure 3000 MiB (a cold need is 10000 MiB)")
        );
    }

    // [D] pure (design §10): the probe slot is named for a heavy job with no cold run only
    #[test]
    fn the_probe_line_names_the_slot_for_a_heavy_job_with_no_cold_run() {
        let unknown = Estimate::Unknown {
            why: UnknownWhy::NoRows,
        };
        assert_eq!(
            probe_line(&unknown, true, 1).as_deref(),
            Some(
                "probe: no cold run of this key yet, so it reserves its whole cap and shares its slot (1 probe at a time) on a machine with other probes"
            )
        );
        assert!(probe_line(&unknown, true, 2).unwrap().contains("2 slots"));
        assert_eq!(
            probe_line(&unknown, false, 1),
            None,
            "a light job is no probe"
        );
        assert_eq!(probe_line(&known(Source::Here), true, 1), None);
    }

    // [D] pure (design §10): the warm mode, how far it is from earned, and the record of each warm prediction
    #[test]
    fn the_warm_lines_give_the_mode_and_each_prediction() {
        let record = [
            Prediction {
                at: 30,
                figure_mib: 3000,
                peak_mib: 2800,
                hit: true,
            },
            Prediction {
                at: 20,
                figure_mib: 3000,
                peak_mib: 3500,
                hit: false,
            },
        ];
        assert_eq!(
            warm_lines(&WarmMode::Cold { hits: 1, needed: 5 }, &record),
            [
                "warm mode: not earned (1 of 5 hits in a row)",
                "  warm run at 30: figure 3000 MiB, peak 2800 MiB: hit",
                "  warm run at 20: figure 3000 MiB, peak 3500 MiB: miss",
            ]
        );
        assert_eq!(
            warm_lines(&WarmMode::Warm, &[])[0],
            "warm mode: earned (its last warm predictions were all hits)"
        );
    }

    // [D] pure (design §10): the ladder's trigger now and its last step; nothing to say when it is normal and idle
    #[test]
    fn the_ladder_line_names_the_trigger_and_the_last_step() {
        let out = |level, cause| StepOut {
            level,
            cause,
            stop_admitting: true,
            shrink_pool: true,
            act: None,
            detail: None,
        };
        let idle = Ladder::default();
        assert_eq!(ladder_line(&out(Level::Normal, None), &idle, 100), None);
        assert_eq!(
            ladder_line(&out(Level::Tight, Some(Signal::MemAvailable)), &idle, 100).as_deref(),
            Some("ladder: tight by mem-available")
        );
        let after = Ladder {
            settling: Some((Step::Evict, 90, 15)),
            ..Ladder::default()
        };
        assert_eq!(
            ladder_line(&out(Level::Pressure, Some(Signal::PsiFull)), &after, 100).as_deref(),
            Some(
                "ladder: pressure by psi-full; last step: evicted a job 10 s ago, settling for 15 s"
            )
        );
        assert_eq!(
            ladder_line(&out(Level::Normal, None), &after, 100).as_deref(),
            Some("ladder: last step: evicted a job 10 s ago, settling for 15 s")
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
