use super::*;
use vordr::facts::Facts;
use vordr::pack::{Check, Rule};
use vordr::rows::{Row as VRow, parse};

fn ev(kind: &str, sel: &str, rows: Vec<VRow>) -> Evidence {
    Evidence {
        kind: kind.into(),
        task: "task:J#1".into(),
        job: "x".into(),
        facts: Facts {
            tree_key: "T".into(),
            env_stamp: "e".into(),
            platform: "linux-x86_64/local".into(),
            selector: sel.into(),
        },
        rows,
        truncated: false,
        at: 1.0,
        note: None,
    }
}

fn pack() -> Pack {
    let rule = |id: &str| Rule {
        id: id.into(),
        kind: "enforced".into(),
        doc: format!("{id} doc"),
    };
    Pack {
        name: "drgnx-org".into(),
        version: 4,
        rules: vec![rule("red-first"), rule("author-check"), rule("review")],
        author_check: vec![Check {
            name: "build".into(),
            dir: String::new(),
            run: vec!["bin/drgnx".into(), "build".into()],
        }],
        ..Pack::default()
    }
}

fn task(n: i64, status: &str) -> TaskFacts {
    TaskFacts {
        id: format!("task:J#{n}"),
        n,
        title: format!("Task {n}"),
        status: status.into(),
        agent: Some("Sonnet".into()),
        ..TaskFacts::default()
    }
}

fn chips(c: &[Cell; 6]) -> Vec<(Chip, &str)> {
    c.iter().map(|c| (c.chip, c.text.as_str())).collect()
}

/// [D] A task's cells: queued waits; a red run is red first's evidence; the build is the newest run; the author
/// check counts its checks green at their newest runs; a held task says why; a pack without a gate shows `—`.
#[test]
fn a_tasks_cells_read_its_evidence_under_the_pack() {
    let p = pack();
    let q = task(0, "open");
    assert_eq!(
        chips(&cells(&q, Some(&p))),
        [
            (Chip::Wait, "queued"),
            (Chip::Wait, "—"),
            (Chip::Wait, "—"),
            (Chip::Wait, "—"),
            (Chip::Wait, "—"),
            (Chip::Wait, "at plan end")
        ]
    );
    // a review the pack routes (not gating) still happens at the plan's end; advice shows none
    for (kind, want) in [("routing", "at plan end"), ("advice", "—")] {
        let mut r = pack();
        r.rules
            .iter_mut()
            .filter(|x| x.id == "review")
            .for_each(|x| x.kind = kind.into());
        assert_eq!(cells(&q, Some(&r))[5].text, want, "{kind}");
    }
    let build = selector_of(&p.author_check[0]);
    let mut t = task(1, "in-review");
    t.evidence = vec![
        ev(
            "red",
            "s",
            parse("test a::x ... FAILED\ntest a::y ... FAILED\n"),
        ),
        ev("green", &build, parse("test b::build ... ok\n")),
        ev(
            "green",
            "s",
            parse("test a::x ... ok\ntest a::y ... ok\ntest a::z ... ok\n"),
        ),
    ];
    t.queue = Queue::Batch;
    assert_eq!(
        chips(&cells(&t, Some(&p))),
        [
            (Chip::Ok, "sent"),
            (Chip::Ok, "2 failed · base"),
            (Chip::Ok, "3 pass"),
            (Chip::Ok, "1/1"),
            (Chip::Run, "checking"),
            (Chip::Wait, "at plan end")
        ]
    );
    // no red at review: red first holds; a gate card's words go in the merge column
    let mut h = task(5, "in-review");
    h.held = Some("no red for its test commit".into());
    let c = cells(&h, Some(&p));
    assert_eq!(
        (c[1].chip, c[1].text.as_str()),
        (Chip::Held, "no red · held")
    );
    // the author check waits for the red; the merge column says held (why is the needs-you chip's and the tile's)
    assert_eq!((c[3].chip, c[3].text.as_str()), (Chip::Na, "waits red"));
    assert_eq!((c[4].chip, c[4].text.as_str()), (Chip::Held, "held"));
    // no pack: no gates
    let none = cells(&t, None);
    assert_eq!(
        (none[1].chip, none[3].chip, none[5].chip),
        (Chip::Na, Chip::Na, Chip::Na)
    );
    assert_eq!(
        cells(&task(2, "done"), Some(&p))[4],
        cell(Chip::Ok, "merged")
    );
}

fn flow() -> Flow {
    let mut held = task(5, "in-review");
    held.held = Some("no red".into());
    held.card = Some(42);
    Flow {
        job: "J".into(),
        title: "Search view".into(),
        pack: Some(pack()),
        tasks: vec![task(1, "running"), held, task(8, "open")],
        batch: vec![Member {
            label: "T2".into(),
            title: "Open buffers".into(),
            tip: "7d21c0e".into(),
            said: Some("trial merge clean".into()),
        }],
        groups: None,
        push: None,
        machines: vec![],
        cost: None,
        agents: None,
        ordered: false,
        base: None,
    }
}

/// [D] The run's line carries its meta chips: how many agents it runs at once, "in order" when the user set one,
/// then the tasks done and its base (short); before any task started, neither agents nor base.
#[test]
fn the_runs_line_says_its_agents_order_and_base() {
    let head = |f: &Flow| {
        let (rows, _) = flow_rows(f, &env(1.0), &fonts());
        rows.into_iter()
            .find(|r| r.key == "head")
            .expect("head")
            .text
    };
    let t = head(&Flow {
        agents: Some(1),
        ordered: true,
        base: Some("4fe72a5aa1".into()),
        ..flow()
    });
    assert!(t.contains("one agent · in order"), "{t}");
    assert!(t.contains("base 4fe72a5") && !t.contains("4fe72a5a"), "{t}");
    assert!(
        t.find("in order") < t.find("done") && t.find("done") < t.find("base"),
        "{t}"
    );
    let t = head(&Flow {
        agents: Some(3),
        ..flow()
    });
    assert!(
        t.contains("3 agents") && !t.contains("in order") && !t.contains("base"),
        "{t}"
    );
    let t = head(&flow());
    assert!(!t.contains("agent"), "{t}");
}

fn fonts() -> rodd::fit::FontSet {
    let mut f = rodd::fit::FontSet::new();
    f.set_role(rodd::fit::UI, None, 7.0);
    f
}

fn check(name: &str) -> Check {
    Check {
        name: name.into(),
        dir: String::new(),
        run: vec!["bin/drgnx".into(), "test".into(), name.into()],
    }
}

