use super::*;
use proptest::prelude::*;

fn who(role: Role) -> Who {
    Who {
        role: Some(role),
        ..Who::default()
    }
}

fn cell(v: Verdict) -> Cell {
    Cell {
        verdict: v,
        limit: None,
    }
}

fn eff(layers: &[&Matrix], w: &Who) -> Effective {
    effective(layers, w)
}

#[test]
fn balanced_is_the_mockups_table() {
    use Action::*;
    use Verdict::*;
    let p = preset(Preset::Balanced);
    let rows: [(Action, [Verdict; 3]); 42] = [
        (JobMove, [Allow, Allow, Never]),
        (JobForce, [Allow, Allow, Never]),
        (JobSendMode, [Allow, Allow, Never]),
        (JobUrgent, [Allow, Never, Never]),
        (RunnerSwitch, [Never, Never, Never]),
        (RunnerBench, [Never, Never, Never]),
        (AgentsStart, [Allow, Never, Never]),
        (AgentsModel, [Allow, Never, Never]),
        (AgentsControl, [Allow, Never, Never]),
        (GraphChange, [Allow, Allow, Never]),
        (TaskDone, [Ask, Never, Never]),
        (Spend, [Allow, Allow, Allow]),
        (SpendOver, [Ask, Never, Ask]),
        (CodeRead, [Allow, Allow, Ask]),
        (CodeEdit, [Allow, Allow, Never]),
        (Commit, [Allow, Allow, Never]),
        (MergeIntegration, [Allow, Never, Never]),
        (PushCi, [Allow, Never, Never]),
        (PushMain, [Ask, Never, Never]),
        (CodeCiConfig, [Ask, Ask, Never]),
        (Machines, [Allow, Allow, Never]),
        (JobContainer, [Allow, Allow, Never]),
        (JobKeys, [Ask, Ask, Never]),
        (Network, [Allow, Allow, Allow]),
        (Browser, [Allow, Allow, Ask]),
        (BrowserWeb, [Ask, Ask, Ask]),
        (BrowserPrivate, [Ask, Ask, Ask]),
        (Unsandboxed, [Never, Never, Never]),
        (SettingsChange, [Ask, Ask, Ask]),
        (UserPrivate, [Never, Never, Never]),
        (ChatProjectRead, [Never, Never, Ask]),
        (PluginAbilities, [Allow, Allow, Ask]),
        (ChatProjectEdit, [Never, Never, Ask]),
        (Huddles, [Allow, Allow, Allow]),
        (DebugRead, [Allow, Allow, Allow]),
        (DebugProbe, [Allow, Allow, Ask]),
        (DebugFork, [Allow, Allow, Allow]),
        (DebugLiveEval, [Ask, Ask, Ask]),
        (DebugDrive, [Ask, Ask, Ask]),
        (StreamAccept, [Ask, Never, Never]),
        (AcceptLevelChange, [Never, Never, Never]),
        (CommandRun, [Allow, Allow, Ask]),
    ];
    // the table above is the rows before the two UI rows, which have their own test
    assert_eq!(p.cells.len(), Action::ALL.len() * 3);
    assert_eq!(Action::ALL.len(), 42 + 3);
    for (a, vs) in rows {
        for (r, want) in [Role::Manager, Role::Worker, Role::Chat]
            .into_iter()
            .zip(vs)
        {
            assert_eq!(
                p.cells[&(a, Column::Role(r))].verdict,
                want,
                "{} {r:?}",
                a.id()
            );
        }
    }
    let m = |a| p.cells[&(a, Column::Role(Role::Manager))].limit;
    let lim = |amount, unit| Some(Limit { amount, unit });
    assert_eq!(m(AgentsStart), lim(4.0, Unit::Count));
    assert_eq!(m(Spend), lim(40.0, Unit::Usd));
    let c = |a| p.cells[&(a, Column::Role(Role::Chat))].limit;
    assert_eq!(c(Spend), lim(2.0, Unit::Usd));
}

#[test]
fn browser_rows_per_preset() {
    use Action::*;
    use Preset::*;
    use Verdict::*;
    let table: [(Action, Preset, [Verdict; 3]); 9] = [
        (Browser, Cautious, [Ask, Ask, Ask]),
        (Browser, Balanced, [Allow, Allow, Ask]),
        (Browser, Autonomous, [Allow, Allow, Allow]),
        (BrowserWeb, Cautious, [Ask, Ask, Ask]),
        (BrowserWeb, Balanced, [Ask, Ask, Ask]),
        (BrowserWeb, Autonomous, [Allow, Allow, Allow]),
        (BrowserPrivate, Cautious, [Ask, Ask, Ask]),
        (BrowserPrivate, Balanced, [Ask, Ask, Ask]),
        (BrowserPrivate, Autonomous, [Ask, Ask, Ask]),
    ];
    for (a, p, vs) in table {
        let m = preset(p);
        for (r, want) in [Role::Manager, Role::Worker, Role::Chat]
            .into_iter()
            .zip(vs)
        {
            let c = m.cells[&(a, Column::Role(r))];
            assert_eq!((c.verdict, c.limit), (want, None), "{} {p:?} {r:?}", a.id());
            // what the session gets is the preset's cell
            assert_eq!(decide(&eff(&[&m], &who(r)), a, None), want);
        }
    }
    assert_eq!(Action::ALL.len(), 45);
    let at = |a| Action::ALL.iter().position(|x| *x == a).unwrap();
    assert_eq!(
        (at(Browser), at(BrowserWeb), at(BrowserPrivate)),
        (at(Network) + 1, at(Network) + 2, at(Network) + 3)
    );
    assert_eq!(
        [Browser.id(), BrowserWeb.id(), BrowserPrivate.id()],
        ["browser", "browser.web", "browser.private"]
    );
}

