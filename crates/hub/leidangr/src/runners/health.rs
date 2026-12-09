//! Strikes, the bench and the health check (docs/develop/hub.md, "Runners: health"; design §6.9).
//!
//! A **strike** is an infrastructure failure that is the runner's ([`is_strike`]); reds, crashes, a job's own OOM,
//! timeouts, preemptions, evictions and the pack's own refusals (`infra: pack`) never are. Two consecutive strikes, or two within an hour, take the runner out
//! of rotation (benched: [`Strikes`]). Every 5 minutes the hub checks each runner ([`judge`] over [`Facts`]: the probe
//! and the contract, a canary `true` in its image under the caps, disk above the guard, its clock within 2 s); a pass
//! returns it with zero strikes.

use forseti::Verdict;
use forseti::classify::infra;

/// Two strikes within this many seconds bench a runner.
pub const BENCH_WINDOW_S: u64 = 3600;
/// How often a runner's health is checked.
pub const CHECK_EVERY_S: u64 = 300;
/// How long a check waits for its answers before judging what it has.
pub const CHECK_WAIT_S: u64 = 120;
/// How long a refused canary waits before the check offers another, when nothing the runner told has changed (its
/// battery): so a check of `CHECK_WAIT_S` offers at most `CHECK_WAIT_S / CANARY_HOLD_S + 1` canaries to a runner that
/// refuses for a lasting reason.
pub const CANARY_HOLD_S: u64 = 60;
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
        infra::SETUP | SYNC | IMAGE | infra::DISK | infra::KILLED | CHECK => true,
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
            | Verdict::Evicted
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
    /// The day (since the epoch) and how many links were lost with jobs running on it.
    lost: (u64, u32),
}

impl Strikes {
    /// A verdict of one of the runner's jobs at NOW; true when it benches the runner now.
    pub fn record(&mut self, now: u64, v: &Verdict, ctx: &StrikeCtx) -> bool {
        if is_strike(v, ctx) {
            return self.strike(now, &v.to_string());
        }
        if ran(v) {
            self.in_a_row = 0;
        }
        false
    }

