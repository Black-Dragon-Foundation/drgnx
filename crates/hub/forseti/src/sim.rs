//! The controller run: jobs, in the order the hub would give them, run through the controller ([`crate::control`]) on
//! one machine, without running anything, to see when each would start. Pure and deterministic.

use crate::ceiling::{self, Mode};
use crate::control::{
    Action, Ctl, Event, Facts, KeyEstimate, Next, Pressure, Push, Running, Targets, WINDOW_MS, step,
};
use crate::model::{JobId, MachineRole, Priority};
use crate::sizing::SizingSettings;

/// The machine of a controller run: it is the same machine at every second; only the jobs change what is free.
#[derive(Clone, Debug, PartialEq)]
pub struct ControlMachine {
    pub role: MachineRole,
    pub mode: Mode,
    pub mem_total_mib: u64,
    /// What the machine has free with no job running, MiB; each job's `need` comes off it.
    pub avail_mib: u64,
    pub floor_mib: u64,
    pub cores: u32,
    pub user_need_mib: u64,
    pub settings: SizingSettings,
}

/// One job of a controller run: its `need` rises in a line from 0 to PEAK_MIB over WALL_S, and it ends then.
#[derive(Clone, Debug, PartialEq)]
pub struct ControlJob {
    pub job: JobId,
    pub priority: Priority,
    pub est: KeyEstimate,
    pub peak_mib: u64,
    pub wall_s: u64,
}

/// What a controller run did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlRun {
    /// Each job and the time it started, ms from the start of the run.
    pub starts: Vec<(JobId, u64)>,
    /// Each job and the time it ended, ms.
    pub ends: Vec<(JobId, u64)>,
}

/// JOBS, in the order the hub would give them, run through the controller on MACHINE for HORIZON_S seconds: a pressure
/// window every 2 s, and an event at each job end. No pressure: the run shows the start rule alone.
pub fn control_run(m: &ControlMachine, jobs: &[ControlJob], horizon_s: u64) -> ControlRun {
    let targets = Targets::default();
    let mut run = ControlRun::default();
    // each running job: its index in JOBS and its start, ms
    let mut live: Vec<(usize, u64)> = Vec::new();
    let mut next = 0;
    let facts = |now_ms: u64, live: &[(usize, u64)], next: usize| {
        let running: Vec<Running> = live
            .iter()
            .map(|(i, start)| {
                let j = &jobs[*i];
                let elapsed_ms = now_ms - start;
                let need = j.peak_mib * elapsed_ms.min(j.wall_s * 1000) / (j.wall_s * 1000);
                Running {
                    job: j.job.clone(),
                    priority: j.priority,
                    need_mib: need,
                    current_mib: need,
                    // the need grows to its peak: the peak so far is the need now
                    peak_mib: need,
                    est: j.est,
                    elapsed_s: elapsed_ms as f64 / 1000.0,
                    acted: 0,
                    slowed: false,
                    frozen_since_ms: None,
                    frozen_for: None,
                    tokens: 1,
                    freezes: 0,
                    cool_until_ms: 0,
                    frozen_signal: None,
                    swap_mib: 0,
                    push: Push::Can,
                    may_swap: true,
                    test_job: false,
                    shares_lock: false,
                    held: false,
                }
            })
            .collect();
        let used: u64 = running.iter().map(|r| r.need_mib).sum();
        Facts {
            now_ms,
            role: m.role,
            mode: m.mode,
            avail_mib: m.avail_mib.saturating_sub(used),
            floor_mib: m.floor_mib,
            ceiling_mib: ceiling::machine(m.mem_total_mib, m.floor_mib, m.role, &m.settings),
            user_need_mib: m.user_need_mib,
            swap_free_mib: 0,
            cores: m.cores,
            pressure: Pressure::default(),
            running,
            next: jobs.get(next).map(|j| Next {
                job: j.job.clone(),
                est: j.est,
                min_mib: 0,
            }),
            head: None,
            waiting: next < jobs.len(),
            psi: true,
        }
    };
    let mut ctl = Ctl::start(&facts(0, &live, next));
    let mut now_ms = 0;
    while now_ms < horizon_s * 1000 {
        now_ms += WINDOW_MS;
        let mut events: Vec<Event> = Vec::new();
        let ended: Vec<(usize, u64)> = live
            .iter()
            .copied()
            .filter(|(i, start)| now_ms - start >= jobs[*i].wall_s * 1000)
            .collect();
        live.retain(|l| !ended.contains(l));
        for (i, _) in &ended {
            run.ends.push((jobs[*i].job.clone(), now_ms));
            events.push(Event::JobEnded(jobs[*i].job.clone()));
        }
        events.push(Event::Window);
        // each start puts its estimate into `owed` at once, so the next step of the same window sees it
        for mut e in events {
            for _ in 0..jobs.len() + 1 {
                let f = facts(now_ms, &live, next);
                let (c, acts) = step(&ctl, &f, &e, &targets, &m.settings);
                ctl = c;
                let pulled = acts.iter().any(|a| matches!(a, Action::Pull { .. }));
                if pulled && next < jobs.len() {
                    run.starts.push((jobs[next].job.clone(), now_ms));
                    live.push((next, now_ms));
                    next += 1;
                    e = Event::JobWaiting;
                } else {
                    break;
                }
            }
        }
    }
    run
}

