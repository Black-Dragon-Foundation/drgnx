//! Types, one parent with no circle, moves and sets of several tasks, and closing with open parts.

use super::*;

const SESSIONS: [&str; 2] = ["s1", "s2"];

/// For each grant (on the task of that `n`), the tasks that it reaches: its task and each one below.
fn reached(fx: &Fx, grants: &[i64], tasks: &[String]) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    for t in tasks {
        let n = fx.n(t);
        let above: Vec<i64> = tree::above(&fx.c, n).unwrap().iter().map(|p| p.n).collect();
        out.extend(
            grants
                .iter()
                .filter(|g| **g == n || above.contains(g))
                .map(|g| (*g, n)),
        );
    }
    out
}

/// Each task has one parent at most and stands on no circle.
fn one_tree(fx: &Fx, tasks: &[String]) -> Result<(), TestCaseError> {
    prop_assert_eq!(
        fx.count(
            "select count(*) from (select dst from link where kind = 'parent_of' and tx_to > 1000000 \
             group by dst having count(*) > 1)"
        ),
        0
    );
    for t in tasks {
        let above = tree::above(&fx.c, fx.n(t)).unwrap();
        prop_assert!(above.iter().all(|p| &p.id != t), "a circle above {}", t);
        // a walk that ended at a task with a parent went round
        if let Some(top) = above.first() {
            let parents = format!(
                "select count(*) from link where kind = 'parent_of' and tx_to > 1000000 and dst = {}",
                top.n
            );
            prop_assert_eq!(fx.count(&parents), 0);
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Random trees, moves, links, unlinks and grants, by the user and by two agents.
    #[test]
    fn random_acts_make_no_circle_no_second_parent_and_no_new_reach(
        acts in proptest::collection::vec((0..5u8, 0..3usize, 0..64usize, 0..64usize), 1..60),
    ) {
        let mut fx = Fx::new();
        let agents = SESSIONS.map(|s| fx.agent(s));
        let user = fx.user(fx.a);
        let mut tasks: Vec<String> = (0..5).map(|i| fx.task(&agents[0], &format!("{i}"))).collect();
        let mut grants: Vec<i64> = Vec::new();
        for (act, who, a, b) in acts {
            let caller = if who < 2 { &agents[who] } else { &user };
            let (x, y) = (tasks[a % tasks.len()].clone(), tasks[b % tasks.len()].clone());
            let before = reached(&fx, &grants, &tasks);
            let mut born = None;
            let done = match act {
                0 => fx.move_one(caller, &x, (x != y).then_some(y.as_str()), None).map(drop),
                1 => fx
                    .run(caller, TaskOp::Link { src: x, kind: "parent_of".into(), dst: y })
                    .map(drop),
                2 => fx
                    .run(caller, TaskOp::Unlink { src: x, kind: "parent_of".into(), dst: y })
                    .map(drop),
                3 => {
                    // the user's act, whoever's turn it is
                    let n = fx.n(&x);
                    fx.write_grant(SESSIONS[b % 2], What::Task(n), &["link"]);
                    grants.push(n);
                    continue;
                }
                _ => {
                    let mut op = create("new");
                    if let TaskOp::Create { parent, .. } = &mut op {
                        *parent = Some(x);
                    }
                    fx.run(caller, op).map(|made| {
                        if let TaskAnswer::Done { id, .. } = made {
                            born = Some(id);
                        }
                    })
                }
            };
            tasks.extend(born.clone());
            if who < 2 {
                let new = born.map(|id| fx.n(&id));
                for pair in reached(&fx, &grants, &tasks) {
                    prop_assert!(
                        before.contains(&pair) || new == Some(pair.1),
                        "act {act} of an agent: a grant reaches one task more: {pair:?}, {done:?}"
                    );
                }
            }
            one_tree(&fx, &tasks)?;
        }
    }
}

// ------------------------------------------------------------------------------------------- types, parents, many tasks

fn typed(op: TaskOp, word: &str) -> TaskOp {
    TaskOp::Typed {
        op: Box::new(op),
        word: word.into(),
    }
}

impl Fx {
    /// A task TITLE of CALLER's with the type WORD: its id.
    fn typed_task(&mut self, caller: &Caller, title: &str, word: &str) -> String {
        match ok(self.run(caller, typed(create(title), word))) {
            TaskAnswer::Done { id, .. } => id,
            other => panic!("{other:?}"),
        }
    }

    fn word(&self, id: &str) -> Option<String> {
        tree::type_of(&self.ent(id)).map(str::to_owned)
    }

    fn move_one(
        &mut self,
        caller: &Caller,
        id: &str,
        parent: Option<&str>,
        from: Option<&str>,
    ) -> Result<TaskAnswer, WriteError> {
        let moves = vec![tree::MoveOne {
            id: id.into(),
            parent: parent.map(str::to_owned),
            from: from.map(str::to_owned),
        }];
        self.run(caller, TaskOp::Move { moves })
    }

    /// The parent of ID, when it has one.
    fn parent(&self, id: &str) -> Option<String> {
        let above = tree::above(&self.c, self.n(id)).unwrap();
        above.last().map(|p| p.id.clone())
    }

    /// A `parent_of` that no check saw, as a store can hold it.
    fn raw_parent(&mut self, parent: &str, child: &str) {
        let (p, c) = (self.n(parent), self.n(child));
        self.write(TxMeta::new("hub", Class::System, "test"), |tx| {
            urdr::graph::link::add(tx, p, "parent_of", c, None, Origin::Recorded, None)
        });
    }

    fn set(&mut self, items: Vec<tree::SetItem>) -> Result<TaskAnswer, WriteError> {
        let user = self.user(self.a);
        self.run(&user, TaskOp::Set { items })
    }
}

fn item(id: &str, ver: i64) -> tree::SetItem {
    tree::SetItem {
        id: id.into(),
        ver,
        ..tree::SetItem::default()
    }
}

/// The fields that a `set` found changed, each with who changed it.
fn clashed(r: Result<TaskAnswer, WriteError>) -> Vec<(String, String)> {
    match r {
        Ok(TaskAnswer::SetConflict { conflicts }) => {
            conflicts.into_iter().map(|c| (c.field, c.by)).collect()
        }
        other => panic!("not a conflict: {other:?}"),
    }
}

#[test]
fn a_type_is_one_line_and_has_no_secret() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let t = fx.typed_task(&agent, "One", " bug\n fix ");
    assert_eq!(fx.word(&t).as_deref(), Some("bug fix"));
    let user = fx.user(fx.a);
    let theirs = fx.task(&user, "The user's");
    ok(fx.update(&user, &theirs, |_| {}));
    let ver = fx.ver(&theirs);
    let change = |ver| TaskOp::Update {
        id: theirs.clone(),
        ver,
        title: None,
        body: None,
        priority: None,
        acceptance: None,
        status: None,
    };
    // a type is as free as a label: also on the user's task
    ok(fx.run(&agent, typed(change(ver), "idea")));
    assert_eq!(fx.word(&theirs).as_deref(), Some("idea"));
    let long = "x".repeat(tree::TYPE_MAX + 1);
    let said = no(fx.run(&agent, typed(change(fx.ver(&theirs)), &long)));
    assert!(said.contains("at most"), "{said}");
    let key = concat!("AKIA", "IOSFODNN7EXAMPLE");
    let said = no(fx.run(&agent, typed(change(fx.ver(&theirs)), key)));
    assert!(said.contains("secret"), "{said}");
    ok(fx.run(&agent, typed(change(fx.ver(&theirs)), "  ")));
    assert_eq!(fx.word(&theirs), None);
}

#[test]
fn a_type_takes_the_spelling_of_the_project() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let first = fx.typed_task(&agent, "One", "Épic");
    let second = fx.typed_task(&agent, "Two", "épic");
    assert_eq!(fx.word(&second).as_deref(), Some("Épic"));
    let other = fx.agent_in("s2", Some(fx.b));
    let there = fx.typed_task(&other, "Three", "épic");
    assert_eq!(fx.word(&there).as_deref(), Some("épic"));
    assert_eq!(fx.word(&first).as_deref(), Some("Épic"));
}

