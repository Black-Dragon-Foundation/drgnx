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

// [D] pure: a project's table that does not decode is ignored alone: the count the user lowered stays lowered (it never
// falls back to the default, which is higher), and a table that decodes still lowers it
#[test]
fn a_project_table_that_does_not_decode_keeps_the_users_counts() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let user = json!({"infra-setup-max": 1, "machine": {"r1": {"stall-max": 0}}});
            q.read_sizing(Arc::new(move || user.clone()));
            let of = |project: Value| {
                q.core(move |st| {
                    let project = crate::runners::sizing_table::ProjectSizing::of(&project);
                    let s = st.settings_of("r1", Some(&project));
                    (s.infra_setup_max, s.stall_max)
                })
            };
            assert_eq!(of(json!({"no-such-key": 1})), (1, 0), "an unknown key");
            assert_eq!(of(json!({"stall-max": "many"})), (1, 0), "a wrong value");
            assert_eq!(of(json!({"infra-setup-max": 0})), (0, 0), "lowered: taken");
        })
    })
    .unwrap();
}

// [D] pure: no context of the job rules holds a retry count that no setting gave: a job the store does not hold, the
// clock's and a restart's contexts all read the settings (this machine's), never a default of their own
#[test]
fn every_job_rule_context_reads_the_retry_counts_from_the_settings() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let user = json!({"infra-setup-max": 7, "stall-max": 6});
            q.read_sizing(Arc::new(move || user.clone()));
            let got = q.core(|st| {
                let (a, b) = (st.ctx_local(1000), st.ctx_for(1000, "no-such-job"));
                (
                    (a.infra_setup_max, a.stall_max),
                    (b.infra_setup_max, b.stall_max),
                )
            });
            assert_eq!(got, ((7, 6), (7, 6)));
        })
    })
    .unwrap();
}
