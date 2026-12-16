//! The disk policy's notice for a machine without PSI.

use super::*;

/// [D] (C22 7c, the user, 2026-12-12) A machine without PSI (`/proc/pressure/io` missing) reads no IO stall, so the guard's
/// wait for a quiet disk never waits. The policy says so in one notice (`disk.psi`) that names the file; a machine with PSI
/// has none.
#[test]
fn a_machine_without_psi_says_so_in_the_policys_notices() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (s, _, calls, _) = serve(b, d.path());
        saman::lock(&calls).no_psi = true;
        let p = s.ctx().disk_policy(b);
        let n = p
            .notices
            .iter()
            .find(|n| n.key == "disk.psi")
            .unwrap_or_else(|| panic!("no notice for a missing PSI: {:?}", p.notices));
        assert!(
            n.text.contains("/proc/pressure/io") && n.text.contains("never waits"),
            "{}",
            n.text
        );
        assert_eq!(
            p.notices.iter().filter(|n| n.key == "disk.psi").count(),
            1,
            "said once"
        );
        saman::lock(&calls).no_psi = false;
        assert!(
            s.ctx()
                .disk_policy(b)
                .notices
                .iter()
                .all(|n| n.key != "disk.psi")
        );
    })
    .unwrap();
}

/// [D] pure (C15 of the concurrency audit) A job is refused for CPU pressure, another for IO pressure: two holds, each ended
/// by its own figure. When IO falls with CPU still over, the runner goes on reading on the beat for the CPU job; a figure
/// that the machine does not give ends its hold.
#[test]
fn two_pressure_refusals_are_two_holds_each_ended_by_its_own_figure() {
    use super::super::wait::PressureHolds;
    let mut holds = PressureHolds::default();
    holds.refused("cpu", 40.0);
    holds.refused("io", 5.0);
    holds.refused("app memory", 30.0);
    let read = |cpu: f64, io: f64| forseti::Psi {
        cpu_some10: cpu,
        io_full10: io,
        ..Default::default()
    };
    // IO fell and the app memory is not given: both holds end; the CPU one stands
    holds.read(&read(54.0, 1.0));
    assert!(holds.any(), "the CPU figure is still over its limit");
    // IO rises again: it is no hold any more (a hold is made by a refusal, not by a reading)
    holds.read(&read(54.0, 9.0));
    assert!(holds.any(), "the CPU figure is still over its limit");
    holds.read(&read(10.0, 9.0));
    assert!(
        !holds.any(),
        "every figure fell or is not given (app memory has no reading)"
    );
}

/// [D] (the install proof of 2026-12-16: a job refused for memory pressure with nothing running was never offered again;
/// its pressure had fallen to 0 within seconds) A job refused for a pressure over its limit leaves the runner a reason to
/// read the machine again: no event says that a pressure fell (a trigger fires when it rises), so `ready` is read on the
/// beat while the figure is over its limit, and the read that finds it under tells the hub, which offers the job again.
/// Once under the limit the runner is idle again: no beat.
#[test]
fn a_job_refused_for_pressure_makes_the_runner_read_until_the_figure_is_under_its_limit() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let idle_wait = s.next_wait();
        saman::lock(&calls).mem_psi = 22.85;
        s.handle(
            b,
            Frame::Offer {
                r: jr(),
                spec: Box::new(super::super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                sizing: None,
            },
        );
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(forseti::WaitReason::Pressure { what: "memory", .. }),
                    ..
                }
            )),
            "{frames:?}"
        );
        // the figure is over its limit: a read is owed on the beat, not at the ping
        s.ready(b);
        out.take();
        assert!(
            s.next_wait() <= super::super::READY_EVERY && idle_wait > super::super::READY_EVERY,
            "no read is owed to a refused job: waits {:?} (idle {idle_wait:?})",
            s.next_wait()
        );
        // the pressure falls with no event; the beat's read finds it and tells the hub
        saman::lock(&calls).mem_psi = 0.0;
        clock.advance(super::super::READY_EVERY);
        assert!(s.tick(b) == Next::Go);
        let told = out.take().into_iter().find_map(|f| match f {
            Frame::Ready { psi, .. } => Some(psi.mem_some10),
            _ => None,
        });
        assert_eq!(told, Some(0.0), "the read after the fall reached the hub");
        assert!(
            s.next_wait() > super::super::READY_EVERY,
            "an idle runner again: {:?}",
            s.next_wait()
        );
    })
    .unwrap();
}
