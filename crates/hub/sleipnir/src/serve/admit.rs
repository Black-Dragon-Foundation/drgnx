//! Admission on the runner: an `offer` is judged by `forseti::admit` against the machine as it is now, under the
//! machine's admission lock, and an admitted attempt's reservation is written before the lock is let go, so two
//! schedulers (two hubs, a hub and jobq) never both fit into the same memory. A running job's grow ([`grow`]) is
//! judged and held the same way.

use super::platform::Platform;
use crate::linux::reserve::Reservation;
use crate::linux::resize::{self, Head, Resize, Sized};
use forseti::{
    Expected, Grant, Job, JobId, JobSpec, JobState, LastStart, Limits, MachineState, Priority,
    RunningJob, WaitReason,
};

/// How long past its timeout an attempt's reservation counts, should nothing remove it.
pub const RESERVATION_SLACK_S: u64 = 600;

/// Why an offer is refused: the text for the hub's log, and `forseti`'s reason when it gave one.
#[derive(Clone, Debug, PartialEq)]
pub struct Refused {
    pub why: String,
    pub reason: Option<WaitReason>,
    /// A raise of a pool job's cap that the room could not give (what it needed, what the room had).
    pub raise: Option<resize::RaiseRefused>,
}

impl Refused {
    fn wait(reason: WaitReason) -> Refused {
        Refused {
            why: format!("{reason:?}"),
            reason: Some(reason),
            raise: None,
        }
    }

    pub fn because(why: impl Into<String>) -> Refused {
        Refused {
            why: why.into(),
            reason: None,
            raise: None,
        }
    }

    fn raise(r: resize::RaiseRefused) -> Refused {
        Refused {
            why: format!("the raise {r}"),
            reason: None,
            raise: Some(r),
        }
    }
}

/// The reservation name of attempt ATTEMPT of job ID.
pub fn reservation_job(id: &str, attempt: u32) -> String {
    format!("{id}-{attempt}")
}

/// An unknown job's expected figures: ten minutes at its grant's cores, no memory history.
pub fn unknown(spec: &JobSpec) -> Expected {
    Expected {
        minutes: 10.0,
        cpu: f64::from(spec.cores.min),
        mem_p95_mib: None,
        io_p95_mbps: None,
    }
}

/// What is offered.
pub struct Offer<'a> {
    pub id: &'a str,
    pub attempt: u32,
    pub spec: &'a JobSpec,
    pub priority: Priority,
    pub expected: Option<Expected>,
    /// The machine's timing island and the timing job on it (`serve --island`); none: no timing lane.
    pub island: Option<forseti::Island>,
    /// The running jobs' declared disk need they have not used yet, GiB: admission counts it as taken (§4.8).
    pub disk_unused_gib: u64,
    /// What the hub knows of the job's key (its estimate and the machine's settings); none: no history, the defaults.
    pub basis: Option<forseti::Basis>,
    /// The jobs of the probe slot running here now ([`forseti::size`] holds a probe while the settings' limit runs).
    pub probes_running: u32,
}

/// What an admitted offer holds: the grant, the `{jobs}` the job runs, and what its sizing was.
#[derive(Clone, Debug, PartialEq)]
pub struct Admitted {
    pub grant: Grant,
    pub jobs: u32,
    pub probe: bool,
    pub why: forseti::SizeWhy,
}

/// The machine as an admission or a grow reads it: the caller's blocking token (the platform's reads are files and
/// processes), the PROBE that reads it, the LIMITS, the SCHEDULER whose reservations these are, its running jobs OURS,
/// and NOW. A function at the argument limit carries the token in its context.
pub struct Here<'a> {
    pub b: &'a saman::Blocking,
    pub probe: &'a dyn Platform,
    pub limits: &'a Limits,
    pub scheduler: &'a str,
    pub ours: &'a [RunningJob],
    pub now: u64,
}