#[test]
fn a_type_never_sets_the_kind_of_work_and_no_gate_reads_it() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let plain = fx.task(&agent, "No type");
    for word in ["design", "bugfix", "trivial", "feature"] {
        let t = fx.typed_task(&agent, word, word);
        let mut data = fx.ent(&t).data;
        assert_eq!(
            data.as_object_mut().unwrap().remove("type"),
            Some(json!(word))
        );
        assert_eq!(data, fx.ent(&plain).data);
    }
}

#[test]
fn a_circle_of_parents_is_refused_with_its_path() {
    for depth in [2, 200] {
        let mut fx = Fx::new();
        let agent = fx.agent("s1");
        let chain: Vec<String> = (0..depth)
            .map(|i| fx.task(&agent, &format!("{i}")))
            .collect();
        for pair in chain.windows(2) {
            fx.link(&agent, &pair[0], "parent_of", &pair[1]);
        }
        let (top, bottom) = (&chain[0], &chain[depth - 1]);
        let said = no(fx.run(
            &agent,
            TaskOp::Link {
                src: bottom.clone(),
                kind: "parent_of".into(),
                dst: top.clone(),
            },
        ));
        assert!(
            said.contains("circle") && said.contains(&chain[1]),
            "{said}"
        );
        let said = no(fx.move_one(&agent, top, Some(bottom), None));
        assert!(said.contains("circle") && said.contains(bottom), "{said}");
        let said = no(fx.move_one(&agent, top, Some(top), None));
        assert!(!said.is_empty());
        assert_eq!(fx.parent(top), None);
    }
}