/// One pool folder of a settle run: its merge takes SECS alone; DEMAND: the jobs that wait for it (none: housekeeping).
#[derive(Clone, Debug, PartialEq)]
pub struct SettleFolder {
    pub id: String,
    pub entries: u64,
    pub secs: u64,
    pub demand: Option<crate::settle::Demand>,
}

/// What a settle run did: each folder's merge start and end, ms from the start of the run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettleRun {
    pub starts: Vec<(String, u64)>,
    pub ends: Vec<(String, u64)>,
}

/// FOLDERS, each with a good closed layer and no layer open, run through the settle scheduler ([`crate::settle::step`])
/// for HORIZON_S seconds with the default targets and settings: each merge in flight adds IO_PER_MERGE to the IO full
/// share, a look every second, and an event at each merge end. Pure and deterministic.
pub fn settle_run(folders: &[SettleFolder], io_per_merge: f64, horizon_s: u64) -> SettleRun {
    use crate::settle::{
        self, Action, Event as SEvent, Facts as SFacts, FolderFact, Kind, KindRate, MergeRates,
    };
    let (targets, settings) = (settle::Targets::default(), settle::Settings::default());
    let mut run = SettleRun::default();
    // per folder: running with (demanded, seconds left), paused with seconds left, or ended
    let mut left: Vec<u64> = folders.iter().map(|f| f.secs).collect();
    let mut running: Vec<Option<bool>> = vec![None; folders.len()];
    let mut started = vec![false; folders.len()];
    let mut ended = vec![false; folders.len()];
    let facts = |running: &[Option<bool>], started: &[bool], ended: &[bool]| {
        let n = running.iter().filter(|r| r.is_some()).count();
        SFacts {
            folders: folders
                .iter()
                .enumerate()
                .filter(|(i, _)| !ended[*i])
                .map(|(i, f)| FolderFact {
                    id: f.id.clone(),
                    kind: match running[i] {
                        Some(demanded) => Kind::Running { demanded },
                        None if started[i] => Kind::Paused,
                        None => Kind::Waiting,
                    },
                    depth: 1,
                    entries: f.entries,
                    rates: Some(MergeRates {
                        kinds: [(
                            "rename".to_string(),
                            KindRate {
                                per_entry: 1.0,
                                secs: f.secs as f64 / f.entries.max(1) as f64,
                            },
                        )]
                        .into(),
                    }),
                })
                .collect(),
            demand: folders
                .iter()
                .enumerate()
                .filter(|(i, _)| !ended[*i])
                .filter_map(|(_, f)| f.demand.clone())
                .collect(),
            io_pct: Some(io_per_merge * n as f64),
            stack_probe: Some(0),
            undurable: 0,
            overdue: None,
        }
    };
    let mut st = settle::State::start();
    let mut events = vec![SEvent::Restart];
    for now_s in 0..=horizon_s {
        // the merges that ended in the last second
        if now_s > 0 {
            for i in 0..folders.len() {
                if running[i].is_some() {
                    left[i] = left[i].saturating_sub(1);
                    if left[i] == 0 {
                        running[i] = None;
                        ended[i] = true;
                        run.ends.push((folders[i].id.clone(), now_s * 1000));
                        events.push(SEvent::MergeEnded {
                            folder: folders[i].id.clone(),
                            tally: Default::default(),
                            prior: None,
                        });
                    }
                }
            }
        }
        events.push(SEvent::Look);
        for e in std::mem::take(&mut events) {
            let f = facts(&running, &started, &ended);
            let (next, out) = settle::step(&st, &f, &e, &targets, &settings);
            st = next;
            for d in out {
                let Some(i) = folders.iter().position(|x| match d.action() {
                    Action::Merge { folder, .. } | Action::Yield { folder } => *folder == x.id,
                    _ => false,
                }) else {
                    continue;
                };
                match d.action() {
                    Action::Merge { demanded, .. } if running[i].is_none() && !ended[i] => {
                        if !started[i] {
                            run.starts.push((folders[i].id.clone(), now_s * 1000));
                        }
                        started[i] = true;
                        running[i] = Some(*demanded);
                    }
                    // a yield ends the call between two entries: the folder is paused with what is left
                    Action::Yield { .. } => running[i] = None,
                    _ => {}
                }
            }
        }
    }
    run
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The desktop's 2026-12-19 mix: three test jobs at 200 MiB (60 s) and one build at 12 288 MiB, on 31 744 MiB with
    /// 19 456 MiB free before any job.
    fn desktop(mode: Mode) -> (ControlMachine, Vec<ControlJob>) {
        let est = |p95: u64, wall: f64| KeyEstimate {
            mem_p95_mib: Some(p95),
            mem_usual_mib: None,
            wall_p50_s: Some(wall),
            wall_p95_s: Some(wall),
            cpu_p50: None,
            par_peak: None,
            protected: false,
        };
        let m = ControlMachine {
            role: MachineRole::Shared,
            mode,
            mem_total_mib: 31_744,
            avail_mib: 19_456,
            floor_mib: 1536,
            cores: 16,
            user_need_mib: 0,
            settings: SizingSettings::default(),
        };
        let mut jobs: Vec<ControlJob> = (0..3)
            .map(|i| ControlJob {
                job: JobId(format!("test{i}")),
                priority: Priority::P3,
                est: est(200, 60.0),
                peak_mib: 200,
                wall_s: 60,
            })
            .collect();
        jobs.push(ControlJob {
            job: JobId("build".into()),
            priority: Priority::P3,
            est: est(12_288, 300.0),
            peak_mib: 12_288,
            wall_s: 300,
        });
        (m, jobs)
    }

    fn started(r: &ControlRun, name: &str) -> Option<u64> {
        r.starts.iter().find(|(j, _)| j.0 == name).map(|(_, t)| *t)
    }

    /// [D] (spec 6.2) Away, the build starts in the first window: free is 16 296 MiB, more than its 12 288 plus its
    /// 1 229 of margin.
    #[test]
    fn the_desktop_mix_starts_all_four_away() {
        let (m, jobs) = desktop(Mode::Away);
        let r = control_run(&m, &jobs, 120);
        assert_eq!(r.starts.len(), 4, "{r:?}");
        for (j, t) in &r.starts {
            assert!(
                *t <= 2000,
                "{j} started at {t} ms: the first window ends at 2000"
            );
        }
    }

    /// [D] (spec 6.2) Present, the reserve is 4096 MiB: free is 13 224 MiB while the three test jobs run, under the
    /// build's 13 517, and 13 824 after they end; the build starts at the first event after that.
    #[test]
    fn the_desktop_mix_holds_the_build_present() {
        let (m, jobs) = desktop(Mode::Present);
        let r = control_run(&m, &jobs, 200);
        for i in 0..3 {
            let t = started(&r, &format!("test{i}")).expect("a test job starts");
            assert!(t <= 2000, "test{i} at {t}");
        }
        let last_end = r
            .ends
            .iter()
            .filter(|(j, _)| j.0.starts_with("test"))
            .map(|(_, t)| *t)
            .max()
            .expect("the test jobs end");
        assert_eq!(last_end, 62_000);
        assert_eq!(started(&r, "build"), Some(62_000), "{r:?}");
    }

    /// The desktop's 2026-12-21 mix: three builders wait for the merges of their `target` folders (240 s each, P3, the
    /// first with a check of four jobs after it), and one folder no job waits for; each merge adds 8 % of IO full.
    fn settle_desktop() -> Vec<SettleFolder> {
        let demand = |id: &str, dependents| crate::settle::Demand {
            folder: id.into(),
            priority: Priority::P3,
            dependents,
            waiting: 1,
        };
        let mut f: Vec<SettleFolder> = ["o10", "o11", "o12"]
            .iter()
            .enumerate()
            .map(|(i, id)| SettleFolder {
                id: (*id).into(),
                entries: 240_000,
                secs: 240,
                demand: Some(demand(id, if i == 2 { 4 } else { 0 })),
            })
            .collect();
        f.push(SettleFolder {
            id: "o20".into(),
            entries: 10_000,
            secs: 10,
            demand: None,
        });
        f
    }

    /// [D] (the settle scheduler, rules 1, 3 and 5; desktop 2026-12-21: three merges ran one after the other, 720 s) the
    /// folder on the critical path merges first, the budget grows at the first end while the pressure is under its
    /// target, so the other two merge at once and every builder's folder is free by 480 s; the folder no job waits for
    /// starts only after the demanded ones have their slots
    #[test]
    fn the_desktop_merges_run_demand_first_and_in_parallel() {
        let r = settle_run(&settle_desktop(), 8.0, 900);
        let at = |v: &[(String, u64)], id: &str| v.iter().find(|(f, _)| f == id).map(|(_, t)| *t);
        assert_eq!(
            r.starts.first().map(|(f, _)| f.as_str()),
            Some("o12"),
            "{r:?}"
        );
        for id in ["o10", "o11", "o12"] {
            let end = at(&r.ends, id).unwrap_or(u64::MAX);
            assert!(end <= 480_000, "{id} ended at {end} ms: {r:?}");
        }
        let house = at(&r.starts, "o20").expect("the housekeeping merge runs");
        assert!(house >= at(&r.starts, "o11").unwrap_or(u64::MAX), "{r:?}");
    }
}