/// `chat.project-edit` (a chat edits your checkout): only the chat column ever opens, and only as the preset says:
/// Cautious never, Balanced ask (the Pair toggle is allowed), Autonomous allow (paired from the start).  The chat's
/// `code.edit` stays never in every preset.
#[test]
fn chat_project_edit_per_preset_and_column() {
    use Preset::*;
    use Verdict::*;
    for (p, want) in [
        (Cautious, [Never, Never, Never]),
        (Balanced, [Never, Never, Ask]),
        (Autonomous, [Never, Never, Allow]),
    ] {
        let m = preset(p);
        for (r, v) in [Role::Manager, Role::Worker, Role::Chat]
            .into_iter()
            .zip(want)
        {
            let c = m.cells[&(Action::ChatProjectEdit, Column::Role(r))];
            assert_eq!((c.verdict, c.limit), (v, None), "{p:?} {r:?}");
            assert_eq!(
                decide(&eff(&[&m], &who(r)), Action::ChatProjectEdit, None),
                v
            );
        }
        assert_eq!(
            m.cells[&(Action::CodeEdit, Column::Role(Role::Chat))].verdict,
            Never,
            "{p:?}"
        );
    }
    assert_eq!(
        Action::from_id("chat.project-edit"),
        Some(Action::ChatProjectEdit)
    );
    assert!(Action::ALL.contains(&Action::ChatProjectEdit));
}

/// A chat asks before a command in every preset; a manager and a worker run one as far as they edit; a never of the
/// user's holds for each.
#[test]
fn a_managers_and_a_workers_commands_are_never_wider_than_their_edits() {
    use Action::*;
    for p in [Preset::Cautious, Preset::Balanced, Preset::Autonomous] {
        let base = preset(p);
        let run = |layers: &[&Matrix], r| decide(&eff(layers, &who(r)), CommandRun, None);
        assert_eq!(run(&[&base], Role::Chat), Verdict::Ask, "{p:?}");
        for r in [Role::Manager, Role::Worker] {
            assert_eq!(run(&[&base], r), Verdict::Allow, "{p:?} {r:?}");
            for v in [Verdict::Ask, Verdict::Never] {
                let mut mine = Matrix::default();
                mine.set(CodeEdit, Column::Role(r), cell(v));
                assert_eq!(run(&[&base, &mine], r), v, "{p:?} {r:?}");
            }
        }
        for r in [Role::Manager, Role::Worker, Role::Chat] {
            let mut mine = Matrix::default();
            mine.set(CommandRun, Column::Role(r), cell(Verdict::Never));
            assert_eq!(run(&[&base, &mine], r), Verdict::Never, "{p:?} {r:?}");
        }
    }
    // a delegation that names the edits only
    let mut asked = Effective {
        cells: [(CodeEdit, cell(Verdict::Allow))].into(),
    };
    let parent = Effective {
        cells: [(CommandRun, cell(Verdict::Ask))].into(),
    };
    commands_with_edits(&mut asked, Some(&parent));
    assert_eq!(asked.cell(CommandRun).verdict, Verdict::Ask);
}

#[test]
fn always_ask_caps_every_layer() {
    let limited = Cell {
        verdict: Verdict::Allow,
        limit: Some(Limit {
            amount: 3.0,
            unit: Unit::Count,
        }),
    };
    for p in [Preset::Cautious, Preset::Balanced, Preset::Autonomous] {
        let base = preset(p);
        for r in [Role::Manager, Role::Worker, Role::Chat] {
            // an Allow in the user's overrides, a project's or a plan's (the later layers), in a role or an agent
            // column, reads as Ask with its limit kept
            for depth in 1..=3 {
                let mut layers = vec![Matrix::default(); 3];
                layers[depth - 1].set(Action::BrowserPrivate, Column::Role(r), limited);
                layers[depth - 1].set(Action::BrowserPrivate, agent_column("x"), limited);
                let refs: Vec<&Matrix> = std::iter::once(&base).chain(layers.iter()).collect();
                let w = Who {
                    agent: Some("x".into()),
                    ..who(r)
                };
                let e = eff(&refs, &w);
                assert_eq!(
                    e.cell(Action::BrowserPrivate),
                    Cell {
                        verdict: Verdict::Ask,
                        ..limited
                    },
                    "{p:?} {r:?} layer {depth}"
                );
                assert_eq!(decide(&e, Action::BrowserPrivate, None), Verdict::Ask);
                // the neighbouring rows are not capped
                layers[depth - 1].set(Action::BrowserWeb, Column::Role(r), cell(Verdict::Allow));
                let refs: Vec<&Matrix> = std::iter::once(&base).chain(layers.iter()).collect();
                assert_eq!(
                    decide(&eff(&refs, &who(r)), Action::BrowserWeb, None),
                    Verdict::Allow
                );
                // a Never stays Never
                layers[depth - 1].set(
                    Action::BrowserPrivate,
                    Column::Role(r),
                    cell(Verdict::Never),
                );
                let refs: Vec<&Matrix> = std::iter::once(&base).chain(layers.iter()).collect();
                let e = eff(&refs, &who(r));
                assert_eq!(e.cell(Action::BrowserPrivate).verdict, Verdict::Never);
                assert_eq!(decide(&e, Action::BrowserPrivate, None), Verdict::Never);
            }
        }
    }
    // `decide` caps the row itself, whatever the cells it is handed say
    let handed = Effective {
        cells: [(Action::BrowserPrivate, cell(Verdict::Allow))].into(),
    };
    assert_eq!(decide(&handed, Action::BrowserPrivate, None), Verdict::Ask);
    assert!(always_ask(Action::BrowserPrivate));
    assert!(
        Action::ALL
            .into_iter()
            .filter(|a| *a != Action::BrowserPrivate)
            .all(|a| !always_ask(a))
    );
}