/// Admits OFFER on the machine HERE, whose scheduler's last start was LAST. Under the machine's admission lock it
/// reads the machine (the others' live reservations included), asks `forseti::admit`, sizes the grant and writes the
/// reservation, held by this process (PID with its start time) until the attempt's job-exec takes it over.
pub fn admit(
    b2: &saman::Blocking,
    here: &Here<'_>,
    last: LastStart,
    offer: &Offer,
) -> Result<Admitted, Refused> {
    let Here {
        b,
        probe,
        limits,
        scheduler,
        ours,
        now,
    } = *here;
    let rs = probe.reservations(b2);
    rs.with_admit_lock(b2, || {
        let mut m = probe
            .machine(b, now, limits)
            .map_err(|e| Refused::because(format!("the machine can't be read: {e}")))?;
        m.running = ours.to_vec();
        m.last_start = last.at;
        m.last_start_small = last.small;
        m.island = offer.island.clone();
        m.disk_unused_gib = offer.disk_unused_gib;
        let budget = forseti::budget(&m, limits);
        let job = Job {
            id: JobId(offer.id.to_string()),
            spec: offer.spec.clone(),
            own: offer.priority,
            submitted: now,
            state: JobState::Queued,
            attempt: offer.attempt,
            evicted_once: false,
            disturbed: false,
            blocked_caller: false,
        };
        let exp = offer.expected.unwrap_or_else(|| unknown(offer.spec));
        // every other check first (the memory is the grant's: it holds the job's need), then the grant
        forseti::admit_with_need(&job, offer.priority, &exp, &m, &budget, limits, 0)
            .map_err(Refused::wait)?;
        let sized = forseti::size_for(
            offer.basis.as_ref(),
            offer.id,
            offer.spec,
            &m,
            limits,
            &budget,
            offer.probes_running,
        )
        .map_err(Refused::wait)?;
        let grant = sized.grant;
        let pid = std::process::id();
        let start_time = probe
            .start_time(b2, pid)
            .map_err(|e| Refused::because(format!("this process's start time: {e}")))?;
        rs.put(
            b2,
            &Reservation {
                scheduler: scheduler.to_string(),
                pid,
                boot_id: m.boot_id.clone(),
                start_time,
                job: reservation_job(offer.id, offer.attempt),
                reserve_mib: grant.reserve_mib,
                current_mib: 0,
                expires: now + offer.spec.timeout_s + RESERVATION_SLACK_S,
            },
        )
        .map_err(|e| Refused::because(format!("the reservation can't be written: {e}")))?;
        Ok(Admitted {
            grant,
            jobs: sized.jobs,
            probe: sized.probe,
            why: sized.why,
        })
    })
    .map_err(|e| Refused::because(format!("the admission lock: {e}")))?
}

/// A running job's grow, as [`grow`] takes it: the job, its reservation's name, and the hub's head reservation on
/// this machine when its `head` frame told one.
pub struct Grow {
    pub job: Sized,
    pub reservation: String,
    pub head: Option<HeadHere>,
}

/// The hub's head reserved on this machine (its `head` frame): what the head needs, and when it is to start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeadHere {
    pub need: forseti::Need,
    pub at: u64,
}

impl HeadHere {
    /// The head as a grow on M must leave it: M's budget at the head's start, from BUDGET (M's now) and OURS' expected
    /// ends ([`forseti::budget_at`]).
    pub fn on(&self, m: &MachineState, budget: &forseti::Budget, ours: &[RunningJob]) -> Head {
        let ends = ours
            .iter()
            .map(|rj| {
                let end = forseti::expected_end(rj.started, rj.expected.minutes * 60.0);
                (rj.id.clone(), end)
            })
            .collect();
        Head {
            machine: m.name.clone(),
            need: self.need,
            at: forseti::budget_at(m, budget, &ends, self.at),
        }
    }
}