#[test]
fn a_second_parent_is_refused_with_the_name_of_the_first() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let [first, second, child] = ["one", "two", "three"].map(|t| fx.task(&agent, t));
    fx.link(&agent, &first, "parent_of", &child);
    let said = no(fx.run(
        &agent,
        TaskOp::Link {
            src: second.clone(),
            kind: "parent_of".into(),
            dst: child.clone(),
        },
    ));
    assert!(said.contains(&first), "{said}");
    // the same link again is no second parent
    fx.link(&agent, &first, "parent_of", &child);
}

#[test]
fn a_move_of_500_tasks_is_one_transaction_and_one_refusal_writes_nothing() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let top = fx.task(&agent, "Top");
    let mut moves: Vec<tree::MoveOne> = (0..500)
        .map(|i| tree::MoveOne {
            id: fx.task(&agent, &format!("{i}")),
            parent: Some(top.clone()),
            from: None,
        })
        .collect();
    let links = "select count(*) from link where kind = 'parent_of'";
    let last = moves[499].clone();
    moves[499].parent = Some("task:al-nothere".into());
    no(fx.run(
        &agent,
        TaskOp::Move {
            moves: moves.clone(),
        },
    ));
    assert_eq!(fx.count(links), 0);
    moves[499] = last;
    let answer = ok_moved(fx.run(
        &agent,
        TaskOp::Move {
            moves: moves.clone(),
        },
    ));
    assert_eq!(answer.len(), 500);
    assert_eq!(fx.count(links), 500);
    assert_eq!(
        fx.count("select count(distinct tx_from) from link where kind = 'parent_of'"),
        1
    );
    moves.push(tree::MoveOne {
        id: top.clone(),
        ..tree::MoveOne::default()
    });
    let said = no(fx.run(&agent, TaskOp::Move { moves }));
    assert!(said.contains("500"), "{said}");
}

fn ok_moved(r: Result<TaskAnswer, WriteError>) -> Vec<tree::Touched> {
    match r {
        Ok(TaskAnswer::Moved { moved, .. }) => moved,
        other => panic!("not moved: {other:?}"),
    }
}

#[test]
fn a_move_with_from_is_refused_after_another_move_and_names_who() {
    let mut fx = Fx::new();
    let (a, b) = (fx.agent("a"), fx.agent("b"));
    let [first, second, child] = ["one", "two", "three"].map(|t| fx.task(&a, t));
    ok_moved(fx.move_one(&a, &child, Some(&first), Some("")));
    let moved = ok_moved(fx.move_one(&b, &child, Some(&second), Some(&first)));
    assert_eq!(moved[0].from.as_deref(), Some(first.as_str()));
    let said = no(fx.move_one(&a, &child, None, Some(&first)));
    assert!(said.contains("agent:b") && said.contains(&second), "{said}");
    ok_moved(fx.move_one(&b, &child, None, Some(&second)));
    let said = no(fx.move_one(&a, &child, Some(&first), Some(&second)));
    assert!(said.contains("agent:b"), "{said}");
}