/// A run of CHECK at TREE on MACHINE, its rows passing or not.
fn run_of(c: &Check, tree: &str, machine: &str, ok: bool) -> Evidence {
    let mut e = ev(
        if ok { "green" } else { "red" },
        &selector_of(c),
        parse(if ok {
            "test g::a ... ok\n"
        } else {
            "test g::a ... FAILED\n"
        }),
    );
    e.facts.tree_key = tree.into();
    e.facts.platform = format!("linux-x86_64/{machine}");
    e
}

/// [D] The table's rows have the mockup's padding: a task row is 30 logical px high, the column heads 24, by a
/// strut (a 1 px space that high) first on the row, at the window's scale; a terminal has none.
#[test]
fn the_tables_rows_are_padded_to_the_mockups_heights() {
    for scale in [1.0, 2.0] {
        let (rows, _) = flow_rows(&flow(), &env(scale), &fonts());
        let strut = |key: &str| {
            let r = rows.iter().find(|r| r.key == key).expect(key);
            r.spaces.first().copied()
        };
        let px = |v: f32| (v * scale).round() as u32;
        assert_eq!(
            strut("task:task:J#1"),
            Some((0, 1, px(30.0))),
            "scale {scale}"
        );
        assert_eq!(strut("cols"), Some((0, 1, px(24.0))), "scale {scale}");
    }
    let mut tty = env(1.0);
    tty.display = Display::Tty;
    let (rows, _) = flow_rows(&flow(), &tty, &fonts());
    assert!(rows.iter().all(|r| r.spaces.is_empty()));
}

/// [D] The columns fit the window: in a window that holds the cells and a third for the titles, each gate column is
/// as wide as its widest cell (whole), the agent's as its widest agent, and the task column takes the rest, a title
/// longer than that cut to it.
#[test]
fn the_columns_fit_the_window_and_the_task_column_gives_way() {
    let mut f = flow();
    f.tasks[0].title =
        "A task with a title far too long for a narrow window's task column".into();
    f.tasks[0].evidence = vec![ev("red", "s", parse("test a::x ... FAILED\n"))];
    for scale in [1.0, 2.0] {
        let mut e = env(scale);
        // the env's fonts are its scale's (device px)
        let mut m = rodd::fit::FontSet::new();
        m.set_role(rodd::fit::UI, None, 7.0 * scale);
        let mut wide = e.clone();
        wide.width_px = 100_000;
        let natural = 100_000 - columns(&tasks(&f), &wide, &m).0[1];
        e.width_px = natural * 3 / 2 + 3;
        let (rows, _) = flow_rows(&f, &e, &m);
        let t1 = &rows[3];
        let stops: Vec<u32> = t1.stops.iter().map(|s| s.1).collect();
        assert!(stops.windows(2).all(|w| w[0] < w[1]), "{stops:?}");
        // the last column's widest cell ends inside the window
        let review = rodd::fit::width(&m, rodd::fit::UI, " at plan end ") as u32;
        assert!(
            stops[6] + review <= e.width_px,
            "scale {scale}: {stops:?} + {review} > {}",
            e.width_px
        );
        // the cells are whole; the title gave way
        assert!(t1.text.contains("1 failed · base"), "{}", t1.text);
        assert!(
            t1.text.contains("A task") && t1.text.contains('…'),
            "scale {scale}: {}",
            t1.text
        );
        assert!(!rows[4].text.contains("no red · h…"), "{}", rows[4].text);
    }
}

/// [D] The gate columns give way to the titles before the titles give way (as in the mockup): in a window too
/// narrow for both, a title of a usual length stays whole and the widest cells are cut instead, each within its
/// column; a title longer than its column's share is still cut, and in a very narrow window the title gives way
/// too, down to the least the task column keeps.
#[test]
fn the_columns_give_way_to_the_titles_before_the_titles_do() {
    let mut f = flow();
    f.tasks[0].title = "Open buffers in the model".into();
    f.tasks[0].evidence = vec![ev("red", "s", parse("test a::x ... FAILED\n"))];
    f.tasks[1].title =
        "A task with a title far too long for any task column's share of a window".into();
    for scale in [1.0, 2.0] {
        let mut e = env(scale);
        let mut m = rodd::fit::FontSet::new();
        m.set_role(rodd::fit::UI, None, 7.0 * scale);
        // the natural cells and the whole title don't both fit here
        let title = rodd::fit::width(&m, rodd::fit::UI, "T1  Open buffers in the model") as u32;
        let natural = {
            let mut wide = e.clone();
            wide.width_px = 100_000;
            let (at, _) = columns(&tasks(&f), &wide, &m);
            100_000 - at[1]
        };
        e.width_px = natural + title / 2;
        let (rows, _) = flow_rows(&f, &e, &m);
        let (t1, t5) = (&rows[3], &rows[4]);
        assert!(
            t1.text.contains("Open buffers in the model"),
            "scale {scale}: {}",
            t1.text
        );
        assert!(
            t5.text.contains("A task") && t5.text.contains('…'),
            "scale {scale}: {}",
            t5.text
        );
        let stops: Vec<u32> = t1.stops.iter().map(|s| s.1).collect();
        assert!(stops.windows(2).all(|w| w[0] < w[1]), "{stops:?}");
        // each cell ends before the next column starts, the last inside the window
        for row in [t1, t5] {
            let mut ends = row.stops.iter().map(|s| s.1).skip(1).chain([e.width_px]);
            for (i, s) in row.stops.iter().enumerate() {
                let next = ends.next().unwrap();
                let from = s.0 as usize + 1;
                let upto = row
                    .stops
                    .get(i + 1)
                    .map_or(row.text.chars().count(), |n| n.0 as usize);
                let cell: String = row
                    .text
                    .chars()
                    .skip(from)
                    .take(upto.saturating_sub(from))
                    .collect();
                let w = rodd::fit::width(&m, rodd::fit::UI, cell.trim_end()) as u32;
                assert!(
                    s.1 + w <= next,
                    "scale {scale}: {cell:?} at {} + {w} > {next}",
                    s.1
                );
            }
        }
        // very narrow: the title gives way too, the task column keeps its least
        e.width_px = natural / 2;
        let (rows, _) = flow_rows(&f, &e, &m);
        assert!(
            rows[3].stops[0].1 >= dpx(&e, TASK_MIN),
            "{:?}",
            rows[3].stops
        );
    }
}

