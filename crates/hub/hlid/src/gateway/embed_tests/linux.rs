//! The embedder's perf row, whose CPU figure is the Linux kernel's count for one thread (`RUSAGE_THREAD`).

use super::*;

/// The perf row `embed-idle-dead-provider`: the hub's embedder over 10 virtual minutes with the only provider (a TEI
/// that refuses, through the gateway) down costs under its budget of one percent of one core's CPU.
#[test]
fn embed_idle_dead_provider() {
    use std::time::Duration;
    use stund::Instant;
    const MIN: Duration = Duration::from_secs(60);
    saman::block_on_current(async move {
        // the budget the Lisp era kept in test/perf/budgets.eld (gone with it)
        let pct: f64 = 1.0;
        let dir = tempfile::tempdir().unwrap();
        // a port that is down, held for the whole row: no other test's socket can be given it
        let down = eitri::socket::refused_port().unwrap();
        let port = down.port();
        let (_gate, e, tree) = tei(dir.path(), port).await;
        let db = super::super::kit_tests::coord(dir.path().join("work.db")).await;
        for i in 0..300 {
            put(
                &db,
                &format!("task:e{i:03}"),
                None,
                &format!("text {i:03}"),
                json!({}),
            )
            .await;
        }
        let deny = allow_all(dir.path()).await;
        let t0 = Instant::ORIGIN;
        let mut d = Driver::new(t0);
        let span = MIN * 10;
        let cpu = || {
            let mut r = std::mem::MaybeUninit::<libc::rusage>::uninit();
            // SAFETY: getrusage fills the struct it is given
            unsafe { libc::getrusage(libc::RUSAGE_THREAD, r.as_mut_ptr()) };
            // SAFETY: filled above
            let r = unsafe { r.assume_init() };
            let us = |t: libc::timeval| t.tv_sec as f64 * 1e6 + t.tv_usec as f64;
            Duration::from_micros((us(r.ru_utime) + us(r.ru_stime)) as u64)
        };
        let before = cpu();
        let mut now = t0;
        while now <= t0 + span {
            if d.next_in(now, &deny) == Some(Duration::ZERO) {
                d.step(&db, &[&e], &deny, 0, now).await;
            }
            now += Duration::from_secs(2);
        }
        let used = cpu() - before;
        assert!(!d.chain().any_answering(), "the provider is down");
        let share = used.as_secs_f64() / span.as_secs_f64() * 100.0;
        assert!(
            share < pct,
            "embed-idle-dead-provider: {share:.3} % of one core over 10 virtual minutes (budget {pct} %)"
        );
        tree.stop(&saman::Cancel::new()).await;
    })
}
