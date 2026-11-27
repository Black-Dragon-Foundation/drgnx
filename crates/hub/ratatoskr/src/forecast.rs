//! The forecasts: in `stjorn::forecast`; its tests that build a hub front stay here.

pub use stjorn::forecast::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::front::Front;
    use crate::settings::{AgentProfile, defaults};
    use norn::forecast::model::{Level, Want};
    use norn::forecast::sample::{self, Made, SampleRow};
    use runstav::methods::forecast::{self as wire, BasisLevel, Range, SessionForecastParams};
    use runstav::methods::matrix::{Role, Unit};
    use runstav::types::Id;
    use serde_json::{Value, json};

    fn profile(model: Option<&str>, command: &str, ai: Option<&str>) -> AgentProfile {
        AgentProfile {
            name: "p".into(),
            command: vec![command.into()],
            env: Vec::new(),
            mode: None,
            ai: ai.map(str::to_owned),
            model: model.map(str::to_owned),
            tracker_tools: None,
            doc: None,
            provider: None,
            job_safe: false,
            acp_v2: None,
        }
    }

    fn shipped() -> Vec<crate::settings::ModelPrice> {
        defaults().values.agents_model_prices.clone()
    }

    /// Pure (D): an id longer than a row's key picks the row with the longest key that is its prefix.
    #[test]
    fn a_model_id_takes_the_longest_matching_prefix() {
        let p = profile(Some("claude-opus-5-5-20261001"), "claude-agent-acp", None);
        let r = rates_in(&shipped(), &p, None).unwrap();
        assert_eq!((r.input, r.output, r.cache_read), (4.0, 20.0, 0.2));
        let s = profile(Some("claude-sonnet-5-5"), "claude-agent-acp", None);
        assert_eq!(rates_in(&shipped(), &s, None).unwrap().input, 2.0);
        // a bare "claude" row never beats a longer one
        let mut table = shipped();
        table.push(crate::settings::ModelPrice {
            key: "claude-".into(),
            input: 99.0,
            output: 99.0,
            cache_read: None,
            write_5m: None,
            write_1h: None,
            as_of: None,
        });
        assert_eq!(rates_in(&table, &p, None).unwrap().input, 4.0);
    }

    /// Pure (D): a Claude profile with no model set is the table's `claude` row.
    #[test]
    fn a_claude_profile_with_no_model_takes_the_claude_row() {
        let p = profile(None, "claude-agent-acp", None);
        assert_eq!(rates_in(&shipped(), &p, None).unwrap().output, 20.0);
    }

    /// Pure (D): with no row for the model, a gateway provider's `:price (IN . OUT)` serves, cache tokens at the
    /// input rate.
    #[test]
    fn a_gateway_provider_price_serves_when_no_row_matches() {
        let p = profile(Some("kimi-k3"), "claude-agent-acp", Some("claude-moonshot"));
        let r = rates_in(&shipped(), &p, Some((3.0, 15.0))).unwrap();
        assert_eq!(
            (r.input, r.output, r.cache_read, r.write_5m, r.write_1h),
            (3.0, 15.0, 3.0, 3.0, 3.0)
        );
    }

    /// Pure (D).
    #[test]
    fn no_row_and_no_price_is_none() {
        let p = profile(Some("gpt-5"), "codex-acp", None);
        assert_eq!(rates_in(&shipped(), &p, None), None);
        // a subscription profile never takes a gateway price
        assert_eq!(rates_in(&shipped(), &p, Some((1.0, 1.0))), None);
    }

    /// Pure (D).
    #[test]
    fn the_default_table_has_the_dated_rows() {
        let t = shipped();
        assert_eq!(prices_as_of(&t), "2026-11-01");
        let key = |k: &str| t.iter().find(|r| r.key == k).unwrap();
        let haiku = key("claude-haiku-5-5");
        assert_eq!((haiku.input, haiku.output), (0.5, 2.5));
        assert_eq!(haiku.write_5m, Some(0.625));
        let fable = key("claude-fable-5-1");
        assert_eq!(
            (fable.input, fable.output, fable.write_1h),
            (10.0, 50.0, Some(20.0))
        );
        assert_eq!(key("claude").input, key("claude-opus-5-5").input);
        assert_eq!(prices_as_of(&[]), "");
    }

    /// Pure (D): who set the TTL decides it.
    #[test]
    fn ttl_follows_who_set_it() {
        let sub = profile(None, "claude-agent-acp", None);
        let gw = profile(None, "claude-agent-acp", Some("claude-openrouter"));
        let codex = profile(None, "codex-acp", None);
        for role in [Role::Worker, Role::Manager, Role::Chat] {
            assert_eq!(ttl_of(&sub, role), 3600.0, "{role:?}");
        }
        assert_eq!(ttl_of(&gw, Role::Worker), 3600.0);
        assert_eq!(ttl_of(&gw, Role::Manager), 3600.0);
        assert_eq!(ttl_of(&gw, Role::Chat), 300.0);
        assert_eq!(ttl_of(&codex, Role::Worker), 300.0);
    }

    /// Pure (D).
    #[test]
    fn a_forecast_says_its_basis_in_words() {
        assert_eq!(
            basis_label(Level::Project, 12, false, "implement", "sonnet"),
            "12 implement tasks on sonnet, this project"
        );
        assert_eq!(
            basis_label(Level::Profile, 7, false, "implement", "sonnet"),
            "7 implement tasks on sonnet"
        );
        assert_eq!(
            basis_label(Level::Role, 9, true, "review", "sonnet"),
            "9 review tasks on another model, repriced"
        );
        assert_eq!(
            basis_label(Level::Any, 11, true, "review", "sonnet"),
            "11 tasks of other roles, repriced"
        );
        assert_eq!(
            basis_label(Level::Prior, 0, false, "implement", "sonnet"),
            "no history: prior"
        );
    }

    /// Pure (D): the factor scales p90 and never takes it below p50; p50 is never touched.
    #[test]
    fn a_calibrated_task_says_so_and_scales_p90_only() {
        let r = Range {
            p50: 100.0,
            p90: 200.0,
        };
        assert_eq!(
            calibrate(r, 2.0),
            Range {
                p50: 100.0,
                p90: 400.0
            }
        );
        assert_eq!(
            calibrate(r, 0.25),
            Range {
                p50: 100.0,
                p90: 100.0
            }
        );
    }

    fn front(dir: &std::path::Path) -> Front {
        Front::new(
            runstav::proof::Cap::generate().unwrap(),
            dir.join("hub-x.sock"),
            crate::store::WorkDb::spawn(dir.join("work.db")).unwrap(),
            norn::store::CoordDb::spawn(dir.join("work.db")),
        )
    }

    async fn session_entity(front: &Front, sid: &str, data: serde_json::Value) {
        use urdr::graph::entity::{self, EntityNew, Origin};
        let id = format!("session:{sid}");
        front
            .writer
            .write(&crate::runner::service(), "agents/start", move |tx| {
                entity::create(
                    tx,
                    EntityNew {
                        id: id.clone(),
                        kind: "session".into(),
                        project: None,
                        title: Some("s".into()),
                        status: None,
                        body: None,
                        priority: None,
                        assignee: None,
                        data: data.clone(),
                        origin: Origin::Recorded,
                        source: None,
                    },
                )
                .map(drop)
                .map_err(|e| norn::store::CoordError::Refused(e.to_string()))
            })
            .await
            .unwrap();
    }

    /// Pure (D): a store in a temp folder, a fixed seed.  A session's forecast is one task of its role and
    /// profile, from the prior on a fresh store, and records nothing.
    #[test]
    fn a_sessions_forecast_is_one_task_of_its_role_and_profile() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path());
            session_entity(
                &f,
                "s1",
                serde_json::json!({"profile": "sonnet", "role": "worker", "job": null}),
            )
            .await;
            let got = session(
                &f,
                SessionForecastParams {
                    session: Id::new("s1").unwrap(),
                    profile: None,
                },
            )
            .await
            .unwrap();
            assert_eq!(got.tasks.len(), 1);
            let t = &got.tasks[0];
            assert_eq!(
                (t.role.as_str(), t.profile.as_str()),
                ("implement", "sonnet")
            );
            assert_eq!(t.basis.level, BasisLevel::Prior);
            assert!(t.tokens.p90 > t.tokens.p50);
            // no price for a profile that is not configured: unpriced, never zero
            assert!(t.cost.is_empty());
            assert_eq!(got.unpriced, ["sonnet"]);
            let made = f
                .writer
                .db
                .read(|c| {
                    Ok(c.query_row("select count(*) from forecast_made", [], |r| {
                        r.get::<_, i64>(0)
                    })?)
                })
                .await
                .unwrap();
            assert_eq!(made, 0);
        })
    }

    /// Pure (D): a thin class never prints a tight range, and a priced profile has one unit.
    #[test]
    fn a_priced_session_forecast_has_its_unit() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path());
            session_entity(
                &f,
                "s2",
                serde_json::json!({"profile": "claude", "role": "worker", "job": null}),
            )
            .await;
            let got = session(
                &f,
                SessionForecastParams {
                    session: Id::new("s2").unwrap(),
                    profile: None,
                },
            )
            .await
            .unwrap();
            let t = &got.tasks[0];
            assert_eq!(t.cost.len(), 1);
            assert_eq!(t.cost[0].unit, Unit::UsdEst);
            assert!(t.cost[0].estimate && t.cost[0].p50 > 0.0);
            assert!(got.unpriced.is_empty());
            assert_eq!(got.prices_as_of, "2026-11-01");
        })
    }

    fn meter(used: f64, rate: f64, resets_at: Option<f64>) -> runstav::methods::timeline::Pace {
        runstav::methods::timeline::Pace {
            provider: "claude".into(),
            used_share: used,
            rate_per_hour: rate,
            exhausted_at: None,
            resets_at,
            estimate: true,
            window: "week".into(),
            rate_7d_per_hour: None,
            history: Vec::new(),
        }
    }

    /// Pure (D): the share per dollar is the meter's rises over what was spent in estimated dollars.
    #[test]
    fn share_per_usd_divides_rises_by_estimated_spend() {
        let history = [(0.0, 0.1), (900.0, 0.2)];
        let got = share_per_usd_of(&history, 20.0).unwrap();
        assert!((got - 0.005).abs() < 1e-12, "{got}");
    }

    /// Pure (D): a store in a temp folder.  `share_per_usd` reads the `usd-est` the provider's steps booked since the
    /// meter's first reading: not another provider's, not another unit, not a step from before the readings.
    #[test]
    fn share_per_usd_reads_the_estimated_spend_of_real_steps() {
        saman::Executor::new(2).unwrap().block_on(async move {
            use norn::write::steps::{StepClass, StepEnd, StepNew, close, open};
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path());
            session_entity(
                &f,
                "s1",
                serde_json::json!({"profile": "claude", "role": "worker", "job": null}),
            )
            .await;
            let scope: runstav::methods::timeline::BudgetScope =
                serde_json::from_value(serde_json::json!({"worker": "w1"})).unwrap();
            f.core
                .budgets
                .reading(&scope, "claude", "5h", 0.10, None, 1000.0);
            f.core
                .budgets
                .reading(&scope, "claude", "5h", 0.20, None, 1900.0);
            f.writer
                .write(&crate::runner::service(), "test/steps", |tx| {
                    // (provider, start, cost, unit)
                    for (provider, start, cost, unit) in [
                        ("claude", 500.0, 50.0, "usd-est"), // before the first reading
                        ("claude", 1100.0, 4.0, "usd-est"),
                        ("claude", 1200.0, 6.0, "usd-est"),
                        ("claude", 1300.0, 9.0, "tokens"), // another unit
                        ("codex", 1400.0, 30.0, "usd-est"), // another provider
                    ] {
                        let id = open(
                            tx,
                            StepNew {
                                session: "session:s1".into(),
                                task: None,
                                plan: None,
                                project: None,
                                agent: None,
                                provider: Some(provider.into()),
                                class: StepClass::Think,
                                start,
                                tool: None,
                                tool_kind: None,
                                message_id: None,
                                turn_id: None,
                                snapshot: None,
                                log_version: None,
                                acp: None,
                                machine: None,
                                slots: None,
                            },
                        )?;
                        close(
                            tx,
                            id,
                            StepEnd {
                                end: start + 1.0,
                                cost: Some(cost),
                                cost_unit: Some(unit.into()),
                                ..StepEnd::default()
                            },
                        )?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
            // the meter rose 0.10 while 4 + 6 estimated dollars were booked
            let got = share_per_usd(&f, "claude", "5h", 2000.0).await.unwrap();
            assert!((got - 0.01).abs() < 1e-12, "{got}");
            assert_eq!(
                share_per_usd(&f, "codex", "5h", 2000.0).await,
                None,
                "no meter readings"
            );
        })
    }

    /// Pure (D): use outside drgnx raises the share per dollar, and the effect says it is an estimate.
    #[test]
    fn outside_use_makes_it_higher_and_it_is_labelled_an_estimate() {
        let ours = share_per_usd_of(&[(0.0, 0.1), (900.0, 0.2)], 20.0).unwrap();
        let with_outside = share_per_usd_of(&[(0.0, 0.1), (900.0, 0.25)], 20.0).unwrap();
        assert!(with_outside > ours);
        let (effect, _) = pace_effect(&meter(0.2, 0.0, None), None, 0.0);
        assert!(effect.estimate);
    }

    /// Pure (D): no estimated spend, or a meter that never rose, has no pace: the view says so.
    #[test]
    fn no_usd_est_or_no_rises_gives_none() {
        assert_eq!(share_per_usd_of(&[(0.0, 0.5), (900.0, 0.5)], 20.0), None);
        assert_eq!(share_per_usd_of(&[(0.0, 0.1), (900.0, 0.2)], 0.0), None);
        assert_eq!(share_per_usd_of(&[], 5.0), None);
        let (effect, warning) = pace_effect(&meter(0.2, 0.0, None), None, 0.0);
        assert_eq!(effect.added_share, None);
        assert!(!effect.runs_out_p90 && warning.is_none());
    }

    /// Pure (D): used 0.6 and 0.01 an hour with the reset 72 h away, and a plan whose p90 adds 0.2, runs out first.
    #[test]
    fn a_plan_that_outruns_the_reset_warns() {
        let now = 1_000_000.0;
        let m = meter(0.6, 0.01, Some(now + 72.0 * 3600.0));
        let added = wire::Range { p50: 0.1, p90: 0.2 };
        let (effect, warning) = pace_effect(&m, Some(added), now);
        assert!(effect.runs_out_p90);
        assert!(warning.unwrap().contains("claude"));
        assert_eq!(effect.added_share, Some(added));
        // the middle share alone also runs out at this rate: when, is before the reset
        assert!(
            effect
                .exhausted_after
                .is_some_and(|t| t < now + 72.0 * 3600.0)
        );
        // a small plan on a slow meter does not
        let slow = meter(0.3, 0.001, Some(now + 72.0 * 3600.0));
        let small = wire::Range {
            p50: 0.01,
            p90: 0.02,
        };
        let (effect, warning) = pace_effect(&slow, Some(small), now);
        assert!(!effect.runs_out_p90 && warning.is_none());
    }

    /// Pure (D): a reset more than a day off is the week, else this window.
    #[test]
    fn resets_more_than_a_day_off_is_the_week_else_this_window() {
        let now = 5_000.0;
        assert_eq!(
            window_of(Some(now + 2.0 * 86_400.0), now),
            wire::PaceWindow::Week
        );
        assert_eq!(window_of(Some(now + 7_200.0), now), wire::PaceWindow::Short);
        assert_eq!(window_of(None, now), wire::PaceWindow::Short);
    }

    /// A finished plan PLAN of one task: what its forecast said of the whole plan (a tokens p90 of P90, before
    /// calibration) and what its task used (ACTUAL tokens).
    fn finished_plan(
        tx: &mut norn::store::WTx<'_>,
        plan: &str,
        p90: f64,
        actual: i64,
    ) -> Result<(), norn::store::CoordError> {
        use norn::write::jobs::{NewJob, NewTask, job_create, job_set};
        job_create(
            tx,
            NewJob {
                id: plan.into(),
                title: "p".into(),
                plan: None,
                repo: None,
                tasks: vec![NewTask {
                    n: 1,
                    title: "t".into(),
                    role: Some("docs".into()),
                    deps: Vec::new(),
                }],
                data: None,
            },
            1.0,
        )?;
        job_set(tx, plan, Some("done"), None, 2.0)?;
        sample::record_made(
            tx,
            &[Made {
                job: plan.into(),
                task: plan.into(),
                made_at: 1.0,
                role: None,
                profile: None,
                model: None,
                tokens_p50: p90 / 2.0,
                tokens_p90: p90,
                secs_p50: 1.0,
                secs_p90: 2.0,
                cost_p50: None,
                cost_p90: None,
                cost_unit: None,
                basis: "1 tasks".into(),
                n: 0,
                start_p50: 0.0,
                start_p90: 0.0,
                finish_p50: 2.0,
                finish_p90: 3.0,
            }],
        )?;
        sample::put(
            tx,
            &SampleRow {
                task: format!("{plan}#1"),
                job: plan.into(),
                project: None,
                role: "docs".into(),
                profile: Some("claude".into()),
                provider: None,
                model: None,
                brief_bytes: 0,
                tasks: 1,
                tokens_in: actual,
                tokens_out: 0,
                cache_read: 0,
                cache_write: 0,
                turns: 1,
                active_secs: 60.0,
                wall_secs: 60.0,
                job_wait_secs: 0.0,
                wakes: 0,
                cold_wakes: 0,
                context: None,
                cost: None,
                cost_unit: None,
                outcome: "done".into(),
                last_step: 1,
                at: 2.0,
            },
        )
    }

    /// Pure (D): a store in a temp folder, a fixed seed.  Nine finished plans each used 3× the tokens their total's
    /// p90 said.  The next plan's total p90, of tokens and of cost (what the Autonomous rule reads), is scaled by that
    /// factor and p50 is not; the row kept for later calibration holds the p90 before it.
    #[test]
    fn the_plan_total_is_calibrated_by_past_plans() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path());
            f.writer
                .write(&crate::runner::service(), "test/history", |tx| {
                    for k in 1..=9 {
                        finished_plan(tx, &format!("P{k}"), 100.0, 300)?;
                    }
                    Ok(())
                })
                .await
                .unwrap();
            let want = |n: i64| Want {
                n,
                role: "implement".into(),
                profile: "claude".into(),
                model: None,
                project: None,
                brief_bytes: 1000,
                deps: Vec::new(),
            };
            let (fc, made) = for_job(&f, "J", vec![want(1), want(2)]).await.unwrap();
            let plan = made.iter().find(|m| m.task == "J").unwrap();
            assert!(
                (fc.tokens.p90 - 3.0 * plan.tokens_p90).abs() < 1e-6,
                "{} against {}",
                fc.tokens.p90,
                plan.tokens_p90
            );
            assert_eq!(fc.tokens.p50, plan.tokens_p50);
            let (cost, kept) = (&fc.cost[0], plan.cost_p90.unwrap());
            assert!(
                (cost.p90 - 3.0 * kept).abs() < 1e-6,
                "{} against {kept}",
                cost.p90
            );
            assert_eq!(cost.p50, plan.cost_p50.unwrap());
        })
    }

    fn want_of(n: i64, deps: &[i64]) -> Want {
        Want {
            n,
            role: "implement".into(),
            profile: "claude".into(),
            model: None,
            project: None,
            brief_bytes: 1000,
            deps: deps.to_vec(),
        }
    }

    fn plan_in(id: &str, hash: &str, tasks: i64) -> PlanIn {
        PlanIn {
            id: id.into(),
            hash: hash.into(),
            wants: (1..=tasks)
                .map(|n| want_of(n, if n > 1 { &[1] } else { &[] }))
                .collect(),
            running: None,
        }
    }

    /// Pure (D): a store in a temp folder, a fixed seed.  Three plans of four tasks drawn together finish by a later
    /// time than one of them, but earlier than the plans one after another: the joint p90 is below the sum of the
    /// plans' own p90s (the slots run them side by side, and the sum of quantiles over-counts).
    #[test]
    fn a_spec_total_is_a_joint_draw_not_a_sum_of_p90s() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path());
            let plans = [
                plan_in("plan:j-a", "1", 4),
                plan_in("plan:j-b", "1", 4),
                plan_in("plan:j-c", "1", 4),
            ];
            let joint = plan_forecast(&f, plans.to_vec()).await.unwrap();
            let mut sum_wall = 0.0;
            let mut sum_tokens = 0.0;
            for p in &plans {
                let one = plan_forecast(&f, vec![p.clone()]).await.unwrap();
                sum_wall += one.forecast.wall_secs.p90;
                sum_tokens += one.forecast.tokens.p90;
            }
            assert!(
                joint.forecast.wall_secs.p90 < sum_wall,
                "{} against {sum_wall}",
                joint.forecast.wall_secs.p90
            );
            assert!(
                joint.forecast.tokens.p90 < sum_tokens,
                "{} against {sum_tokens}",
                joint.forecast.tokens.p90
            );
            assert_eq!(joint.forecast.tasks.len(), 12);
            assert!(joint.running.is_empty());
        })
    }

    /// Pure (D): a plan with a running job is answered with that job's own forecast and is not in the draw: adding it
    /// changes nothing of the joint forecast (Review Focus 5: a spec's total is never the sum of a running plan's too).
    #[test]
    fn a_spec_with_a_running_plan_is_not_summed() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path());
            let alone = plan_forecast(&f, vec![plan_in("plan:r-a", "1", 3)])
                .await
                .unwrap();
            let own = plan_forecast(&f, vec![plan_in("plan:r-run", "1", 6)])
                .await
                .unwrap()
                .forecast;
            let mut running = plan_in("plan:r-run", "1", 6);
            running.running = Some(("job-1".into(), own.clone()));
            let both = plan_forecast(&f, vec![plan_in("plan:r-a", "1", 3), running])
                .await
                .unwrap();
            assert_eq!(both.forecast.tokens, alone.forecast.tokens);
            assert_eq!(both.forecast.tasks.len(), 3);
            assert_eq!(both.running.len(), 1);
            assert_eq!(
                (both.running[0].plan.as_str(), both.running[0].job.as_str()),
                ("plan:r-run", "job-1")
            );
            assert_eq!(both.running[0].remaining, own);
        })
    }

    /// Pure (D): an answer is kept for the plans' versions and not served for another one: a plan edit (its hash)
    /// misses, the same version hits, and a minute on misses too.
    #[test]
    fn the_cache_misses_after_a_plan_edit() {
        let mut c = PlanCache::default();
        let now = crate::clock::now();
        let a = plan_in("plan:a", "h1", 1);
        let fc = |t: f64| wire::Forecast {
            tasks: Vec::new(),
            tokens: Range { p50: t, p90: t },
            active_secs: Range::default(),
            wall_secs: Range::default(),
            cost: Vec::new(),
            unpriced: Vec::new(),
            wake: None,
            manager: None,
            pace: Vec::new(),
            warnings: Vec::new(),
            prices_as_of: String::new(),
            made_at: 0.0,
            baseline: None,
        };
        c.put(&[&a], now, fc(1.0));
        assert_eq!(c.get(&[&a], now).map(|f| f.tokens.p50), Some(1.0));
        let edited = plan_in("plan:a", "h2", 1);
        assert!(c.get(&[&edited], now).is_none(), "an edited plan is a miss");
        let later = now + std::time::Duration::from_secs(PLAN_CACHE_SECS + 1);
        assert!(c.get(&[&a], later).is_none(), "a minute on is a miss");
    }

    /// The perf lane's rows `forecast-plan-hit` (5 ms) and `forecast-plan-miss` (300 ms): 12 plans of 20 tasks drawn
    /// together, the first call (a miss) and the repeats (hits).  Ignored in normal runs: release, pinned
    /// (`perf-exclusive.sh env DRGNX_PERF_CPUS=4 cargo test --release -p ratatoskr --lib -- --ignored
    /// --nocapture forecast_plan_perf`).
    #[test]
    #[ignore = "timing: perf lane, the plan forecast's miss and hit budgets"]
    fn forecast_plan_perf() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path());
            let plans: Vec<PlanIn> = (0..12)
                .map(|i| plan_in(&format!("plan:perf-{i}"), "1", 20))
                .collect();
            let t = crate::clock::real_now();
            plan_forecast(&f, plans.clone()).await.unwrap();
            let miss = t.elapsed();
            let mut hits = Vec::new();
            for _ in 0..50 {
                let t = crate::clock::real_now();
                plan_forecast(&f, plans.clone()).await.unwrap();
                hits.push(t.elapsed());
            }
            hits.sort();
            let hit = hits[(hits.len() * 95).div_ceil(100) - 1];
            crate::soft::out_line(&format!("forecast-plan: miss {miss:?}, hit p95 {hit:?}"));
            assert!(
                miss < std::time::Duration::from_millis(300),
                "miss {miss:?}"
            );
            assert!(hit < std::time::Duration::from_millis(5), "hit p95 {hit:?}");
        })
    }

    /// A job J of TASKS tasks, each needing the one before, with its tasks' data as a proposal keeps it; tasks
    /// numbered in DONE are finished, each with one closed step that ended before NOW.
    async fn half_done_job(f: &Front, tasks: i64, done: &[i64], now: f64) {
        use norn::write::jobs::{NewJob, NewTask, job_create, job_set};
        use norn::write::steps::{StepClass, StepEnd, StepNew, close, open};
        let done = done.to_vec();
        f.writer
            .write(&crate::runner::service(), "test/job", move |tx| {
                let deps = |n: i64| if n > 1 { vec![n - 1] } else { Vec::new() };
                let data: Vec<Value> = (1..=tasks)
                    .map(|n| json!({"n": n, "role": "implement", "deps": deps(n), "body": "b"}))
                    .collect();
                job_create(
                    tx,
                    NewJob {
                        id: "J".into(),
                        title: "j".into(),
                        plan: None,
                        repo: None,
                        tasks: (1..=tasks)
                            .map(|n| NewTask {
                                n,
                                title: format!("t{n}"),
                                role: Some("implement".into()),
                                deps: deps(n),
                            })
                            .collect(),
                        data: Some(json!({"tasks": data, "routes": {"implement": "claude"}})),
                    },
                    1.0,
                )?;
                job_set(tx, "J", Some("running"), None, 2.0)?;
                for n in &done {
                    let tid = format!("J#{n}");
                    norn::write::tasks::force_status(tx, &tid, "done", None, now)?;
                    let start = now - 1000.0 * (3 - n) as f64;
                    let id = open(
                        tx,
                        StepNew {
                            session: format!("session:s{n}"),
                            task: Some(tid.clone()),
                            plan: None,
                            project: None,
                            agent: None,
                            provider: None,
                            class: StepClass::Think,
                            start,
                            tool: None,
                            tool_kind: None,
                            message_id: None,
                            turn_id: None,
                            snapshot: None,
                            log_version: None,
                            acp: None,
                            machine: None,
                            slots: None,
                        },
                    )?;
                    close(
                        tx,
                        id,
                        StepEnd {
                            end: start + 600.0,
                            cost: Some(0.5),
                            cost_unit: Some("usd-est".into()),
                            ..StepEnd::default()
                        },
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    /// Pure (D): a store in a temp folder, a fixed seed.  With two of four chained tasks done, what remains of the job
    /// (the running plan `forecast/plan` shows) ends sooner than the whole job's forecast, and costs less; the done
    /// tasks are their actuals at the wall clock, the next one starts no earlier than now.
    #[test]
    fn a_half_done_plans_remaining_is_under_its_whole_forecast() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path());
            let now = 1_000_000.0;
            half_done_job(&f, 4, &[1, 2], now).await;
            let whole = job_forecast(&f, "J").await.unwrap();
            let left = remaining_forecast(&f, "J", now).await.unwrap();
            assert!(
                left.wall_secs.p50 < whole.wall_secs.p50,
                "{} against {}",
                left.wall_secs.p50,
                whole.wall_secs.p50
            );
            assert!(left.tokens.p50 < whole.tokens.p50);
            let at: Vec<Option<wire::TaskAt>> = left.tasks.iter().map(|t| t.at).collect();
            use wire::TaskAt::{Done, Waiting};
            assert_eq!(at, [Some(Done), Some(Done), Some(Waiting), Some(Waiting)]);
            assert_eq!(
                left.tasks[0].start,
                Range {
                    p50: now - 2000.0,
                    p90: now - 2000.0
                }
            );
            assert_eq!(left.tasks[1].finish.p50, now - 400.0);
            assert_eq!(left.tasks[1].finish.p90, now - 400.0);
            assert!(left.tasks[2].start.p50 >= now, "{:?}", left.tasks[2].start);
            // a proposal's forecast has no state on its tasks
            assert!(whole.tasks.iter().all(|t| t.at.is_none()));
        })
    }

    /// The perf lane's row `forecast-remaining` (300 ms): what remains of a 40-task job, half done, asked once (a
    /// miss of the cache).  Ignored in normal runs: release, pinned (`perf-exclusive.sh env DRGNX_PERF_CPUS=4 cargo
    /// test --release -p ratatoskr --lib -- --ignored --nocapture forecast_remaining_perf`).
    #[test]
    #[ignore = "timing: perf lane, what remains of a 40-task job within 300 ms"]
    fn forecast_remaining_perf() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = front(dir.path());
            let now = 1_000_000.0;
            half_done_job(&f, 40, &(1..=20).collect::<Vec<_>>(), now).await;
            let t = crate::clock::real_now();
            remaining_forecast(&f, "J", now).await.unwrap();
            let took = t.elapsed();
            crate::soft::out_line(&format!("forecast-remaining: {took:?}"));
            assert!(took < std::time::Duration::from_millis(300), "{took:?}");
        })
    }

    /// Pure (D): the runner's tick and the forecast count slots with one function.
    #[test]
    fn the_slot_count_is_the_runners() {
        let dir = tempfile::tempdir().unwrap();
        let f = front(dir.path());
        assert_eq!(crate::runner::agent_slots(&f), crate::runner::MAX_AGENTS);
        let tick = include_str!("../../stjorn/src/runner/tick.rs");
        assert!(tick.contains("agent_slots("));
        assert!(!tick.contains("count < MAX_AGENTS"));
    }
}