#[test]
fn an_agent_cannot_bring_a_task_under_a_grant() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let user = fx.user(fx.a);
    let chain: Vec<String> = (0..100).map(|i| fx.task(&user, &format!("{i}"))).collect();
    for pair in chain.windows(2) {
        fx.link(&user, &pair[0], "parent_of", &pair[1]);
    }
    let mine = fx.task(&agent, "Mine");
    let theirs = fx.task(&user, "The user's");
    fx.link(&user, &mine, "parent_of", &theirs);
    let n = fx.n(&chain[0]);
    let grant = fx.write_grant("s1", What::Task(n), &["link", "update.body"]);
    let deep = &chain[99];
    let said = no(fx.move_one(&agent, &mine, Some(deep), None));
    assert!(said.contains("only the user"), "{said}");
    let said = no(fx.run(
        &agent,
        TaskOp::Link {
            src: deep.clone(),
            kind: "parent_of".into(),
            dst: mine.clone(),
        },
    ));
    assert!(said.contains("only the user"), "{said}");
    match fx.move_one(&user, &mine, Some(deep), None) {
        Ok(TaskAnswer::Moved { gained, .. }) => {
            assert_eq!(gained.len(), 1);
            assert_eq!(
                (gained[0].grant.as_str(), gained[0].tasks),
                (grant.as_str(), 2)
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_plan_is_no_new_parent_and_its_parts_do_not_move() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let [part, other] = ["part", "other"].map(|t| fx.task(&agent, t));
    let home = Home::project(fx.a);
    fx.write(TxMeta::new("hub", Class::System, "test"), |tx| {
        entity::create(
            tx,
            EntityNew {
                id: "plan:p".into(),
                kind: "plan".into(),
                home,
                title: Some("P".into()),
                status: None,
                body: None,
                priority: None,
                assignee: None,
                data: json!({}),
                origin: Origin::Recorded,
                source: None,
            },
        )
    });
    no(fx.move_one(&agent, &other, Some("plan:p"), None));
    fx.raw_parent("plan:p", &part);
    let said = no(fx.move_one(&agent, &part, None, None));
    assert!(said.contains("plan_write"), "{said}");
    ok_moved(fx.move_one(&agent, &other, Some(&part), None));
}

#[test]
fn a_circle_in_the_store_ends_each_walk() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let [one, two, three] = ["one", "two", "three"].map(|t| fx.task(&agent, t));
    fx.raw_parent(&one, &two);
    fx.raw_parent(&two, &one);
    // a grant elsewhere, so that the agent's move reads the grants' walk and gains nothing
    let n = fx.n(&three);
    fx.write_grant("s1", What::Task(n), &["link"]);
    let n = fx.n(&one);
    assert_eq!(tree::above(&fx.c, n).unwrap().len(), 1);
    assert_eq!(tree::below(&fx.c, n).unwrap(), (0, 0));
    ok_moved(fx.move_one(&agent, &three, Some(&two), None));
    ok_moved(fx.move_one(&agent, &two, None, None));
    assert_eq!(fx.parent(&two), None);
}

#[test]
fn two_parents_in_the_store_give_the_rights_of_the_oldest_link() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let other = fx.agent_in("s2", Some(fx.b));
    // the newer parent is the older entity
    let [newer, older, child] = ["newer", "older", "child"].map(|t| fx.task(&user, t));
    fx.raw_parent(&older, &child);
    fx.raw_parent(&newer, &child);
    let n = fx.n(&newer);
    fx.write_grant("s2", What::Task(n), &["note"]);
    let note = || TaskOp::Note {
        id: child.clone(),
        text: "seen".into(),
    };
    no(fx.run(&other, note()));
    let n = fx.n(&older);
    fx.write_grant("s2", What::Task(n), &["note"]);
    ok(fx.run(&other, note()));
}

#[test]
fn a_grant_on_a_parent_reaches_level_200() {
    let mut fx = Fx::new();
    let user = fx.user(fx.a);
    let other = fx.agent_in("s2", Some(fx.b));
    let chain: Vec<String> = (0..200).map(|i| fx.task(&user, &format!("{i}"))).collect();
    for pair in chain.windows(2) {
        fx.link(&user, &pair[0], "parent_of", &pair[1]);
    }
    let n = fx.n(&chain[0]);
    fx.write_grant("s2", What::Task(n), &["note"]);
    ok(fx.run(
        &other,
        TaskOp::Note {
            id: chain[199].clone(),
            text: "seen".into(),
        },
    ));
}