/// [D] A member's note names the job's tasks by their labels, and adds what the merge-notes check found.
#[test]
fn a_members_note_names_tasks_by_label_and_adds_the_audit() {
    let names = [("j#1", "T1"), ("j#10", "T10")].map(|(a, b)| (a.to_string(), b.to_string()));
    assert_eq!(
        note(Some("j#10 merges first"), None, &names).as_deref(),
        Some("T10 merges first")
    );
    assert_eq!(
        note(Some("waits for the batch ahead (j#1, j#10)"), None, &names).as_deref(),
        Some("waits for the batch ahead (T1, T10)")
    );
    assert_eq!(
        note(
            Some("trial merge clean"),
            Some("1 hunk by intent · notes"),
            &names
        )
        .as_deref(),
        Some("trial merge clean · 1 hunk by intent · notes")
    );
    assert_eq!(note(None, None, &names), None);
}

/// [D] The batch and the line gate: the batch's heading with its affected groups' chip (green of listed at the
/// combined tree), a row per member (its tip, title and what the queue said to it), a row per machine with each
/// group's tick; the line gate's heading with its tiers' chip at the line's head, a row per machine, and a note
/// that the push stays the user's.  A pack without a push gate has no line gate.
#[test]
fn the_batch_and_the_line_gate_show_their_runs_per_machine() {
    let mut f = flow();
    let (unit, gui) = (check("unit"), check("gui"));
    f.pack.as_mut().unwrap().rules.push(Rule {
        id: "push-gate".into(),
        kind: "enforced".into(),
        doc: "One full run before a push".into(),
    });
    f.pack.as_mut().unwrap().push_tiers = vec![unit.clone(), gui.clone()];
    f.groups = Some(Runs {
        at: "B".into(),
        checks: vec![unit.clone(), gui.clone()],
        evidence: vec![
            run_of(&unit, "B", "desktop", true),
            run_of(&gui, "B", "mac-mini", false),
        ],
    });
    f.push = Some(Runs {
        at: "L".into(),
        checks: vec![unit.clone(), gui.clone()],
        evidence: vec![
            run_of(&unit, "L", "desktop", true),
            run_of(&gui, "L", "desktop", true),
        ],
    });
    let e = env(1.0);
    let (rows, _) = flow_rows(&f, &e, &fonts());
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    let tail: Vec<&str> = keys[keys.iter().position(|k| *k == "gap").unwrap() + 1..].to_vec();
    // the two cards side by side: the batch's 5 lines (heading, a member, 2 machines, what a red does), the line
    // gate's 3
    assert_eq!(
        tail,
        ["cards:0", "cards:1", "cards:2", "cards:3", "cards:4"]
    );
    let row = |k: &str| rows.iter().find(|r| r.key == k).unwrap();
    let text: Vec<&str> = tail.iter().map(|k| row(k).text.as_str()).collect();
    assert!(text[0].contains("Merge batch") && text[0].contains("affected groups 1/2"));
    assert!(
        text[0].contains("Line gate") && text[0].contains("green on L"),
        "{}",
        text[0]
    );
    assert!(row("cards:0").runs.iter().any(|r| r.2 == Chip::Err.face()));
    assert!(row("cards:0").runs.iter().any(|r| r.2 == Chip::Ok.face()));
    assert!(
        text[1].contains("T2")
            && text[1].contains("7d21c0e")
            && text[1].contains("trial merge clean")
    );
    assert!(
        text[1].contains("desktop") && text[1].contains("unit"),
        "{}",
        text[1]
    );
    // the batch's machines on its lines 3 and 4 (the line gate's note beside the first)
    assert!(
        text[2].contains("desktop:") && text[2].contains("Pushing needs you"),
        "{}",
        text[2]
    );
    assert!(
        text[3].contains("mac-mini") && text[3].contains("gui"),
        "{}",
        text[3]
    );
    assert!(text.iter().any(|t| t.contains("Pushing needs you")));
    // each card is a ring block on every one of its rows (Glitnir's `glitnir-blocks`), the batch on the left
    // half and the line gate on the right, its rows filled to its edge in the card's face
    let blocks = |r: &Row| -> Vec<Value> {
        r.props
            .iter()
            .filter(|p| p.2 == BLOCK)
            .map(|p| p.3.clone())
            .collect()
    };
    let half = e.width_px / 2;
    for k in &tail[..3] {
        let b = blocks(row(k));
        assert!(
            b.iter().any(|v| v[0] == "ring"
                && v[1] == "batch"
                && v[2] == 0
                && v[3].as_u64().unwrap() < u64::from(half)),
            "{k}: {b:?}"
        );
        assert!(
            b.iter().any(|v| v[0] == "ring"
                && v[1] == "line"
                && v[2].as_u64().unwrap() > u64::from(half)),
            "{k}: {b:?}"
        );
        assert!(row(k).runs.iter().any(|r| r.2 == CARD), "{k}");
        // one face per span: a fill under text would replace its face where the rows are inserted
        let mut runs = row(k).runs.clone();
        runs.sort();
        assert!(runs.windows(2).all(|w| w[0].1 <= w[1].0), "{k}: {runs:?}");
        assert!(
            row(k)
                .runs
                .iter()
                .any(|r| r.2 == CARD_TEXT || r.2 == CARD_HEAD || r.2 == CARD_CODE)
        );
    }
    // the batch's 4th and 5th lines: the line gate has none there, so only the batch's ring
    assert_eq!(blocks(row("cards:3")).len(), 1);
    assert!(row("cards:4").text.contains("On a red"));
    // the headings and every task row carry a rule (a hairline under the row, across the table)
    for k in ["cols", "task:task:J#1", "task:task:J#5", "task:task:J#8"] {
        let b = blocks(row(k));
        assert!(
            b.iter().any(|v| v[0] == "rule" && v[1] == k && v[2] == 0),
            "{k}: {b:?}"
        );
    }
    // no push gate in the pack: no line gate, the batch's card across the table
    let mut g = f.clone();
    g.pack
        .as_mut()
        .unwrap()
        .rules
        .retain(|r| r.id != "push-gate");
    let (rows, _) = flow_rows(&g, &e, &fonts());
    assert!(!rows.iter().any(|r| r.text.contains("Line gate")));
    let c0 = rows.iter().find(|r| r.key == "cards:0").unwrap();
    assert!(
        blocks(c0)
            .iter()
            .any(|v| v[1] == "batch" && v[3].as_u64().unwrap() > u64::from(half))
    );
    // a push gate with no push asked yet says so
    let mut h = f.clone();
    h.push = None;
    let (rows, _) = flow_rows(&h, &e, &fonts());
    assert!(
        rows.iter()
            .any(|r| r.key == "cards:0" && r.text.contains("no push asked"))
    );
}

