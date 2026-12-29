//! What the jobs service holds for a store of many ended jobs (2026-12-25: a real store of 7,468 jobs gave 1.5 GB of
//! RssAnon and swap at its peak). The figures are of this test's own process: nextest runs a test in a process of its own.

use super::*;
use serde_json::json;
use std::sync::Arc;

/// The ended jobs of the generated store: what `jobs.ended-days` keeps of a busy week.
const JOBS: usize = 7500;
/// How much more the process may hold at rest, and at its peak, than before it opened the store. An ended job is kept as
/// its facts and its packed record: about 20 MiB at rest and 116 MiB at the peak for these (measured 2026-12-25; with
/// each record whole it was 291 and 383).
const REST_MIB: u64 = 40;
const PEAK_MIB: u64 = 200;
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

/// Fills the store beside EXEC with [`JOBS`] copies of its ended job ID, each about 17 KB as the hub's jobs are (a
/// command and a start of many short words, and a list of artifacts that no other job has), with the folder its record
/// is in.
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
    c.execute("begin", ()).unwrap();
    for i in 1..=JOBS {
        let uses: Vec<_> = (0..20)
            .map(|a| {
                json!({"name": format!("job{i}-art{a}"), "kind": "image", "use_": "image",
                    "key": format!("{i:032x}{a:032x}")})
            })
            .collect();
        c.execute(
            "update job set body = json_set(body, '$.spec.artifacts', json(?1)) where id = ?2",
            (json!(uses).to_string(), format!("{id}-{i}")),
        )
        .unwrap();
    }
    c.execute("commit", ()).unwrap();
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
        let filled = id.clone();
        on_thread(b, move |b| fill(b, &at, &filled));
        let before = held_mib(b);
        let (rest, open_trimmed, peak, held, times) = rt.block_on(async {
            // the restart: the store of them all is opened and its queue restored, to the first answer
            let t = crate::clock::real_now();
            let r = open(b, d.path());
            // the reads of a start and of a running service: the restore, the live set the hub follows, the lists
            assert!(r.list(None, true).await.unwrap().is_empty());
            let restart = t.elapsed();
            r.live().all();
            assert!(r.list(None, true).await.unwrap().is_empty());
            let rest = held_mib(b).saturating_sub(before);
            let peak = status_mib(b, "VmHWM:").saturating_sub(before);
            // how much of it the allocator holds with nothing in it, while the store is still open
            // SAFETY: it only gives the allocator's free pages back.
            unsafe { libc::malloc_trim(0) };
            let open_trimmed = held_mib(b).saturating_sub(before);
            // one ended job, its queue and its runner: after the stop and the drop nothing may hold any of them
            // how long `jobs`, `jobs why` of an ended job and the list of all take
            let inner = r.inner.get().unwrap();
            let one = format!("{id}-{JOBS}");
            let t = crate::clock::real_now();
            r.list(None, true).await.unwrap();
            let jobs = t.elapsed();
            let t = crate::clock::real_now();
            inner.queue.why(&one).await.unwrap();
            inner.queue.wait_lines(&one, 0).await.unwrap();
            assert!(inner.end(&one).await.unwrap().is_some());
            let why = t.elapsed();
            let t = crate::clock::real_now();
            assert!(!r.list(None, false).await.unwrap().is_empty());
            let all = t.elapsed();
            // what `exec/list` reads: the first page
            let first = runstav::page::Page {
                limit: 50,
                after: None,
            };
            let t = crate::clock::real_now();
            let (rows, _) = r.list_page(None, false, &first, "t").await.unwrap();
            assert_eq!(rows.len(), 50);
            let page = t.elapsed();
            let times = format!(
                "restart {restart:?}, jobs {jobs:?}, jobs why {why:?}, list of all {all:?}, its first page {page:?}"
            );
            let held = (
                Arc::downgrade(inner.queue.read_jobs().last().unwrap()),
                Arc::downgrade(&inner.queue),
                Arc::downgrade(inner),
            );
            r.stop_tasks().await;
            blocking(b, move |b| r.shutdown_queue(b));
            (rest, open_trimmed, peak, held, times)
        });
        // SAFETY: it only gives the allocator's free pages back.
        unsafe { libc::malloc_trim(0) };
        let trimmed = held_mib(b).saturating_sub(before);
        assert_eq!(
            (held.0.strong_count(), held.1.strong_count(), held.2.strong_count()),
            (0, 0, 0),
            "a job, the queue or the runner is held after the stop and the drop ({trimmed} MiB over {before} after a trim)"
        );
        let figures = format!(
            "MiB over {before} before the open: {rest} at rest, {open_trimmed} after a trim with the store open, {peak} at \
             the peak, {trimmed} after the stop and a trim; {times}"
        );
        assert!(
            rest <= REST_MIB && peak <= PEAK_MIB && trimmed <= CLOSED_MIB,
            "{figures}"
        );
    })
    .unwrap();
}
