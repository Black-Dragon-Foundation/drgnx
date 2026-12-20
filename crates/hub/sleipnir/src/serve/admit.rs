//! Admission on the runner: an `offer` is judged by `forseti::admit` against the machine as it is now, under the
//! machine's admission lock, and an admitted attempt's reservation is written before the lock is let go, so two
//! schedulers (two hubs, a hub and jobq) never both fit into the same memory.

use super::platform::Platform;
use crate::linux::reserve::Reservation;
use forseti::{
    Expected, Grant, Job, JobId, JobSpec, JobState, LastStart, Limits, Priority, RunningJob,
    WaitReason,
};

/// How long past its timeout an attempt's reservation counts, should nothing remove it.
pub const RESERVATION_SLACK_S: u64 = 600;

/// Why an offer is refused: the text for the hub's log, and `forseti`'s reason when it gave one.
#[derive(Clone, Debug, PartialEq)]
pub struct Refused {
    pub why: String,
    pub reason: Option<WaitReason>,
}

impl Refused {
    fn wait(reason: WaitReason) -> Refused {
        Refused {
            why: format!("{reason:?}"),
            reason: Some(reason),
        }
    }

    pub fn because(why: impl Into<String>) -> Refused {
        Refused {
            why: why.into(),
            reason: None,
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
    /// The key's estimate the hub sent (all none: a key with no history).
    pub est: forseti::estimate::KeyEstimate,
    /// The guard of the job's slice, MiB: the machine's ceiling less the runaway margin ([`super::work::Ctx::guard_mib`]).
    pub guard_mib: u64,
}

/// What an admitted offer holds: the grant and the `{jobs}` the job runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Admitted {
    pub grant: Grant,
    pub jobs: u32,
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
        // the machine's own checks (the controller decided memory and pressure before this call), then the grant
        forseti::admit::machine_checks(&job, &exp, &m, limits).map_err(Refused::wait)?;
        let est_mib = offer.est.mem_p95_mib.unwrap_or(offer.spec.mem_mib.min);
        let (grant, jobs) =
            forseti::grant::grant_for(offer.spec, &offer.est, est_mib, offer.guard_mib);
        // what other schedulers hold on this machine, counted under the lock: the one check that only the lock can make
        // (the memory is the controller's: two schedulers, a hub and jobq, never both fit into the same memory)
        let others = forseti::count_others(&m.others, &m.boot_id, &|_, _| true, "", m.now);
        let free = m.mem_available_mib as i64 - limits.floor_mib as i64 - others as i64;
        if free < grant.reserve_mib as i64 {
            return Err(Refused::wait(WaitReason::NoRoom {
                need_mib: grant.reserve_mib,
                free_mib: free,
            }));
        }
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
        Ok(Admitted { grant, jobs })
    })
    .map_err(|e| Refused::because(format!("the admission lock: {e}")))?
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::linux::probe::Probe;
    use crate::linux::reserve::Reservations;
    use crate::serve::platform::LinuxPlatform;

    /// The Linux platform on the fixture machine P.
    fn lp(p: &Probe) -> LinuxPlatform {
        LinuxPlatform::from_probe(p.clone())
    }
    use forseti::{Expect, JobTrust, Kind, Lane, MachineRole, PsiLimits, Range, Weight};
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
        }
    }

    fn limits() -> Limits {
        Limits {
            role: MachineRole::Dedicated,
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
            // a job with no history reserves its minimum (the controller's estimate), 4 GiB here
            let s = spec(4096);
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
                        est: Default::default(),
                        guard_mib: 7168,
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
                est: Default::default(),
                guard_mib: 7168,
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
        let real = Limits::for_role(MachineRole::Dedicated, 16384, 8);
        let small = spec(64);
        let offer = |id| Offer {
            id,
            attempt: 1,
            spec: &small,
            priority: Priority::P3,
            expected: None,
            island: None,
            disk_unused_gib: 0,
            est: Default::default(),
            guard_mib: 7168,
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
        let ws = Limits::for_role(MachineRole::Shared, 16384, 8);
        // (a workstation reads its user's apps' pressure too)
        let apps = d.path().join("manager/app.slice");
        eitri::fs::create_dir_all(b, &apps).unwrap();
        eitri::replace_file(b, std::path::Path::new(&apps.join("memory.pressure")), "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n".as_bytes())
        .unwrap();
        let wp = p;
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