/// [D] The model: a task node per task, the `flow` form's links up and down, its gates' chips as fields; the held
/// tasks are the list `held` (the needs-you chips).
#[test]
fn the_flow_model_links_tasks_and_lists_the_held() {
    let d = flow_doc(&flow());
    assert_eq!(d.lists["tasks"], ["task:J#1", "task:J#5", "task:J#8"]);
    assert_eq!(d.lists["held"], ["task:J#5"]);
    let nav = |id: &str, n: &str| d.nodes[id]["navs"]["flow"][n].as_str().map(str::to_owned);
    assert_eq!(nav("task:J#1", "down").as_deref(), Some("task:J#5"));
    assert_eq!(nav("task:J#5", "up").as_deref(), Some("task:J#1"));
    assert_eq!(nav("task:J#1", "up"), None);
    let fields = &d.nodes["task:J#5"]["fields"];
    assert!(
        fields
            .as_array()
            .unwrap()
            .contains(&json!(["Red first", "held"])),
        "{fields}"
    );
    assert!(
        fields
            .as_array()
            .unwrap()
            .contains(&json!(["held", "no red"])),
        "{fields}"
    );
}

fn env(scale: f32) -> ViewEnv {
    ViewEnv {
        view: "f".into(),
        class: "c".into(),
        epoch: 1,
        display: Display::Gui,
        scale,
        fonts: vec![],
        cell: (8, 16),
        width_px: (1280.0 * scale) as u32,
        tail: None,
        badge: None,
        palette: vec![],
        tty_widths: vec![],
        tz: String::new(),
        reduced_motion: false,
        hc: false,
        glyphs: Vec::new(),
        ascii: false,
        density: Default::default(),
        attach: false,
        rows_in_sja: false,
        headless: false,
    }
}

/// [D] A heading that does not fit its column is never cut to a stub ("B…", "R…"): the column shows its icon alone (its
/// name in the icon's `help-echo`); one that fits is written whole.  The work-flow scene's widths lint found the stubs.
#[test]
fn a_heading_that_does_not_fit_its_column_shows_its_icon_alone() {
    for scale in [1.0, 2.0] {
        let mut tile = env(scale);
        tile.width_px = (420.0 * scale) as u32;
        let (rows, _) = flow_rows(&flow(), &tile, &fonts());
        let cols = rows.iter().find(|r| r.key == "cols").expect("cols");
        assert!(!cols.text.contains('…'), "scale {scale}: {}", cols.text);
        assert_eq!(cols.images.len(), 6, "scale {scale}");
        let named: Vec<&str> = GATES
            .iter()
            .copied()
            .filter(|g| cols.text.contains(g))
            .collect();
        let echoed = cols.props.iter().filter(|p| p.2 == "help-echo").count();
        assert_eq!(named.len() + echoed, 6, "{named:?} {echoed}: {}", cols.text);
        assert!(
            echoed > 0,
            "a 420 px tile fits no six headings: {}",
            cols.text
        );
        let wide = flow_rows(&flow(), &env(scale), &fonts()).0;
        let wide = wide.iter().find(|r| r.key == "cols").expect("cols");
        assert!(GATES.iter().all(|g| wide.text.contains(g)), "{}", wide.text);
        assert!(wide.props.iter().all(|p| p.2 != "help-echo"));
    }
}

/// [D] The rows: the run's line, the headings (an icon each), a row per task with a chip per gate in its state's
/// face at the column's stop (device px: the scale's), the task's id on the row; then the batch.  Icons are drawn
/// at 14 logical px, each image once; an empty cell is a ring, a held one carries a lock.
#[test]
fn the_flow_rows_put_a_chip_per_gate_at_its_column() {
    for scale in [1.0, 2.0] {
        let (rows, images) = flow_rows(&flow(), &env(scale), &fonts());
        let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "needs",
                "head",
                "cols",
                "task:task:J#1",
                "task:task:J#5",
                "task:task:J#8",
                "gap",
                "cards:0",
                "cards:1",
                "cards:2",
            ]
        );
        assert!(
            rows[1].text.contains("Search view") && rows[1].text.contains("rules drgnx-org v4")
        );
        let px = |v: f32| (v * scale).round() as u32;
        // every image a row names is in the build's images, once, at 14 logical px
        let named: Vec<ImageId> = rows
            .iter()
            .flat_map(|r| r.images.iter().map(|i| i.1))
            .collect();
        assert!(named.iter().all(|id| images.iter().any(|(i, _)| i == id)));
        let mut ids: Vec<ImageId> = images.iter().map(|(i, _)| *i).collect();
        ids.dedup();
        assert_eq!(ids.len(), images.len());
        assert!(
            images[0].1.contains(&format!("width=\"{}\"", px(14.0))),
            "{}",
            images[0].1
        );
        // six column icons on the headings
        assert_eq!(rows[2].images.len(), 6);
        // the needs-you chips: one per held task, in the held face, carrying the task's id
        let needs = &rows[0];
        assert!(needs.text.contains("T5 held: no red"), "{}", needs.text);
        assert!(needs.runs.iter().any(|r| r.2 == Chip::Held.face()));
        assert!(
            needs
                .props
                .iter()
                .any(|p| p.2 == "drgnx-work-id" && p.3 == json!("task:J#5"))
        );
        let held = &rows[4];
        // the held task's row carries its card, for the actions
        assert!(
            held.props
                .iter()
                .any(|p| p.2 == FaceId::WorkCard.name() && p.3 == json!(42))
        );
        let stops: Vec<u32> = held.stops.iter().map(|s| s.1).collect();
        assert_eq!(stops.len(), 7);
        // at 1280 logical px the task column keeps the mockup's 220 px at least
        assert!(stops[0] >= px(220.0), "scale {scale}: {stops:?}");
        let faces: Vec<&str> = held.runs.iter().map(|r| r.2.as_str()).collect();
        assert!(faces.contains(&Chip::Held.face()), "{faces:?}");
        assert!(faces.contains(&TEXT) && faces.contains(&LABEL), "{faces:?}");
        // the held red-first cell carries a lock; the queued task's empty cells are rings
        assert!(!held.images.is_empty());
        assert!(rows[5].images.len() >= 4, "{:?}", rows[5].images);
        assert!(
            held.props
                .iter()
                .any(|p| p.2 == "drgnx-work-id" && p.3 == json!("task:J#5"))
        );
        assert!(rows[2].text.contains("Red first") && rows[2].text.contains("Merge batch"));
    }
    let empty = Flow {
        tasks: vec![],
        ..flow()
    };
    // no held task: no needs-you row
    assert_eq!(flow_rows(&empty, &env(1.0), &fonts()).0[2].key, "none");
}

