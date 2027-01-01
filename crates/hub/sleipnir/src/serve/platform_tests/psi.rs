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
            n.text.contains(&format!(
                "{}/{}",
                crate::platform::PROC_ROOT,
                jord::linux::psi::SYSTEM_IO
            )) && n.text.contains("never waits"),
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

/// [D] (the install proof of 2026-12-16: a job refused for memory pressure with nothing running was never offered again;
/// its pressure had fallen to 0 within seconds) A job refused for a pressure over its limit leaves the runner a reason to
/// read the machine again: no event says that a pressure fell (a trigger fires when it rises), so the machine is read on
/// the beat while the figure is over its limit, and the look that finds it under tells the hub in a `state`, which offers
/// the job again. Once under the limit the runner is idle again: no beat. The pressure is the growth of the counter over a
/// window of 2 s.
#[test]
fn a_job_refused_for_pressure_makes_the_runner_read_until_the_figure_is_under_its_limit() {
    saman::entry(|b| {
        let clock = stund::Manual::default();
        clock.advance(Duration::from_secs(3600));
        let _clock = clock.on_this_thread();
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        saman::lock(&calls).psi_trigger = true;
        // 500 MiB free for jobs, under the cache margin: with memory free, its pressure holds no start
        set_avail(&calls, 900);
        hello(b, &mut s);
        out.take();
        // the first read is the base of the pressure windows
        s.ready(b);
        out.take();
        let idle_wait = s.next_wait();
        // 20 % of a 2 s window stalled outside the work slice: over the hold target of memory some (the system's file
        // alone is no signal, Task 16b)
        clock.advance(Duration::from_secs(2));
        {
            let mut c = saman::lock(&calls);
            c.read.mem_some_system_us = 400_000;
            c.read.mem_some_system_slice_us = 400_000;
        }
        s.ready(b);
        let frames = out.take();
        // the controller holds for the pressure and says so; a runner that holds pulls no job
        assert!(
            frames.iter().any(|f| matches!(
                f,
                Frame::State {
                    frame: forseti::control::StateFrame {
                        state: forseti::control::State::Hold(forseti::control::Reason::Over { .. }),
                        ..
                    },
                    ..
                }
            )),
            "{frames:?}"
        );
        assert!(
            !frames.iter().any(|f| matches!(f, Frame::Pull { .. })),
            "{frames:?}"
        );
        // the hub says a job waits that this runner could take: while the controller holds, a read is owed on the beat,
        // not at the ping
        s.handle(
            b,
            Frame::JobWaiting {
                yes: true,
                disk_mib: None,
            },
        );
        s.ready(b);
        out.take();
        assert!(
            s.next_wait() <= super::super::READY_EVERY && idle_wait > super::super::READY_EVERY,
            "a read is owed while a job waits and the controller holds: waits {:?} (idle {idle_wait:?})",
            s.next_wait()
        );
        // the pressure falls with no event (the counter stops growing); the beat's look finds it and tells the hub
        clock.advance(super::super::READY_EVERY);
        assert!(s.tick(b) == Next::Go);
        let told = wire::states(&out.take());
        assert!(
            told.last().is_some_and(|(_, _, holds)| !holds),
            "the look after the fall reached the hub: {told:?}"
        );
        // the hub gave the job elsewhere: no job waits, so no read is owed
        s.handle(
            b,
            Frame::JobWaiting {
                yes: false,
                disk_mib: None,
            },
        );
        s.ready(b);
        out.take();
        assert!(
            s.next_wait() > super::super::READY_EVERY,
            "an idle runner again: {:?}",
            s.next_wait()
        );
    })
    .unwrap();
}