    /// A strike at NOW for REASON; true when it benches the runner now.
    pub fn strike(&mut self, now: u64, reason: &str) -> bool {
        self.in_a_row += 1;
        self.at.push((now, reason.to_string()));
        let recent = self
            .at
            .iter()
            .filter(|(t, _)| now.saturating_sub(*t) <= BENCH_WINDOW_S)
            .count();
        if (self.in_a_row >= 2 || recent >= 2) && self.benched.is_none() {
            self.benched = Some(reason.to_string());
            return true;
        }
        false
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

/// What a health check found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The probe's answer came.
    pub probed: bool,
    /// What the runner contract finds missing.
    pub missing: Vec<String>,
    /// Why container jobs can't be capped there (`check_limits`), if they can't.
    pub limits: Option<String>,
    pub disk_free_gb: u64,
    pub disk_total_gb: u64,
    /// The canary's verdict.
    pub canary: Option<Verdict>,
    /// Why the runner turned the last canary down, in words ("on battery"): the canary never ran, so it has no verdict.
    /// A later canary that ends clears it.
    pub turned_down: Option<String>,
    /// The runner's clock against the hub's, from its last `pong`.
    pub skew: Option<Skew>,
}

impl Facts {
    /// Every answer is in.
    pub fn complete(&self) -> bool {
        self.probed && self.canary.is_some() && self.skew.is_some()
    }
}

/// The check's verdict on F: a pass, or every part that failed, in words (`; ` between them).
pub fn judge(f: &Facts) -> villa::Result<()> {
    let mut failed = Vec::new();
    if !f.probed {
        failed.push("the probe didn't answer".to_string());
    } else {
        if !f.missing.is_empty() {
            failed.push(format!("the runner lacks {}", f.missing.join(", ")));
        }
        if let Some(why) = &f.limits {
            failed.push(format!("container jobs can't be capped: {why}"));
        }
        let floor = DISK_FLOOR_GB.max((f.disk_total_gb * DISK_FLOOR_PCT).div_ceil(100));
        if f.disk_free_gb < floor {
            failed.push(format!(
                "{} GB of disk free, under the floor of {floor} GB",
                f.disk_free_gb
            ));
        }
    }
    match &f.canary {
        None => match &f.turned_down {
            Some(why) => failed.push(format!("the canary `true` was turned down: {why}")),
            None => failed.push("the canary `true` didn't finish".into()),
        },
        Some(Verdict::Pass) => {}
        Some(v) => failed.push(format!("the canary `true` ended {v}")),
    }
    match f.skew {
        None => failed.push("the runner's clock wasn't read".into()),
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
    if failed.is_empty() {
        Ok(())
    } else {
        Err(villa::Error::unavailable(failed.join("; ")))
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
            (Verdict::Timeout, ctx),
            (infra(infra::PREEMPTED), ctx),
            (Verdict::Evicted, ctx),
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
        assert!(!s.record(0, &bad, &c));
        assert!(s.record(7200, &bad, &c));
        assert_eq!(s.benched(), Some("infra: setup"));
        // a pass between, within the hour: benched
        let mut s = Strikes::default();
        assert!(!s.record(0, &bad, &c));
        assert!(!s.record(100, &Verdict::Pass, &c));
        assert!(s.record(3600, &bad, &c));
        // a pass between, past the hour: not benched
        let mut s = Strikes::default();
        assert!(!s.record(0, &bad, &c));
        assert!(!s.record(100, &Verdict::Pass, &c));
        assert!(!s.record(3601, &bad, &c));
        assert_eq!(s.benched(), None);
        // a preemption between is no pass: still in a row
        let mut s = Strikes::default();
        assert!(!s.record(0, &bad, &c));
        assert!(!s.record(100, &infra(infra::PREEMPTED), &c));
        assert!(s.record(7200, &bad, &c));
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
            limits: None,
            disk_free_gb: 100,
            disk_total_gb: 200,
            canary: Some(Verdict::Pass),
            turned_down: None,
            skew: Some(Skew {
                ms: 1_000,
                within_ms: 0,
            }),
        };
        assert_eq!(judge(&ok), Ok(()));
        let fails = |f: Facts, word: &str| {
            let e = judge(&f).unwrap_err();
            assert!(e.message().contains(word), "{e}");
        };
        fails(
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
                disk_free_gb: 25,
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
        fails(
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
        fails(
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
            Ok(())
        );
    }

    // [D] pure: a canary the runner turned down never ran: the check says why, never "didn't finish"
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
        let said = judge(&turned).unwrap_err().message().to_string();
        assert!(said.contains("turned down: on battery"), "{said}");
        assert!(!said.contains("didn't finish"), "{said}");
        // no reason known: the old words
        let unknown = Facts {
            turned_down: None,
            ..turned
        };
        assert!(
            judge(&unknown)
                .unwrap_err()
                .message()
                .contains("didn't finish")
        );
    }

    fn with_clock(skew: Skew) -> Facts {
        Facts {
            probed: true,
            disk_free_gb: 100,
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
        assert_eq!(judge(&with_clock(s)), Ok(()));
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
        let e = judge(&with_clock(s)).unwrap_err();
        assert!(
            e.message()
                .contains("the runner's clock is 5.0 s off the hub's (±0.1 s; at most 2 s)"),
            "{e}"
        );
        // the uncertainty is taken off before the limit: 4 s off, 2.5 s sure, is within it
        assert_eq!(
            judge(&with_clock(Skew {
                ms: -4_000,
                within_ms: 2_500
            })),
            Ok(())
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
        assert_eq!(judge(&with_clock(s)), Ok(()));
        let note = clock_note(&with_clock(s)).expect("a note");
        assert!(note.contains("can't judge"), "{note}");
        assert!(note.contains("20.0 s round trip"), "{note}");
    }
}