/// [D] The strip under the run's line: a chip per held task with its jump key's badge (`g 1` …), the push the line
/// gate leaves to the user once it is green, and at the window's right edge the run's cost against its budget and
/// each machine's load, with a server icon.
#[test]
fn the_strip_says_what_needs_you_and_the_machines_load() {
    let unit = check("unit");
    for scale in [1.0, 2.0] {
        let f = Flow {
            push: Some(Runs {
                at: "9c41e07a".into(),
                checks: vec![unit.clone()],
                evidence: vec![run_of(&unit, "9c41e07a", "desktop", true)],
            }),
            machines: vec![("desk".into(), 4, 6), ("mac-mini".into(), 1, 2)],
            cost: Some((6.2, Some(18.0))),
            ..flow()
        };
        let e = env(scale);
        let (rows, _) = flow_rows(&f, &e, &fonts());
        let strip = &rows[0];
        assert_eq!(strip.key, "needs");
        assert!(strip.text.contains("T5 held: no red"), "{}", strip.text);
        assert!(
            strip.text.contains("push job/J? gate green"),
            "{}",
            strip.text
        );
        assert!(strip.text.contains("$6.20 / $18"), "{}", strip.text);
        assert!(strip.text.contains("desk 4/6") && strip.text.contains("mac-mini 1/2"));
        // the held chip's key badge in the key face
        let g1 = strip.text[..strip.text.find("g1").expect("g1")]
            .chars()
            .count() as u32;
        assert!(
            strip
                .runs
                .iter()
                .any(|r| r.0 <= g1 && g1 < r.1 && r.2 == KEY),
            "{:?}",
            strip.runs
        );
        // a server icon per machine, and the right part starts past the window's middle, ending inside it
        // two flags (the held task, the push) and two servers
        assert!(strip.images.len() >= 4, "{:?}", strip.images);
        let stop = strip.stops.last().expect("a stop").1;
        assert!(stop > e.width_px / 2 && stop < e.width_px, "{stop}");
    }
    // a narrow window: the held reasons give way (ellipsis), the push's words stay whole, and the left part ends
    // before the right part's stop
    let mut f = Flow {
        push: Some(Runs {
            at: "9c41e07a".into(),
            checks: vec![unit.clone()],
            evidence: vec![run_of(&unit, "9c41e07a", "desktop", true)],
        }),
        machines: vec![("desk".into(), 4, 6), ("mac-mini".into(), 1, 2)],
        cost: Some((6.2, Some(18.0))),
        ..flow()
    };
    f.tasks[1].held =
        Some("the gates hold the merge: no red for its test commit, so it waits".into());
    let mut e = env(1.0);
    e.width_px = 900;
    let fs = fonts();
    let (rows, _) = flow_rows(&f, &e, &fs);
    let strip = &rows[0];
    assert!(
        strip.text.contains("push job/J? gate green"),
        "{}",
        strip.text
    );
    assert!(strip.text.contains('…'), "{}", strip.text);
    let (at, stop) = *strip.stops.last().expect("a stop");
    let left: String = strip.text.chars().take(at as usize).collect();
    let icons = strip.images.iter().filter(|i| i.0 < at).count() as u32;
    let px = text_px(&fs, LABEL, &left) + icons * dpx(&e, 14.0);
    assert!(px <= stop, "{px} > {stop}: {left}");
    // narrower still: the cost and the machines give way to what needs you
    e.width_px = 400;
    let (rows, _) = flow_rows(&f, &e, &fs);
    let strip = &rows[0];
    assert!(
        strip.stops.is_empty() && !strip.text.contains("desk 4/6"),
        "{}",
        strip.text
    );
    assert!(
        strip.text.contains("push job/J? gate green"),
        "{}",
        strip.text
    );
    // a push gate not green yet: no push chip; no budget: the cost alone
    let f = Flow {
        cost: Some((1.5, None)),
        ..flow()
    };
    let strip = &flow_rows(&f, &env(1.0), &fonts()).0[0];
    assert!(!strip.text.contains("push job/"));
    assert!(strip.text.contains("$1.50") && !strip.text.contains(" / $"));
}

/// [D] The Rules tile: its heading, the columns, a row per rule (its words, its kind as a chip, how the hub holds
/// it); an enforced rule's chip carries a lock in the ok face, the others are in the accent; no pack says so.
#[test]
fn the_rules_tile_lists_the_pack() {
    let mut f = flow();
    f.pack.as_mut().unwrap().rules[2].kind = "routing".into();
    let (rows, images) = rules_rows(&f, None, &env(1.0), &fonts());
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "rules-head",
            "rules-cols",
            "rule:red-first",
            "rule:author-check",
            "rule:review"
        ]
    );
    assert!(rows[0].text.contains("Rules · drgnx-org v4"));
    assert!(!rows[0].text.contains("Evidence"));
    assert!(rows[1].text.contains("How the hub holds it"));
    // the tile's tabs as the mockup's: the Rules tab, then the selected task's Evidence, muted
    let (rows, _) = rules_rows(&f, Some("task:J#5"), &env(1.0), &fonts());
    assert!(rows[0].text.ends_with("Evidence · T5"), "{}", rows[0].text);
    assert!(
        rows[0].runs.iter().any(|r| r.2 == LABEL),
        "{:?}",
        rows[0].runs
    );
    let red = &rows[2];
    assert!(red.text.contains("red-first doc") && red.text.contains("enforced"));
    assert!(red.text.contains("checked at the merge"));
    assert!(red.runs.iter().any(|r| r.2 == Chip::Ok.face()));
    assert_eq!(red.images.len(), 1);
    assert!(rows[4].runs.iter().any(|r| r.2 == Chip::Run.face()));
    assert!(rows[4].images.is_empty());
    assert!(!images.is_empty());
    let none = Flow {
        pack: None,
        ..flow()
    };
    let (rows, _) = rules_rows(&none, None, &env(1.0), &fonts());
    assert_eq!(rows.len(), 1);
    assert!(rows[0].text.contains("no rule pack"));
}

