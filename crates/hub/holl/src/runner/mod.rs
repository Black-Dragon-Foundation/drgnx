//! Plan runs: in `stjorn::runner` (docs/develop/hub.md, "Crates of the hub"). The tests that build a hub front stay
//! here, with the `effects`, `huddle` and `predict` re-exports that keep theirs.

pub use stjorn::runner::*;

pub mod effects;
pub mod huddle;
pub mod predict;

#[cfg(test)]
mod price_tests {
    use super::*;
    use norn::read::jobs::Job;
    use norn::write::jobs::NewJob;
    use runstav::methods::timeline::BudgetScope;
    use runstav::types::{Bounded, Id};
    use serde_json::{Value, json};

    /// Pure (D).
    #[test]
    fn a_held_gates_card_offers_a_waiver_and_telling_the_agent() {
        let names = |v: Value| -> Vec<String> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|p| p[0].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            names(card_actions("gate", &json!({"key": "gates", "tip": "T"}))),
            vec!["merge", "retry", "waive", "drop"]
        );
    }

    /// Pure (D).
    #[test]
    fn plan_id_does_not_double_the_prefix() {
        let job = |plan: Option<&str>| Job {
            id: "JOB".into(),
            title: None,
            plan: plan.map(str::to_string),
            repo: None,
            status: None,
            created: None,
            data: None,
        };
        assert_eq!(plan_id(&job(Some("plan:ab-1"))), "plan:ab-1");
        assert_eq!(plan_id(&job(Some("/p/x.md"))), "plan:/p/x.md");
        assert_eq!(plan_id(&job(None)), "plan:JOB");
        // the budget: the plan document, across runs, and the run apart
        assert_eq!(
            plan_scope(&job(Some("/p/x.md"))),
            Some(BudgetScope::Plan(Bounded("plan:/p/x.md".into())))
        );
        assert_eq!(plan_scope(&job(None)), None);
        assert_eq!(
            run_scope(&job(None)),
            BudgetScope::Run(Id::new("JOB").unwrap())
        );
    }

    use runstav::methods::forecast::{CostRange, Forecast, Range};
    use runstav::methods::matrix::{Limit, Unit};

    fn range(p50: f64, p90: f64) -> Range {
        Range { p50, p90 }
    }

    /// A forecast of 40M to 130M tokens in 2 h 10 to 4 h, costing the amounts COST (unit, p50, p90).
    fn forecast(cost: &[(Unit, f64, f64)], unpriced: &[&str]) -> Forecast {
        Forecast {
            tasks: Vec::new(),
            tokens: range(40.0e6, 130.0e6),
            active_secs: range(3600.0, 7200.0),
            wall_secs: range(7800.0, 14400.0),
            cost: cost
                .iter()
                .map(|&(unit, p50, p90)| CostRange {
                    unit,
                    p50,
                    p90,
                    estimate: unit == Unit::UsdEst,
                })
                .collect(),
            unpriced: unpriced.iter().map(|s| (*s).to_owned()).collect(),
            wake: None,
            manager: None,
            pace: Vec::new(),
            warnings: Vec::new(),
            prices_as_of: "2026-11-01".into(),
            made_at: 0.0,
            baseline: None,
        }
    }

    /// Pure (D).
    #[test]
    fn the_card_shows_the_range_not_zero() {
        let f = forecast(&[(Unit::UsdEst, 12.4, 41.2)], &[]);
        assert_eq!(
            card_title(3, &f),
            "3 tasks, about 12–41 USD (estimate), 40M–130M tokens, 2 h 10–4 h: approve to start"
        );
    }

    /// Pure (D).
    #[test]
    fn an_unpriced_profile_shows_tokens_and_never_zero() {
        let f = forecast(&[], &["local"]);
        let title = card_title(3, &f);
        assert_eq!(
            title,
            "3 tasks, 40M–130M tokens, 2 h 10–4 h, unpriced: approve to start"
        );
        assert!(!title.contains("0.00"));
    }

    /// Pure (D).
    #[test]
    fn some_unpriced_is_said() {
        let f = forecast(&[(Unit::Usd, 1.5, 4.0)], &["local"]);
        let title = card_title(1, &f);
        assert!(
            title.starts_with("1 task, about 1.50–4.00 USD (some unpriced), "),
            "{title}"
        );
    }

    /// Pure (D): `usd`, `unit`, `tokens` and `unpriced` keep their keys and types for the frozen reader.
    #[test]
    fn the_estimate_keeps_its_keys() {
        let f = forecast(&[(Unit::UsdEst, 12.4, 41.2)], &["x"]);
        let e = estimate_of(Some(&f), 3);
        assert!(e["usd"].is_number());
        assert_eq!(e["unit"], "usd-est");
        assert_eq!(e["tokens"], 40_000_000);
        assert_eq!(e["unpriced"], json!(["x"]));
        assert_eq!(e["forecast"]["wall_secs"]["p50"], 7800.0);
        // no forecast: the prior's tokens, a null forecast, never a zero price
        let none = estimate_of(None, 2);
        assert!(none["forecast"].is_null());
        assert!(none["tokens"].as_u64().unwrap() > 0);
    }

    /// Pure (D): a dollar limit on a plan with a subscription profile binds the estimate too (and is joint).
    #[test]
    fn a_dollar_limit_on_a_subscription_plan_is_joint() {
        let usd = Limit {
            amount: 20.0,
            unit: Unit::Usd,
        };
        let (limits, joint) = joint_limits(vec![usd], true);
        assert!(joint);
        assert_eq!(
            limits,
            [
                usd,
                Limit {
                    amount: 20.0,
                    unit: Unit::UsdEst
                }
            ]
        );
    }

    /// Pure (D): a gateway-only plan keeps its one limit, and a limit-share is never turned into dollars.
    #[test]
    fn a_gateway_only_plan_keeps_its_limits_as_given() {
        let usd = Limit {
            amount: 20.0,
            unit: Unit::Usd,
        };
        let share = Limit {
            amount: 0.15,
            unit: Unit::LimitShare,
        };
        assert_eq!(joint_limits(vec![usd], false), (vec![usd], false));
        // a share alone, even on a subscription plan: no dollar limit, no joint pair
        assert_eq!(joint_limits(vec![share], true), (vec![share], false));
    }

    /// Pure (D): a p90 over the budget is a warning, never a refusal.
    #[test]
    fn p90_over_budget_warns_and_does_not_block() {
        let f = forecast(&[(Unit::UsdEst, 12.0, 41.0)], &[]);
        let w = budget_warnings(&f, Some(20.0));
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("41") && w[0].contains("20"), "{}", w[0]);
        assert!(budget_warnings(&f, Some(50.0)).is_empty());
        assert!(budget_warnings(&f, None).is_empty());
    }

    /// Pure (D): a mixed plan's budget binds the measured and the estimated dollars together, so its warning reads
    /// their sum: $15 of each at p90 is over $20.
    #[test]
    fn a_mixed_plans_p90_is_warned_on_the_sum() {
        let f = forecast(&[(Unit::Usd, 5.0, 15.0), (Unit::UsdEst, 5.0, 15.0)], &[]);
        let w = budget_warnings(&f, Some(20.0));
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(
            w[0].contains("30") && w[0].contains("estimate") && w[0].contains("20"),
            "{}",
            w[0]
        );
        assert!(budget_warnings(&f, Some(31.0)).is_empty());
    }

    /// Pure (D): a cheap task's cost under a cent reads "<0.01", never "0.00", and a cost of nothing is left off.
    #[test]
    fn a_cost_under_a_cent_is_never_zero() {
        let f = forecast(&[(Unit::Usd, 0.002, 0.004)], &[]);
        let title = card_title(1, &f);
        assert!(title.starts_with("1 task, about <0.01 USD, "), "{title}");
        let f = forecast(&[(Unit::Usd, 0.002, 0.02)], &[]);
        assert!(card_title(1, &f).contains("about <0.01–0.02 USD"));
        let free = forecast(&[(Unit::Usd, 0.0, 0.0)], &[]);
        assert!(
            !card_title(1, &free).contains("0.00"),
            "{}",
            card_title(1, &free)
        );
        for title in [card_title(1, &f), card_title(2, &forecast(&[], &["x"]))] {
            assert!(!title.contains("0.00"), "{title}");
        }
    }

    fn made(job: &str, task: &str, p50: f64) -> norn::forecast::sample::Made {
        norn::forecast::sample::Made {
            job: job.into(),
            task: task.into(),
            made_at: 1.0,
            role: Some("implement".into()),
            profile: Some("claude".into()),
            model: None,
            tokens_p50: p50,
            tokens_p90: p50 * 2.0,
            secs_p50: 1.0,
            secs_p90: 2.0,
            cost_p50: None,
            cost_p90: None,
            cost_unit: None,
            basis: "no history: prior".into(),
            n: 0,
            start_p50: 0.0,
            start_p90: 0.0,
            finish_p50: 1.0,
            finish_p90: 2.0,
        }
    }

    fn new_job(id: &str) -> NewJob {
        NewJob {
            id: id.into(),
            title: "t".into(),
            plan: None,
            repo: None,
            tasks: vec![],
            data: None,
        }
    }

    use super::graph_plan_tests::front;

    /// Pure (D): a temp store.  One forecast row per task and one for the plan are written with the job.
    #[test]
    fn every_forecast_made_is_recorded() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            let rows = vec![
                made("J", "J#1", 10.0),
                made("J", "J#2", 20.0),
                made("J", "J", 30.0),
            ];
            f.writer
                .write(&user(), "coord/job-create", move |tx| {
                    create_with_forecast(tx, new_job("J"), &rows, 1.0)
                })
                .await
                .unwrap();
            let n = f
                .writer
                .db
                .read(|c| {
                    Ok(c.query_row(
                        "select count(*) from forecast_made where job = 'J'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )?)
                })
                .await
                .unwrap();
            assert_eq!(n, 3);
            f.end_now().await;
        })
    }

    /// Pure (D): when the forecast rows do not write, the job is not made either.
    #[test]
    fn the_job_and_its_forecast_are_one_write() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            f.writer
                .write(&user(), "coord/job-create", |tx| {
                    create_with_forecast(tx, new_job("K"), &[], 1.0)
                })
                .await
                .unwrap();
            // a NaN is stored as NULL, which the not-null column refuses
            let bad = vec![made("J", "J#1", f64::NAN)];
            let got = f
                .writer
                .write(&user(), "coord/job-create", move |tx| {
                    create_with_forecast(tx, new_job("J"), &bad, 1.0)
                })
                .await;
            assert!(got.is_err());
            assert!(load(&f, "J", false).await.unwrap().is_none());
            f.end_now().await;
        })
    }
}

