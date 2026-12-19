//! Strikes, the bench and the health check (docs/develop/hub.md, "Runners: health"; design §6.9).
//!
//! A **strike** is an infrastructure failure that is the runner's ([`is_strike`]); reds, crashes, a job's own OOM,
//! timeouts, preemptions, evictions and the pack's own refusals (`infra: pack`) never are. Two consecutive strikes, or two within an hour, take the runner out
//! of rotation (benched: [`Strikes`]). The hub checks a runner on an event ([`judge`] over [`Facts`]: the probe
//! and the contract, a canary `true` in its image under the caps, disk above the guard, its clock within 2 s); a pass
//! returns it with zero strikes. A check runs on an event, never on a clock: see [`RETRY_S`].

use forseti::Verdict;
use forseti::classify::infra;

/// `jobs.sizing.strikes-to-bench` strikes (two by default) within this many seconds bench a runner.
pub const BENCH_WINDOW_S: u64 = 3600;
/// How long after a check that did not pass (the runner gave no answer, or failed) the next one runs. One timer, set
/// by that check alone: no event can end it, because a runner that did not answer, or is benched, tells nothing when
/// it is well again. A check that passes sets no timer: a healthy runner is checked on an event only (a new link, a
/// new bundle, a strike, `check now`, jobs switched on).
pub const RETRY_S: u64 = 300;
/// How long a check waits for its answers before judging what it has. A one-shot deadline of the check: a peer that
/// does not answer sends no event.
pub const CHECK_WAIT_S: u64 = 120;
/// How far a runner's clock may be off the hub's.
pub const CLOCK_SKEW_S: i64 = 2;
/// A clock reading less sure than this (half its round trip) judges nothing: the check says so and never benches.
pub const CLOCK_JUDGE_MAX_MS: u64 = 5_000;

/// How long a call of a runner's `serve` may run before the hub says it is stuck (serve frame loop design, item 5): one
/// WARN per call, and `runner list` shows it. Not a strike: the runner answers.
pub const SLOW_CALL_S: u64 = 60;

/// SLOW, the oldest call RUNNER's `serve` had in flight at its last `pong`, when it has run past [`SLOW_CALL_S`].
pub fn past_bound(slow: Option<&sleipnir::proto::SlowCall>) -> Option<&sleipnir::proto::SlowCall> {
    slow.filter(|s| s.age_ms >= SLOW_CALL_S * 1000)
}

/// The WARN for SLOW on RUNNER, once per call: TOLD is the call last warned of, and becomes this one.
pub fn slow_warning(
    runner: &str,
    slow: &sleipnir::proto::SlowCall,
    told: &mut Option<u64>,
) -> Option<String> {
    if *told == Some(slow.call) {
        return None;
    }
    *told = Some(slow.call);
    let attempt = slow
        .attempt
        .as_deref()
        .map(|a| format!(" ({a})"))
        .unwrap_or_default();
    Some(format!(
        "runners: {runner}: serve's `{}`{attempt} runs for {} s",
        slow.label,
        slow.age_ms / 1000
    ))
}

/// The runner's clock against the hub's, read NTP-style from one `ping`/`pong`: MS the runner's minus the hub's, and
/// WITHIN_MS how sure that is (half the round trip: the runner answered somewhere inside it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Skew {
    pub ms: i64,
    pub within_ms: u64,
}

/// The skew of a runner that answered at RUNNER_MS (its clock) a ping the hub sent at SENT_MS and heard back at
/// BACK_MS (the hub's clock at the pong's receipt): the runner's time against the midpoint of the two.
pub fn skew_of(sent_ms: u64, runner_ms: u64, back_ms: u64) -> Skew {
    let half = back_ms.saturating_sub(sent_ms) / 2;
    Skew {
        ms: runner_ms as i64 - (sent_ms + half) as i64,
        within_ms: half,
    }
}

