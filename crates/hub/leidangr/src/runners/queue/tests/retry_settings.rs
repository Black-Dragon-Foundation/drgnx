//! The strikes that bench a runner are the setting `jobs.sizing.strikes-to-bench` (two by default): the user's table, and
//! the runner's own key over it. test-pattern: [D] pure, the queue fed by hand.

use super::*;

/// How many strikes of kind `infra: sync` on runner r1 bench it, under the `jobs.sizing` table TABLE.
fn strikes_until_benched(b: &saman::Blocking, table: Value) -> u32 {
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = test_queue(b, dir.path(), None, true);
    add(&q, "r1", 600);
    hello(&q, "r1", true, 100);
    ready(&q, "r1", 8000, &[], &[], 100);
    q.read_sizing(Arc::new(move || table.clone()));
    let sync = forseti::Verdict::Infra(crate::runners::health::SYNC.into());
    for n in 1..=8u32 {
        let (v, at) = (sync.clone(), 1000 * u64::from(n));
        q.core(move |st| Queue::strike_of(st, "r1", &v, at));
        let state = q.runner_on_owner("r1").unwrap().state;
        if matches!(
            state,
            runstav::methods::runners::RunnerStatus::Benched { .. }
        ) {
            return n;
        }
    }
    panic!("never benched");
}

// [D] pure: the strikes that bench a runner follow `strikes-to-bench`, and a machine's own key wins over the user's
#[test]
fn a_changed_strikes_to_bench_changes_how_many_strikes_bench_a_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            assert_eq!(strikes_until_benched(b, json!({})), 2, "the default");
            assert_eq!(strikes_until_benched(b, json!({"strikes-to-bench": 4})), 4);
            assert_eq!(
                strikes_until_benched(
                    b,
                    json!({"strikes-to-bench": 4, "machine": {"r1": {"strikes-to-bench": 1}}})
                ),
                1
            );
        })
    })
    .unwrap();
}
