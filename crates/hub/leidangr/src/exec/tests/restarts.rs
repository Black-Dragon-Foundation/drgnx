//! What a runner that just opened holds of the jobs of before, and a stop that comes right then.

use super::*;

/// The first whole set that the hub is told is read as soon as the runner is open: it holds the jobs of before.
#[test]
fn the_live_set_holds_the_jobs_that_a_restart_puts_back() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let first = tokio::runtime::Runtime::new().unwrap();
        let (last, id) = first.block_on(async {
            let r = plain(b, d.path(), 0);
            let id = r.start(agents(d.path(), "sleep 60")).await.unwrap();
            (r, id)
        });
        last.shutdown_queue(b);
        first.shutdown_background();
        saman::block_on_current(async move {
            let r = plain(b, d.path(), 0);
            let ids: Vec<String> = r
                .live()
                .all()
                .into_values()
                .flatten()
                .map(|j| j.id)
                .collect();
            assert_eq!(ids, std::slice::from_ref(&id));
            r.stop(&id).await.unwrap();
        });
    })
    .unwrap();
}

/// A stop right after the start ends at once: it does not wait out the bound of a question that the restore holds.
#[test]
fn a_stop_right_after_the_start_is_not_held_by_the_restore() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let r = open_with(b, d.path(), hooks());
            stund::real::timeout(Duration::from_secs(20), r.prepare_stop())
                .await
                .expect("the stop");
        });
    })
    .unwrap();
}