/// What the check says of a clock it could not judge (a round trip too long to tell a skew from the link's delay).
pub fn clock_note(f: &Facts) -> Option<String> {
    match f.skew {
        Some(s) if s.within_ms > CLOCK_JUDGE_MAX_MS => Some(format!(
            "can't judge the runner's clock: a {:.1} s round trip (at most {} s to judge)",
            (s.within_ms * 2) as f64 / 1000.0,
            CLOCK_JUDGE_MAX_MS * 2 / 1000
        )),
        _ => None,
    }
}
/// The disk that stays free on a runner: at least this many GB, and [`DISK_FLOOR_PCT`] of its filesystem.
pub const DISK_FLOOR_GB: u64 = 20;
pub const DISK_FLOOR_PCT: u64 = 10;

/// The infra reasons the hub adds to forseti's: the job's image missing or its pull failed, sync failed, and the
/// health check (or `check_limits`) failed.
pub const IMAGE: &str = "image";
pub const SYNC: &str = "sync";
pub const CHECK: &str = "health check";

/// What decides a strike besides the verdict.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StrikeCtx {
    /// How many times the runner's link was lost with jobs running today, this one included.
    pub link_lost_today: u32,
    /// The runner's link stayed up through the job.
    pub link_stayed_up: bool,
}

/// Whether V is the runner's fault (design §6.9): setup or sync failed, the image is missing or its pull failed, the
/// disk guard couldn't free room, the runner's ladder killed jobs, the link was lost while jobs ran (twice the same
/// day), the health check failed, a key not delivered on a link that stayed up.
pub fn is_strike(v: &Verdict, ctx: &StrikeCtx) -> bool {
    let Verdict::Infra(why) = v else {
        return false;
    };
    match why.as_str() {
        infra::SETUP | SYNC | IMAGE | infra::DISK | infra::KILLED | infra::RECORDER | CHECK => true,
        infra::RUNNER_LOST => ctx.link_lost_today >= 2,
        infra::KEY_NOT_DELIVERED => ctx.link_stayed_up,
        _ => false,
    }
}

/// A verdict that shows the runner ran a job: it ends a run of strikes.
fn ran(v: &Verdict) -> bool {
    matches!(
        v,
        Verdict::Pass
            | Verdict::Red
            | Verdict::Crash
            | Verdict::Timeout
            | Verdict::Oom
            | Verdict::Shed
            | Verdict::ContentionOom
            | Verdict::Cancelled
    )
}

/// One runner's strikes since its last passing check, and its bench.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Strikes {
    /// Each strike: when, and why.
    at: Vec<(u64, String)>,
    in_a_row: u32,
    benched: Option<String>,
    /// Checks in a row that could not tell, the first one's time and the last one's words.
    unknown: (u32, u64, String),
    /// The day (since the epoch) and how many links were lost with jobs running on it.
    lost: (u64, u32),
}

impl Strikes {
    /// A verdict of one of the runner's jobs at NOW; true when it benches the runner now (TO_BENCH strikes).
    pub fn record(&mut self, now: u64, v: &Verdict, ctx: &StrikeCtx, to_bench: u32) -> bool {
        if is_strike(v, ctx) {
            return self.strike(now, &v.to_string(), to_bench);
        }
        if ran(v) {
            self.in_a_row = 0;
        }
        false
    }

    /// A strike at NOW for REASON; true when it benches the runner now: TO_BENCH strikes in a row, or within
    /// [`BENCH_WINDOW_S`] (`jobs.sizing.strikes-to-bench`).
    pub fn strike(&mut self, now: u64, reason: &str, to_bench: u32) -> bool {
        self.in_a_row += 1;
        self.at.push((now, reason.to_string()));
        let recent = self
            .at
            .iter()
            .filter(|(t, _)| now.saturating_sub(*t) <= BENCH_WINDOW_S)
            .count();
        if (self.in_a_row >= to_bench || recent as u32 >= to_bench) && self.benched.is_none() {
            self.benched = Some(reason.to_string());
            return true;
        }
        false
    }

    /// A check at NOW that could not tell (the probe, a tool of it or a reading did not answer): WHY, in words. True
    /// when it is the LIMITth in a row (`jobs.sizing.unknown-checks`), which holds the runner ([`Strikes::unanswered`]).
    /// Never a strike.
    pub fn unknown(&mut self, now: u64, why: &str, limit: u32) -> bool {
        if self.unknown.0 == 0 {
            self.unknown.1 = now;
        }
        self.unknown.0 += 1;
        self.unknown.2 = why.to_string();
        self.unknown.0 == limit
    }

