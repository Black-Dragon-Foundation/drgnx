//! Recorded keys, phase 2: the key facts of a runner, as its probe tells them and as the hub keeps them.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them.

use super::*;
use sleipnir::proto::Facts;

fn facts(pairs: &[(&str, &str)]) -> Facts {
    Facts {
        key_facts: pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        ..Facts::default()
    }
}

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    facts(pairs).key_facts
}

fn probe(facts: Option<Facts>) -> Frame {
    Frame::ProbeResult {
        facts,
        missing: vec![],
        limits: None,
        features: vec![],
        mem_available_mib: 8192,
    }
}

/// What the hub holds of runner RUNNER's key facts.
fn held(q: &Queue, runner: &str) -> Option<BTreeMap<String, String>> {
    let name = runner.to_string();
    q.core(move |st| st.runners.get(&name).and_then(|r| r.key_facts.clone()))
}

/// Runner NAME of trust TRUST and architecture ARCH, linked, with the key facts PAIRS from its probe.
fn runner(q: &Arc<Queue>, name: &str, trust: RunnerTrust, arch: &str, pairs: &[(&str, &str)]) {
    prove(q, name);
    q.add_runner_on_owner(
        RemoteRunner {
            trust,
            arch: arch.into(),
            ..remote(name, 600)
        },
        Session::start(name, idle(), q.route(), q.link_events()),
    );
    hello(q, name, true, 100);
    frame(q, name, probe(Some(facts(pairs))), 101);
}

// [D] pure: each probe-result replaces the key facts whole: a fact that the second probe lacks is gone
#[test]
fn a_probe_result_replaces_the_key_facts_whole() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, true);
        add(&q, "r1", 600);
        hello(&q, "r1", true, 100);
        assert_eq!(held(&q, "r1"), None, "before its first probe");
        frame(
            &q,
            "r1",
            probe(Some(facts(&[("kernel", "7.3"), ("gpu", "a")]))),
            101,
        );
        assert_eq!(
            held(&q, "r1"),
            Some(map(&[("kernel", "7.3"), ("gpu", "a")]))
        );
        frame(&q, "r1", probe(Some(facts(&[("kernel", "7.4")]))), 102);
        assert_eq!(held(&q, "r1"), Some(map(&[("kernel", "7.4")])));
    })
    .unwrap();
}

// [D] pure: a probe that has no facts, or that read none, makes the key facts unknown: no lookup is made on a guess
#[test]
fn a_probe_without_facts_makes_the_key_facts_unknown() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, true);
        add(&q, "r1", 600);
        hello(&q, "r1", true, 100);
        frame(&q, "r1", probe(Some(facts(&[("kernel", "7.3")]))), 101);
        assert!(held(&q, "r1").is_some());
        frame(&q, "r1", probe(None), 102);
        assert_eq!(held(&q, "r1"), None, "no facts at all");
        frame(&q, "r1", probe(Some(facts(&[("kernel", "7.3")]))), 103);
        frame(&q, "r1", probe(Some(facts(&[]))), 104);
        assert_eq!(held(&q, "r1"), None, "facts with none read");
    })
    .unwrap();
}

// [D] pure: the user's own runners of the architecture give each distinct value once; a runner of another
// architecture and a shared runner never count
#[test]
fn key_facts_of_gives_each_value_once_and_only_own_runners_of_the_arch() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, true);
        let a = [("kernel", "7.3"), ("gpu", "a")];
        runner(&q, "r1", RunnerTrust::Mine, "x86_64", &a);
        runner(&q, "r2", RunnerTrust::Mine, "x86_64", &a);
        runner(&q, "r3", RunnerTrust::Mine, "aarch64", &[("kernel", "7.3")]);
        runner(
            &q,
            "r4",
            RunnerTrust::Shared,
            "x86_64",
            &[("kernel", "9.9")],
        );
        assert_eq!(
            q.core(|st| Queue::key_facts_of(st, "x86_64")),
            vec![map(&a)]
        );
        assert_eq!(
            q.core(|st| Queue::key_facts_of(st, "aarch64")),
            vec![map(&[("kernel", "7.3")])]
        );
        runner(&q, "r5", RunnerTrust::Mine, "x86_64", &[("kernel", "7.4")]);
        assert_eq!(
            q.core(|st| Queue::key_facts_of(st, "x86_64")),
            vec![map(&a), map(&[("kernel", "7.4")])],
            "sorted"
        );
    })
    .unwrap();
}