/// [D] The Rules and Detail tiles cut their words by what the fonts measure, not by the cell: in a font narrower
/// than the cell (7 px for 8) a cut text fills its room, short of it by at most the fit's slack, a glyph and the
/// ellipsis (a scene's check: "rows cut with … whose full text fits").
#[test]
fn the_rules_and_detail_rows_are_cut_by_measure() {
    let fs = fonts();
    let drawn = |text: &str| {
        let cut: String = text.chars().take_while(|c| *c != '…').collect();
        assert!(text.contains('…'), "not cut: {text}");
        text_px(&fs, LABEL, &cut) + 7
    };
    let mut f = flow();
    f.pack.as_mut().unwrap().rules[0].doc = "word ".repeat(80);
    let e = env(1.0);
    let (rows, _) = rules_rows(&f, None, &e, &fs);
    let room = e.width_px * 2 / 5 - 8;
    let px = drawn(&rows[2].text);
    assert!(px + 10 + 7 >= room && px <= room, "{px} of {room}");
    f.tasks[1].base = Some("4fe72a5aa1".into());
    f.tasks[1].commits = vec![CommitFact {
        sha: "a90e3f1aa".into(),
        subject: "search: scope tests ".repeat(10),
        tests: true,
    }];
    let mut tile = env(1.0);
    tile.width_px = 400;
    let rows = detail_tile(&f, "task:J#5", &tile, &fs).0;
    let line = rows
        .iter()
        .find(|r| r.key == "d:commits:1")
        .expect("the commit's row");
    let px = drawn(&line.text);
    assert!(
        px + 10 + 7 >= 400 && px <= 400,
        "{px} of 400: {}",
        line.text
    );
}

/// [D] The detail tile of a held task: its head (id and card on it), why it is held (the card's words and the
/// held gates), what clears it, the evidence so far, and the actions with their keys, the waiver the user's
/// alone; a task the gates don't hold has no hold sections and only the evidence action; an unknown task says so.
/// [D] The detail tile's commits block (base .. tip, each commit with its sha, tests-only ones marked) and its
/// evidence table: a label column (brief, tests, green, red) at a stop, the value after it; no red says "none
/// recorded" in the attention (held) face.
#[test]
fn the_detail_tile_has_the_commits_and_an_evidence_table() {
    let mut f = flow();
    f.tasks[1].base = Some("4fe72a5aa1".into());
    f.tasks[1].commits = vec![
        CommitFact {
            sha: "a90e3f1aa".into(),
            subject: "search: scope tests".into(),
            tests: true,
        },
        CommitFact {
            sha: "7d21c0eaa".into(),
            subject: "search: git scopes".into(),
            tests: false,
        },
    ];
    let mut green = ev(
        "green",
        "cargo test -p s",
        parse("test a::x ... ok\ntest a::y ... ok\n"),
    );
    green.facts.platform = "linux-x86_64/desktop".into();
    f.tasks[1].evidence = vec![green];
    let mut tile = env(1.0);
    tile.width_px = 400;
    let rows = detail_tile(&f, "task:J#5", &tile, &fonts()).0;
    let all: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
    let all = all.join("\n");
    assert!(
        all.contains("base 4fe72a5 .. tip 7d21c0e · 2 commits"),
        "{all}"
    );
    assert!(
        all.contains("1 a90e3f1 tests") && all.contains("2 7d21c0e code"),
        "{all}"
    );
    let row = |label: &str| {
        rows.iter()
            .find(|r| r.key == format!("d:ev:{label}"))
            .unwrap_or_else(|| panic!("no {label} row in\n{all}"))
    };
    for label in ["brief", "tests", "green", "red"] {
        let r = row(label);
        assert!(r.text.starts_with(label), "{}", r.text);
        assert_eq!(r.stops.len(), 1, "{label}: a stop before the value");
    }
    assert!(
        row("brief").text.contains("T5") && row("brief").text.contains("rules drgnx-org v4")
    );
    assert!(
        row("tests").text.contains("cargo test -p s") && row("tests").text.contains("2 rows")
    );
    assert!(row("green").text.contains("desktop") && row("green").text.contains("2 pass"));
    let red = row("red");
    assert!(red.text.contains("none recorded"), "{}", red.text);
    assert!(
        red.runs.iter().any(|r| r.2 == Chip::Held.face()),
        "{:?}",
        red.runs
    );
}

#[test]
fn the_detail_tile_says_why_a_task_is_held_and_what_clears_it() {
    let mut f = flow();
    f.tasks[1].evidence = vec![ev("green", "s", parse("test a::x ... ok\n"))];
    // the tile's width: 50 cells
    let mut tile = env(1.0);
    tile.width_px = 400;
    let rows = detail_tile(&f, "task:J#5", &tile, &fonts()).0;
    let text: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
    let all = text.join("\n");
    assert!(
        text[2].starts_with("T5") && text[2].contains("Task 5"),
        "{all}"
    );
    assert!(
        rows[1]
            .props
            .iter()
            .any(|p| p.2 == FaceId::WorkCard.name() && p.3 == json!(42))
    );
    for want in [
        "Why it is held",
        "no red",
        "Red first: no red",
        "What clears it",
        "test commit",
        "Evidence so far",
        "green",
        "1 pass",
        "Run the red  r",
        "Tell the agent  s",
        "Waive once  w",
        "Evidence  e",
        "yours only",
    ] {
        assert!(all.contains(want), "no {want:?} in\n{all}");
    }
    // each button's key is the kit's key hint (its cap face) inside the button
    for button in [
        "Run the red  r",
        "Tell the agent  s",
        "Waive once  w",
        "Evidence  e",
    ] {
        let row = rows
            .iter()
            .find(|r| r.text.contains(button))
            .expect("a button row");
        let at = row.text[..row.text.find(button).expect("button")]
            .chars()
            .count()
            + button.chars().count()
            - 1;
        let at = at as u32;
        assert!(
            row.runs
                .iter()
                .any(|r| r.0 <= at && at < r.1 && r.2 == FaceId::KitKeyHintCap.name()),
            "{button}: {:?}",
            row.runs
        );
    }
    // the lines fit the tile: none wider than it, as the fonts measure them
    assert!(
        text.iter()
            .all(|t| text_px(&fonts(), LABEL, t) <= tile.width_px),
        "{all}"
    );
    let free = detail_tile(&f, "task:J#1", &tile, &fonts()).0;
    let free_all: Vec<&str> = free.iter().map(|r| r.text.as_str()).collect();
    let free_all = free_all.join("\n");
    assert!(
        !free_all.contains("Why it is held") && !free_all.contains("Waive"),
        "{free_all}"
    );
    assert!(free_all.contains("Evidence  e") && free_all.contains("none recorded"));
    let none = detail_tile(&f, "task:J#99", &tile, &fonts()).0;
    assert_eq!(none.len(), 2);
    assert!(none[1].text.contains("Select a task"));
}

