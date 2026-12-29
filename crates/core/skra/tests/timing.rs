//! The timing tests of the log (real time is what they measure): append p99, a journal that never waits on a stalled
//! reader (Review Focus 2), and the log's overhead on opening a 100 MB document (Review Focus 1). The stalled-reader
//! test runs in the gate; the bars marked `K-perf` run on the perf island.
//!
//! test-pattern: timing (real time on purpose; files in the sandbox's temp HOME).

use crate::scene;

use skra::{DocId, Event, EventId, Journal, JournalPos, Op, Record, Segment, Version, WriterId};

fn ev(seq: u64, text: &str) -> Event {
    Event {
        id: EventId {
            writer: WriterId([9; 16]),
            seq,
        },
        parents: Version::default(),
        task: None,
        time_ms: seq,
        op: Op::Insert {
            doc: DocId(1),
            pos: seq as usize,
            text: text.to_string(),
        },
    }
}

fn dir(b: &saman::Blocking, sb: &raun::Sandbox, name: &str) -> std::path::PathBuf {
    let d = sb.home().join(name);
    eitri::fs::create_dir_all(b, &d).expect("a folder in the sandbox");
    d
}

fn p99(mut us: Vec<f64>) -> f64 {
    us.sort_by(f64::total_cmp);
    us[us.len() * 99 / 100]
}

#[test]
#[ignore = "K-perf: a timing bar"]
fn append_p99_under_50us() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let d = dir(b, &sb, "perf");
        let seg = Segment::open(b, &d, "a.seg").expect("open");
        let mut us = Vec::new();
        for i in 0..20_000 {
            let t = stund::real::Instant::now();
            seg.append(&Record::Event(ev(i, "a typed character")))
                .expect("append");
            us.push(t.elapsed().as_secs_f64() * 1e6);
            if i % 1_000 == 999 {
                seg.sync(b).expect("sync");
            }
        }
        let p = p99(us);
        assert!(p < 50.0, "append p99 is {p} us");
    })
    .unwrap();
}

#[test]
#[ignore = "K-perf: a timing bar"]
fn append_p99_under_50us_with_a_stalled_reader() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = dir(b, &sb, "perf-reader");
        let j = Journal::open(b, &root, DocId(1)).expect("open");
        let seg_path = root.join(format!("{:016x}", 1)).join("0000.seg");
        // a reader that holds the file open and reads nothing
        let held = eitri::open_read(b, &seg_path).expect("the reader's handle");
        let mut us = Vec::with_capacity(20_000);
        for i in 0..20_000 {
            let t = stund::real::Instant::now();
            j.append(b, &ev(i, "a typed character")).expect("append");
            us.push(t.elapsed().as_secs_f64() * 1e6);
            if i % 1_000 == 999 {
                j.sync(b).expect("sync");
            }
        }
        let p = p99(us);
        assert!(p < 50.0, "append p99 is {p} us with a stalled reader");
        drop(held);
    })
    .unwrap();
}

#[test]
fn append_never_waits_on_a_stalled_reader() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let root = dir(b, &sb, "journals");
        let j = Journal::open(b, &root, DocId(1)).expect("open");
        let seg_path = root.join(format!("{:016x}", 1)).join("0000.seg");
        // a reader that holds the file open and reads nothing
        let held = eitri::open_read(b, &seg_path).expect("the reader's handle");
        let mut us = Vec::with_capacity(10_000);
        for i in 0..10_000 {
            let t = stund::real::Instant::now();
            j.append(b, &ev(i, "x")).expect("append");
            us.push(t.elapsed().as_secs_f64() * 1e6);
            if i % 1_000 == 999 {
                j.sync(b).expect("sync");
            }
        }
        j.sync(b).expect("sync");
        // A stall bound, not a speed bar: this row runs in the gate, beside every other test, and a wait for a reader
        // that reads nothing does not end. The speed of an append is `append_p99_under_50us`, on the perf island.
        let p = p99(us);
        assert!(p < 250_000.0, "append p99 is {p} us with a stalled reader");
        let (events, pos) =
            Journal::read_from(b, &root, DocId(1), JournalPos::default()).expect("read");
        assert_eq!(events.len(), 10_000, "a later read gets every event");
        assert_eq!(pos, j.pos());
        drop(held);
    })
    .unwrap();
}

#[test]
#[ignore = "K-perf: a timing bar"]
fn history_open_overhead_within_10ms_every_rep() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let d = dir(b, &sb, "scene");
        let s = scene::prepare(b, &d, 100 << 20, 200_000).expect("the scene");
        let t0 = stund::real::Instant::now();
        let now = move || t0.elapsed().as_secs_f64();
        let mut diffs = Vec::new();
        for rep in 0..5 {
            let (plain, logged) = scene::rep(b, &s, rep, &now).expect("a rep");
            diffs.push(logged - plain);
        }
        let worst = diffs.iter().copied().fold(f64::MIN, f64::max);
        let mut metrics = std::collections::BTreeMap::new();
        metrics.insert("overhead_max_s".to_string(), worst);
        let report = vag::Report {
            name: "history_open_overhead".into(),
            commit: stig::var("DRGNX_COMMIT").unwrap_or_else(|| "unknown".into()),
            machine: stig::var("DRGNX_MACHINE").unwrap_or_else(|| "unknown".into()),
            metrics,
        };
        report
            .write_json(b, "target/vag/history_open_overhead.json")
            .expect("the report");
        assert!(
            worst <= 0.010,
            "the open costs {worst} s more than a plain one: {diffs:?}"
        );
    })
    .unwrap();
}