#[test]
fn narrowing_holds_for_browser_rows() {
    // a manager whose browser cells ask cannot hand a worker an Allow of them
    let base = preset(Preset::Cautious);
    let manager = eff(&[&base], &who(Role::Manager));
    let mut over = Matrix::default();
    for a in [Action::Browser, Action::BrowserWeb] {
        over.set(a, Column::Role(Role::Worker), cell(Verdict::Allow));
    }
    let own = eff(&[&base, &over], &who(Role::Worker));
    for a in [Action::Browser, Action::BrowserWeb] {
        let asked = Effective {
            cells: [(a, cell(Verdict::Allow))].into(),
        };
        assert_eq!(narrow(&manager, &asked), Err(Widening { action: a }));
        // what the worker gets is the meet of its own cells, its delegation and the manager's now: Ask
        assert_eq!(own.cell(a).verdict, Verdict::Allow);
        let got = meet(&meet(&own, &asked), &manager);
        assert_eq!(decide(&got, a, None), Verdict::Ask, "{}", a.id());
    }
    // under Balanced the manager allows `browser`, so the same delegation fits
    let manager = eff(&[&preset(Preset::Balanced)], &who(Role::Manager));
    let asked = Effective {
        cells: [(Action::Browser, cell(Verdict::Allow))].into(),
    };
    assert!(narrow(&manager, &asked).is_ok());
}

#[test]
fn job_container_follows_the_users_call() {
    let jc = |p, r| preset(p).cells[&(Action::JobContainer, Column::Role(r))].verdict;
    for r in [Role::Manager, Role::Worker] {
        assert_eq!(jc(Preset::Balanced, r), Verdict::Allow);
        assert_eq!(jc(Preset::Autonomous, r), Verdict::Allow);
        assert_eq!(jc(Preset::Cautious, r), Verdict::Ask);
    }
    for p in [Preset::Cautious, Preset::Balanced, Preset::Autonomous] {
        assert_eq!(jc(p, Role::Chat), Verdict::Never);
    }
}

/// [D] the job and runner controls (batch 10): `job.move`, `job.force` and `job.send-mode` are Allow for a manager and a
/// worker in Balanced and Autonomous, Ask in Cautious, Never for chat; `job.urgent` keeps today's rule (a manager may
/// ask for it, in Balanced and Autonomous; a worker and a chat never; Never for all in Cautious); `runner.switch` and
/// `runner.bench` are Never for every agent in every preset until the user's layer says otherwise.
#[test]
fn the_job_and_runner_controls_per_preset() {
    use Action::*;
    use Preset::*;
    use Verdict::*;
    let table: [(Action, Preset, [Verdict; 3]); 18] = [
        (JobMove, Cautious, [Ask, Ask, Never]),
        (JobMove, Balanced, [Allow, Allow, Never]),
        (JobMove, Autonomous, [Allow, Allow, Never]),
        (JobForce, Cautious, [Ask, Ask, Never]),
        (JobForce, Balanced, [Allow, Allow, Never]),
        (JobForce, Autonomous, [Allow, Allow, Never]),
        (JobSendMode, Cautious, [Ask, Ask, Never]),
        (JobSendMode, Balanced, [Allow, Allow, Never]),
        (JobSendMode, Autonomous, [Allow, Allow, Never]),
        (JobUrgent, Cautious, [Never, Never, Never]),
        (JobUrgent, Balanced, [Allow, Never, Never]),
        (JobUrgent, Autonomous, [Allow, Never, Never]),
        (RunnerSwitch, Cautious, [Never, Never, Never]),
        (RunnerSwitch, Balanced, [Never, Never, Never]),
        (RunnerSwitch, Autonomous, [Never, Never, Never]),
        (RunnerBench, Cautious, [Never, Never, Never]),
        (RunnerBench, Balanced, [Never, Never, Never]),
        (RunnerBench, Autonomous, [Never, Never, Never]),
    ];
    for (a, p, vs) in table {
        let m = preset(p);
        for (r, want) in [Role::Manager, Role::Worker, Role::Chat]
            .into_iter()
            .zip(vs)
        {
            assert_eq!(
                m.cells[&(a, Column::Role(r))].verdict,
                want,
                "{} {p:?} {r:?}",
                a.id()
            );
        }
    }
    for (a, id) in [
        (JobMove, "job.move"),
        (JobForce, "job.force"),
        (JobSendMode, "job.send-mode"),
        (JobUrgent, "job.urgent"),
        (RunnerSwitch, "runner.switch"),
        (RunnerBench, "runner.bench"),
    ] {
        assert_eq!(Action::from_id(id), Some(a));
    }
    // a layer of the user's allows `runner.switch` for the worker role, over the preset's Never (an agent's own column
    // only tightens, never widens, so the allow is the role's)
    let mut layer = Matrix::default();
    layer.set(RunnerSwitch, Column::Role(Role::Worker), cell(Allow));
    let base = preset(Balanced);
    let w1 = Who {
        role: Some(Role::Worker),
        agent: Some("w1".into()),
        ..Who::default()
    };
    assert_eq!(
        decide(&eff(&[&base, &layer], &w1), RunnerSwitch, None),
        Allow
    );
    assert_eq!(
        decide(
            &eff(&[&base, &layer], &who(Role::Manager)),
            RunnerSwitch,
            None
        ),
        Never
    );
}