/// [D] A tile too narrow for two buttons side by side puts the second on a row of its own (a 212 px tile drew
/// "Run the red" and "Tell the agent" 3 px past its edge); wide enough, they share one.
#[test]
fn the_detail_tile_s_buttons_wrap_to_its_width() {
    let f = flow();
    let m = fonts();
    let one = button_px(&m, &env(1.0), "Run the red", "r", true);
    let two = button_px(&m, &env(1.0), "Tell the agent", "s", false);
    let gap = text_px(&m, LABEL, " ");
    let keys = |w: u32| {
        let mut tile = env(1.0);
        tile.width_px = w;
        detail_tile(&f, "task:J#5", &tile, &m)
            .0
            .into_iter()
            .filter(|r| r.key.starts_with("d:act"))
            .map(|r| r.key)
            .collect::<Vec<_>>()
    };
    let roomy = one + gap + two + rodd::fit::SLACK as u32;
    assert_eq!(keys(roomy).first().map(String::as_str), Some("d:act"));
    assert!(
        !keys(roomy).contains(&"d:act:2".to_owned()),
        "{:?}",
        keys(roomy)
    );
    let tight = keys(roomy - 3);
    assert!(
        tight.starts_with(&["d:act".to_owned(), "d:act:2".to_owned()]),
        "{tight:?}"
    );
}

/// [D] hub-orchestration.html's detail head: "Sonnet · search-quick" (the model, then the agent's session), and
/// under it the task with the agent's time, spend and context; without them, the task's status.
#[test]
fn the_detail_head_names_the_session_and_the_sub_line_its_time_spend_and_context() {
    let mut f = flow();
    f.tasks[1].agent = Some("Sonnet".into());
    f.tasks[1].session = Some("search-quick".into());
    f.tasks[1].minutes = Some(41);
    f.tasks[1].spend = Some("$0.90".into());
    f.tasks[1].context = Some(88);
    let (rows, _) = detail_tile(&f, "task:J#5", &env(1.0), &fonts());
    assert!(
        rows[1].text.contains("Sonnet · search-quick"),
        "{}",
        rows[1].text
    );
    assert!(
        rows[2].text.ends_with("· 41 min · ≈$0.90 · ctx 88%"),
        "{}",
        rows[2].text
    );
    let (rows, _) = detail_tile(&flow(), "task:J#5", &env(1.0), &fonts());
    assert!(rows[2].text.ends_with("· in-review"), "{}", rows[2].text);
    // a title too long for the tile is cut, never the time, spend and context after it
    f.tasks[1].title = "Git scopes and changed lines ".repeat(8);
    let (rows, _) = detail_tile(&f, "task:J#5", &env(1.0), &fonts());
    assert!(
        rows[2].text.ends_with("· 41 min · ≈$0.90 · ctx 88%"),
        "{}",
        rows[2].text
    );
}

/// [D] The tile is titled as the mockup's (hub-orchestration.html `.tile-h`): the panel icon and "Detail · T5", the
/// task's id, in the heading face; with no task selected, "Detail" alone.
#[test]
fn the_detail_tile_is_titled_with_its_task() {
    let (rows, images) = detail_tile(&flow(), "task:J#5", &env(2.0), &fonts());
    let title = &rows[0];
    assert_eq!(title.key, "d:title");
    assert!(title.text.ends_with("Detail · T5"), "{}", title.text);
    assert_eq!(title.images.len(), 1);
    assert!(images.iter().any(|(id, _)| *id == title.images[0].1));
    assert!(title.runs.iter().any(|r| r.2 == HEAD), "{:?}", title.runs);
    let (rows, _) = detail_tile(&flow(), "task:nope", &env(1.0), &fonts());
    assert!(rows[0].text.ends_with("Detail"), "{}", rows[0].text);
}

/// [D] The detail's action rows are the mockup's (`.detail .acts`: buttons 6 px apart): each as tall as the kit's
/// small button (22 logical px, a strut first on the row; its box fills the row, so a taller row drew a taller button),
/// with a 6 px row of its own between two rows of buttons (the boxes abutted); a terminal has none.
#[test]
fn the_detail_s_action_rows_are_as_tall_as_the_buttons_with_a_gap_between() {
    for scale in [1.0, 2.0] {
        let (rows, _) = detail_tile(&flow(), "task:J#5", &env(scale), &fonts());
        for key in ["d:act", "d:act2"] {
            let r = rows.iter().find(|r| r.key == key).expect(key);
            assert_eq!(
                r.spaces.first().copied(),
                Some((0, 1, (22.0 * scale).round() as u32)),
                "{key} at scale {scale}"
            );
        }
        let at = |key: &str| rows.iter().position(|r| r.key == key).expect(key);
        let gap = &rows[at("d:act") + 1];
        assert_eq!(gap.key, "d:gapact", "scale {scale}");
        assert_eq!(
            gap.spaces.first().copied(),
            Some((0, 1, (6.0 * scale).round() as u32)),
            "scale {scale}"
        );
        assert_eq!(at("d:act2"), at("d:act") + 2, "scale {scale}");
    }
    let mut tty = env(1.0);
    tty.display = Display::Tty;
    let (rows, _) = detail_tile(&flow(), "task:J#5", &tty, &fonts());
    assert!(
        rows.iter()
            .filter(|r| r.key.starts_with("d:act"))
            .all(|r| r.spaces.is_empty())
    );
}

/// [D] The detail's buttons are clickable and small: each carries its command as the kit's action (kind `work-command`,
/// the registry id as its argument), so the kit adds its 4 px hit pads, and the note under them (`Waiving is yours`)
/// has a 6 px row above it.
#[test]
fn the_detail_s_buttons_carry_their_command_and_the_note_has_room_above() {
    let scale = 2.0;
    let (rows, _) = detail_tile(&flow(), "task:J#5", &env(scale), &fonts());
    let want = [
        ("d:act", "Run the red", "work-flow-run-red"),
        ("d:act", "Tell the agent", "work-flow-tell-agent"),
        ("d:act2", "Waive once", "work-flow-waive"),
        ("d:act2", "Evidence", "work-flow-evidence"),
    ];
    for (key, label, command) in want {
        let row = rows.iter().find(|r| r.key == key).expect(key);
        assert!(
            row.props.iter().any(|p| p.2 == "drgnx-action"
                && p.3 == json!(["work-command", command])
                && row.text.contains(label)),
            "{label}: {:?}",
            row.props
        );
    }
    let first = rows.iter().find(|r| r.key == "d:act").expect("d:act");
    assert!(
        first.spaces.iter().any(|s| s.1 == (4.0 * scale) as u32),
        "the hit pad: {:?}",
        first.spaces
    );
    let at = |key: &str| rows.iter().position(|r| r.key == key).expect(key);
    let gap = &rows[at("d:waive:0") - 1];
    assert_eq!(gap.key, "d:gapnote");
    assert_eq!(
        gap.spaces.first().copied(),
        Some((0, 1, (6.0 * scale) as u32))
    );
}