    /// Since when the checks got no answer, and why (the last one's words), while LIMIT checks in a row got none and no
    /// check has answered since.
    pub fn unanswered(&self, limit: u32) -> Option<(u64, &str)> {
        (self.unknown.0 >= limit).then_some((self.unknown.1, self.unknown.2.as_str()))
    }

    /// A check that answered (a pass or a failure): the checks that could not tell are forgotten.
    pub fn answered(&mut self) {
        self.unknown = (0, 0, String::new());
    }

    /// The runner's link was lost with jobs running at NOW: how many times today, this one included.
    pub fn lost_link(&mut self, now: u64) -> u32 {
        let day = now / 86_400;
        if self.lost.0 != day {
            self.lost = (day, 0);
        }
        self.lost.1 += 1;
        self.lost.1
    }

    /// A passing check, or the user's `unbench`: no strikes, back in rotation.
    pub fn clear(&mut self) {
        *self = Strikes {
            lost: self.lost,
            ..Strikes::default()
        };
    }

    /// The reason of the strike that benched the runner, while it is benched.
    pub fn benched(&self) -> Option<&str> {
        self.benched.as_deref()
    }

    /// Strikes since the last clear.
    pub fn count(&self) -> u32 {
        self.at.len() as u32
    }

    /// The last strike's reason.
    pub fn last(&self) -> Option<&str> {
        self.at.last().map(|(_, r)| r.as_str())
    }

    /// The wall seconds of its last two strikes, oldest first: what the runner list shows of a bench.
    pub fn last_two(&self) -> Vec<u64> {
        let mut t: Vec<u64> = self.at.iter().rev().take(2).map(|(t, _)| *t).collect();
        t.reverse();
        t
    }
}

/// Whether a runner's bundle has passed a health check, as the job store keeps it ([`super::job::Store::health`]): a
/// runner added, or given a new bundle, is unproven and is offered no job until its canary passes. A restart keeps it:
/// an unproven runner's check runs again at its next link.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Health {
    /// No check has passed on this bundle yet: its check is due at once.
    Unproven,
    /// Its last check passed, at AT.
    Healthy { at: u64 },
    /// Unproven, and its check failed: why, in the check's words. The next check (every [`CHECK_EVERY_S`], or
    /// `runner check`) may prove it.
    Failed(String),
}

/// What a health check made of its facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Judged {
    /// Every part passed.
    Pass,
    /// A part did not answer (the probe, a tool of it, a reading): no fact, so no pass and no failure. WHY in words.
    Unknown(String),
    /// A part answered and failed: every part that failed, in words.
    Fail(String),
}

/// What a health check found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The probe's answer came.
    pub probed: bool,
    /// What the runner contract finds missing (the runner answered: it lacks them).
    pub missing: Vec<String>,
    /// What the runner's tools did not answer in time (a `podman info` that took longer than its bound): not a lack.
    pub late: Vec<String>,
    /// Why container jobs can't be capped there (`check_limits`), if they can't.
    pub limits: Option<String>,
    /// The free disk, when the probe read it: none when its answer had no facts.
    pub disk_free_gb: Option<u64>,
    pub disk_total_gb: u64,
    /// The canary's verdict.
    pub canary: Option<Verdict>,
    /// Why the runner turned the last canary down, in words ("on battery"): the canary never ran, so it has no verdict.
    /// A later canary that ends clears it.
    pub turned_down: Option<String>,
    /// The text the runner gave when it refused the canary with no typed reason (a register it cannot read, a bundle that
    /// lacks a helper): the canary never ran, and the runner's own words say why. It is a failure of the runner, never a
    /// wait.
    pub refused: Option<String>,
    /// The runner's clock against the hub's, from its last `pong`.
    pub skew: Option<Skew>,
}

impl Facts {
    /// Every answer is in.
    pub fn complete(&self) -> bool {
        self.probed && (self.canary.is_some() || self.refused.is_some()) && self.skew.is_some()
    }

