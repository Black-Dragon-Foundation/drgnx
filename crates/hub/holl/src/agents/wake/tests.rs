use super::*;
use crate::front::Front;
use leidangr::exec::ends::wake_text;
use runstav::methods::exec::{ExecDone, ExecStatus, ExecSummary};

fn done(status: ExecStatus, exit: Option<i32>, failing: &[&str]) -> ExecDone {
    ExecDone {
        id: "x1".into(),
        session: Some("s1".into()),
        status,
        exit,
        summary: ExecSummary {
            exit,
            failing: failing.iter().map(|s| s.to_string()).collect(),
            lines: vec!["1 test failed".into()],
            log: "/state/exec/x1/log".into(),
        },
    }
}

#[test]
fn the_wake_names_the_job_its_end_and_where_the_log_is() {
    let t = wake_text(&done(ExecStatus::Done, Some(101), &["a::b"]));
    assert!(t.starts_with("[job x1 finished — exit 101]"), "{t}");
    assert!(t.contains("failing: a::b"), "{t}");
    assert!(
        t.contains("1 test failed") && t.contains("/state/exec/x1/log"),
        "{t}"
    );
    assert!(wake_text(&done(ExecStatus::TimedOut, None, &[])).contains("timed out"));
    assert!(wake_text(&done(ExecStatus::Stopped, None, &[])).contains("stopped"));
    assert!(
        wake_text(&done(ExecStatus::Done, None, &[]))
            .starts_with("[job x1 finished — exit unknown]")
    );
}

#[test]
fn the_wake_key_and_the_clock() {
    assert_eq!(wake_key("x1"), "wake:x1");
    let t = skuld::host_now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    assert!((now() - t).abs() < 60.0);
}

/// [`front_in`] from async code: one blocking hop.
async fn front(dir: &std::path::Path, db: bool) -> (Front, Option<urdr::Store>) {
    let dir = dir.to_owned();
    crate::clock::blocking(move |b| front_in(b, &dir, db))
        .await
        .unwrap()
}

/// A front whose `runtime.db` (the wake rows) is open, and no jobs.
fn front_in(b: &saman::Blocking, dir: &std::path::Path, db: bool) -> (Front, Option<urdr::Store>) {
    let f = Front::new(
        runstav::proof::Cap::generate().unwrap(),
        dir.join("hub-x.sock"),
        crate::store::WorkDb::spawn(dir.join("work.db")).unwrap(),
        norn::store::CoordDb::spawn(b, dir.join("work.db")),
    );
    f.in_process_jobs
        .store(true, std::sync::atomic::Ordering::Relaxed);
    if !db {
        return (f, None);
    }
    let (store, handle) = crate::runtime_db::open(b, dir).unwrap();
    f.core.agents.open_store(handle);
    (f, Some(store))
}

/// The jobs whose wakes are on file.
async fn rows(f: &Front) -> Vec<String> {
    write(f, |c| {
        let mut q = c.prepare("select job from wake order by job")?;
        Ok(q.query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?)
    })
    .await
    .unwrap()
}

#[test]
fn a_wake_is_kept_once_and_only_with_a_store() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let (none, _) = front(d.path(), false).await;
        assert!(write(&none, |_| Ok(1)).await.is_none());
        record(&none, &done(ExecStatus::Done, Some(0), &[])).await;

        let d = tempfile::tempdir().unwrap();
        let (f, _store) = front(d.path(), true).await;
        assert_eq!(write(&f, |_| Ok(7)).await, Some(7));
        // a job that no session started has no wake
        let mut other = done(ExecStatus::Done, Some(0), &[]);
        other.session = None;
        record(&f, &other).await;
        assert!(rows(&f).await.is_empty());
        let d1 = done(ExecStatus::Done, Some(0), &[]);
        record(&f, &d1).await;
        record(&f, &d1).await;
        assert_eq!(rows(&f).await, ["x1"]);
        f.end_now().await;
        none.end_now().await;
    })
}

#[test]
fn a_wake_with_no_session_yet_stays_on_file() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let (f, _store) = front(d.path(), true).await;
        let d1 = done(ExecStatus::Done, Some(0), &[]);
        record(&f, &d1).await;
        deliver(&f, &d1).await;
        assert_eq!(rows(&f).await, ["x1"]);
        f.end_now().await;
    })
}

#[test]
fn recovery_drops_the_wakes_of_jobs_that_are_gone() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let (f, _store) = front(d.path(), true).await;
        record(&f, &done(ExecStatus::Done, Some(0), &[])).await;
        assert_eq!(rows(&f).await.len(), 1);
        recover(&f).await;
        assert!(rows(&f).await.is_empty());
        f.end_now().await;
    })
}
