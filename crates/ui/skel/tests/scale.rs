//! T1 tests of outputs and scale against nh-recorder.
//! The harness is `common/mod.rs`.

#![cfg(target_os = "linux")]

mod common;

use common::*;
use skel::api::ShellBackend;
use skel::event::{Kind, Record, ShellEvent};

mod scale {
    use super::*;
    use kvardi::Px;

    fn is_scale(id: u64, v: u32) -> impl Fn(&Record) -> bool {
        move |e| matches!(e.event, ShellEvent::Scale(s) if e.window == id && s.scale120 == v)
    }

    /// A window made on an output at 1.25, where `wl_output.scale` and `preferred_buffer_scale` round up to 2, takes the
    /// fractional scale alone: no `SCALE` of the integer hint comes before it.  (A child frame given that hint first
    /// opened its fonts at 2 and then at 1.25 again, and lost a size asked for in between.)
    #[test]
    fn new_window_on_a_fractional_output_never_takes_the_integer_hint() {
        saman::entry(|b2| {
            use skel::api::{NHSHELL_ACK_CONTENT, WindowDesc};
            let rec = Recorder::start(b2, "sway");
            let mut shell = rec.open(b2);
            assert!(
                rec.control(b2, r#"{"cmd":"scale","value120":150}"#)
                    .contains("\"ok\":true")
            );
            // every scale each window is given, from its making on, kept while waiting for something; a deadline bounds a
            // failure only
            type Seen = std::collections::BTreeMap<u64, Vec<u32>>;
            fn pump(
                shell: &mut skel::wayland::WaylandShell,
                seen: &mut Seen,
                done: &dyn Fn(&Seen, Option<&Record>) -> bool,
            ) -> Option<Record> {
                let deadline = stund::Instant::now() + std::time::Duration::from_secs(10);
                while !done(seen, None) {
                    while let Some(e) = shell.next_event().unwrap() {
                        if let ShellEvent::Scale(s) = e.event {
                            seen.entry(e.window).or_default().push(s.scale120);
                        }
                        if done(seen, Some(&e)) {
                            return Some(e);
                        }
                    }
                    assert!(stund::Instant::now() < deadline, "never came: {seen:?}");
                    readable_within(shell.wake_fd(), 50);
                }
                None
            }
            let mut seen = Seen::new();
            let id = shell
                .window_new(&WindowDesc {
                    w: 200,
                    h: 100,
                    title: "t".into(),
                    app_id: "nidhogg.test".into(),
                    flags: 0,
                })
                .unwrap();
            let ev = pump(&mut shell, &mut seen, &|_, e| {
                e.is_some_and(|e| e.kind() == Kind::Configure && e.window == id)
            })
            .unwrap();
            shell
                .ack_configure(id, configure_of(&ev).serial, NHSHELL_ACK_CONTENT)
                .unwrap();
            // the window maps with its first buffer
            let b = shell.present_begin(id, 250, 125).unwrap();
            // SAFETY: the buffer is `stride * h` writable bytes.
            unsafe { std::ptr::write_bytes(b.pixels, 0x80, (b.stride * b.h) as usize) };
            shell
                .present_commit(
                    id,
                    &[glitnir::geom::Rect::new(Px(0), Px(0), Px(250), Px(125))],
                )
                .unwrap();
            shell.flush().unwrap();
            pump(&mut shell, &mut seen, &|seen, _| {
                seen.get(&id).is_some_and(|v| v.contains(&150))
            });
            // every record the recorder's answers so far brought is in
            shell
                .reader_roundtrip(b2, std::time::Duration::from_secs(10))
                .unwrap();
            while let Some(e) = shell.next_event().unwrap() {
                if let ShellEvent::Scale(s) = e.event {
                    seen.entry(e.window).or_default().push(s.scale120);
                }
            }
            assert_eq!(
                seen.get(&id).map(Vec::as_slice),
                Some(&[150][..]),
                "the window's: {seen:?}"
            );
        })
        .unwrap();
    }

    #[test]
    fn fractional_event_reaches_window() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            let id = shell.surface_new().unwrap();
            shell.scale_attach(id).unwrap();
            shell.flush().unwrap();
            assert_eq!(shell.window_scale(id).unwrap(), 120);
            assert!(
                rec.control(b, r#"{"cmd":"scale","value120":150}"#)
                    .contains("\"ok\":true")
            );
            wait_for(&mut shell, is_scale(id, 150));
            assert_eq!(shell.window_scale(id).unwrap(), 150);
        })
        .unwrap();
    }

    /// The fractional scale is the surface's scale where the compositor has it: the integer buffer scale that comes
    /// with it (rounded up, and to a new surface first) posts no scale of its own (a child frame made at 1.25 heard 2
    /// for a moment, re-opened its fonts and grew).
    #[test]
    fn a_new_surface_hears_only_its_fractional_scale() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            assert!(
                rec.control(b, r#"{"cmd":"scale","value120":150}"#)
                    .contains("\"ok\":true")
            );
            let id = shell.surface_new().unwrap();
            shell.scale_attach(id).unwrap();
            shell.flush().unwrap();
            let deadline = stund::Instant::now() + std::time::Duration::from_secs(5);
            let mut seen = Vec::new();
            while !seen.contains(&150) {
                assert!(stund::Instant::now() < deadline, "no scale 150: {seen:?}");
                while let Some(e) = shell.next_event().unwrap() {
                    if let ShellEvent::Scale(s) = e.event
                        && e.window == id
                    {
                        seen.push(s.scale120);
                    }
                }
                readable_within(shell.wake_fd(), 50);
            }
            assert_eq!(seen, vec![150]);
            assert_eq!(shell.window_scale(id).unwrap(), 150);
        })
        .unwrap();
    }

    #[test]
    fn fallback_to_buffer_scale_without_fractional() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "no-fractional");
            let mut shell = rec.open(b);
            assert_eq!(shell.caps().fractional_scale, 0);
            let id = shell.surface_new().unwrap();
            shell.scale_attach(id).unwrap();
            shell.flush().unwrap();
            assert!(
                rec.control(b, r#"{"cmd":"scale","value120":240}"#)
                    .contains("\"ok\":true")
            );
            wait_for(&mut shell, is_scale(id, 240));
            assert_eq!(shell.window_scale(id).unwrap(), 240);
        })
        .unwrap();
    }

    #[test]
    fn outputs_listed_with_names() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            let ev = wait_for(&mut shell, |e| e.kind() == Kind::OutputAdd);
            let o = output_of(&ev);
            let name = std::ffi::CStr::from_bytes_until_nul(&o.name).unwrap();
            assert_eq!(name.to_str().unwrap(), "nh-0");
            assert_eq!((o.w, o.h, o.scale120), (1920, 1080, 120));
        })
        .unwrap();
    }
}