    /// The probe answered and the runner turned the canary down for its own state (on battery): the check waits for
    /// that state to change (an event: the runner offers its canary again when its battery does), with no time limit,
    /// and it is no verdict on the runner's health. A lost link ends it, as it ends any check.
    pub fn parked(&self) -> bool {
        self.probed && self.canary.is_none() && self.turned_down.is_some()
    }
}

/// The check's verdict on F: a pass; every part that answered and failed, in words (`; ` between them); or, when no part
/// failed and some gave no answer (the probe, a tool of it killed at its bound, a reading, the canary, the clock), what
/// did not answer. A part with no answer is no fact: never a failure, and never a pass.
pub fn judge(f: &Facts) -> Judged {
    let mut failed = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    if !f.probed {
        unknown.push("the probe didn't answer".to_string());
    } else {
        if !f.missing.is_empty() {
            failed.push(format!("the runner lacks {}", f.missing.join(", ")));
        }
        unknown.extend(f.late.iter().cloned());
        if let Some(why) = &f.limits {
            failed.push(format!("container jobs can't be capped: {why}"));
        }
        let floor = DISK_FLOOR_GB.max((f.disk_total_gb * DISK_FLOOR_PCT).div_ceil(100));
        match f.disk_free_gb {
            Some(free) if free < floor => failed.push(format!(
                "{free} GB of disk free, under the floor of {floor} GB"
            )),
            Some(_) => {}
            // a late tool or a lack already says why there are no facts; else the probe left the reading out
            None if f.late.is_empty() && f.missing.is_empty() => {
                unknown.push("the probe gave no disk reading".into())
            }
            None => {}
        }
    }
    match &f.canary {
        // the runner answered that it turned the canary down for its own state (on battery): the canary never ran, so it
        // tells nothing of the runner's health. That is no failure and never a bench (proof run ipf5), and it names its
        // reason; a canary with no word at all is no fact too
        None => match (&f.refused, &f.turned_down) {
            (Some(text), _) => failed.push(format!("the canary `true` was refused: {text}")),
            (None, Some(why)) => unknown.push(format!("the canary `true` was turned down: {why}")),
            (None, None) => unknown.push("the canary `true` didn't finish".into()),
        },
        Some(Verdict::Pass) => {}
        Some(v) => failed.push(format!("the canary `true` ended {v}")),
    }
    match f.skew {
        None => unknown.push("the runner's clock wasn't read".into()),
        // too unsure to judge: `clock_note` says so, and it is never a failure
        Some(s) if s.within_ms > CLOCK_JUDGE_MAX_MS => {}
        // off by more than the limit even at the near end of what the round trip allows
        Some(s) if s.ms.unsigned_abs().saturating_sub(s.within_ms) > CLOCK_SKEW_S as u64 * 1000 => {
            failed.push(format!(
                "the runner's clock is {:.1} s off the hub's (±{:.1} s; at most {CLOCK_SKEW_S} s)",
                s.ms as f64 / 1000.0,
                s.within_ms as f64 / 1000.0
            ))
        }
        Some(_) => {}
    }
    if !failed.is_empty() {
        Judged::Fail(failed.join("; "))
    } else if !unknown.is_empty() {
        Judged::Unknown(unknown.join("; "))
    } else {
        Judged::Pass
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn infra(why: &str) -> Verdict {
        Verdict::Infra(why.into())
    }

    // [D] pure: §6.9's strikes, and what never is one
    #[test]
    fn strike_table_is_the_designs() {
        let ctx = StrikeCtx::default();
        let up = StrikeCtx {
            link_stayed_up: true,
            ..ctx
        };
        let twice = StrikeCtx {
            link_lost_today: 2,
            ..ctx
        };
        let strikes: &[(Verdict, StrikeCtx)] = &[
            // setup or sync failed; the image missing or its pull failed
            (infra(infra::SETUP), ctx),
            (infra(SYNC), ctx),
            (infra(IMAGE), ctx),
            // the disk guard couldn't free room; the runner's ladder killed jobs at danger level
            (infra(infra::DISK), ctx),
            (infra(infra::KILLED), ctx),
            // the link lost while jobs ran, twice the same day
            (infra(infra::RUNNER_LOST), twice),
            // the health check (or check_limits) failed
            (infra(CHECK), ctx),
            // a key not delivered on a link that stayed up
            (infra(infra::KEY_NOT_DELIVERED), up),
            // a traced job's recorder ended before the job
            (infra(infra::RECORDER), ctx),
        ];
        for (v, c) in strikes {
            assert!(is_strike(v, c), "{v} with {c:?} is a strike");
        }
        let never: &[(Verdict, StrikeCtx)] = &[
            (Verdict::Pass, ctx),
            (Verdict::Red, ctx),
            (Verdict::Crash, ctx),
            // the job's own OOM, timeouts, preemptions and evictions
            (Verdict::Oom, ctx),
            (infra(infra::OOMD_KILLED), ctx),
            // a kill another process sent, named or not: the runner did not fail
            (infra("killed from outside: podman kill of x"), ctx),
            (infra("killed from outside (sender unknown)"), ctx),
            (Verdict::Timeout, ctx),
            (infra(infra::PREEMPTED), ctx),
            (Verdict::Shed, ctx),
            (Verdict::ContentionOom, ctx),
            (Verdict::Cancelled, ctx),
            // a link lost once today, a key lost with its link
            (
                infra(infra::RUNNER_LOST),
                StrikeCtx {
                    link_lost_today: 1,
                    ..ctx
                },
            ),
            (infra(infra::KEY_NOT_DELIVERED), ctx),
        ];
        for (v, c) in never {
            assert!(!is_strike(v, c), "{v} with {c:?} is not a strike");
        }
    }

    // [D] pure: two consecutive strikes, or two within 3600 s, bench; a passing job between them breaks the run only
    #[test]
    fn two_in_an_hour_benches() {
        let c = StrikeCtx::default();
        let bad = infra(infra::SETUP);
        // two in a row, hours apart: benched
        let mut s = Strikes::default();
        assert!(!s.record(0, &bad, &c, 2));
        assert!(s.record(7200, &bad, &c, 2));
        assert_eq!(s.benched(), Some("infra: setup"));
        // a pass between, within the hour: benched
        let mut s = Strikes::default();
        assert!(!s.record(0, &bad, &c, 2));
        assert!(!s.record(100, &Verdict::Pass, &c, 2));
        assert!(s.record(3600, &bad, &c, 2));
        // a pass between, past the hour: not benched
        let mut s = Strikes::default();
        assert!(!s.record(0, &bad, &c, 2));
        assert!(!s.record(100, &Verdict::Pass, &c, 2));
        assert!(!s.record(3601, &bad, &c, 2));
        assert_eq!(s.benched(), None);
        // a preemption between is no pass: still in a row
        let mut s = Strikes::default();
        assert!(!s.record(0, &bad, &c, 2));
        assert!(!s.record(100, &infra(infra::PREEMPTED), &c, 2));
        assert!(s.record(7200, &bad, &c, 2));
        // the list's words, and a pass of the check clears it all
        assert_eq!(s.last_two(), vec![0, 7200]);
        s.clear();
        assert_eq!(
            (s.benched(), s.count(), s.last_two()),
            (None, 0, Vec::<u64>::new())
        );
    }

    // [D] pure: the check passes only with every part, and names each that failed
    #[test]
    fn the_check_judges_each_part() {
        let ok = Facts {
            probed: true,
            missing: vec![],
            late: vec![],
            limits: None,
            disk_free_gb: Some(100),
            disk_total_gb: 200,
            canary: Some(Verdict::Pass),
            turned_down: None,
            refused: None,
            skew: Some(Skew {
                ms: 1_000,
                within_ms: 0,
            }),
        };
        assert_eq!(judge(&ok), Judged::Pass);
        let fails = |f: Facts, word: &str| match judge(&f) {
            Judged::Fail(e) => assert!(e.contains(word), "{e}"),
            other => panic!("{word}: {other:?}"),
        };
        // a part that gave no answer is unknown, never a failure
        let unknown = |f: Facts, word: &str| match judge(&f) {
            Judged::Unknown(e) => assert!(e.contains(word), "{e}"),
            other => panic!("{word}: {other:?}"),
        };
        unknown(
            Facts {
                probed: false,
                ..ok.clone()
            },
            "probe",
        );
        fails(
            Facts {
                missing: vec!["linger".into()],
                ..ok.clone()
            },
            "linger",
        );
        fails(
            Facts {
                limits: Some("no memory controller".into()),
                ..ok.clone()
            },
            "capped",
        );
        // the floor is 20 GB and 10 %: 25 GB of 400 is under 40
        fails(
            Facts {
                disk_free_gb: Some(25),
                disk_total_gb: 400,
                ..ok.clone()
            },
            "floor of 40 GB",
        );
        fails(
            Facts {
                canary: Some(Verdict::Infra("setup".into())),
                ..ok.clone()
            },
            "canary",
        );
        unknown(
            Facts {
                canary: None,
                ..ok.clone()
            },
            "canary",
        );
        fails(
            Facts {
                skew: Some(Skew {
                    ms: -3_000,
                    within_ms: 0,
                }),
                ..ok.clone()
            },
            "clock",
        );
        unknown(
            Facts {
                skew: None,
                ..ok.clone()
            },
            "clock",
        );
        assert_eq!(
            judge(&Facts {
                skew: Some(Skew {
                    ms: -2_000,
                    within_ms: 0,
                }),
                ..ok
            }),
            Judged::Pass
        );
    }

    // [D] pure: a canary the runner turned down never ran: the check says why, never "didn't finish", and it is no failure
    #[test]
    fn a_canary_turned_down_says_why_and_not_that_it_did_not_finish() {
        let turned = Facts {
            canary: None,
            turned_down: Some("on battery".into()),
            ..with_clock(Skew {
                ms: 0,
                within_ms: 0,
            })
        };
        let Judged::Unknown(said) = judge(&turned) else {
            panic!(
                "a canary turned down is no fact of its health: {:?}",
                judge(&turned)
            );
        };
        assert!(said.contains("turned down: on battery"), "{said}");
        assert!(!said.contains("didn't finish"), "{said}");
        // no reason known: no word from the runner at all, so no fact (unknown), in the old words
        let unknown = Facts {
            turned_down: None,
            ..turned
        };
        let Judged::Unknown(said) = judge(&unknown) else {
            panic!("a canary with no word is unknown: {:?}", judge(&unknown));
        };
        assert!(said.contains("didn't finish"), "{said}");
    }

    // [D] pure (the false bench of the desktop, 2026-12-09: "podman took longer than 30s; 0 GB of disk free"): a
    // `podman info` that came late, or a probe with no disk reading, is unknown: it is neither a pass nor a failure, and
    // it names what did not answer. A part that answered and failed still fails, whatever else did not answer.
    #[test]
    fn a_late_podman_info_and_a_missing_disk_reading_are_unknown_never_a_failure() {
        let ok = Facts {
            probed: true,
            disk_free_gb: Some(100),
            disk_total_gb: 200,
            canary: Some(Verdict::Pass),
            skew: Some(Skew {
                ms: 0,
                within_ms: 5,
            }),
            ..Facts::default()
        };
        // a late tool: no disk reading came with it (the contract failed as a whole)
        let late = Facts {
            late: vec!["rootless podman 5 or newer (podman took longer than 30s)".into()],
            disk_free_gb: None,
            ..ok.clone()
        };
        match judge(&late) {
            Judged::Unknown(why) => {
                assert!(why.contains("took longer than 30s"), "{why}");
                assert!(!why.contains("0 GB"), "{why}");
            }
            other => panic!("a late podman info: {other:?}"),
        }
        // no reading and nothing late: unknown, naming the disk
        match judge(&Facts {
            disk_free_gb: None,
            ..ok.clone()
        }) {
            Judged::Unknown(why) => assert!(why.contains("disk"), "{why}"),
            other => panic!("no disk reading: {other:?}"),
        }
        // a real lack beside a late tool fails, naming the lack and no late part as a failure
        match judge(&Facts {
            missing: vec!["git".into()],
            ..late.clone()
        }) {
            Judged::Fail(why) => {
                assert!(why.contains("git"), "{why}");
                assert!(!why.contains("0 GB"), "{why}");
            }
            other => panic!("a lack: {other:?}"),
        }
        // a read disk under its floor still fails
        match judge(&Facts {
            disk_free_gb: Some(5),
            ..ok
        }) {
            Judged::Fail(why) => assert!(why.contains("5 GB of disk free"), "{why}"),
            other => panic!("a low disk: {other:?}"),
        }
    }

    // [D] pure: checks that could not tell hold the runner at the third one in a row, with the last one's words and the
    // first one's time; no check of them is a strike; one check that answers (a pass or a failure) ends it
    #[test]
    fn three_unknown_checks_in_a_row_hold_the_runner_and_an_answer_clears_it() {
        let mut s = Strikes::default();
        assert!(!s.unknown(1_000, "podman took longer than 30s", 3));
        assert!(!s.unknown(1_300, "podman took longer than 30s", 3));
        assert_eq!(s.unanswered(3), None, "two are not enough");
        assert!(s.unknown(1_600, "no disk reading", 3));
        assert_eq!(s.unanswered(3), Some((1_000, "no disk reading")));
        assert_eq!(s.unanswered(4), None, "a higher limit holds it no more");
        assert_eq!(s.count(), 0, "no strike");
        assert_eq!(s.benched(), None, "never a bench");
        s.answered();
        assert_eq!(s.unanswered(3), None);
        // after the answer the count starts again
        assert!(!s.unknown(2_000, "x", 3));
        assert!(!s.unknown(2_300, "x", 3));
        assert_eq!(s.unanswered(3), None);
    }

    fn with_clock(skew: Skew) -> Facts {
        Facts {
            probed: true,
            disk_free_gb: Some(100),
            disk_total_gb: 200,
            canary: Some(Verdict::Pass),
            skew: Some(skew),
            ..Facts::default()
        }
    }

    // [D] pure: the org hub benched the desktop as "-6 s off" over a slow link with both clocks NTP-synced
    // (2026-11-28). A 3 s one-way delay each way with equal clocks reads as no skew, ±3 s sure, and passes
    #[test]
    fn a_slow_link_with_equal_clocks_passes_the_clock_check() {
        let s = skew_of(100_000, 103_000, 106_000);
        assert_eq!(
            s,
            Skew {
                ms: 0,
                within_ms: 3_000
            }
        );
        assert_eq!(judge(&with_clock(s)), Judged::Pass);
        assert_eq!(clock_note(&with_clock(s)), None);
    }

    // [D] pure: a runner whose clock is really 5 s ahead, over a quick link, fails, its skew in tenths
    #[test]
    fn a_clock_five_seconds_ahead_fails_the_check() {
        let s = skew_of(100_000, 105_100, 100_200);
        assert_eq!(
            s,
            Skew {
                ms: 5_000,
                within_ms: 100
            }
        );
        let Judged::Fail(e) = judge(&with_clock(s)) else {
            panic!("a clock 5 s ahead fails");
        };
        assert!(
            e.contains("the runner's clock is 5.0 s off the hub's (±0.1 s; at most 2 s)"),
            "{e}"
        );
        // the uncertainty is taken off before the limit: 4 s off, 2.5 s sure, is within it
        assert_eq!(
            judge(&with_clock(Skew {
                ms: -4_000,
                within_ms: 2_500
            })),
            Judged::Pass
        );
    }

    // [D] pure: a 20 s round trip can't tell a skew from the link's delay: the check says so and never benches
    #[test]
    fn a_round_trip_too_long_to_judge_says_so_and_never_benches() {
        let s = skew_of(100_000, 130_000, 120_000);
        assert_eq!(
            s,
            Skew {
                ms: 20_000,
                within_ms: 10_000
            }
        );
        assert_eq!(judge(&with_clock(s)), Judged::Pass);
        let note = clock_note(&with_clock(s)).expect("a note");
        assert!(note.contains("can't judge"), "{note}");
        assert!(note.contains("20.0 s round trip"), "{note}");
    }
}
