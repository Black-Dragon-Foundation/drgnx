//! T0 tests of the recorder's timing additions: held-buffer writes, commit times, regions, the 120 Hz clock.
mod common;
use common::Env;
use serde_json::{json, Value};
use std::os::unix::fs::FileExt;
use std::time::Duration;
use stund::Instant;
use wayland_client::protocol::{wl_compositor::WlCompositor, wl_surface::WlSurface};
use wayland_client::Proxy;
use wayland_protocols::wp::presentation_time::client::wp_presentation::WpPresentation;

/// Show a fresh 16 x 16 buffer on `s`; returns the file behind it.
fn show(env: &mut Env, s: &WlSurface) -> std::sync::Arc<std::fs::File> {
    let b = env.buffer(16, 16);
    let path = env.pool_file();
    s.attach(Some(&b), 0, 0);
    s.damage_buffer(0, 0, 16, 16);
    s.commit();
    env.roundtrip();
    path
}

fn scribble(f: &std::fs::File) {
    f.write_all_at(&[0xff; 64], 0).unwrap();
}

fn writes(b: &saman::Blocking, env: &Env) -> Vec<Value> {
    let r = env
        .rec
        .control(b, json!({"cmd": "held_buffer_writes", "since": 0}));
    assert_eq!(r["ok"], true, "{r}");
    r["writes"].as_array().unwrap().clone()
}

#[test]
fn held_buffer_write_is_logged() {
    saman::entry(|b| {
        let mut env = Env::new(b, "sway", &[]);
        let s = env.surface();
        let a = show(&mut env, &s);
        scribble(&a); // A is attached, not released
        show(&mut env, &s); // B replaces A: A's release finds the change
        let w = writes(b, &env);
        assert_eq!(w.len(), 1, "{w:?}");
        assert_eq!(w[0]["attached_seq"], 1);
        assert_eq!(w[0]["released_seq"], 2);
        assert_eq!(w[0]["surface"], s.id().protocol_id());
    })
    .unwrap();
}

#[test]
fn release_then_write_is_not_logged() {
    saman::entry(|b| {
        let mut env = Env::new(b, "sway", &[]);
        let s = env.surface();
        let a = show(&mut env, &s);
        show(&mut env, &s); // A is released, unchanged
        scribble(&a); // the client owns A again
        show(&mut env, &s);
        assert!(writes(b, &env).is_empty());
    })
    .unwrap();
}

#[test]
fn a_held_buffer_is_checked_when_it_leaves_the_queue() {
    saman::entry(|b| {
        let mut env = Env::new(b, "kwin", &["--clock", "manual"]);
        let s = env.surface();
        let a = show(&mut env, &s);
        show(&mut env, &s); // A is replaced but held
        scribble(&a);
        assert!(writes(b, &env).is_empty());
        env.rec.control(b, json!({"cmd": "release"}));
        assert_eq!(writes(b, &env).len(), 1);
    })
    .unwrap();
}

#[test]
fn commit_has_a_timestamp() {
    saman::entry(|b| {
        let mut env = Env::new(b, "sway", &[]);
        let s = env.surface();
        show(&mut env, &s);
        stund::sleep_blocking(Duration::from_millis(5));
        show(&mut env, &s);
        let c = env.rec.commits(b);
        let (t0, t1) = (
            c[0]["t_ns"].as_u64().unwrap(),
            c[1]["t_ns"].as_u64().unwrap(),
        );
        assert!(t0 > 0 && t1 >= t0 + 5_000_000, "{t0} {t1}");
    })
    .unwrap();
}

#[test]
fn opaque_and_input_regions_logged() {
    saman::entry(|b| {
        let mut env = Env::new(b, "sway", &[]);
        let compositor: WlCompositor = env.bind("wl_compositor", 6);
        let (s, plain) = (env.surface(), env.surface());
        let opaque = compositor.create_region(&env.qh, ());
        opaque.add(0, 0, 10, 8);
        let input = compositor.create_region(&env.qh, ());
        s.set_opaque_region(Some(&opaque));
        s.set_input_region(Some(&input));
        show(&mut env, &s);
        show(&mut env, &plain);
        let c = env.rec.commits(b);
        assert_eq!(c[0]["opaque"], json!([[0, 0, 10, 8]]));
        assert_eq!(c[0]["input"], json!([]));
        assert_eq!(c[1]["opaque"], Value::Null);
        assert_eq!(c[1]["input"], Value::Null);
    })
    .unwrap();
}

#[test]
fn refresh_120_paces_callbacks() {
    saman::entry(|b2| {
        let mut env = Env::new(b2, "sway", &["--refresh-mhz", "120000"]);
        let presentation: WpPresentation = env.bind("wp_presentation", 2);
        let s = env.surface();
        let b = env.buffer(16, 16);
        s.attach(Some(&b), 0, 0);
        for n in 1..=10 {
            s.frame(&env.qh, ());
            presentation.feedback(&s, &env.qh, ());
            s.damage_buffer(0, 0, 16, 16);
            s.commit();
            let end = Instant::now() + Duration::from_secs(2);
            while env.client.frames < n || env.client.presented.len() < n as usize {
                env.roundtrip();
                assert!(Instant::now() < end, "callback {n} never came");
                stund::sleep_blocking(Duration::from_micros(300));
            }
        }
        // the compositor's own presentation times are the vblanks of its refresh grid: each is a whole number of periods
        // of 1/120 s (8_333_333 ns) after the one before, however late the recorder's or the client's wake-ups ran (a
        // slow client may miss a vblank, so the count of periods is not fixed, but it is never a fraction of one)
        const PERIOD: u128 = 8_333_333;
        let stamps = &env.client.presented;
        for pair in stamps.windows(2) {
            let gap = (pair[1] - pair[0]).as_nanos();
            let periods = (gap + PERIOD / 2) / PERIOD;
            assert!(
                periods >= 1 && gap.abs_diff(periods * PERIOD) <= 1_000 * periods,
                "{gap} ns after the one before is not whole periods of {PERIOD} ns"
            );
        }
    })
    .unwrap();
}