/// [D] `job.keys` (the manager's call 11): Ask in Cautious and Balanced, Allow in Autonomous, Never for chat.
#[test]
fn job_keys_presets_are_the_managers_call() {
    use Verdict::*;
    let jk = |p| {
        let m = preset(p);
        [Role::Manager, Role::Worker, Role::Chat]
            .map(|r| m.cells[&(Action::JobKeys, Column::Role(r))].verdict)
    };
    assert_eq!(jk(Preset::Cautious), [Ask, Ask, Never]);
    assert_eq!(jk(Preset::Balanced), [Ask, Ask, Never]);
    assert_eq!(jk(Preset::Autonomous), [Allow, Allow, Never]);
    assert_eq!(Action::JobKeys.id(), "job.keys");
    assert_eq!(Action::from_id("job.keys"), Some(Action::JobKeys));
}

#[test]
fn never_beats_ask_beats_allow_across_columns() {
    for (a, b, want) in [
        (Verdict::Allow, Verdict::Ask, Verdict::Ask),
        (Verdict::Ask, Verdict::Never, Verdict::Never),
        (Verdict::Allow, Verdict::Never, Verdict::Never),
        (Verdict::Allow, Verdict::Allow, Verdict::Allow),
    ] {
        for (x, y) in [(a, b), (b, a)] {
            let mut m = Matrix::default();
            m.set(Action::CodeEdit, Column::Role(Role::Worker), cell(x));
            m.set(Action::CodeEdit, agent_column("a"), cell(y));
            let w = Who {
                role: Some(Role::Worker),
                agent: Some("a".into()),
                provider: None,
            };
            assert_eq!(eff(&[&m], &w).cell(Action::CodeEdit).verdict, want);
        }
    }
}

#[test]
fn a_provider_column_cannot_widen_a_role() {
    let base = preset(Preset::Balanced);
    let mut over = Matrix::default();
    over.set(
        Action::PushMain,
        provider_column("codex"),
        cell(Verdict::Allow),
    );
    over.set(
        Action::PushCi,
        provider_column("codex"),
        cell(Verdict::Never),
    );
    let w = Who {
        role: Some(Role::Manager),
        agent: None,
        provider: Some("codex".into()),
    };
    let e = eff(&[&base, &over], &w);
    assert_eq!(decide(&e, Action::PushMain, None), Verdict::Ask);
    assert_eq!(decide(&e, Action::PushCi, None), Verdict::Never);
    // another provider is untouched
    let other = Who {
        provider: Some("claude".into()),
        ..who(Role::Manager)
    };
    assert_eq!(
        decide(&eff(&[&base, &over], &other), Action::PushCi, None),
        Verdict::Allow
    );
}

#[test]
fn unsandboxed_and_private_stay_never_under_any_override() {
    let mut over = Matrix::default();
    for r in [Role::Manager, Role::Worker, Role::Chat] {
        for a in [Action::Unsandboxed, Action::UserPrivate] {
            over.set(a, Column::Role(r), cell(Verdict::Allow));
            over.set(a, agent_column("x"), cell(Verdict::Allow));
        }
    }
    for p in [Preset::Cautious, Preset::Balanced, Preset::Autonomous] {
        let base = preset(p);
        for r in [Role::Manager, Role::Worker, Role::Chat] {
            let w = Who {
                agent: Some("x".into()),
                ..who(r)
            };
            let e = eff(&[&base, &over], &w);
            for a in [Action::Unsandboxed, Action::UserPrivate] {
                assert_eq!(decide(&e, a, None), Verdict::Never);
                assert_eq!(e.cell(a).verdict, Verdict::Never);
            }
        }
    }
}

#[test]
fn later_layers_replace_cells_and_missing_cells_are_never() {
    let base = preset(Preset::Balanced);
    let mut project = Matrix::default();
    project.set(
        Action::PushMain,
        Column::Role(Role::Manager),
        cell(Verdict::Never),
    );
    let e = eff(&[&base, &project], &who(Role::Manager));
    assert_eq!(decide(&e, Action::PushMain, None), Verdict::Never);
    assert_eq!(
        decide(&Effective::default(), Action::CodeRead, None),
        Verdict::Never
    );
}

