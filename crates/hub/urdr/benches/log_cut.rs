//! What an interactive write waits for while the write-ahead log of its store is cut (`src/sync.rs`): background work
//! writes 1 MiB rows, so the log reaches its limit again and again; four questions and small interactive writes go on. Once
//! with commits that do not wait for the disk and once with commits that do. The disk is what it measures, so `TMPDIR`
//! names a folder on it; both rounds write about 1 GB. Ignored in normal runs:
//! `cargo test -p urdr --bench log_cut --release -- --ignored --nocapture`.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use stund::Instant;
use urdr::schema::Commit;
use urdr::{Handle, Mode, Schema, Store, StoreSpec};

/// How many MiB the background work writes: the log's limit is 64 MiB.
const MIB: usize = 256;

const DDL: &str = "create table big(x blob); create table small(k integer primary key, v blob)";

static FAST: Schema = Schema::once("fast.db", || DDL.into());
static DURABLE: Schema = Schema {
    commit: Some(Commit::Durable),
    ..Schema::once("durable.db", || DDL.into())
};

async fn log_size(file: &Path) -> u64 {
    let log = file.with_extension("db-wal");
    saman::spawn_blocking("urdr-bench-size", move |b| {
        eitri::fs::metadata(b, &log).map_or(0, |m| m.len())
    })
    .await
    .unwrap()
}

async fn small_write(h: &Handle, key: usize) -> Duration {
    let key = i64::try_from(key % 100).unwrap();
    let start = Instant::now();
    h.write(move |c| {
        Ok(c.execute(
            "insert or replace into small values (?1, zeroblob(400))",
            [key],
        )?)
    })
    .await
    .unwrap();
    start.elapsed()
}

/// The middle, the 99th of 100 and the longest of TIMES, in ms.
fn told(times: &mut [Duration]) -> String {
    times.sort_unstable();
    if times.is_empty() {
        return "none".into();
    }
    let ms = |i: usize| times[i].as_secs_f64() * 1e3;
    let last = times.len() - 1;
    format!(
        "{} writes, middle {:.1} ms, 99 % under {:.1} ms, longest {:.1} ms",
        times.len(),
        ms(last / 2),
        ms(last * 99 / 100),
        ms(last)
    )
}

async fn round(schema: &'static Schema) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(schema.file);
    let spec = StoreSpec {
        path: file.clone(),
        mode: Mode::ReadWrite { file_mode: 0o600 },
        schema: Some(schema),
    };
    let (store, h) = saman::spawn_blocking("urdr-bench-open", move |b| Store::spawn(b, spec))
        .await
        .unwrap()
        .unwrap();
    let ended = Arc::new(AtomicBool::new(false));
    let work = {
        let (h, ended) = (h.background(), ended.clone());
        saman::spawn("urdr-bench-work", async move {
            for _ in 0..MIB {
                h.write(|c| Ok(c.execute("insert into big values (zeroblob(1048576))", [])?))
                    .await
                    .unwrap();
            }
            ended.store(true, Ordering::SeqCst);
        })
    };
    // always some question reads, each with a snapshot of its own time
    let questions: Vec<_> = (0..4)
        .map(|_| {
            let (h, ended) = (h.clone(), ended.clone());
            saman::spawn("urdr-bench-ask", async move {
                while !ended.load(Ordering::SeqCst) {
                    h.read(|c| {
                        Ok(c.query_row(
                            "with recursive n(i) as (select 1 union all select i + 1 from n where i < 100000)
                             select count(*) + (select count(*) from small) from n",
                            [],
                            |r| r.get::<_, i64>(0),
                        )?)
                    })
                    .await
                    .unwrap();
                }
            })
        })
        .collect();
    let (mut at_cut, mut other, mut largest, mut n) = (Vec::new(), Vec::new(), 0, 0);
    let mut before = 0;
    while !ended.load(Ordering::SeqCst) {
        let took = small_write(&h, n).await;
        n += 1;
        let after = log_size(&file).await;
        // the log became smaller: this write, or the time just before it, held the cut
        if after < before {
            at_cut.push(took);
        } else {
            other.push(took);
        }
        largest = largest.max(after);
        before = after;
    }
    work.await.unwrap();
    for q in questions {
        q.await.unwrap();
    }
    annall::cli_out(&format!(
        "{:?}: the log had {} MiB at most\n  at a cut: {}\n  else: {}",
        schema.commit(),
        largest >> 20,
        told(&mut at_cut),
        told(&mut other)
    ))
    .unwrap();
    saman::spawn_blocking("urdr-bench-shutdown", move |_b| store.shutdown())
        .await
        .unwrap();
}

#[test]
#[ignore]
fn interactive_writes_while_the_log_is_cut() {
    saman::block_on_current(async {
        round(&FAST).await;
        round(&DURABLE).await;
    });
}
