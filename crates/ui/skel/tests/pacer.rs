//! T1 tests of the frame pacer against nh-recorder, one per way a window's frames used to stop (the numbers are the
//! paths of the pacing assessment): a commit without damage whose feedback never comes (1), a surface that is not
//! shown (2), a compositor that holds callbacks and says `suspended` (3), buffers a compositor never releases (4),
//! commits that are not counted (5), an ack in the middle of a wait (6) and readiness without any compositor event (7).
//! The harness is `common/mod.rs`.

use crate::common::*;
use glitnir::geom::Rect;
use kvardi::Px;
use skel::api::{
    NHSHELL_ACK_CONTENT, NHSHELL_READY_CONTENT, NHSHELL_READY_OWED, ShellBackend, ShellError,
    WindowDesc,
};
use skel::event::*;
use skel::wayland::WaylandShell;
use std::time::Duration;
use stund::Instant;

fn full() -> Rect {
    Rect::new(Px(0), Px(0), Px(200), Px(100))
}

/// (callbacks, feedback, buffers) the recorder has not answered or released.
fn outstanding(b: &saman::Blocking, rec: &Recorder) -> (u64, u64, u64) {
    let r = rec.control(b, r#"{"cmd":"outstanding"}"#);
    let n = |k| number(&r, k).unwrap_or_else(|| panic!("{k} in {r}"));
    (n("callbacks"), n("feedback"), n("buffers"))
}

fn present(b: &saman::Blocking, rec: &Recorder) {
    let r = rec.control(b, r#"{"cmd":"present","advance_ns":16000000}"#);
    assert!(r.contains("\"ok\":true"), "{r}");
}

/// Dispatch the shell's records until `f` holds (10 s at most).
fn until(shell: &mut WaylandShell, what: &str, f: impl Fn(&mut WaylandShell) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        while shell.next_event().unwrap().is_some() {}
        if f(shell) {
            return;
        }
        assert!(Instant::now() < deadline, "never: {what}");
        stund::sleep_blocking(Duration::from_millis(10));
    }
}

fn waiting(shell: &WaylandShell, id: u64) -> bool {
    shell.present_pacer(id).unwrap().0
}

fn starved(shell: &WaylandShell, id: u64) -> bool {
    shell.present_pacer(id).unwrap().1
}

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

/// One frame: begin, fill, commit.  The buffer's age.
fn draw(shell: &mut WaylandShell, id: u64, damage: &[Rect]) -> u32 {
    fill(shell, id, (200, 100), GREY, damage)
}

/// Two shown frames: both pool buffers have been written, and (on a profile that does not hold) the first is released.
fn warm(b: &saman::Blocking, shell: &mut WaylandShell, rec: &Recorder, id: u64) {
    for _ in 0..2 {
        draw(shell, id, &[full()]);
        present(b, rec);
        until(shell, "the frame callback", |s| !waiting(s, id));
    }
    // the releases the recorder sent with the callbacks are handled
    sync(b, shell);
}

/// The pacer's ready bits (`NHSHELL_READY_*`) of window `id`.
fn bits(shell: &mut WaylandShell, id: u64) -> u32 {
    shell.window_ready(id).unwrap()
}

fn ready(shell: &mut WaylandShell, id: u64) -> bool {
    bits(shell, id) != 0
}

/// Send a configure of `size` (with `states`), wait for it, record its ack with `flags`; its serial.
fn configure_acked(
    b: &saman::Blocking,
    shell: &mut WaylandShell,
    rec: &Recorder,
    id: u64,
    size: (i32, i32),
    states: &str,
    flags: u32,
) -> u32 {
    let r = rec.control(
        b,
        &format!(
            r#"{{"cmd":"configure","surface":"focused","size":[{},{}],"states":[{states}]}}"#,
            size.0, size.1
        ),
    );
    let serial = number(&r, "serial").expect("a serial") as u32;
    wait_for(shell, |e| e.kind() == Kind::Configure);
    shell.ack_configure(id, serial, flags).unwrap();
    serial
}

/// A configure of the same size (a bare ack).
fn reconfigure(
    b: &saman::Blocking,
    shell: &mut WaylandShell,
    rec: &Recorder,
    id: u64,
    states: &str,
) -> u32 {
    configure_acked(b, shell, rec, id, (200, 100), states, 0)
}

fn commit_log(b: &saman::Blocking, rec: &Recorder) -> String {
    rec.control(b, r#"{"cmd":"log","since":1}"#)
}

/// The recorder's next commit number.
fn next_seq(b: &saman::Blocking, rec: &Recorder) -> u64 {
    number(&rec.control(b, r#"{"cmd":"log","since":1}"#), "next").expect("next")
}

/// The log from commit `seq` on.
fn log_since(b: &saman::Blocking, rec: &Recorder, seq: u64) -> String {
    rec.control(b, &format!(r#"{{"cmd":"log","since":{seq}}}"#))
}

fn acked(log: &str, serial: u32) -> bool {
    log.contains(&format!("\"ack_serial\":{serial}"))
}

mod pacer_cases {
    use super::*;

    /// Path 1: an ack goes out with a commit that has no damage.  It asks for no callback and no feedback, so the
    /// compositor owes nothing (sway answers feedback only for content) and the pacer does not wait for it.
    #[test]
    fn ack_commit_without_damage_owes_nothing() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            warm(b, &mut shell, &rec, id);
            reconfigure(b, &mut shell, &rec, id, "");
            assert!(draw(&mut shell, id, &[]) > 0, "a reused buffer");
            sync(b, &shell);
            let o = outstanding(b, &rec);
            assert_eq!(
                (o.0, o.1),
                (0, 0),
                "nothing owed for a commit without content"
            );
            assert!(!waiting(&shell, id));
            shell.window_dirty(id).unwrap();
            assert!(ready(&mut shell, id), "the next frame may go at once");
        })
        .unwrap();
    }

    /// Path 2: a commit on a surface that is not shown is never answered.  A configure re-arms the wait with a new
    /// callback and an empty commit (sent with the tree's next commit), and when the surface is shown again
    /// everything is answered.
    #[test]
    fn hidden_surface_is_asked_again_on_configure() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "mutter", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(&mut shell, id, &[full()]);
            assert!(
                rec.control(b, r#"{"cmd":"occlude"}"#)
                    .contains("\"ok\":true")
            );
            present(b, &rec);
            assert!(waiting(&shell, id));
            assert_eq!(outstanding(b, &rec).0, 1);
            reconfigure(b, &mut shell, &rec, id, "");
            wait_for(&mut shell, |e| e.kind() == Kind::FrameReady);
            shell.present_bare(id).unwrap();
            until(&mut shell, "the re-armed callback", |_| {
                outstanding(b, &rec).0 == 2
            });
            rec.control(b, r#"{"cmd":"unocclude"}"#);
            present(b, &rec);
            until(&mut shell, "the pacer idle again", |s| !waiting(s, id));
            let o = outstanding(b, &rec);
            assert_eq!((o.0, o.1), (0, 0));
        })
        .unwrap();
    }

    /// Path 2, answered after all: the compositor shows the commit that waits just before it reads the re-arm.  That
    /// answer ends the wait: the re-arm says nothing that the host draws.  The re-arm's own answer, which comes after
    /// the next commit, does not end the wait of that commit.
    #[test]
    fn the_first_callback_ends_the_wait_after_a_rearm() {
        saman::entry(|b| {
            let oldest = r#"{"cmd":"present","advance_ns":16000000,"callbacks":1}"#;
            let rec = Recorder::start_clock(b, "mutter", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(&mut shell, id, &[full()]);
            reconfigure(b, &mut shell, &rec, id, "");
            wait_for(&mut shell, |e| e.kind() == Kind::FrameReady);
            shell.present_bare(id).unwrap();
            until(&mut shell, "the re-armed callback", |_| {
                outstanding(b, &rec).0 == 2
            });
            rec.control(b, oldest);
            sync(b, &shell);
            assert!(!waiting(&shell, id), "the commit's own callback came");
            draw(&mut shell, id, &[full()]);
            sync(b, &shell);
            assert_eq!(outstanding(b, &rec).0, 2, "the re-arm's and the new one");
            rec.control(b, oldest);
            sync(b, &shell);
            assert!(waiting(&shell, id), "the re-arm's says nothing of it");
            rec.control(b, oldest);
            sync(b, &shell);
            assert!(!waiting(&shell, id), "the new commit's own does");
        })
        .unwrap();
    }

    /// Path 3: mutter holds callbacks of an occluded window and says `suspended` later.  A suspended window only
    /// acks (the ack's commit goes out, content waits), and the end of suspension makes the pacer ready.
    #[test]
    fn suspended_window_only_acks() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "mutter", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            warm(b, &mut shell, &rec, id);
            let serial = reconfigure(b, &mut shell, &rec, id, r#""suspended""#);
            assert!(ready(&mut shell, id), "the ack is owed");
            draw(&mut shell, id, &[]);
            let log = commit_log(b, &rec);
            assert!(log.contains(&format!("\"ack_serial\":{serial}")), "{log}");
            shell.window_dirty(id).unwrap();
            assert!(!ready(&mut shell, id), "suspended: content waits");
            while shell.next_event().unwrap().is_some() {}
            reconfigure(b, &mut shell, &rec, id, "");
            wait_for(&mut shell, |e| e.kind() == Kind::FrameReady);
            // the release of the buffer before the last one is handled
            sync(b, &shell);
            assert!(draw(&mut shell, id, &[]) > 0, "a reused buffer");
            shell.window_dirty(id).unwrap();
            assert!(ready(&mut shell, id), "suspension ended");
        })
        .unwrap();
    }

    /// Path 4: the compositor keeps buffers.  With two buffers busy the pool grows to three; with three busy the pacer is
    /// starved and leaves that state on a release.
    #[test]
    fn busy_buffers_grow_the_pool_then_starve() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "kwin", "manual");
            rec.control(b, r#"{"cmd":"mode","hold_buffers":2}"#);
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            for _ in 0..2 {
                draw(&mut shell, id, &[full()]);
                present(b, &rec);
                until(&mut shell, "the frame callback", |s| !waiting(s, id));
            }
            // both buffers are the compositor's: the third frame has a third buffer
            draw(&mut shell, id, &[full()]);
            present(b, &rec);
            until(&mut shell, "the frame callback", |s| !waiting(s, id));
            let refused = shell.present_begin(id, 200, 100).err();
            assert_eq!(refused, Some(ShellError::Busy), "all three busy");
            assert!(starved(&shell, id));
            while shell.next_event().unwrap().is_some() {}
            shell.window_dirty(id).unwrap();
            assert!(!ready(&mut shell, id), "starved");
            rec.control(b, r#"{"cmd":"release"}"#);
            wait_for(&mut shell, |e| e.kind() == Kind::FrameReady);
            assert!(!starved(&shell, id));
            assert!(ready(&mut shell, id));
        })
        .unwrap();
    }

    /// Path 4, waiting: the compositor releases nothing.  There are three buffers at most and no picture after them, and
    /// nothing wakes the host for one, also not the frame callback of the last commit: only a release does, once, and then
    /// the newest place is shown.
    #[test]
    fn a_buffer_not_released_makes_no_loop() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "kwin", "manual");
            rec.control(b, r#"{"cmd":"mode","hold_buffers":2}"#);
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            for colour in [0xff10_1010, 0xff20_2020, 0xff30_3030] {
                fill(&mut shell, id, (200, 100), colour, &[full()]);
            }
            let stats = shell.present_stats(id).unwrap();
            assert_eq!((stats.0, stats.1), (3, 0), "three buffers, none freed");
            assert!(waiting(&shell, id));
            shell.window_dirty(id).unwrap();
            let refused = shell.present_begin(id, 200, 100).err();
            assert_eq!(refused, Some(ShellError::Busy), "all three busy");
            assert!(starved(&shell, id));
            while shell.next_event().unwrap().is_some() {}
            // the compositor shows frames and says so, and has all the buffers still
            let mut wakes = 0;
            for _ in 0..5 {
                present(b, &rec);
                sync(b, &shell);
                for e in collect(&mut shell, 0) {
                    wakes += usize::from(e.kind() == Kind::FrameReady);
                }
            }
            assert!(!waiting(&shell, id), "the frame callback came");
            assert_eq!(wakes, 0, "a wake with no buffer to paint into");
            assert!(starved(&shell, id));
            assert_eq!(shell.present_stats(id).map(|s| s.0), Some(3));
            rec.control(b, r#"{"cmd":"release"}"#);
            sync(b, &shell);
            let ready = |e: &Record| e.kind() == Kind::FrameReady && e.window == id;
            let woken = collect(&mut shell, 0).iter().filter(|e| ready(e)).count();
            assert_eq!(woken, 1, "one wake for the release");
            assert_eq!(bits(&mut shell, id), NHSHELL_READY_CONTENT);
            let newest = 0xff40_4040;
            fill(&mut shell, id, (200, 100), newest, &[full()]);
            sync(b, &shell);
            present(b, &rec);
            let snap = rec.snapshot(b);
            assert_eq!(Recorder::snapshot_pixel(&snap, 10, 10), newest);
        })
        .unwrap();
    }

    /// Path 5: there is no count of commits to drift: two commits before the first callback end the wait together.
    #[test]
    fn commits_are_not_counted() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(&mut shell, id, &[full()]);
            draw(&mut shell, id, &[full()]);
            present(b, &rec);
            until(&mut shell, "the frame callbacks", |s| !waiting(s, id));
            shell.window_dirty(id).unwrap();
            assert!(ready(&mut shell, id));
        })
        .unwrap();
    }

    /// Path 6: an ack never waits: a configure that arrives while a frame is pending is acked, and its commit is
    /// made, with no compositor event in between.
    #[test]
    fn ack_does_not_wait_for_the_frame_callback() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(&mut shell, id, &[full()]);
            assert!(waiting(&shell, id));
            let serial = reconfigure(b, &mut shell, &rec, id, "");
            assert!(ready(&mut shell, id), "waiting, with an ack owed");
            draw(&mut shell, id, &[full()]);
            let log = commit_log(b, &rec);
            assert!(log.contains(&format!("\"ack_serial\":{serial}")), "{log}");
        })
        .unwrap();
    }

    /// Path 7: a window that is idle and drawn on is ready with nothing from the compositor, and says so once.
    #[test]
    fn dirty_idle_window_is_ready() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            warm(b, &mut shell, &rec, id);
            while shell.next_event().unwrap().is_some() {}
            shell.window_dirty(id).unwrap();
            shell.window_dirty(id).unwrap();
            // the marks post at once, and the manual clock sends nothing that could post another
            sync(b, &shell);
            let mut posted = 0;
            while let Some(e) = shell.next_event().unwrap() {
                posted += usize::from(e.kind() == Kind::FrameReady && e.window == id);
            }
            assert_eq!(posted, 1);
            assert!(ready(&mut shell, id));
        })
        .unwrap();
    }

    /// A bare commit has no buffer, frame callback or feedback, and leaves the pacer alone.
    #[test]
    fn bare_commit_has_no_buffer_or_callback() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            warm(b, &mut shell, &rec, id);
            let seq = next_seq(b, &rec);
            shell.present_bare(id).unwrap();
            until(&mut shell, "the bare commit", |_| {
                log_since(b, &rec, seq).contains("\"role\":\"toplevel\"")
            });
            let log = log_since(b, &rec, seq);
            assert!(log.contains("\"buffer\":null"), "{log}");
            assert!(log.contains("\"frame_cb\":false"), "{log}");
            assert!(log.contains("\"presentation\":false"), "{log}");
            assert!(!waiting(&shell, id));
            let o = outstanding(b, &rec);
            assert_eq!((o.0, o.1), (0, 0));
        })
        .unwrap();
    }

    /// An ack goes out right before the commit that carries it, and with nothing else.
    #[test]
    fn ack_goes_out_with_its_commit() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            warm(b, &mut shell, &rec, id);
            let serial = reconfigure(b, &mut shell, &rec, id, "");
            sync(b, &shell);
            assert!(!acked(&commit_log(b, &rec), serial), "no commit, no ack");
            draw(&mut shell, id, &[full()]);
            sync(b, &shell);
            assert!(
                acked(&commit_log(b, &rec), serial),
                "{}",
                commit_log(b, &rec)
            );
        })
        .unwrap();
    }

    /// A waiting pacer re-arms at a configure (a frame callback and an empty commit).  The re-arm waits for the
    /// tree's commit and goes after it, as a commit of its own: it carries no ack, and the bare commit no callback.
    #[test]
    fn rearm_never_carries_an_ack() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(&mut shell, id, &[full()]);
            assert!(waiting(&shell, id));
            let serial = reconfigure(b, &mut shell, &rec, id, "");
            sync(b, &shell);
            assert_eq!(outstanding(b, &rec).0, 1, "recorded, not sent");
            let seq = next_seq(b, &rec);
            shell.present_bare(id).unwrap();
            until(&mut shell, "the re-armed callback", |_| {
                outstanding(b, &rec).0 == 2
            });
            let log = log_since(b, &rec, seq);
            let commits: Vec<&str> = log.split("{\"ack_serial\":").skip(1).collect();
            assert_eq!(commits.len(), 2, "{log}");
            assert!(commits[0].starts_with(&serial.to_string()), "{log}");
            assert!(commits[0].contains("\"frame_cb\":false"), "{log}");
            assert!(commits[1].starts_with("null"), "{log}");
            assert!(commits[1].contains("\"frame_cb\":true"), "{log}");
        })
        .unwrap();
    }

    /// A configure of a new size reaches a waiting pacer: the content ack's buffer commit asks for a new callback
    /// itself, so the re-arm owes no commit before it, and the ack is the one commit.
    #[test]
    fn content_ack_takes_the_rearm() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(&mut shell, id, &[full()]);
            assert!(waiting(&shell, id));
            let seq = next_seq(b, &rec);
            let serial =
                configure_acked(b, &mut shell, &rec, id, (240, 120), "", NHSHELL_ACK_CONTENT);
            assert_eq!(
                bits(&mut shell, id) & NHSHELL_READY_OWED,
                0,
                "nothing owed bare"
            );
            draw(&mut shell, id, &[full()]);
            until(&mut shell, "the ack's callback", |_| {
                outstanding(b, &rec).0 == 2
            });
            let log = log_since(b, &rec, seq);
            let commits: Vec<&str> = log.split("{\"ack_serial\":").skip(1).collect();
            assert_eq!(commits.len(), 1, "{log}");
            assert!(commits[0].starts_with(&serial.to_string()), "{log}");
            assert!(commits[0].contains("\"frame_cb\":true"), "{log}");
        })
        .unwrap();
    }

    /// Three buffers busy and a new size acked: nothing is owed that could go bare, a bare commit carries no ack, and
    /// the buffer commit after a release carries it.
    #[test]
    fn resize_ack_never_bare_while_starved() {
        saman::entry(|b2| {
            let rec = Recorder::start_clock(b2, "kwin", "manual");
            rec.control(b2, r#"{"cmd":"mode","hold_buffers":2}"#);
            let mut shell = rec.open(b2);
            let id = window(&mut shell);
            for _ in 0..3 {
                draw(&mut shell, id, &[full()]);
                present(b2, &rec);
                until(&mut shell, "the frame callback", |s| !waiting(s, id));
            }
            assert!(shell.present_begin(id, 200, 100).is_err(), "all three busy");
            assert!(starved(&shell, id));
            while shell.next_event().unwrap().is_some() {}
            let serial = configure_acked(
                b2,
                &mut shell,
                &rec,
                id,
                (300, 150),
                "",
                NHSHELL_ACK_CONTENT,
            );
            assert_eq!(bits(&mut shell, id), 0, "a held content ack is not owed");
            let seq = next_seq(b2, &rec);
            shell.present_bare(id).unwrap();
            until(&mut shell, "the bare commit", |_| {
                log_since(b2, &rec, seq).contains("\"role\":\"toplevel\"")
            });
            assert!(!acked(&log_since(b2, &rec, seq), serial), "no bare ack");
            rec.control(b2, r#"{"cmd":"release"}"#);
            wait_for(&mut shell, |e| e.kind() == Kind::FrameReady);
            let b = bits(&mut shell, id);
            assert_ne!(b & NHSHELL_READY_CONTENT, 0);
            assert_ne!(b & skel::api::NHSHELL_READY_ACK, 0, "a content ack waits");
            draw(&mut shell, id, &[full()]);
            sync(b2, &shell);
            assert!(
                acked(&log_since(b2, &rec, seq), serial),
                "the buffer carries it"
            );
        })
        .unwrap();
    }

    /// A begin that finds every buffer busy does not take the draw that `window_ready` reported: the release brings
    /// `FRAME_READY` and `CONTENT` with no new `window_dirty`.
    #[test]
    fn starved_begin_keeps_the_draw() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "kwin", "manual");
            rec.control(b, r#"{"cmd":"mode","hold_buffers":2}"#);
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            for _ in 0..3 {
                draw(&mut shell, id, &[full()]);
                present(b, &rec);
                until(&mut shell, "the frame callback", |s| !waiting(s, id));
            }
            shell.window_dirty(id).unwrap();
            assert_eq!(bits(&mut shell, id), NHSHELL_READY_CONTENT);
            assert!(shell.present_begin(id, 200, 100).is_err(), "all three busy");
            while shell.next_event().unwrap().is_some() {}
            rec.control(b, r#"{"cmd":"release"}"#);
            wait_for(&mut shell, |e| e.kind() == Kind::FrameReady);
            assert_eq!(bits(&mut shell, id), NHSHELL_READY_CONTENT);
        })
        .unwrap();
    }

    /// A content ack waives the wait: the pool grows to three buffers where two are busy and the pacer waits.
    #[test]
    fn content_ack_grows_the_pool_while_waiting() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "kwin", "manual");
            rec.control(b, r#"{"cmd":"mode","hold_buffers":2}"#);
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(&mut shell, id, &[full()]);
            draw(&mut shell, id, &[full()]);
            assert!(waiting(&shell, id));
            let serial =
                configure_acked(b, &mut shell, &rec, id, (300, 150), "", NHSHELL_ACK_CONTENT);
            // a third buffer
            fill(&mut shell, id, (300, 150), GREY, &[full()]);
            sync(b, &shell);
            assert!(acked(&commit_log(b, &rec), serial));
        })
        .unwrap();
    }

    /// A bare ack is ready (OWED) while the pacer is starved, and content is not.
    #[test]
    fn bare_ack_is_ready_while_starved() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "kwin", "manual");
            rec.control(b, r#"{"cmd":"mode","hold_buffers":2}"#);
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            for _ in 0..3 {
                draw(&mut shell, id, &[full()]);
                present(b, &rec);
                until(&mut shell, "the frame callback", |s| !waiting(s, id));
            }
            assert!(shell.present_begin(id, 200, 100).is_err());
            while shell.next_event().unwrap().is_some() {}
            let serial = reconfigure(b, &mut shell, &rec, id, "");
            assert_eq!(bits(&mut shell, id), NHSHELL_READY_OWED);
            shell.present_bare(id).unwrap();
            sync(b, &shell);
            assert!(
                acked(&commit_log(b, &rec), serial),
                "{}",
                commit_log(b, &rec)
            );
        })
        .unwrap();
    }

    /// Asking `window_ready` takes the draw: with nothing presented, the next callbacks post no `FRAME_READY`.
    #[test]
    fn ready_clears_dirty() {
        saman::entry(|b| {
            let rec = Recorder::start_clock(b, "sway", "manual");
            let mut shell = rec.open(b);
            let id = window(&mut shell);
            draw(&mut shell, id, &[full()]);
            while shell.next_event().unwrap().is_some() {}
            shell.window_dirty(id).unwrap();
            present(b, &rec);
            wait_for(&mut shell, |e| e.kind() == Kind::FrameReady);
            assert_ne!(bits(&mut shell, id) & NHSHELL_READY_CONTENT, 0);
            // the host decided on "nothing": a second ask finds nothing, and no record follows
            assert_eq!(bits(&mut shell, id), 0);
            // every callback the recorder sent is handled
            sync(b, &shell);
            assert!(
                collect(&mut shell, 0)
                    .iter()
                    .all(|e| e.kind() != Kind::FrameReady)
            );
        })
        .unwrap();
    }
}