/// What a graph plan's tasks name (their role, profile, model and body) reaching the proposal.
#[cfg(test)]
pub(crate) mod graph_plan_tests {
    use super::*;
    use crate::front::Front;
    use crate::store::WorkDb;
    use norn::read::jobs as read_jobs;
    use runstav::methods::agents::ById;
    use runstav::methods::jobs::{JobSummary, ProposeParams, WithLimits};
    use runstav::methods::matrix::{Limit, Unit};
    use runstav::proof::Cap;
    use runstav::wire::Error;
    use serde_json::{Map, Value, json};
    use std::path::Path;

    pub(crate) fn front_in(b: &saman::Blocking, dir: &Path) -> Front {
        Front::new(
            Cap::generate().unwrap(),
            dir.join("hub-x.sock"),
            WorkDb::spawn(dir.join("work.db")).unwrap(),
            norn::store::CoordDb::spawn(b, dir.join("work.db")),
        )
    }

    /// [`front_in`] from async code: one blocking hop (the stores open).
    pub(crate) async fn front(dir: &Path) -> Front {
        let dir = dir.to_owned();
        let f = crate::clock::blocking(move |b| front_in(b, &dir))
            .await
            .unwrap();
        f.start_owners();
        f
    }

    /// The coordination store on PATH, opened from async code: one blocking hop (the store opens its file).
    pub(crate) async fn coord(path: std::path::PathBuf) -> norn::store::CoordDb {
        crate::clock::blocking(move |b| norn::store::CoordDb::spawn(b, path))
            .await
            .unwrap()
    }