#[test]
fn the_detail_s_actions_are_buttons_the_first_one_primary() {
    // hub-orchestration.html `.acts`: `.btn.pri` Run the red, then `.btn`s: the kit's buttons, the key of each its
    // key hint, their pads the kit's spaces
    let (rows, _) = detail_tile(&flow(), "task:J#5", &env(1.0), &fonts());
    let has = |key: &str, face: &str| {
        let r = rows.iter().find(|r| r.key == key).expect(key);
        r.runs.iter().any(|r| r.2 == face)
    };
    assert!(has("d:act", FaceId::KitButtonPrimary.name()));
    assert!(has("d:act", FaceId::KitButtonSecondary.name()));
    assert!(has("d:act", FaceId::KitKeyHintCap.name()));
    assert!(has("d:act2", FaceId::KitButtonSecondary.name()));
    assert!(!has("d:act2", FaceId::KitButtonPrimary.name()));
    let row = rows.iter().find(|r| r.key == "d:act").expect("d:act");
    assert!(row.text.contains("Run the red  r"), "{}", row.text);
    assert!(!row.spaces.is_empty(), "the kit's pads are spaces");
}

/// [D] The detail tile as the mockup (hub-orchestration.html `.detail`): the head is the agent's avatar (a 16 px
/// circle in its colour, its initial cut out) and name, with the held chip; the task under it in the muted face;
/// the section heads (`h5`) muted and semibold, the text in the detail's own face (12.5 px, not the table's 12).
#[test]
fn the_detail_tile_opens_with_the_agent_s_avatar_and_muted_section_heads() {
    let mut tile = env(2.0);
    tile.width_px = 800;
    tile.palette = vec![("agent-1".into(), "rebeccapurple".into())];
    let (rows, images) = detail_tile(&flow(), "task:J#5", &tile, &fonts());
    let all: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
    let all = all.join("\n");
    let head = &rows[1];
    assert_eq!(head.images.len(), 1, "{all}");
    assert!(
        head.text.contains("Sonnet") && head.text.contains("held"),
        "{all}"
    );
    assert!(head.runs.iter().any(|r| r.2 == AGENT), "{:?}", head.runs);
    assert!(
        head.props
            .iter()
            .any(|p| p.2 == FaceId::WorkCard.name() && p.3 == json!(42))
    );
    let (_, svg) = images
        .iter()
        .find(|(id, _)| *id == head.images[0].1)
        .expect("the avatar's image");
    assert!(
        svg.contains("<circle") && svg.contains("rebeccapurple") && svg.contains(">S<"),
        "{svg}"
    );
    assert!(
        svg.contains("width=\"32\""),
        "16 logical px at scale 2: {svg}"
    );
    let sub = &rows[2];
    assert!(
        sub.text.starts_with("T5") && sub.text.contains("Task 5"),
        "{all}"
    );
    assert!(sub.runs.iter().all(|r| r.2 == LABEL), "{:?}", sub.runs);
    for key in ["d:why-h", "d:clear-h", "d:ev-h"] {
        let r = rows
            .iter()
            .find(|r| r.key == key)
            .unwrap_or_else(|| panic!("no {key} in\n{all}"));
        assert!(r.runs.iter().all(|x| x.2 == SECTION), "{key}: {:?}", r.runs);
    }
    let why = rows.iter().find(|r| r.key == "d:why").expect("why");
    assert!(why.runs.iter().all(|x| x.2 == DTEXT), "{:?}", why.runs);
}

/// [D] The cards' lines as the mockup's `.bcard`: a machine's checks read "name ✓" (the name in the code face,
/// the tick after it); a member's tip is in the code face and its note right-aligned at the card's content edge;
/// the batch ends with what a red does.
#[test]
fn the_cards_name_their_checks_before_the_tick_and_right_align_the_notes() {
    let mut f = flow();
    let unit = check("unit");
    f.groups = Some(Runs {
        at: "B".into(),
        checks: vec![unit.clone()],
        evidence: vec![run_of(&unit, "B", "desktop", true)],
    });
    let m = machine_lines(f.groups.as_ref().unwrap());
    let kinds: Vec<String> = m[0]
        .iter()
        .map(|p| match p {
            Piece::Text(t, face) => format!("text {} {face}", t.trim()),
            Piece::Icon(n, _, _) => format!("icon {n}"),
            Piece::Chip(..) => "chip".into(),
            Piece::At(_) => "at".into(),
        })
        .filter(|k| k != &format!("text  {LABEL}"))
        .collect();
    assert_eq!(
        kinds,
        [
            format!("text desktop: {LABEL}"),
            format!("text unit {CODE}"),
            "icon check".into()
        ]
    );
    let cw = 600;
    let lines = batch_lines(&f, cw, &fonts());
    let member = &lines[1];
    assert!(
        member
            .iter()
            .any(|p| matches!(p, Piece::Text(t, CODE) if t.contains("7d21c0e")))
    );
    let (at, said) = match &member[member.len() - 2..] {
        [Piece::At(x), Piece::Text(t, LABEL)] => (*x, t.clone()),
        _ => panic!("the note last, at a stop"),
    };
    assert_eq!(
        at + text_px(&fonts(), LABEL, &said),
        cw,
        "right-aligned: {said}"
    );
    let last = lines.last().expect("a footer");
    assert!(
        last.iter()
            .any(|p| matches!(p, Piece::Text(t, LABEL) if t.starts_with("On a red")))
    );
}

/// [D] A task's row lights under the pointer (the mockup's `.row:hover`, `--hover`): `mouse-face` over its span.
#[test]
fn a_task_row_lights_under_the_pointer() {
    let (rows, _) = flow_rows(&flow(), &env(1.0), &fonts());
    let row = rows
        .iter()
        .find(|r| r.key == "task:task:J#5")
        .expect("T5's row");
    assert!(
        row.props
            .iter()
            .any(|p| p.2 == "mouse-face" && p.3 == json!(HOVER)),
        "{:?}",
        row.props
    );
}
