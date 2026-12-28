//! T1 tests of the presenter against nh-recorder (manual clock): damage, viewport, frame callbacks, idle trim.
//! The harness is `common/mod.rs`.

use crate::common::*;
use glitnir::geom::Rect;
use skel::api::{NHSHELL_ACK_CONTENT, ShellBackend, WindowDesc};
use skel::event::*;
use skel::wayland::WaylandShell;
use std::time::Duration;
use stund::Instant;

/// Whether a matching record arrives within `ms`.
fn arrives(shell: &mut WaylandShell, ms: u64, kind: Kind) -> bool {
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        while let Some(ev) = shell.next_event().unwrap() {
            if ev.kind() == kind {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        readable_within(shell.wake_fd(), 20);
    }
}

/// The commits of a `log` reply, one JSON object text each, that carry a buffer.
fn buffer_commits(b: &saman::Blocking, rec: &Recorder) -> Vec<String> {
    let log = rec.control(b, r#"{"cmd":"log","since":1}"#);
    // the reply's objects have sorted keys, so `ack_serial` opens each commit
    log.split("{\"ack_serial\":")
        .skip(1)
        .map(|c| format!("{{\"ack_serial\":{c}"))
        .filter(|c| c.contains("\"buffer\":{"))
        .collect()
}

fn wait_buffer_commits(b: &saman::Blocking, rec: &Recorder, n: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let all = buffer_commits(b, rec);
        if all.len() >= n || Instant::now() > deadline {
            return all;
        }
        stund::sleep_blocking(Duration::from_millis(10));
    }
}

fn present(b: &saman::Blocking, rec: &Recorder) {
    let r = rec.control(b, r#"{"cmd":"present","advance_ns":16000000}"#);
    assert!(r.contains("\"ok\":true"), "{r}");
}

/// A window of 200x100 logical pixels whose first configure is acked.
fn window(shell: &mut WaylandShell) -> u64 {
    let id = shell
        .window_new(&WindowDesc {
            w: 200,
            h: 100,
            title: "t".into(),
            app_id: "nidhogg.test".into(),
            flags: 0,
        })
        .unwrap();
    let ev = wait_for(shell, |e| e.kind() == Kind::Configure);
    shell
        .ack_configure(id, configure_of(&ev).serial, NHSHELL_ACK_CONTENT)
        .unwrap();
    id
}

fn draw(shell: &mut WaylandShell, id: u64, w: i32, h: i32, damage: &[Rect]) -> u32 {
    fill(shell, id, (w, h), GREY, damage)
}

#[allow(clippy::module_inception)]
mod present {
    use super::*;
    use kvardi::Px;

    #[test]
    fn damage_is_logged() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            assert!(
                rec.control(b, r#"{"cmd":"scale","value120":180}"#)
                    .contains("\"ok\":true")
            );
            wait_for(
                &mut shell,
                |e| matches!(e.event, ShellEvent::Scale(s) if s.scale120 == 180),
            );
            let (w, h) = shell.present_buffer_size(id, 200, 100);
            assert_eq!((w, h), (300, 150));
            // the first picture is committed whole; the ones after it with the host's own damage
            draw(
                &mut shell,
                id,
                w,
                h,
                &[Rect::new(Px(5), Px(6), Px(100), Px(20))],
            );
            let first = wait_buffer_commits(b, &rec, 1);
            assert!(
                first[0].contains("\"rect\":[0,0,300,150]}]"),
                "{}",
                first[0]
            );
            assert!(first[0].contains("\"dst\":[200,100]"), "{}", first[0]);
            assert!(first[0].contains("\"buffer_scale\":1"), "{}", first[0]);
            let mut n = 1;
            loop {
                present(b, &rec);
                // the callback and the releases sent with it are handled
                sync(b, &shell);
                n += 1;
                if draw(
                    &mut shell,
                    id,
                    w,
                    h,
                    &[Rect::new(Px(5), Px(6), Px(100), Px(20))],
                ) > 0
                {
                    break;
                }
                assert!(n < 6, "no buffer was ever reused");
            }
            let log = wait_buffer_commits(b, &rec, n);
            let c = log.last().unwrap();
            assert!(c.contains("\"rect\":[5,6,100,20]}]"), "{c}");
        })
        .unwrap();
    }

    #[test]
    fn every_commit_is_made() {
        saman::entry(|b| {
            // a commit while the previous frame is pending is made at once. It goes out in a new buffer, and what differs
            // from the picture on the screen is only the host's damage
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(
                &mut shell,
                id,
                200,
                100,
                &[Rect::new(Px(0), Px(0), Px(10), Px(10))],
            );
            draw(
                &mut shell,
                id,
                200,
                100,
                &[Rect::new(Px(50), Px(50), Px(10), Px(10))],
            );
            let log = wait_buffer_commits(b, &rec, 2);
            assert_eq!(log.len(), 2);
            assert!(log[0].contains("\"rect\":[0,0,200,100]}]"), "{}", log[0]);
            assert!(log[1].contains("\"rect\":[50,50,10,10]}]"), "{}", log[1]);
        })
        .unwrap();
    }

    /// A window closes, or takes another size, while a picture of it is painted: the paint's memory is mapped until the
    /// paint ends, and gone after it.
    #[test]
    fn memory_stays_until_the_last_lease_ends() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let all = [Rect::new(Px(0), Px(0), Px(200), Px(100))];
            // closed
            let id = window(&mut shell);
            draw(&mut shell, id, 200, 100, &all);
            let mut leases = shell.present_begin(id, 200, 100).unwrap();
            assert_eq!(mapped_buffers(b), 2, "the target and the source");
            shell.window_destroy(id).unwrap();
            shell.flush().unwrap();
            assert_eq!(mapped_buffers(b), 2, "a paint has them still");
            let canvas = leases.canvas();
            canvas.target.px.fill(7);
            assert_eq!(canvas.source.unwrap().px[0], GREY);
            assert!(!shell.present_open(id, &leases));
            shell.present_drop(id, leases);
            assert_eq!(mapped_buffers(b), 0, "nobody has them");
            // resized: the picture that is painted now is shown, and the next one has the new size and no source
            let id = window(&mut shell);
            draw(&mut shell, id, 200, 100, &all);
            let mut leases = shell.present_begin(id, 200, 100).unwrap();
            assert_eq!(
                shell.present_begin(id, 300, 150).err(),
                Some(skel::api::ShellError::State),
                "one picture at a time"
            );
            assert_eq!(mapped_buffers(b), 2);
            leases.canvas().target.px.fill(GREY);
            assert!(shell.present_open(id, &leases));
            shell.present_commit(id, leases, &all).unwrap();
            // the first buffer's release comes with the frame
            present(b, &rec);
            sync(b, &shell);
            let next = shell.present_begin(id, 300, 150).unwrap();
            assert!(next.source_memory().is_none(), "nothing of this size");
            assert_eq!(
                mapped_buffers(b),
                2,
                "the one on the screen and the new one"
            );
            shell.present_commit(id, next, &[]).unwrap();
            // the release of the one that was on the screen, and housekeeping
            present(b, &rec);
            sync(b, &shell);
            shell.dispatch_main().unwrap();
            assert_eq!(mapped_buffers(b), 1, "the old size is gone");
        })
        .unwrap();
    }

    #[test]
    fn frame_callback_paces_without_presentation() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "no-presentation", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(
                &mut shell,
                id,
                200,
                100,
                &[Rect::new(Px(0), Px(0), Px(10), Px(10))],
            );
            wait_buffer_commits(b, &rec, 1);
            assert_eq!(shell.present_pacer(id).map(|p| p.0), Some(true), "waits");
            while shell.next_event().unwrap().is_some() {}
            shell.window_dirty(id).unwrap();
            assert_eq!(
                shell.window_ready(id).unwrap(),
                0,
                "not before the callback"
            );
            present(b, &rec);
            wait_for(&mut shell, |e| {
                e.kind() == Kind::FrameReady && e.window == id
            });
            assert_ne!(
                shell.window_ready(id).unwrap(),
                0,
                "{:?}",
                shell.present_pacer(id)
            );
            assert_eq!(shell.present_pacer(id).map(|p| p.0), Some(false));
        })
        .unwrap();
    }

    #[test]
    fn frame_done_after_present() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(
                &mut shell,
                id,
                200,
                100,
                &[Rect::new(Px(0), Px(0), Px(10), Px(10))],
            );
            wait_buffer_commits(b, &rec, 1);
            assert!(
                !arrives(&mut shell, 200, Kind::FrameDone),
                "manual clock: no frame yet"
            );
            present(b, &rec);
            let ev = wait_for(&mut shell, |e| e.kind() == Kind::FrameDone);
            assert_eq!(ev.window, id);
            let ShellEvent::FrameDone(fd) = ev.event else {
                unreachable!()
            };
            assert_ne!(fd.presented_ns, 0, "the profile has wp_presentation");
            assert!(fd.refresh_ns > 0);
        })
        .unwrap();
    }

    #[test]
    fn idle_frees_buffers() {
        saman::entry(|b| {
            // The recorder does not log buffer destruction: the shell's own count stands in for it.
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            for _ in 0..2 {
                draw(
                    &mut shell,
                    id,
                    200,
                    100,
                    &[Rect::new(Px(0), Px(0), Px(10), Px(10))],
                );
                present(b, &rec);
                wait_for(&mut shell, |e| e.kind() == Kind::FrameDone);
            }
            // the first buffer's release is handled
            sync(b, &shell);
            assert_eq!(shell.present_stats(id).map(|s| (s.0, s.1)), Some((2, 0)));
            // the pool's quiet period (2 s) is time itself: a sleep never ends before it has passed
            stund::sleep_blocking(Duration::from_millis(2100));
            shell.dispatch_main().unwrap();
            assert_eq!(shell.present_stats(id).map(|s| (s.0, s.1)), Some((1, 1)));
        })
        .unwrap();
    }

    #[test]
    fn memfd_pages_aligned() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(&mut shell, id, 201, 101, &[]);
            let (_, _, len) = shell.present_stats(id).unwrap();
            // SAFETY: sysconf has no preconditions.
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
            assert!(len > 0 && len % page == 0, "{len}");
        })
        .unwrap();
    }
}