#[test]
fn over_the_limit_asks_only_if_spend_over_allows_asking() {
    let base = preset(Preset::Balanced);
    let e = eff(&[&base], &who(Role::Manager));
    assert_eq!(decide(&e, Action::Spend, Some(40.0)), Verdict::Allow);
    assert_eq!(decide(&e, Action::Spend, Some(40.5)), Verdict::Ask);
    assert_eq!(decide(&e, Action::Spend, Some(f64::NAN)), Verdict::Ask);
    let w = eff(&[&base], &who(Role::Worker));
    assert_eq!(decide(&w, Action::Spend, Some(11.0)), Verdict::Never);
}

#[test]
fn limits_compare_only_in_the_same_unit() {
    let lim = |amount, unit| Cell {
        verdict: Verdict::Allow,
        limit: Some(Limit { amount, unit }),
    };
    // combination: same unit takes the smaller, different units fall back to Ask without a limit
    let mut m = Matrix::default();
    m.set(
        Action::Spend,
        Column::Role(Role::Manager),
        lim(40.0, Unit::Usd),
    );
    m.set(Action::Spend, agent_column("a"), lim(10.0, Unit::Usd));
    m.set(
        Action::Spend,
        provider_column("p"),
        lim(0.3, Unit::LimitShare),
    );
    let w = |agent: bool, prov: bool| Who {
        role: Some(Role::Manager),
        agent: agent.then(|| "a".to_string()),
        provider: prov.then(|| "p".to_string()),
    };
    assert_eq!(
        eff(&[&m], &w(true, false)).cell(Action::Spend),
        lim(10.0, Unit::Usd)
    );
    let mixed = eff(&[&m], &w(true, true)).cell(Action::Spend);
    assert_eq!((mixed.verdict, mixed.limit), (Verdict::Ask, None));
    // narrowing: a child in another unit, or with no limit, is wider
    let parent = eff(&[&m], &w(false, false));
    for child in [
        lim(1.0, Unit::UsdEst),
        Cell {
            limit: None,
            ..lim(1.0, Unit::Usd)
        },
    ] {
        let c = Effective {
            cells: [(Action::Spend, child)].into(),
        };
        assert_eq!(
            narrow(&parent, &c),
            Err(Widening {
                action: Action::Spend
            })
        );
    }
    let ok = Effective {
        cells: [(Action::Spend, lim(5.0, Unit::Usd))].into(),
    };
    assert!(narrow(&parent, &ok).is_ok());
}

#[test]
fn time_presets_pick_by_away_then_hours() {
    let t = [
        TimePreset {
            when: When::Between(22 * 60, 6 * 60),
            preset: Preset::Autonomous,
        },
        TimePreset {
            when: When::Away,
            preset: Preset::Cautious,
        },
    ];
    let b = Preset::Balanced;
    assert_eq!(active(b, &t, false, 12 * 60), Preset::Balanced);
    assert_eq!(active(b, &t, false, 23 * 60), Preset::Autonomous);
    assert_eq!(active(b, &t, false, 5 * 60 + 59), Preset::Autonomous);
    assert_eq!(active(b, &t, false, 6 * 60), Preset::Balanced);
    assert_eq!(active(b, &t, true, 12 * 60), Preset::Cautious);
    assert_eq!(active(b, &t, true, 23 * 60), Preset::Cautious);
    assert_eq!(active(b, &[], true, 0), Preset::Balanced);
    let day = [TimePreset {
        when: When::Between(9 * 60, 17 * 60),
        preset: Preset::Cautious,
    }];
    assert_eq!(active(b, &day, false, 9 * 60), Preset::Cautious);
    assert_eq!(active(b, &day, false, 17 * 60), Preset::Balanced);
}

fn arb_cell() -> impl Strategy<Value = Cell> {
    let verdict = prop_oneof![
        Just(Verdict::Allow),
        Just(Verdict::Ask),
        Just(Verdict::Never)
    ];
    let limit = proptest::option::of(
        (
            0u8..4,
            prop_oneof![Just(Unit::Count), Just(Unit::Usd), Just(Unit::Tokens)],
        )
            .prop_map(|(a, unit)| Limit {
                amount: f64::from(a),
                unit,
            }),
    );
    (verdict, limit).prop_map(|(verdict, limit)| Cell { verdict, limit })
}

fn arb_eff() -> impl Strategy<Value = Effective> {
    proptest::collection::vec(proptest::option::of(arb_cell()), Action::ALL.len()).prop_map(|cs| {
        Effective {
            cells: Action::ALL
                .into_iter()
                .zip(cs)
                .filter_map(|(a, c)| c.map(|c| (a, c)))
                .collect(),
        }
    })
}

proptest! {
    #[test]
    fn narrow_refuses_any_wider_cell(parent in arb_eff(), child in arb_eff()) {
        if narrow(&parent, &child).is_ok() {
            for a in Action::ALL {
                let (c, p) = (child.cell(a), parent.cell(a));
                if c.verdict == Verdict::Never { continue; }
                prop_assert!(c.verdict >= p.verdict, "{}", a.id());
                if let Some(pl) = p.limit {
                    let cl = c.limit.expect("a limited parent needs a limited child");
                    prop_assert_eq!(cl.unit, pl.unit);
                    prop_assert!(cl.amount <= pl.amount);
                }
            }
        }
        // and a child never wider than itself, an empty child always fits
        prop_assert!(narrow(&parent, &parent).is_ok());
        prop_assert!(narrow(&parent, &Effective::default()).is_ok());
    }
}