    /// The user's profiles: PROFILES, an object of name → plist as JSON.
    pub(crate) async fn set_profiles(f: &Front, profiles: Value) {
        f.settings
            .set_overrides(
                None,
                vec![crate::settings::overrides::Override {
                    name: "agents.profiles".into(),
                    value: profiles,
                    source: "test".into(),
                }],
            )
            .await
            .unwrap();
    }

    /// A graph plan of TASKS proposed by the user for REPO: the job's id and data.
    pub(crate) async fn proposed(
        f: &Front,
        repo: &Path,
        tasks: Value,
    ) -> (String, Map<String, Value>) {
        let w = effects::plans_write(
            f,
            &user(),
            serde_json::from_value(json!({"title": "P", "tasks": tasks})).unwrap(),
        )
        .await
        .unwrap();
        let p: ProposeParams =
            serde_json::from_value(json!({"plan": w.plan, "repo": repo.to_string_lossy()}))
                .unwrap();
        let s = propose(f, &user(), p).await.unwrap();
        let l = load(f, &s.id, false).await.unwrap().unwrap();
        (s.id, data_of(&l.job))
    }

    /// Pure (D): a temp store.  A plan that names no pack carries the one drgnx ships in its proposal, and its
    /// approval records it as the job's `rule_pack`, which the gates read from then on.
    #[test]
    fn the_approved_proposals_pack_is_the_jobs() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            let (id, data) = proposed(
                &f,
                dir.path(),
                json!([{"number": "1", "title": "a", "body": "x"}]),
            )
            .await;
            assert_eq!(data["pack"]["name"], json!("drgnx-default"));
            let jid = id.clone();
            let read = |f: &Front| {
                let jid = jid.clone();
                let db = f.writer.db.clone();
                async move {
                    db.read(move |c| norn::read::evidence::pack_of_job(c, &jid))
                        .await
                        .unwrap()
                }
            };
            assert_eq!(read(&f).await, None, "nothing before the approval");
            approve_job(&f, &user(), &id, None).await.unwrap();
            assert_eq!(read(&f).await, Some(crate::orch::policy::default_pack()));
            f.end_now().await;
        })
    }

    /// Pure (D): a temp store.  A plan under a pack with `:models` and `:procedures`: the procedures' text is read
    /// beside the pack and frozen in the proposal; a task runs on its role's (and its paths') first profile; a plan
    /// line's `**Profile:**` narrows that, and one outside the role's profiles is refused.
    #[test]
    fn the_pack_routes_roles_and_carries_its_procedures() {
        saman::Executor::new(2).unwrap().block_on(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        set_profiles(
            &f,
            json!({"sonnet": {"command": ["claude-agent-acp"]}, "opus": {"command": ["claude-agent-acp"]}}),
        )
        .await;
        eitri::fs::create_dir_async(dir.path().join("procedures")).await.unwrap();
        eitri::fs::write_async(
            dir.path().join("procedures/red-first.md"),
            "Write the failing test first.\n",
        ).await
        .unwrap();
        eitri::fs::write_async(
            dir.path().join("pack.toml"),
            "name = \"t\"\nversion = 1\n\
             rules = [{ id = \"red-first\", kind = \"enforced\", doc = \"d\" }]\n\
             models = [\n  { role = \"implement\", profiles = [\"sonnet\", \"opus\"] },\n  \
             { role = \"implement\", paths = [\"runtime/*\"], profiles = [\"opus\"] },\n]\n\
             procedures = [{ name = \"red-first\", path = \"procedures/red-first.md\", roles = [\"implement\"] }]\n",
        ).await
        .unwrap();
        let plan = |profile: &str| {
            format!(
                "# P\n\n**Pack:** pack.toml\n\n### Task 1: a\n\nTouch `wb/a.el`.\n\n### Task 2: b\n\nTouch \
                 `runtime/x.rs`.\n{profile}\n"
            )
        };
        let propose_file = |text: String| {
            let f = &f;
            let dir = dir.path().to_owned();
            async move {
                let file = dir.join("plan.md");
                eitri::fs::write_async(&file, text).await.unwrap();
                let p: ProposeParams = serde_json::from_value(
                    json!({"plan": file.to_string_lossy(), "repo": dir.to_string_lossy()}),
                )
                .unwrap();
                propose(f, &user(), p).await
            }
        };
        let refused = propose_file(plan("\n**Profile:** sonnet")).await;
        let why = refused.expect_err("refused").message;
        assert!(why.contains("task 2") && why.contains("sonnet"), "{why}");
        let s = propose_file(plan("")).await.unwrap();
        let l = load(&f, &s.id, false).await.unwrap().unwrap();
        let data = data_of(&l.job);
        assert_eq!(
            data["pack"]["procedures"][0]["text"],
            json!("Write the failing test first.\n")
        );
        assert_eq!(data["routes"]["implement"], json!("sonnet"));
        let task = |n: i64| {
            l.tasks
                .iter()
                .find(|t| t.row.id == format!("{}#{n}", s.id))
                .unwrap()
        };
        assert_eq!(profile_of(&f, &data, task(1)), "sonnet");
        assert_eq!(profile_of(&f, &data, task(2)), "opus");
    f.end_now().await;
})
    }

    /// Pure (D): a temp store.  A task's named profile is the job's reassignment for it, which `profile_of` answers.
    #[test]
    fn a_proposed_task_runs_on_its_named_profile() {
        saman::Executor::new(2).unwrap().block_on(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        set_profiles(&f, json!({"opus": {"command": ["claude-agent-acp"]}})).await;
        let (id, data) = proposed(
            &f,
            dir.path(),
            json!([{"number": "1", "title": "a", "body": "x"},
                   {"number": "2", "title": "b", "role": "review", "profile": "opus", "blocks": ["1"], "body": "y"}]),
        )
        .await;
        assert_eq!(
            data_for(&data, "profiles", &format!("{id}#2")),
            Some(&json!("opus"))
        );
        assert_eq!(data_for(&data, "profiles", &format!("{id}#1")), None);
        let l = load(&f, &id, false).await.unwrap().unwrap();
        let t2 = l
            .tasks
            .iter()
            .find(|t| t.row.id == format!("{id}#2"))
            .unwrap();
        assert_eq!(t2.row.role.as_deref(), Some("review"));
        assert_eq!(profile_of(&f, &data, t2), "opus");
    f.end_now().await;
})
    }

    /// Pure (D): a temp store.  A model beside a profile is not what runs: the profile does, and the proposal says
    /// the model was ignored.
    #[test]
    fn a_task_with_model_and_profile_runs_on_the_profile() {
        saman::Executor::new(2).unwrap().block_on(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        set_profiles(
            &f,
            json!({"opus": {"command": ["claude-agent-acp"], "model": "claude-opus-5-5"}}),
        )
        .await;
        let (id, data) = proposed(
            &f,
            dir.path(),
            json!([{"number": "1", "title": "a", "model": "claude-haiku-5-5", "profile": "opus", "body": "x"}]),
        )
        .await;
        assert_eq!(
            data_for(&data, "profiles", &format!("{id}#1")),
            Some(&json!("opus"))
        );
        let warnings: Vec<&str> = data
            .get("warnings")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            warnings.contains(
                &"task 1: model claude-haiku-5-5 ignored, profile opus runs claude-opus-5-5"
            ),
            "{warnings:?}"
        );
        let wants = crate::forecast::wants_from(&f, &id, &data);
        assert_eq!(wants[0].profile, "opus");
        assert_eq!(wants[0].model.as_deref(), Some("claude-opus-5-5"));
    f.end_now().await;
})
    }

    /// A graph plan of TASKS proposed by the user for REPO: the job's summary, or why it was refused.
    async fn try_propose(f: &Front, repo: &Path, tasks: Value) -> Result<JobSummary, Error> {
        let w = effects::plans_write(
            f,
            &user(),
            serde_json::from_value(json!({"title": "P", "tasks": tasks})).unwrap(),
        )
        .await?;
        let p: ProposeParams =
            serde_json::from_value(json!({"plan": w.plan, "repo": repo.to_string_lossy()}))
                .unwrap();
        propose(f, &user(), p).await
    }

    /// Pure (D): a temp store.  A plan an agent wrote names the profile a task runs on: one a job may not run on
    /// (Codex, whose lock is not proven) or one that is not there is refused at the proposal, as `job/reassign` and
    /// Say refuse it, and no job is made.
    #[test]
    fn a_plan_tasks_profile_goes_through_the_jobs_refusal() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            set_profiles(&f, json!({"codex": {"command": ["codex-acp"]}})).await;
            for (profile, why) in [
                ("codex", "lock is not proven"),
                ("nope", "no agent profile"),
            ] {
                let e = try_propose(
                    &f,
                    dir.path(),
                    json!([{"number": "1", "title": "a", "body": "x"},
                       {"number": "3", "title": "c", "profile": profile, "body": "z"}]),
                )
                .await
                .unwrap_err();
                assert!(
                    e.message.contains("task 3") && e.message.contains(why),
                    "{}",
                    e.message
                );
            }
            let jobs = f
                .writer
                .db
                .read(|c| read_jobs::jobs(c, None))
                .await
                .unwrap();
            assert!(jobs.is_empty(), "{jobs:?}");
            f.end_now().await;
        })
    }

    /// Pure (D): a temp store.  A task that runs on a profile other than its role's route says so on the proposal,
    /// where the user reads it before the OK; a task on its route's profile adds nothing.
    #[test]
    fn a_tasks_own_profile_is_shown_beside_its_routes() {
        saman::Executor::new(2).unwrap().block_on(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        set_profiles(&f, json!({"opus": {"command": ["claude-agent-acp"]}})).await;
        let (_, data) = proposed(
            &f,
            dir.path(),
            json!([{"number": "1", "title": "a", "profile": "claude", "body": "x"},
                   {"number": "2", "title": "b", "role": "review", "profile": "opus", "body": "y"}]),
        )
        .await;
        let warnings: Vec<&str> = data["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            warnings.contains(&"task 2 runs on opus, not the review route's claude"),
            "{warnings:?}"
        );
        assert!(
            !warnings.iter().any(|w| w.starts_with("task 1 ")),
            "{warnings:?}"
        );
    f.end_now().await;
})
    }

    /// Pure (D): a temp store.  "$20" on a plan with a subscription profile and a gateway one: what the gateway
    /// measured and what the subscription's agent estimated count together, so $19 of each reaches the limit (and the
    /// gateway may spend nothing more); the limit reached says it is an estimate.
    #[test]
    fn a_dollar_budget_on_a_mixed_plan_binds_the_sum() {
        saman::Executor::new(2).unwrap().block_on(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path()).await;
        let (id, _) = proposed(
            &f,
            dir.path(),
            json!([{"number": "1", "title": "a", "profile": "claude", "body": "x"},
                   {"number": "2", "title": "b", "role": "review", "profile": "claude (OpenRouter)", "body": "y"}]),
        )
        .await;
        let l = load(&f, &id, false).await.unwrap().unwrap();
        fallback::set_limits(
            &f,
            &l.job,
            vec![Limit {
                amount: 20.0,
                unit: Unit::Usd,
            }],
            true,
        );
        let scope = plan_scope(&l.job).unwrap();
        let b = &f.core.budgets;
        assert!(b.spend(&scope, Unit::UsdEst, 19.0).is_empty());
        let hits = b.spend(&scope, Unit::Usd, 19.0);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(
            hits[0].estimate() && (hits[0].spent - 38.0).abs() < 1e-9,
            "{hits:?}"
        );
        assert_eq!(b.usd_left(&id), Some(0.0));
        // one card for the plan, not one per unit
        assert!(b.spend(&scope, Unit::UsdEst, 1.0).is_empty());
    f.end_now().await;
})
    }

    /// Pure (D): a temp store.  A job approved with a limit by unit has that limit on its plan's scope as given: a share
    /// of the week is no dollar limit.
    #[test]
    fn approve_sets_limit_share_on_the_plan_scope() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            let (id, _) = proposed(
                &f,
                dir.path(),
                json!([{"number": "1", "title": "a", "body": "x"}]),
            )
            .await;
            let p: WithLimits = serde_json::from_value(
                json!({"id": id, "limits": [{"amount": 0.15, "unit": "limit-share"}]}),
            )
            .unwrap();
            approve(&f, &user(), p).await.unwrap();
            let l = load(&f, &id, false).await.unwrap().unwrap();
            let scope = plan_scope(&l.job).unwrap();
            assert_eq!(
                f.core.budgets.limits(&scope),
                [Limit {
                    amount: 0.15,
                    unit: Unit::LimitShare
                }]
            );
            assert!(
                f.core
                    .budgets
                    .limits(&scope)
                    .iter()
                    .all(|l| l.unit != Unit::Usd),
                "no dollar limit is made"
            );
            let s = summary(&f, &id, false).await.unwrap();
            assert_eq!(s.limits.len(), 1);
            f.end_now().await;
        })
    }

    /// Pure (D): a temp store.  A resume without limits leaves the plan's as they are; an empty list clears them.
    #[test]
    fn resume_without_limits_keeps_them_and_empty_limits_clear() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            let (id, _) = proposed(
                &f,
                dir.path(),
                json!([{"number": "1", "title": "a", "body": "x"}]),
            )
            .await;
            let with = |v: Value| -> WithLimits { serde_json::from_value(v).unwrap() };
            approve(
                &f,
                &user(),
                with(json!({"id": id, "limits": [{"amount": 7.0, "unit": "usd"}]})),
            )
            .await
            .unwrap();
            let l = load(&f, &id, false).await.unwrap().unwrap();
            let scope = plan_scope(&l.job).unwrap();
            // the plan has a subscription profile: the dollars bind the estimate too (joint)
            let want = [
                Limit {
                    amount: 7.0,
                    unit: Unit::Usd,
                },
                Limit {
                    amount: 7.0,
                    unit: Unit::UsdEst,
                },
            ];
            assert_eq!(f.core.budgets.limits(&scope), want);
            // stop, then resume with no limits: untouched
            let me: ById = serde_json::from_value(json!({"id": id})).unwrap();
            stop(&f, &user(), me.clone()).await.unwrap();
            resume(&f, &user(), with(json!({"id": id}))).await.unwrap();
            assert_eq!(f.core.budgets.limits(&scope), want);
            // empty limits: cleared
            stop(&f, &user(), me).await.unwrap();
            resume(&f, &user(), with(json!({"id": id, "limits": []})))
                .await
                .unwrap();
            assert!(f.core.budgets.limits(&scope).is_empty());
            f.end_now().await;
        })
    }

    /// Pure (D): a temp store.  With no profile named, the task's model is what the forecast prices.
    #[test]
    fn a_model_without_a_profile_is_the_forecasts_model() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            let (id, data) = proposed(
                &f,
                dir.path(),
                json!([{"number": "1", "title": "a", "model": "claude-haiku-5-5", "body": "x"}]),
            )
            .await;
            assert_eq!(data_for(&data, "profiles", &format!("{id}#1")), None);
            let wants = crate::forecast::wants_from(&f, &id, &data);
            assert_eq!(wants[0].model.as_deref(), Some("claude-haiku-5-5"));
            f.end_now().await;
        })
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;
    use crate::dispatch::Caller;
    use crate::front::Front;
    use norn::write::jobs::{self as write_jobs, NewJob};
    use runstav::methods::agents::ById;
    use runstav::methods::jobs::WithLimits;
    use runstav::registry::Class;
    use serde_json::json;
    use std::sync::Arc;

    use super::graph_plan_tests::front;

    const JOB: &str = "job-20261103-100000";

    fn user() -> Caller {
        Caller {
            class: Class::User,
            sid: None,
            job: None,
            conn_id: 1,
        }
    }

    async fn propose(front: &Front, caller: &Caller) {
        front
            .writer
            .write(caller, "coord/job-create", |tx| {
                write_jobs::job_create(
                    tx,
                    NewJob {
                        id: JOB.into(),
                        title: "t".into(),
                        plan: None,
                        repo: None,
                        tasks: vec![],
                        data: None,
                    },
                    now(),
                )
            })
            .await
            .unwrap();
    }

    fn by_id() -> ById {
        serde_json::from_value(json!({ "id": JOB })).unwrap()
    }

    fn with_budget() -> WithLimits {
        serde_json::from_value(json!({ "id": JOB })).unwrap()
    }

    async fn status_of(front: &Front) -> String {
        let l = load(front, JOB, false).await.unwrap().unwrap();
        l.job.status.unwrap_or_default()
    }

    #[test]
    fn a_rejected_proposal_does_not_resume() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            let c = user();
            propose(&f, &c).await;
            stop(&f, &c, by_id()).await.unwrap();
            assert_eq!(status_of(&f).await, "stopped");
            let e = resume(&f, &c, with_budget()).await.unwrap_err();
            assert!(e.message.contains("was never approved"), "{}", e.message);
            assert_eq!(status_of(&f).await, "stopped");
            f.end_now().await;
        })
    }

    #[test]
    fn a_stopped_approved_job_resumes() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path()).await;
            let c = user();
            propose(&f, &c).await;
            approve_job(&f, &c, JOB, None).await.unwrap();
            stop(&f, &c, by_id()).await.unwrap();
            assert_eq!(status_of(&f).await, "stopped");
            resume(&f, &c, with_budget()).await.unwrap();
            assert_eq!(status_of(&f).await, "running");
            f.end_now().await;
        })
    }

    /// [D] A stop answers only once the job's work in flight ended: a task still starting (its tree being written)
    /// keeps its mark until its own work clears it, and `job/stop` waits for that, so nothing of the job writes after
    /// the answer (say-test's teardown removed a tree the start was still writing).
    #[test]
    fn a_stop_waits_for_the_jobs_work_in_flight() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = Arc::new(front(dir.path()).await);
            let c = user();
            propose(&f, &c).await;
            approve_job(&f, &c, JOB, None).await.unwrap();
            let task = format!("{JOB}#1");
            f.core.runs.set_busy(&task, Some("starting"));
            let (f2, c2) = (f.clone(), c.clone());
            let stopping = crate::clock::spawn_untracked(module_path!(), async move {
                stop(&f2, &c2, by_id()).await
            });
            // the stop's write lands; then it has every chance to answer early (counted yields, no clock)
            while status_of(&f).await != "stopped" {
                tokio::task::yield_now().await;
            }
            for _ in 0..10_000 {
                if stopping.is_finished() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            assert!(
                !stopping.is_finished(),
                "the stop answered while the task was still starting"
            );
            assert_eq!(
                f.core.runs.busy_of(&task),
                Some("starting"),
                "the start's own mark stays"
            );
            // the start ends: the stop answers
            f.core.runs.set_busy(&task, None);
            stopping.await.unwrap().unwrap();
            f.end_now().await;
        })
    }

    /// A start or merge that panics still clears its mark (`BusyMark` drops on the unwind), so `job/stop` answers
    /// instead of waiting for a mark no one will clear.
    #[test]
    fn a_mark_whose_work_panicked_is_cleared() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = Arc::new(front(dir.path()).await);
            let task = format!("{JOB}#1");
            let mark = BusyMark::set(&f.host(), &task, "merging");
            assert_eq!(f.core.runs.busy_of(&task), Some("merging"));
            let died = crate::clock::spawn_untracked(module_path!(), async move {
                let _mark = mark;
                panic!("a merge that panics");
            })
            .await;
            assert!(died.is_err());
            assert_eq!(f.core.runs.busy_of(&task), None);
            f.core.runs.settled(JOB).await;
            f.end_now().await;
        })
    }
}
