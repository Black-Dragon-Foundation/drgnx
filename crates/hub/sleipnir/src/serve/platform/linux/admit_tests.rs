//! `admit` on the Linux platform's machine checks (the fixture machine of a `Probe`).

use crate::serve::admit::*;
use crate::serve::platform::LinuxPlatform;
use forseti::control::StateFrame;
use forseti::{JobSpec, Limits, Priority, WaitReason};
use jord::linux::probe::Probe;

/// The Linux platform on the fixture machine P.
fn lp(p: &Probe) -> LinuxPlatform {
    LinuxPlatform::from_probe(p.clone())
}
use forseti::{Expect, JobTrust, Kind, Lane, MachineRole, Range, Weight};
use std::path::{Path, PathBuf};

/// A `state` frame with room for every job of these rows: they are about the machine's own checks.
fn roomy() -> StateFrame {
    StateFrame {
        state: forseti::control::State::Fill,
        free_for_jobs_mib: 8192,
        mode: forseti::ceiling::Mode::Away,
        role: MachineRole::Dedicated,
        ceiling_mib: 0,
        need_mib: 0,
        terms: Default::default(),
        cache_margin_mib: 0,
        backfill: None,
        above: None,
        pause_swap_mib: 0,
        when_empty: None,
    }
}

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

/// A machine of fixture files under D: 8 GiB available, no pressure, its own boot id.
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
    }
}

/// The machine of PLATFORM under LIMITS at 1000 with the controller's FRAME and no running job, read with the test
/// thread's token B.
fn here<'a>(
    b: &'a saman::Blocking,
    platform: &'a LinuxPlatform,
    limits: &'a Limits,
    frame: &'a StateFrame,
) -> Here<'a> {
    Here {
        b,
        probe: platform,
        limits,
        frame,
        ours: &[],
        now: 1000,
    }
}

/// [D] (the manager's call, 2026-12-20) The room is the controller's frame, by the one formula: the machine has 8 GiB
/// available, but a frame whose `free for jobs` is 3000 MiB refuses a 4 GiB job for room with that figure, and admits a
/// 1 GiB one. Nothing is written for either.
#[test]
fn the_room_of_an_admission_is_the_frames() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let p = probe(b, d.path());
        let limits = Limits {
            // no disk floor here: these rows are about memory
            disk_stop_gb: 0,
            ..Limits::for_role(MachineRole::Dedicated, 16384, 8)
        };
        let frame = StateFrame {
            free_for_jobs_mib: 3000,
            ..roomy()
        };
        let big = spec(4096);
        let offer = Offer {
            id: "b1",
            attempt: 1,
            spec: &big,
            priority: Priority::P3,
            island: None,
            disk_unused_gib: 0,
            est: Default::default(),
            guard_mib: 7168,
        };
        let refused = admit(&here(b, &lp(&p), &limits, &frame), &offer).unwrap_err();
        assert!(
            matches!(
                refused.reason,
                Some(WaitReason::NoRoom { need_mib, free_mib: 3000 }) if need_mib >= 4096
            ),
            "{refused:?}"
        );
        let small = spec(1024);
        let offer = Offer {
            spec: &small,
            ..offer
        };
        assert!(admit(&here(b, &lp(&p), &limits, &frame), &offer).is_ok());
        assert!(
            eitri::fs::read_dir(b, d.path().join("run"))
                .unwrap()
                .next()
                .is_none(),
            "an admission wrote a file"
        );
    })
    .unwrap();
}

/// [D] (the runner faults of 2026-12-20: "turned down: needs 0 MiB of memory; -764 MiB is free for jobs") A health
/// check's canary passes the room of a loaded machine, so the check tells whether the runner runs a job; a job of
/// any other kind with the same need waits for room.
#[test]
fn a_canary_passes_the_room_of_a_loaded_machine() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let p = probe(b, d.path());
        let limits = Limits {
            disk_stop_gb: 0,
            ..Limits::for_role(MachineRole::Dedicated, 16384, 8)
        };
        let frame = StateFrame {
            free_for_jobs_mib: -764,
            ..roomy()
        };
        let mut canary = spec(64);
        canary.kind = Kind::Canary;
        let offer = Offer {
            id: "health1",
            attempt: 1,
            spec: &canary,
            priority: Priority::P1,
            island: None,
            disk_unused_gib: 0,
            est: Default::default(),
            guard_mib: 7168,
        };
        let got = admit(&here(b, &lp(&p), &limits, &frame), &offer);
        assert!(got.is_ok(), "{got:?}");
        let test = spec(64);
        let offer = Offer {
            spec: &test,
            ..offer
        };
        let refused = admit(&here(b, &lp(&p), &limits, &frame), &offer).unwrap_err();
        assert!(
            matches!(refused.reason, Some(WaitReason::NoRoom { .. })),
            "{refused:?}"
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
    let quiet = r#"{
                    "disk_free_gb": 400, "disk_total_gb": 475, "mem_available_mib": 8192}"#;
    facts(quiet);
    assert_eq!(
        admit(
            &here(b, &lp(&p), &real, &roomy()),
            &offer("q1")
        )
        .map(|_| ()),
        Ok(()),
        "the host's pressure or disk reached a test build"
    );
    // the facts are the machine: low disk in them is refused under §4.8's stop floor (20 GB), as on a real runner
    facts(&quiet.replace("\"disk_free_gb\": 400", "\"disk_free_gb\": 19"));
    assert_eq!(
        admit(
            &here(b, &lp(&p), &real, &roomy()),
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
    let e = admit(
        &here(b, &lp(&p), &real, &roomy()),
        &offer("q3"),
    )
    .unwrap_err();
    assert!(e.why.contains("test-machine.json"), "{e:?}");
    // and mains power is in them too (the host's `power_supply` may show a battery): a shared machine on battery
    // whose pause is set admits nothing
    let ws = Limits::for_role(MachineRole::Shared, 16384, 8).with_battery_ok(false);
    // (a shared machine reads its user's apps' pressure too)
    let apps = d.path().join("manager/app.slice");
    eitri::fs::create_dir_all(b, &apps).unwrap();
    eitri::replace_file(b, std::path::Path::new(&apps.join("memory.pressure")), "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n".as_bytes())
    .unwrap();
    let wp = p;
    facts(&quiet.replace(
        "\"mem_available_mib\": 8192",
        "\"mem_available_mib\": 8192, \"on_ac\": false",
    ));
    let e = admit(
        &here(b, &lp(&wp), &ws, &roomy()),
        &offer("q4"),
    )
    .unwrap_err();
    assert_eq!(e.reason, Some(WaitReason::OnBattery), "{e:?}");
}).unwrap();
}