mod monitors {
    use super::*;

    fn out_id(ev: &Record) -> u64 {
        output_of(ev).id
    }

    #[test]
    fn scale_change_is_one_change_record() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            wait_for(&mut shell, |e| e.kind() == Kind::OutputAdd);
            assert!(
                rec.control(b, r#"{"cmd":"scale","value120":240}"#)
                    .contains("\"ok\":true")
            );
            let ev = wait_for(&mut shell, |e| e.kind() == Kind::OutputChange);
            assert_eq!(output_of(&ev).scale120, 240);
        })
        .unwrap();
    }

    #[test]
    fn scale_enter_and_leave_name_the_output() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            let add = wait_for(&mut shell, |e| e.kind() == Kind::OutputAdd);
            let first = out_id(&add);
            let id = shell.surface_new().unwrap();
            shell.scale_attach(id).unwrap();
            shell.flush().unwrap();
            let cmd = |op: &str| {
                format!(r#"{{"cmd":"output","op":"{op}","name":"nh-0","surface":{id}}}"#)
            };
            assert!(rec.control_ok(b, &cmd("enter")).contains("\"ok\":true"));
            let ev = wait_for(&mut shell, |e| e.kind() == Kind::EnterOutput);
            assert_eq!((ev.window, out_id(&ev)), (id, first));
            assert!(rec.control_ok(b, &cmd("leave")).contains("\"ok\":true"));
            let ev = wait_for(&mut shell, |e| e.kind() == Kind::LeaveOutput);
            assert_eq!((ev.window, out_id(&ev)), (id, first));
        })
        .unwrap();
    }
}

mod monitors_added {
    use super::*;

    #[test]
    fn scale_added_output_is_one_add_record() {
        saman::entry(|b| {
            let rec = Recorder::start(b, "sway");
            let mut shell = rec.open(b);
            wait_for(&mut shell, |e| e.kind() == Kind::OutputAdd);
            rec.control_ok(
                b,
                r#"{"cmd":"output","op":"add","name":"nh-1","size":[800,600],"scale120":240}"#,
            );
            // outputs that come and go are the host's to dispatch (the main queue).  Each round answers the requests of
            // the one before: the global, the bind, the output's own events and what they ask for are all in by the last.
            let mut evs = Vec::new();
            for _ in 0..4 {
                sync(b, &shell);
                shell.dispatch_main().unwrap();
                while let Some(ev) = shell.next_event().unwrap() {
                    evs.push(ev);
                }
            }
            let mut kinds = Vec::new();
            kinds.extend(
                evs.iter()
                    .map(|e| e.kind())
                    .filter(|&k| k == Kind::OutputAdd || k == Kind::OutputChange),
            );
            assert_eq!(kinds, vec![Kind::OutputAdd], "{kinds:?}");
        })
        .unwrap();
    }
}
