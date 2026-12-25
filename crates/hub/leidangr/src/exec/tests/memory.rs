//! What the jobs service holds for a store of many ended jobs (2026-12-25: a real store of 7,468 jobs gave 1.5 GB of
//! RssAnon and swap at its peak). The figures are of this test's own process: nextest runs a test in a process of its own.

use super::*;
use serde_json::json;
use std::sync::{Arc, Weak};

/// The ended jobs of the generated store: what `jobs.ended-days` keeps of a busy week.
const JOBS: usize = 7500;
/// How much more the process may hold at rest, and at its peak, than before it opened the store. The store keeps each
/// job once (about 450 MiB for these, measured 2026-12-25: 452 at rest, 545 at the peak); one more copy of them breaks
/// the bound. With the copies of before it was 1,670 at rest and 1,834 at the peak.
const REST_MIB: u64 = 550;
const PEAK_MIB: u64 = 700;
/// How much more the process may hold after the store is closed and the allocator has given its free pages back.
const CLOSED_MIB: u64 = 100;

/// A field of this process's `/proc/self/status`, in MiB.
fn status_mib(b: &saman::Blocking, field: &str) -> u64 {
    let path = format!("/proc/{}/status", std::process::id());
    let text =
        eitri::read_string(b, Path::new(&path), eitri::SMALL_FILE).expect("this process's status");
    let line = text.lines().find(|l| l.starts_with(field)).expect(field);
    let kib: u64 = line
        .split_whitespace()
        .nth(1)
        .and_then(|n| n.parse().ok())
        .expect(field);
    kib / 1024
}

/// What the process holds now: resident and swapped, both.
fn held_mib(b: &saman::Blocking) -> u64 {
    status_mib(b, "RssAnon:") + status_mib(b, "VmSwap:")
}

/// Fills the store beside EXEC with [`JOBS`] copies of its ended job ID, each about 14 KB as the hub's jobs are (a
/// command and a start of many short words), with the folder its record is in.
fn fill(b: &saman::Blocking, exec: &Path, id: &str) {
    let words = json!(vec!["--a-flag-of-20-bytes"; 300]).to_string();
    let store = crate::runners::job::store::file_beside(exec);
    let c = urdr::open_scratch(&store).unwrap();
    c.execute(
        "with recursive n(i) as (select 1 union all select i + 1 from n where i < ?1) \
         insert into job(id, phase, ended_at, due_at, rev, body) \
         select j.id || '-' || n.i, j.phase, j.ended_at, null, j.rev, \
         json_set(j.body, '$.id', j.id || '-' || n.i, '$.spec.command', json(?2), '$.pending.argv', json(?2)) \
         from job j, n where j.id = ?3",
        (JOBS as i64, &words, id),
    )
    .unwrap();
    let record = eitri::read_string(b, &exec.join(id).join(RECORDED), eitri::SMALL_FILE).unwrap();
    for i in 1..=JOBS {
        let dir = exec.join(format!("{id}-{i}"));
        eitri::fs::create_dir_all(b, &dir).unwrap();
        let file = dir.join(RECORDED);
        eitri::create_new(b, &file, 0o600).unwrap();
        eitri::write_in_place(b, &file, record.as_bytes()).unwrap();
    }
}

#[test]
fn many_ended_jobs_stay_within_their_memory() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let exec = d.path().join("exec");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let id = rt.block_on(async {
            let r = open(b, d.path());
            let id = r
                .start(spec(Starter::User, d.path(), "true", Duration::from_secs(60)))
                .await
                .unwrap();
            ended(&r, &id).await;
            r.stop_tasks().await;
            blocking(b, move |b| r.shutdown_queue(b));
            id
        });
        let at = exec.clone();
        on_thread(b, move |b| fill(b, &at, &id));
        let before = held_mib(b);
        let (rest, open_trimmed, peak, held) = rt.block_on(async {
            let r = open(b, d.path());
            // the reads of a start and of a running service: the restore, the live set the hub follows, the lists
            assert!(r.list(None, true).await.unwrap().is_empty());
            r.live().all();
            assert!(r.list(None, true).await.unwrap().is_empty());
            let rest = held_mib(b).saturating_sub(before);
            let peak = status_mib(b, "VmHWM:").saturating_sub(before);
            // how much of it the allocator holds with nothing in it, while the store is still open
            // SAFETY: it only gives the allocator's free pages back.
            unsafe { libc::malloc_trim(0) };
            let open_trimmed = held_mib(b).saturating_sub(before);
            // one ended job, its queue and its runner: after the stop and the drop nothing may hold any of them
            let inner = r.inner.get().unwrap();
            let held = (
                Arc::downgrade(inner.queue.read_jobs().last().unwrap()),
                Arc::downgrade(&inner.queue),
                Arc::downgrade(inner),
            );
            r.stop_tasks().await;
            blocking(b, move |b| r.shutdown_queue(b));
            (rest, open_trimmed, peak, held)
        });
        // SAFETY: it only gives the allocator's free pages back.
        unsafe { libc::malloc_trim(0) };
        let trimmed = held_mib(b).saturating_sub(before);
        let counts = |held: &(Weak<_>, Weak<_>, Weak<_>)| {
            format!(
                "job {}, queue {}, runner {}",
                held.0.strong_count(),
                held.1.strong_count(),
                held.2.strong_count()
            )
        };
        let stopped = counts(&held);
        let left = held.0.strong_count();
        // DIAGNOSIS (not to be kept): does the holder end by itself, and how long does that take?
        let (waited, tasks) = rt.block_on(async {
            let from = stund::real::instant();
            let tasks = tokio::runtime::Handle::current().metrics().num_alive_tasks();
            while held.0.strong_count() > 0 && from.elapsed() < Duration::from_secs(90) {
                crate::clock::sleep(Duration::from_millis(50)).await;
            }
            (from.elapsed(), tasks)
        });
        // SAFETY: it only gives the allocator's free pages back.
        unsafe { libc::malloc_trim(0) };
        let waited_mib = held_mib(b).saturating_sub(before);
        let after_wait = counts(&held);
        drop(rt);
        assert_eq!(
            left, 0,
            "a job is held after the stop and the drop; holders: {stopped}; after {waited:?} with {tasks} tasks alive: \
             {after_wait}, {waited_mib} MiB; without the runtime: {}; {trimmed} MiB over {before} after the stop and a trim",
            counts(&held)
        );
        let figures = format!(
            "MiB over {before} before the open: {rest} at rest, {open_trimmed} after a trim with the store open, {peak} at \
             the peak, {trimmed} after the stop and a trim"
        );
        assert!(
            rest <= REST_MIB && peak <= PEAK_MIB && trimmed <= CLOSED_MIB,
            "{figures}"
        );
    })
    .unwrap();
}
