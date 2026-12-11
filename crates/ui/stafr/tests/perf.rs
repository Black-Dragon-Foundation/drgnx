//! The text stack's timing rows (K-perf). They are `#[ignore]`: they run on a quiet desktop in the manager's timing batch
//! (`docs/develop/testing.md`), never in a gate.
//! test-pattern: time one call with the real clock and hold it to the bar.

use kvardi::Scale;
use stafr::{FontSettings, Fonts, LineCache, Role, shape};
use std::time::Duration;

/// F's result and how long it took.
fn took<R>(f: impl FnOnce() -> R) -> (R, Duration) {
    let t = stund::Instant::now();
    let r = f();
    (r, t.elapsed())
}

#[test]
#[ignore = "timing: a quiet desktop"]
fn discovery_cold_under_20ms() {
    saman::entry(|b| {
        let s = Scale::default();
        let (first, d) = took(|| {
            let f = Fonts::open(&FontSettings::default()).unwrap();
            // the first line of text: the UI font's list is asked and its face opened
            shape(b, &f, Role::Ui, "Explorer", None, &s)
        });
        assert!(!first.glyphs.is_empty());
        assert!(d < Duration::from_millis(20), "{d:?}");
    })
    .unwrap();
}

#[test]
#[ignore = "timing: a quiet desktop"]
fn shaping_10k_glyphs_cold_under_4ms_cached_under_1ms() {
    saman::entry(|b| {
        let s = Scale::default();
        let f = Fonts::open(&FontSettings::default()).unwrap();
        // the faces are open and the lists made: this row times shaping
        let warm = shape(b, &f, Role::Code, "warm up", None, &s);
        assert!(!warm.glyphs.is_empty());
        let line = "fn shape(text: &str) -> Vec<Glyph> { text.chars().map(glyph).collect() }  ";
        let text = line.repeat(10_000 / line.chars().count() + 1);
        let mut cache = LineCache::new(8);
        let (cold_run, cold) = took(|| cache.get(b, &f, Role::Code, &text, None, &s));
        let (cached_run, cached) = took(|| cache.get(b, &f, Role::Code, &text, None, &s));
        assert!(std::sync::Arc::ptr_eq(&cold_run, &cached_run));
        assert!(cold < Duration::from_millis(4), "cold {cold:?}");
        assert!(cached < Duration::from_millis(1), "cached {cached:?}");
    })
    .unwrap();
}