/// Grows G's job when [`resize::grow`] says so, under the admission lock of the machine HERE: the budget is the
/// machine's as it is now (the others' live reservations and HERE's running jobs counted), APPLY carries the grow out,
/// and the job's reservation (held by HERE's scheduler) then holds the share it added, so no scheduler admits into it.
/// None: no grow; a grow APPLY couldn't carry out leaves the reservation as it was.
pub fn grow(
    b2: &saman::Blocking,
    here: &Here<'_>,
    g: &Grow,
    apply: impl FnOnce(&Resize) -> villa::Result<()>,
) -> Result<Option<Resize>, Refused> {
    resized(
        b2,
        here,
        g,
        |budget, head| Ok(resize::grow(&g.job, budget, head)),
        apply,
    )
}

/// Raises G's job to TO_MIB ([`resize::raise`]: the cap the pool's tokens need, ahead of their use) under the same lock,
/// the same budget and the same reservation as a grow.
pub fn raise(
    b2: &saman::Blocking,
    here: &Here<'_>,
    g: &Grow,
    to_mib: u64,
    apply: impl FnOnce(&Resize) -> villa::Result<()>,
) -> Result<Option<Resize>, Refused> {
    resized(
        b2,
        here,
        g,
        // the room is [`forseti::alloc::room_mib`], the pool's own computation, read again under the lock
        |budget, head| resize::raise(&g.job, to_mib, budget, head).map_err(Refused::raise),
        apply,
    )
}

/// Lowers G's job to TO_MIB ([`resize::shrink`]: the cap its tokens need now, after they were taken back), under the same
/// lock; the job's reservation falls by what it gives back, so the room is the machine's again ([`forseti::alloc::room_mib`]).
/// A cap under the job's use is refused.
pub fn lower(
    b2: &saman::Blocking,
    here: &Here<'_>,
    g: &Grow,
    to_mib: u64,
    apply: impl FnOnce(&Resize) -> villa::Result<()>,
) -> Result<Option<Resize>, Refused> {
    resized(
        b2,
        here,
        g,
        |_, _| {
            resize::shrink(&g.job, to_mib)
                .map(Some)
                .map_err(|e| Refused::because(e.to_string()))
        },
        apply,
    )
}