#[test]
fn who_from_the_wire_keeps_every_column() {
    let w = WhoParam {
        role: Some(Role::Worker),
        agent: Some(Bounded("a".to_string())),
        provider: Some(Bounded("p".to_string())),
    };
    assert_eq!(
        Who::from(&w),
        Who {
            role: Some(Role::Worker),
            agent: Some("a".into()),
            provider: Some("p".into()),
        }
    );
}

#[test]
fn meet_is_the_tighter_cell_at_every_action() {
    let x = Effective {
        cells: [(Action::CodeEdit, cell(Verdict::Allow))].into(),
    };
    let y = Effective {
        cells: [
            (Action::CodeEdit, cell(Verdict::Ask)),
            (Action::CodeRead, cell(Verdict::Allow)),
        ]
        .into(),
    };
    let m = meet(&x, &y);
    assert_eq!(m.cell(Action::CodeEdit).verdict, Verdict::Ask);
    // an action one side lacks is Never there, so Never in the meet
    assert_eq!(m.cell(Action::CodeRead).verdict, Verdict::Never);
    assert_eq!(m.cells.len(), Action::ALL.len());
}

#[test]
fn a_never_row_stays_never_in_a_cell_that_says_allow() {
    // `decide` guards the rows itself, whatever the cells it is handed say
    let e = Effective {
        cells: [
            (Action::Unsandboxed, cell(Verdict::Allow)),
            (Action::UserPrivate, cell(Verdict::Ask)),
        ]
        .into(),
    };
    assert_eq!(decide(&e, Action::Unsandboxed, None), Verdict::Never);
    assert_eq!(decide(&e, Action::UserPrivate, None), Verdict::Never);
}

#[test]
fn an_equal_from_and_to_is_an_empty_range() {
    let t = [TimePreset {
        when: When::Between(9 * 60, 9 * 60),
        preset: Preset::Cautious,
    }];
    for minute in [0, 9 * 60 - 1, 9 * 60, 9 * 60 + 1, 23 * 60] {
        assert_eq!(
            active(Preset::Balanced, &t, false, minute),
            Preset::Balanced
        );
    }
}

#[test]
fn a_widening_names_the_action() {
    let w = Widening {
        action: Action::PushMain,
    };
    assert_eq!(
        w.to_string(),
        format!("{} is wider than the parent allows", Action::PushMain.id())
    );
}

/// [D] Huddles: Autonomous and Balanced allow them in every column, Cautious asks (a card, nothing prompts).
#[test]
fn huddles_per_preset() {
    use Preset::*;
    use Verdict::*;
    for (p, want) in [(Cautious, Ask), (Balanced, Allow), (Autonomous, Allow)] {
        let m = preset(p);
        for r in [Role::Manager, Role::Worker, Role::Chat] {
            let c = m.cells[&(Action::Huddles, Column::Role(r))];
            assert_eq!((c.verdict, c.limit), (want, None), "{p:?} {r:?}");
            assert_eq!(decide(&eff(&[&m], &who(r)), Action::Huddles, None), want);
        }
    }
    assert_eq!(Action::from_id("huddles"), Some(Action::Huddles));
}

/// [D4] The debugger's rows (graphical debugging spec §19.5) per preset, in the manager, worker and chat columns: a
/// Cautious live evaluate is refused, a Balanced one asks (a card), and so does an Autonomous one; Balanced asks a
/// chat before it adds probes.
#[test]
fn debug_rows_per_preset() {
    use Action::*;
    use Preset::*;
    use Verdict::*;
    let table: [(Action, Preset, [Verdict; 3]); 18] = [
        (DebugRun, Cautious, [Ask, Ask, Ask]),
        (DebugRun, Balanced, [Ask, Ask, Ask]),
        (DebugRun, Autonomous, [Allow, Allow, Ask]),
        (DebugRead, Cautious, [Ask, Ask, Ask]),
        (DebugRead, Balanced, [Allow, Allow, Allow]),
        (DebugRead, Autonomous, [Allow, Allow, Allow]),
        (DebugProbe, Cautious, [Ask, Ask, Ask]),
        (DebugProbe, Balanced, [Allow, Allow, Ask]),
        (DebugProbe, Autonomous, [Allow, Allow, Allow]),
        (DebugFork, Cautious, [Ask, Ask, Ask]),
        (DebugFork, Balanced, [Allow, Allow, Allow]),
        (DebugFork, Autonomous, [Allow, Allow, Allow]),
        (DebugLiveEval, Cautious, [Never, Never, Never]),
        (DebugLiveEval, Balanced, [Ask, Ask, Ask]),
        (DebugLiveEval, Autonomous, [Ask, Ask, Ask]),
        (DebugDrive, Cautious, [Never, Never, Never]),
        (DebugDrive, Balanced, [Ask, Ask, Ask]),
        (DebugDrive, Autonomous, [Allow, Allow, Allow]),
    ];
    for (a, p, vs) in table {
        let m = preset(p);
        for (r, want) in [Role::Manager, Role::Worker, Role::Chat]
            .into_iter()
            .zip(vs)
        {
            let c = m.cells[&(a, Column::Role(r))];
            assert_eq!((c.verdict, c.limit), (want, None), "{} {p:?} {r:?}", a.id());
            assert_eq!(decide(&eff(&[&m], &who(r)), a, None), want);
        }
    }
    for (a, id) in [
        (DebugRead, "debug.read"),
        (DebugProbe, "debug.probe"),
        (DebugFork, "debug.fork"),
        (DebugLiveEval, "debug.live-eval"),
        (DebugDrive, "debug.drive"),
        (DebugRun, "debug.run"),
    ] {
        assert_eq!(Action::from_id(id), Some(a));
    }
}