#[test]
fn an_agent_cannot_close_a_parent_with_open_parts_by_any_door() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let parent = fx.task(&agent, "Parent");
    let lease = fx.claim(&agent, &parent);
    let part = fx.task(&agent, "Part");
    fx.link(&agent, &parent, "parent_of", &part);
    let ver = fx.ver(&parent);
    let said = no(fx.run(
        &agent,
        TaskOp::Complete {
            id: parent.clone(),
            lease,
            note: None,
        },
    ));
    assert!(said.contains(&part), "{said}");
    for status in ["done", "dropped"] {
        let said = no(fx.update(&agent, &parent, |f| f.status = Some(status.into())));
        assert!(said.contains(&part), "{status}: {said}");
    }
    for status in ["accepted", "superseded"] {
        no(fx.update(&agent, &parent, |f| f.status = Some(status.into())));
    }
    let said = no(fx.run(
        &agent,
        TaskOp::Split {
            id: parent.clone(),
            ver,
            parts: vec!["Other".into()],
            mode: Some("replace".into()),
        },
    ));
    assert!(said.contains(&part), "{said}");
    assert_eq!(fx.ver(&parent), ver);
    // the user closes it
    let user = fx.user(fx.a);
    ok(fx.run(
        &user,
        TaskOp::Reassign {
            id: parent.clone(),
            ver,
            to: None,
            note: "mine".into(),
        },
    ));
    ok(fx.update(&user, &parent, |f| f.status = Some("done".into())));
}

#[test]
fn a_set_of_a_field_passes_a_heartbeat_and_stops_at_a_change_of_the_same_field() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let user = fx.user(fx.a);
    let t = fx.task(&user, "Old");
    let lease = fx.claim(&agent, &t);
    let ver = fx.ver(&t);
    ok(fx.run(
        &agent,
        TaskOp::Heartbeat {
            id: t.clone(),
            lease,
        },
    ));
    assert!(fx.ver(&t) > ver, "a heartbeat is a new version");
    let fields = |ver| tree::SetItem {
        title: Some("New".into()),
        word: Some("bug".into()),
        add: vec!["ui".into()],
        ..item(&t, ver)
    };
    match fx.set(vec![fields(ver)]) {
        Ok(TaskAnswer::Set { set }) => assert_eq!(set[0].ver, fx.ver(&t)),
        other => panic!("{other:?}"),
    }
    let e = fx.ent(&t);
    assert_eq!(
        (e.title.as_deref(), fx.word(&t)),
        (Some("New"), Some("bug".into()))
    );
    assert_eq!(labels_of(&e), ["ui"]);
    // the same fields again from the old version: each names who changed it
    let by = |field: &str| (field.to_owned(), "user".to_owned());
    assert_eq!(
        clashed(fx.set(vec![fields(ver)])),
        [by("title"), by("type"), by("labels")]
    );
    // another field passes
    ok_set(fx.set(vec![tree::SetItem {
        priority: Some(1),
        ..item(&t, ver)
    }]));
}

fn ok_set(r: Result<TaskAnswer, WriteError>) {
    assert!(matches!(r, Ok(TaskAnswer::Set { .. })), "{r:?}");
}

#[test]
fn a_set_of_a_state_stops_at_any_change_of_the_holder() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let user = fx.user(fx.a);
    let t = fx.task(&user, "Mine");
    let ver = fx.ver(&t);
    let lease = fx.claim(&agent, &t);
    ok(fx.run(
        &agent,
        TaskOp::Release {
            id: t.clone(),
            lease,
            note: None,
        },
    ));
    let said = clashed(fx.set(vec![tree::SetItem {
        status: Some("done".into()),
        ..item(&t, ver)
    }]));
    assert_eq!(said[0].0, "status");
}

#[test]
fn a_set_with_a_held_part_writes_nothing_and_names_it() {
    let mut fx = Fx::new();
    let agent = fx.agent("s1");
    let user = fx.user(fx.a);
    let free = fx.task(&user, "Free");
    let held = fx.task(&user, "Held");
    fx.claim(&agent, &held);
    let drop = |id: &str| tree::SetItem {
        status: Some("dropped".into()),
        ..item(id, fx.ver(id))
    };
    let items = vec![drop(&free), drop(&held)];
    let said = no(fx.set(items));
    assert!(said.contains(&held), "{said}");
    assert_eq!(fx.ent(&free).status.as_deref(), Some("open"));
    no(fx.run(
        &agent,
        TaskOp::Set {
            items: vec![item(&free, 1)],
        },
    ));
}
