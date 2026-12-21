//! The pool is the one writer of cgroup properties, and a job's memory limit is a fixed guard (allocator design, 5.4).
//!
//! test-pattern: [D] `serve` driven by hand over the fake platform, which records every property the pool set and the
//! limits each job started with.

use super::*;

/// The machine's ceiling, MiB, as the hello said it.
fn ceiling_of_hello(out: &Out) -> u64 {
    out.take()
        .into_iter()
        .find_map(|f| match f {
            Frame::HelloOk { ceiling_mib, .. } => Some(ceiling_mib),
            _ => None,
        })
        .expect("a hello-ok")
}

/// The value of property KEY in PROPS.
fn value<'a>(props: &'a [(String, String)], key: &str) -> Option<&'a str> {
    props
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// [D] (F1) A job whose memory is nearly all page cache (`current` at 95 % of its limit) never changes its limit: after
/// the start, a hundred looks write no cgroup property at all.
#[test]
fn a_job_full_of_page_cache_never_changes_its_cap() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        let ceiling = ceiling_of_hello(&out);
        assert!(ceiling > 0, "the machine's ceiling is told");
        offer_and_start(b, &mut s, &out, &super::tests_spec());
        saman::lock(&calls).used_mib = Some(ceiling / 100 * 95);
        s.ready(b);
        let after_start = saman::lock(&calls).props.len();
        for _ in 0..100 {
            s.ready(b);
        }
        let props = saman::lock(&calls).props.clone();
        assert_eq!(
            props.len(),
            after_start,
            "a look wrote a cgroup property: {:?}",
            &props[after_start..]
        );
    })
    .unwrap();
}

/// [D] (F2) A job's `MemoryMax` is the ceiling less the runaway margin at its start and no write changes it after: the
/// only memory limit the pool writes is the work slice's, once, at the hello.
#[test]
fn no_cap_lower_exists() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        let ceiling = ceiling_of_hello(&out);
        offer_and_start(b, &mut s, &out, &super::tests_spec());
        for used in [10, 4000, 10] {
            saman::lock(&calls).used_mib = Some(used);
            s.ready(b);
        }
        let c = saman::lock(&calls);
        assert_eq!(c.start_limits.len(), 1);
        assert_eq!(
            value(&c.start_limits[0].1, "MemoryMax"),
            Some(format!("{}M", ceiling - 256).as_str()),
            "the job's limit is the ceiling less the runaway margin"
        );
        let memory_writes: Vec<_> = c
            .props
            .iter()
            .filter(|(_, p)| p.iter().any(|(k, _)| k == "MemoryMax"))
            .collect();
        assert_eq!(
            memory_writes.len(),
            1,
            "only the work slice's limit, once: {memory_writes:?}"
        );
        assert_eq!(memory_writes[0].0, "Work");
        assert_eq!(
            value(&memory_writes[0].1, "MemoryMax"),
            Some(format!("{ceiling}M").as_str())
        );
    })
    .unwrap();
}

/// [D] (F4; L3 of the 2026-12-21 utilization audit) No slice gets a memory protection: the runner's slices set
/// `MemoryLow` 0 (they clear one an old unit left), and no slice sets any other `…Low` value.
#[test]
fn no_slice_sets_memory_low() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        offer_and_start(b, &mut s, &out, &super::tests_spec());
        s.ready(b);
        let c = saman::lock(&calls);
        let all: Vec<&(String, String)> = c
            .props
            .iter()
            .flat_map(|(_, p)| p.iter())
            .chain(c.start_limits.iter().flat_map(|(_, p)| p.iter()))
            .collect();
        assert!(all.len() >= 4, "the writes were recorded: {all:?}");
        assert!(
            all.iter()
                .all(|(k, v)| !k.to_lowercase().contains("low") || (k == "MemoryLow" && v == "0")),
            "{all:?}"
        );
    })
    .unwrap();
}