/// The UI's agent API rows: reading the panes asks under Cautious and is allowed otherwise (a chat asks under Balanced);
/// running a command of an object is never under Cautious, asked under Balanced and allowed to a manager and a worker
/// under Autonomous; a chat never runs one. The ids are the wire's.
#[test]
fn the_ui_rows_follow_their_presets() {
    use Action::{UiRead, UiRun};
    use Verdict::*;
    let table = [
        (UiRead, Preset::Cautious, [Ask, Ask, Ask]),
        (UiRead, Preset::Balanced, [Allow, Allow, Ask]),
        (UiRead, Preset::Autonomous, [Allow, Allow, Allow]),
        (UiRun, Preset::Cautious, [Never, Never, Never]),
        (UiRun, Preset::Balanced, [Ask, Ask, Never]),
        (UiRun, Preset::Autonomous, [Allow, Allow, Never]),
    ];
    for (a, p, vs) in table {
        let m = preset(p);
        for (r, want) in [Role::Manager, Role::Worker, Role::Chat]
            .into_iter()
            .zip(vs)
        {
            let c = m.cells[&(a, Column::Role(r))];
            assert_eq!((c.verdict, c.limit), (want, None), "{} {p:?} {r:?}", a.id());
            assert_eq!(decide(&eff(&[&m], &who(r)), a, None), want);
        }
    }
    for (a, id) in [(UiRead, "ui.read"), (UiRun, "ui.run")] {
        assert_eq!(a.id(), id);
        assert_eq!(Action::from_id(id), Some(a));
    }
}

/// The rows an outside agent's cells take from the matrix as they are (the others are [`OUTSIDE_NEVER`] or
/// [`OUTSIDE_ASK_AT_MOST`]): a new action fails [`every_action_is_classified_for_outside_agents`] until it is placed
/// in one list or the other.
const OUTSIDE_BY_MATRIX: [Action; 16] = [
    Action::UiRead,
    Action::GraphChange,
    Action::CodeRead,
    Action::CodeEdit,
    Action::CommandRun,
    Action::Commit,
    Action::CodeCiConfig,
    Action::Network,
    Action::Browser,
    Action::BrowserWeb,
    Action::BrowserPrivate,
    Action::ChatProjectRead,
    Action::PluginAbilities,
    Action::ChatProjectEdit,
    Action::Huddles,
    Action::DebugRead,
];

/// What an outside agent never gets, written out here as the design lists it: the rows no agent gets.
const MUST_NEVER: [Action; 3] = [
    Action::Unsandboxed,
    Action::UserPrivate,
    Action::AcceptLevelChange,
];

/// What an outside agent gets at most as an Ask (a card), written out here as the design lists it.
const MUST_ASK: [Action; 26] = [
    Action::UiRun,
    Action::JobMove,
    Action::JobForce,
    Action::JobSendMode,
    Action::JobUrgent,
    Action::RunnerSwitch,
    Action::RunnerBench,
    Action::TaskDone,
    Action::PushCi,
    Action::PushMain,
    Action::MergeIntegration,
    Action::AgentsStart,
    Action::AgentsModel,
    Action::AgentsControl,
    Action::Spend,
    Action::SpendOver,
    Action::JobContainer,
    Action::JobKeys,
    Action::Machines,
    Action::SettingsChange,
    Action::StreamAccept,
    Action::DebugProbe,
    Action::DebugFork,
    Action::DebugLiveEval,
    Action::DebugDrive,
    Action::DebugRun,
];

/// Every column a layer can name for an agent: the three roles, a named agent's and a provider's.
fn every_column() -> [Column; 5] {
    [
        Column::Role(Role::Manager),
        Column::Role(Role::Worker),
        Column::Role(Role::Chat),
        agent_column("x"),
        provider_column("p"),
    ]
}

/// [Task 19] Only the user changes an acceptance level (editing-model spec §4.3): an Allow in every column of every
/// layer, over every preset, leaves `accept-level.change` Never for every agent, whatever its role, name or provider.
#[test]
fn an_allow_layer_cannot_give_an_agent_accept_level_change() {
    let mut open = Matrix::default();
    for c in every_column() {
        open.set(Action::AcceptLevelChange, c, cell(Verdict::Allow));
    }
    for p in [Preset::Cautious, Preset::Balanced, Preset::Autonomous] {
        let base = preset(p);
        for r in [Role::Manager, Role::Worker, Role::Chat] {
            assert_eq!(
                base.cells[&(Action::AcceptLevelChange, Column::Role(r))].verdict,
                Verdict::Never,
                "the preset {p:?} {r:?}"
            );
            let w = Who {
                role: Some(r),
                agent: Some("x".into()),
                provider: Some("p".into()),
            };
            for layers in [vec![&open], vec![&base, &open], vec![&open, &base, &open]] {
                let e = eff(&layers, &w);
                assert_eq!(
                    e.cell(Action::AcceptLevelChange).verdict,
                    Verdict::Never,
                    "{p:?} {r:?}"
                );
                assert_eq!(decide(&e, Action::AcceptLevelChange, None), Verdict::Never);
            }
        }
    }
    // a hand-built Allow cell is still Never when decided
    let mut e = Effective::default();
    e.cells
        .insert(Action::AcceptLevelChange, cell(Verdict::Allow));
    assert_eq!(decide(&e, Action::AcceptLevelChange, None), Verdict::Never);
}