/// The one body of a grow, a raise and a lowering: DECIDE says the resize from the machine's budget and the head; APPLY carries it out.
fn resized(
    b2: &saman::Blocking,
    here: &Here<'_>,
    g: &Grow,
    decide: impl FnOnce(&forseti::Budget, Option<&Head>) -> Result<Option<Resize>, Refused>,
    apply: impl FnOnce(&Resize) -> villa::Result<()>,
) -> Result<Option<Resize>, Refused> {
    let Here {
        b,
        probe,
        limits,
        scheduler,
        ours,
        now,
    } = *here;
    let rs = probe.reservations(b2);
    rs.with_admit_lock(b2, || {
        let mut m = probe
            .machine(b, now, limits)
            .map_err(|e| Refused::because(format!("the machine can't be read: {e}")))?;
        m.running = ours.to_vec();
        let budget = forseti::budget(&m, limits);
        let head = g.head.map(|h| h.on(&m, &budget, ours));
        let Some(r) = decide(&budget, head.as_ref())? else {
            return Ok(None);
        };
        let mut held = rs
            .read(b2, scheduler, &g.reservation)
            .map_err(|e| Refused::because(format!("the job's reservation: {e}")))?;
        apply(&r).map_err(|e| Refused::because(e.to_string()))?;
        held.reserve_mib = (held.reserve_mib + r.delta_mib()).saturating_sub(r.released_mib());
        rs.put(b2, &held)
            .map_err(|e| Refused::because(format!("the reservation can't be written: {e}")))?;
        Ok(Some(r))
    })
    .map_err(|e| Refused::because(format!("the admission lock: {e}")))?
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::linux::probe::Probe;
    use crate::linux::reserve::{self, Reservations};
    use crate::serve::platform::LinuxPlatform;

    /// The Linux platform on the fixture machine P.
    fn lp(p: &Probe) -> LinuxPlatform {
        LinuxPlatform::from_probe(p.clone())
    }
    use forseti::{Expect, JobTrust, Kind, Lane, Profile, PsiLimits, Range, Weight};
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::Duration;

    fn spec(mem_min: u64) -> JobSpec {
        JobSpec {
            os: Default::default(),
            name: "t".into(),
            kind: Kind::Test,
            weight: Weight::Light,
            suite: None,
            tree: PathBuf::from("/src/p"),
            cwd: PathBuf::from("."),
            command: vec!["true".into()],
            select: None,
            needs: vec![],
            inputs_extra: vec![],
            inputs_outside: vec![],
            features: vec![],
            cores: Range { min: 1, max: 2 },
            mem_mib: Range {
                min: mem_min,
                max: mem_min * 2,
            },
            disk_gib: 0,
            timeout_s: 600,
            restartable: true,
            writes_tree: false,
            priority: None,
            for_user: None,
            gate: None,
            expect: Expect::default(),
            outputs: vec![],
            state: vec![],
            on: None,
            lane: Lane::Work,
            fresh: false,
            stop_on_red: false,
            project: "p".into(),
            role: Default::default(),
            trust: JobTrust::Private,
            keys: vec![],
            local_only: false,
            writes: vec![],
            derived: Default::default(),
            artifacts: Default::default(),
        }
    }

    /// A machine of fixture files under D: 8 GiB available, no pressure, its own boot id; this process's `/proc`
    /// entry is the real one, so the reservation it writes counts as alive.
    fn probe(b: &saman::Blocking, d: &Path) -> Probe {
        let proc_root = d.join("proc");
        eitri::fs::create_dir_all(b, proc_root.join("pressure")).unwrap();
        eitri::fs::create_dir_all(b, proc_root.join("sys/kernel/random")).unwrap();
        eitri::replace_file(
            b,
            std::path::Path::new(&proc_root.join("meminfo")),
            "MemTotal: 16777216 kB\nMemAvailable: 8388608 kB\n".as_bytes(),
        )
        .unwrap();
        for what in ["memory", "cpu", "io"] {
            eitri::replace_file(b, std::path::Path::new(&proc_root.join("pressure").join(what)), "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n".as_bytes())
            .unwrap();
        }
        eitri::replace_file(
            b,
            std::path::Path::new(&proc_root.join("sys/kernel/random/boot_id")),
            "b00t\n".as_bytes(),
        )
        .unwrap();
        let me = std::process::id();
        // this process's own stat line, as the proc root has it (eitri reads through no link)
        eitri::fs::create_dir_all(b, proc_root.join(me.to_string())).unwrap();
        eitri::replace_file(
            b,
            std::path::Path::new(&proc_root.join(me.to_string()).join("stat")),
            AsRef::<[u8]>::as_ref(
                &eitri::read_string(
                    b,
                    std::path::Path::new(&format!("/proc/{me}/stat")),
                    eitri::SMALL_FILE,
                )
                .unwrap(),
            ),
        )
        .unwrap();
        eitri::fs::create_dir_all(b, d.join("sys")).unwrap();
        eitri::fs::create_dir_all(b, d.join("run")).unwrap();
        Probe {
            name: "runner".into(),
            proc_root,
            sys_root: d.join("sys"),
            manager: d.join("manager"),
            runtime_dir: d.join("run"),
            folder: d.to_path_buf(),
            slice_root: "t".into(),
            scheduler: "drgnx-hubA".into(),
            profile: Profile::Dedicated,
        }
    }

    fn limits() -> Limits {
        Limits {
            floor_mib: 1024,
            reserve_user_mib: 0,
            reserve_user_threads: 0,
            cores_usable: 8,
            psi: PsiLimits {
                mem_some10: 10.0,
                cpu_some10: 40.0,
                io_full10: 10.0,
                app_mem_some10: None,
            },
            // no disk floor here: these rows are about memory and the lock
            disk: forseti::disk::DiskRules {
                stop_below_gb: 0,
                ..forseti::disk::DiskRules::standard()
            },
            light_only: false,
            overcommit: 1.0,
            no_jobs_on_battery: false,
            fixed_slots: None,
            start_gap_s: forseti::admit::START_GAP_S,
            io_device_mbps: None,
            max_job_mib: None,
            heavy_until: None,
        }
    }

    /// The machine of PLATFORM for SCHEDULER under LIMITS at NOW, our running jobs OURS, read with the test thread's
    /// token B.
    fn here<'a>(
        b: &'a saman::Blocking,
        platform: &'a LinuxPlatform,
        limits: &'a Limits,
        scheduler: &'a str,
        ours: &'a [RunningJob],
        now: u64,
    ) -> Here<'a> {
        Here {
            b,
            probe: platform,
            limits,
            scheduler,
            ours,
            now,
        }
    }

    /// [B] through the gate: the admission lock is the gate. While another holder has it, an offer's admission waits
    /// and writes nothing; once it is free the offer is admitted and its reservation is on file with the grant's
    /// reserve, so another scheduler's next admission counts it and is refused for room.
    #[test]
    fn admit_runs_under_the_lock_and_reserves() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let p = probe(b, d.path());
            let rs = Reservations::at(&p.runtime_dir);
            let (tx, rx) = mpsc::channel();
            let p2 = p.clone();
            // a job with no history reserves its whole cap (the probe rule), 4 GiB here
            let s = spec(2048);
            rs.with_admit_lock(b, || {
                let s = s.clone();
                saman::spawn_thread("admit-test", move |b| {
                    let offer = Offer {
                        id: "a1",
                        attempt: 1,
                        spec: &s,
                        priority: Priority::P3,
                        expected: None,
                        island: None,
                        disk_unused_gib: 0,
                        basis: None,
                        probes_running: 0,
                    };
                    tx.send(admit(
                        b,
                        &here(b, &lp(&p2), &limits(), "drgnx-hubA", &[], 1000),
                        LastStart::default(),
                        &offer,
                    ))
                    .unwrap();
                })
                .unwrap();
                skuld::window(
                    Duration::from_millis(300),
                    "the admission returns while the lock is held",
                );
                assert!(rx.try_recv().is_err(), "admitted inside another's lock");
                assert!(
                    rs.read_others(b, "nobody").is_empty(),
                    "a reservation inside another's lock"
                );
            })
            .unwrap();
            let grant = skuld::wait_until("the admission", 30, || rx.try_recv().ok())
                .unwrap()
                .grant;
            assert!(grant.reserve_mib >= 4096, "{grant:?}");
            let on_file = rs.read_others(b, "nobody");
            assert_eq!(on_file.len(), 1, "{on_file:?}");
            let r = &on_file[0];
            assert_eq!(
                (r.scheduler.as_str(), r.job.as_str(), r.reserve_mib, r.pid),
                ("drgnx-hubA", "a1-1", grant.reserve_mib, std::process::id())
            );
            // another hub on the same machine counts it: 8 GiB − 1 GiB floor − the 4 GiB held leaves no room for 4 GiB
            let mut other = p.clone();
            other.scheduler = "drgnx-hubB".into();
            let offer = Offer {
                id: "b1",
                attempt: 1,
                spec: &s,
                priority: Priority::P3,
                expected: None,
                island: None,
                disk_unused_gib: 0,
                basis: None,
                probes_running: 0,
            };
            let refused = admit(
                b,
                &here(b, &lp(&other), &limits(), "drgnx-hubB", &[], 1000),
                LastStart::default(),
                &offer,
            )
            .unwrap_err();
            assert!(
                matches!(
                    refused.reason,
                    Some(WaitReason::NoRoom { need_mib: 4096, .. })
                ),
                "{refused:?}"
            );
            // and a smaller job still fits
            let small = spec(1024);
            let offer = Offer {
                spec: &small,
                ..offer
            };
            assert!(
                admit(
                    b,
                    &here(b, &lp(&other), &limits(), "drgnx-hubB", &[], 1000),
                    LastStart::default(),
                    &offer
                )
                .is_ok()
            );
        })
        .unwrap();
    }

    /// [D] A grow is judged under the admission lock against the machine as it is, then held: once applied, the job's
    /// reservation carries what it added, so the next admission counts it. A grow its apply can't carry out leaves the
    /// reservation as it was, and with another scheduler holding the room there is no grow.
    #[test]
    fn a_grow_holds_its_share_in_the_reservation() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let p = probe(b, d.path());
            let rs = Reservations::at(&p.runtime_dir);
            let s = spec(2048);
            let offer = Offer {
                id: "a1",
                attempt: 1,
                spec: &s,
                priority: Priority::P3,
                expected: None,
                island: None,
                disk_unused_gib: 0,
                basis: None,
                probes_running: 0,
            };
            let grant = admit(
                b,
                &here(b, &lp(&p), &limits(), "drgnx-hubA", &[], 1000),
                LastStart::default(),
                &offer,
            )
            .unwrap()
            .grant;
            // no history: the probe rule reserves the whole cap
            assert_eq!((grant.mem_cap_mib, grant.reserve_mib), (4096, 4096));
            // long past its start, it uses 3,600 of its 4,096 cap
            let now = 5000;
            let ours = [RunningJob {
                id: JobId("a1".into()),
                priority: Priority::P3,
                started: 1000,
                reserve_mib: 4096,
                current_mib: 3600,
                cores: 1,
                expected: unknown(&s),
                restartable: true,
                evicted_once: false,
                long_build: false,
            }];
            let g = Grow {
                job: Sized {
                    job: JobId("a1".into()),
                    container: "drgnx-run-a1".into(),
                    machine: "runner".into(),
                    cap_mib: 4096,
                    current_mib: 3600,
                    max_mib: 8192,
                },
                reservation: reservation_job("a1", 1),
                head: None,
            };
            let held = || rs.read_others(b, "nobody")[0].reserve_mib;
            let (platform, lim) = (lp(&p), limits());
            let at = here(b, &platform, &lim, "drgnx-hubA", &ours, now);
            let grown = grow(b, &at, &g, |_| Ok(())).unwrap();
            assert_eq!(grown.as_ref().map(|r| r.to_mib), Some(5120));
            assert_eq!(held(), 4096 + 1024);
            // an apply that fails holds nothing more
            let failed = grow(b, &at, &g, |_| {
                Err(villa::Error::unavailable("podman update: no"))
            });
            assert!(failed.unwrap_err().why.contains("podman update"));
            assert_eq!(held(), 4096 + 1024);
            // another scheduler holds the room: no grow
            rs.put(
                b,
                &Reservation {
                    scheduler: "jobq".into(),
                    pid: std::process::id(),
                    boot_id: "b00t".into(),
                    start_time: reserve::start_time(b, std::process::id()).unwrap(),
                    job: "big".into(),
                    reserve_mib: 7200,
                    current_mib: 0,
                    expires: now + 600,
                },
            )
            .unwrap();
            assert_eq!(grow(b, &at, &g, |_| Ok(())), Ok(None));
        })
        .unwrap();
    }

    /// [D] (proof 10e: a probe held its whole 22528 MiB ceiling while it used a few GiB, and every other stage waited) A
    /// job that waits for room starts once a running probe's reservation has followed its peak down: at its ceiling the
    /// probe holds the room, at `peak × margin` it frees it.
    #[test]
    fn a_waiting_job_is_admitted_when_a_probes_reservation_follows_its_peak() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let p = probe(b, d.path());
            let s = spec(2048);
            let offer = Offer {
                id: "b1",
                attempt: 1,
                spec: &s,
                priority: Priority::P3,
                expected: None,
                island: None,
                disk_unused_gib: 0,
                basis: None,
                probes_running: 1,
            };
            let probe_job = |reserve_mib: u64| {
                [RunningJob {
                    id: JobId("a1".into()),
                    priority: Priority::P3,
                    started: 1000,
                    reserve_mib,
                    current_mib: 300,
                    cores: 1,
                    expected: unknown(&s),
                    restartable: true,
                    evicted_once: false,
                    long_build: false,
                }]
            };
            let lim = limits();
            let platform = lp(&p);
            // at its ceiling the probe holds the room: the waiting job's 4096 MiB does not fit
            let at_ceiling = probe_job(7168);
            let refused = admit(
                b,
                &here(b, &platform, &lim, "drgnx-hubA", &at_ceiling, 2000),
                LastStart::default(),
                &offer,
            )
            .unwrap_err();
            assert!(
                matches!(refused.reason, Some(WaitReason::NoRoom { .. })),
                "{refused:?}"
            );
            // its peak so far is 300 MiB: its reservation is the floor, and the job is admitted
            let followed = forseti::grant::held_mib(
                7168,
                300,
                None,
                &forseti::SizingSettings::default().hold(),
            );
            assert_eq!(followed, 2048);
            let at_peak = probe_job(followed);
            assert!(
                admit(
                    b,
                    &here(b, &platform, &lim, "drgnx-hubA", &at_peak, 2000),
                    LastStart::default(),
                    &offer
                )
                .is_ok()
            );
        })
        .unwrap();
    }

    /// [D] The hub's head reserved here holds a grow to what the machine will have at the head's start less the head's
    /// need: a head starting before the job's expected end, needing the room, leaves no grow; one starting after it
    /// counts the job's memory back by then, and the job grows.
    #[test]
    fn a_grow_leaves_the_hubs_head_its_room() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let p = probe(b, d.path());
            let s = spec(2048);
            let offer = Offer {
                id: "a1",
                attempt: 1,
                spec: &s,
                priority: Priority::P3,
                expected: None,
                island: None,
                disk_unused_gib: 0,
                basis: None,
                probes_running: 0,
            };
            admit(
                b,
                &here(b, &lp(&p), &limits(), "drgnx-hubA", &[], 1000),
                LastStart::default(),
                &offer,
            )
            .unwrap();
            // started at 1000, expected to take an hour: it ends at 4600
            let now = 2000;
            let ours = [RunningJob {
                id: JobId("a1".into()),
                priority: Priority::P3,
                started: 1000,
                reserve_mib: 2048,
                current_mib: 3600,
                cores: 1,
                expected: Expected {
                    minutes: 60.0,
                    ..unknown(&s)
                },
                restartable: true,
                evicted_once: false,
                long_build: false,
            }];
            let grow_with = |head: Option<HeadHere>| {
                let g = Grow {
                    job: Sized {
                        job: JobId("a1".into()),
                        container: "drgnx-run-a1".into(),
                        machine: "runner".into(),
                        cap_mib: 4096,
                        current_mib: 3600,
                        max_mib: 8192,
                    },
                    reservation: reservation_job("a1", 1),
                    head,
                };
                grow(
                    b,
                    &here(b, &lp(&p), &limits(), "drgnx-hubA", &ours, now),
                    &g,
                    |_| Ok(()),
                )
                .unwrap()
                .map(|r| r.to_mib)
            };
            let head = |at: u64| {
                Some(HeadHere {
                    need: forseti::Need {
                        mem_mib: 7500,
                        cpu: 1.0,
                    },
                    at,
                })
            };
            assert_eq!(grow_with(head(3000)), None);
            assert_eq!(grow_with(head(5000)), Some(5120));
        })
        .unwrap();
    }

    /// [D] A fake runner shares its host's pressure files and disk, so a test build takes the machine's pressure,
    /// disk and available memory from `test-machine.json` in the runner folder when one is there: a busy, nearly
    /// full host neither refuses nor admits a fleet row's job, and the profile's limits stay as strict as ever.
    #[cfg(feature = "test-hooks")]
    #[test]
    fn a_test_build_takes_the_machine_from_the_facts_file() {
        saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let p = probe(b, d.path());
        // the host as the desktop was: IO stalled, 44 GB free of 475
        eitri::replace_file(b, std::path::Path::new(&p.proc_root.join("pressure/io")), "some avg10=30.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=28.13 avg60=0.00 avg300=0.00 total=0\n".as_bytes())
        .unwrap();
        let real = Limits::for_profile(Profile::Dedicated, 16384, 8);
        let small = spec(64);
        let offer = |id| Offer {
            id,
            attempt: 1,
            spec: &small,
            priority: Priority::P3,
            expected: None,
            island: None,
            disk_unused_gib: 0,
            basis: None,
            probes_running: 0,
        };
        let facts = |json: &str| {
            eitri::replace_file(b,
                std::path::Path::new(&d.path().join("test-machine.json")),
                AsRef::<[u8]>::as_ref(&json),
            )
            .unwrap()
        };
        let quiet = r#"{"psi": {"mem_some10": 0.0, "cpu_some10": 0.0, "io_full10": 0.0, "app_mem_some10": null},
                        "disk_free_gb": 400, "disk_total_gb": 475, "mem_available_mib": 8192}"#;
        facts(quiet);
        assert_eq!(
            admit(b,
                &here(b, &lp(&p), &real, "drgnx-hubA", &[], 1000),
                LastStart::default(),
                &offer("q1")
            )
            .map(|_| ()),
            Ok(()),
            "the host's pressure or disk reached a test build"
        );
        // the facts are the machine: low disk in them is refused under §4.8's stop floor (20 GB), as on a real runner
        facts(&quiet.replace("\"disk_free_gb\": 400", "\"disk_free_gb\": 19"));
        assert_eq!(
            admit(b,
                &here(b, &lp(&p), &real, "drgnx-hubA", &[], 1000),
                LastStart::default(),
                &offer("q2")
            )
            .unwrap_err()
            .reason,
            Some(WaitReason::DiskFloorStop {
                free_mib: 19 * 1024,
                stop_mib: 20 * 1024,
            })
        );
        // a broken facts file is a loud refusal, never the host's figures
        facts("{");
        let e = admit(b,
            &here(b, &lp(&p), &real, "drgnx-hubA", &[], 1000),
            LastStart::default(),
            &offer("q3"),
        )
        .unwrap_err();
        assert!(e.why.contains("test-machine.json"), "{e:?}");
        // and mains power is in them too (the host's `power_supply` may show a battery): a workstation on battery
        // admits nothing
        let ws = Limits::for_profile(Profile::Workstation, 16384, 8);
        // (a workstation reads its user's apps' pressure too)
        let apps = d.path().join("manager/app.slice");
        eitri::fs::create_dir_all(b, &apps).unwrap();
        eitri::replace_file(b, std::path::Path::new(&apps.join("memory.pressure")), "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n".as_bytes())
        .unwrap();
        let mut wp = p;
        wp.profile = Profile::Workstation;
        facts(&quiet.replace(
            "\"mem_available_mib\": 8192",
            "\"mem_available_mib\": 8192, \"on_ac\": false",
        ));
        let e = admit(b,
            &here(b, &lp(&wp), &ws, "drgnx-hubA", &[], 1000),
            LastStart::default(),
            &offer("q4"),
        )
        .unwrap_err();
        assert_eq!(e.reason, Some(WaitReason::OnBattery), "{e:?}");
    }).unwrap();
    }
}