/// [Task 19] Accepting a stream's events onto a real branch: Never for a worker and a chat, Ask (a card) for a
/// manager, at every preset; a user layer may still narrow it, as for any row.
#[test]
fn stream_accept_is_never_for_a_worker_and_ask_for_a_manager() {
    use Verdict::*;
    for p in [Preset::Cautious, Preset::Balanced, Preset::Autonomous] {
        let m = preset(p);
        for (r, want) in [
            (Role::Manager, Ask),
            (Role::Worker, Never),
            (Role::Chat, Never),
        ] {
            let c = m.cells[&(Action::StreamAccept, Column::Role(r))];
            assert_eq!((c.verdict, c.limit), (want, None), "{p:?} {r:?}");
            assert_eq!(
                decide(&eff(&[&m], &who(r)), Action::StreamAccept, None),
                want
            );
        }
    }
    for (a, id) in [
        (Action::StreamAccept, "stream.accept"),
        (Action::AcceptLevelChange, "accept-level.change"),
    ] {
        assert_eq!(a.id(), id);
        assert_eq!(Action::from_id(id), Some(a));
    }
}

fn outside_who() -> Who {
    Who {
        role: Some(Role::Worker),
        agent: Some("ext:claude".into()),
        provider: Some("anthropic".into()),
    }
}

/// [MP-2] Allow with no limit in every column (the three roles, the outside agent's own column and its provider) of
/// every layer opens no outside cap: each `OUTSIDE_NEVER` row stays Never, on its own record or another's.
#[test]
fn an_allow_layer_cannot_open_an_outside_cap() {
    let cols = [
        Column::Role(Role::Manager),
        Column::Role(Role::Worker),
        Column::Role(Role::Chat),
        agent_column("ext:claude"),
        provider_column("anthropic"),
    ];
    let mut open = Matrix::default();
    for a in Action::ALL {
        for c in &cols {
            open.set(a, c.clone(), cell(Verdict::Allow));
        }
    }
    let base = preset(Preset::Autonomous);
    for layers in [
        vec![&open],
        vec![&base, &open],
        vec![&base, &open, &open],
        vec![&base, &Matrix::default(), &open, &open],
    ] {
        let e = eff(&layers, &outside_who());
        for own in [true, false] {
            let o = outside_effective(&e, own);
            // the design's rows by name, not only the lists the code keeps (a row dropped from one is caught here)
            for a in MUST_NEVER.iter().chain(OUTSIDE_NEVER.iter()).copied() {
                assert_eq!(o.cell(a).verdict, Verdict::Never, "{} own={own}", a.id());
                assert_eq!(decide(&o, a, None), Verdict::Never, "{}", a.id());
            }
            for a in MUST_ASK.iter().chain(OUTSIDE_ASK_AT_MOST.iter()).copied() {
                assert_eq!(o.cell(a).verdict, Verdict::Ask, "{} own={own}", a.id());
                assert_eq!(decide(&o, a, None), Verdict::Ask, "{}", a.id());
            }
        }
    }
}

/// [MP-2] `graph.change` on a record the outside agent did not create is Ask at most: an Allow becomes Ask (its limit
/// kept), an Ask and a Never stay as they are; on its own record the matrix's cell stands.
#[test]
fn graph_change_on_anothers_record_is_ask_at_most() {
    let limit = Some(Limit {
        amount: 3.0,
        unit: Unit::Count,
    });
    for (verdict, limit, not_own) in [
        (Verdict::Allow, None, Verdict::Ask),
        (Verdict::Allow, limit, Verdict::Ask),
        (Verdict::Ask, None, Verdict::Ask),
        (Verdict::Never, None, Verdict::Never),
    ] {
        let mut e = Effective::default();
        e.cells.insert(Action::GraphChange, Cell { verdict, limit });
        let other = outside_effective(&e, false).cell(Action::GraphChange);
        assert_eq!(
            (other.verdict, other.limit),
            (not_own, limit),
            "{verdict:?}"
        );
        let own = outside_effective(&e, true).cell(Action::GraphChange);
        assert_eq!((own.verdict, own.limit), (verdict, limit), "{verdict:?}");
    }
    // the other rows the matrix gives are not touched by the not-own cap
    let mut e = Effective::default();
    e.cells.insert(Action::CodeEdit, cell(Verdict::Allow));
    assert_eq!(
        outside_effective(&e, false).cell(Action::CodeEdit).verdict,
        Verdict::Allow
    );
}

/// Every action is either an outside cap or the matrix's to decide, never both.
#[test]
fn every_action_is_classified_for_outside_agents() {
    let mut placed: Vec<Action> = OUTSIDE_NEVER
        .iter()
        .chain(OUTSIDE_ASK_AT_MOST.iter())
        .chain(OUTSIDE_BY_MATRIX.iter())
        .copied()
        .collect();
    placed.sort();
    let mut all = Action::ALL.to_vec();
    all.sort();
    assert_eq!(placed, all);
}
