use super::rows::{grep_doc_in, window_of};
use super::run::{DIGEST_MAX, Mark, Snap, buffer_snap, match_id, snapshot};
use super::*;
use rodd::faces::FaceId;
use runstav::methods::view::{Display, ViewEnv};

const CONN: u64 = 1;

/// The run a model is built for in the tests that build one without a search: the first run's number.
const RUN: u64 = 1;

/// FILES as one run found them: its matches numbered in order from 0.
fn founds(files: Vec<(String, Vec<Match>)>) -> Vec<Found> {
    let mut n = 0;
    files
        .into_iter()
        .map(|(file, ms)| {
            let ns = (n..).take(ms.len()).collect();
            n += ms.len() as u32;
            Found::new(file, ms, ns, None)
        })
        .collect()
}

/// A file read as SNAP, with no context.
fn read_of(snap: Snap) -> Read {
    Read {
        snap,
        ctx: vec![],
        marks: vec![],
    }
}

fn env(class: &str, epoch: u64) -> ViewEnv {
    ViewEnv {
        view: "s".into(),
        class: class.into(),
        epoch,
        display: Display::Gui,
        scale: 1.0,
        fonts: vec![],
        cell: (8, 16),
        width_px: 400,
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

fn m(file: &str, line: u32, before: &str, text: &str, after: &str) -> Match {
    Match {
        file: file.into(),
        line,
        col: before.chars().count() as u32,
        end: (before.chars().count() + text.chars().count()) as u32,
        text: text.into(),
        before: before.into(),
        after: after.into(),
    }
}

fn query() -> Query {
    Query {
        root: "/r".into(),
        text: "needle".into(),
        ..Query::default()
    }
}

fn store() -> Store {
    let mut s = Store::new(7);
    s.env(CONN, env("gui-1", 1));
    s
}

fn run_of(greps: &Greps, replace: &str) -> u64 {
    greps.start(CONN, "s", query(), replace.into(), &[]).0
}

#[test]
fn streams_rows_per_file() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    let first = start_patches(&mut s, CONN, "s");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].ops, vec![Op::Reset(vec![])]);
    let mut seen = Vec::new();
    for (file, n) in [("/r/a.txt", 2), ("/r/sub/b.txt", 1)] {
        let ms = (0..n)
            .map(|i| m(file, i + 1, "x ", "needle", " y"))
            .collect();
        let (_, p) = greps
            .with(CONN, "s", id, |run| {
                batch_patches(&mut s, CONN, "s", run, file.into(), ms, None)
            })
            .unwrap();
        assert_eq!(p.len(), 1);
        seen.push(p.into_iter().next().unwrap());
    }
    // one insert per file: its header, then its matches, after the row before
    let Op::Insert { after, rows } = &seen[0].ops[0] else {
        panic!("{:?}", seen[0].ops)
    };
    assert_eq!(after, &None);
    assert_eq!(
        rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        ["f:a.txt", "m:1:0", "m:1:1"]
    );
    let Op::Insert { after, rows } = &seen[1].ops[0] else {
        panic!("{:?}", seen[1].ops)
    };
    assert_eq!(after.as_deref(), Some("m:1:1"));
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (seen[0].base, seen[0].version, seen[1].base, seen[1].version),
        (
            first[0].version,
            first[0].version + 1,
            first[0].version + 1,
            first[0].version + 2
        )
    );
    assert_eq!(rows[0].text, "[x] b.txt  sub/");
}

/// [D] A text search lists its files by path, whatever order the walk finds them in (rg's threads, the file system):
/// a file found after one that sorts after it goes before it, in the rows the view gets and in the run's files; the
/// path compares by component (`a/x` before `a-b/x`), as VS Code lists them.
#[test]
fn a_text_search_keeps_its_files_in_path_order() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    for file in ["/r/b.txt", "/r/a-b/x.txt", "/r/a/x.txt", "/r/c.txt"] {
        let ms = vec![m(file, 1, "x ", "needle", " y")];
        greps
            .with(CONN, "s", id, |run| {
                batch_patches(&mut s, CONN, "s", run, file.into(), ms, None)
            })
            .unwrap();
    }
    let (files, keys) = greps
        .with(CONN, "s", id, |run| {
            let keys: Vec<String> = view_rows(run).into_iter().map(|r| r.key).collect();
            (
                run.files.iter().map(|f| f.file.clone()).collect::<Vec<_>>(),
                keys,
            )
        })
        .unwrap();
    assert_eq!(
        files,
        ["/r/a/x.txt", "/r/a-b/x.txt", "/r/b.txt", "/r/c.txt"]
    );
    let headers: Vec<&str> = keys
        .iter()
        .filter(|k| k.starts_with("f:"))
        .map(String::as_str)
        .collect();
    assert_eq!(
        headers,
        ["f:a/x.txt", "f:a-b/x.txt", "f:b.txt", "f:c.txt"],
        "{keys:?}"
    );
}

/// [D] Each file's batch sends the model first: a `tree` of the files in the rows' order, each open, its matches as
/// children with what Replace writes from; the rows it names carry the node ids, and a later batch is a diff.
#[test]
fn grep_model_is_a_tree_of_files_and_matches() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    let (model, p) = greps
        .with(CONN, "s", id, |run| {
            batch_patches(
                &mut s,
                CONN,
                "s",
                run,
                "/r/a.txt".into(),
                vec![m("/r/a.txt", 3, "let ", "needle", ";")],
                None,
            )
        })
        .unwrap();
    let model = model.expect("the first batch's model");
    assert!(model.reset);
    assert_eq!(p[0].model, Some(model.version), "the rows name the model");
    let v: &Value = &model.model;
    let reset = &v["ops"][0]["reset"];
    assert_eq!(reset["descriptor"]["scheme"], "tree");
    assert_eq!(reset["descriptor"]["flags"], json!(["expanded"]));
    assert_eq!(
        reset["lists"],
        json!([{"name": "order", "ids": ["f:a.txt", "m:1:0"]}])
    );
    let nodes = reset["nodes"].as_array().unwrap();
    let file = nodes.iter().find(|n| n["id"] == "f:a.txt").unwrap();
    assert_eq!((&file["kind"], &file["flags"]), (&json!("file"), &json!(1)));
    let hit = nodes.iter().find(|n| n["id"] == "m:1:0").unwrap();
    assert_eq!(hit["parent"], "f:a.txt");
    assert_eq!(
        hit["fields"],
        json!([
            ["label", "let needle;"],
            ["line", 3],
            ["col", 4],
            ["end", 10],
            ["text", "needle"]
        ])
    );
    let Op::Insert { rows, .. } = &p[0].ops[0] else {
        panic!("{:?}", p[0].ops)
    };
    let ids: Vec<&Value> = rows
        .iter()
        .map(|r| &r.props.iter().find(|p| p.2 == "drgnx-work-id").unwrap().3)
        .collect();
    assert_eq!(ids, [&json!("f:a.txt"), &json!("m:1:0")]);
    // the next file: a diff, not a reset
    let (model, _) = greps
        .with(CONN, "s", id, |run| {
            batch_patches(
                &mut s,
                CONN,
                "s",
                run,
                "/r/b.txt".into(),
                vec![m("/r/b.txt", 1, "", "needle", "")],
                None,
            )
        })
        .unwrap();
    assert!(!model.expect("the second batch's model").reset);
}

/// [D] Past its window the model holds the first entries, its list `order` a window of all of them (Sjá takes no
/// longer list unwindowed).
#[test]
fn grep_model_windows_a_long_search() {
    let files = founds(vec![
        (
            "/r/a.txt".to_owned(),
            (1..=3)
                .map(|l| m("/r/a.txt", l, "", "needle", ""))
                .collect(),
        ),
        (
            "/r/b.txt".to_owned(),
            vec![m("/r/b.txt", 1, "", "needle", "")],
        ),
    ]);
    let d = grep_doc_in(Path::new("/r"), RUN, &files, 3, None);
    assert_eq!(d.lists["order"], ["f:a.txt", "m:1:0", "m:1:1"]);
    assert_eq!(d.nodes.len(), 3);
    assert_eq!(d.windows.get("order"), Some(&(6, 0)));
    let all = grep_doc_in(Path::new("/r"), RUN, &files, 6, None);
    assert_eq!(all.lists["order"].len(), 6);
    assert!(all.windows.is_empty(), "no window when everything fits");
    // a window from the third entry: a's last two matches and b; a's node is there (their parent), not in `order`
    let mid = grep_doc_in(Path::new("/r"), RUN, &files, 3, Some(2));
    assert_eq!(mid.lists["order"], ["m:1:1", "m:1:2", "f:b.txt"]);
    assert!(mid.nodes.contains_key("f:a.txt"));
    assert_eq!(mid.windows.get("order"), Some(&(6, 2)));
    // past the end: the last window
    let end = grep_doc_in(Path::new("/r"), RUN, &files, 3, Some(99));
    assert_eq!(end.windows.get("order"), Some(&(6, 3)));
    assert_eq!(end.lists["order"][2], "m:1:3");
    assert_eq!(
        grep_doc_in(Path::new("/r"), RUN, &files, 6, Some(4))
            .windows
            .len(),
        0,
        "all fits: no window, whatever the from"
    );
}

#[test]
fn new_query_starts_with_reset() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    greps
        .with(CONN, "s", id, |run| {
            batch_patches(
                &mut s,
                CONN,
                "s",
                run,
                "/r/a.txt".into(),
                vec![m("/r/a.txt", 1, "", "needle", "")],
                None,
            )
        })
        .unwrap();
    // the next search: one reset to no rows, whatever the first one showed
    run_of(&greps, "");
    let again = start_patches(&mut s, CONN, "s");
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].ops, vec![Op::Reset(vec![])]);
    assert_eq!(again[0].version, 3);
}

#[test]
fn late_rows_of_a_stopped_query_are_dropped() {
    let greps = Greps::default();
    let old = run_of(&greps, "");
    let new = run_of(&greps, "");
    assert!(greps.with(CONN, "s", old, |_| ()).is_none());
    assert!(greps.with(CONN, "s", new, |_| ()).is_some());
    greps.stop(CONN, "s");
    assert!(greps.with(CONN, "s", new, |_| ()).is_none());
}

#[test]
fn replace_preview_runs() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    greps
        .with(CONN, "s", id, |run| {
            batch_patches(
                &mut s,
                CONN,
                "s",
                run,
                "/r/a.txt".into(),
                vec![m("/r/a.txt", 1, "let ", "needle", ";")],
                None,
            )
        })
        .unwrap();
    let patches = greps
        .current(CONN, "s", |run| {
            run.replace = "pin".into();
            rebuild_patches(&mut s, CONN, "s", run)
        })
        .unwrap();
    let Op::Replace(rows) = &patches[0].ops[0] else {
        panic!("{:?}", patches[0].ops)
    };
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.text, "  [x] let needlepin;");
    assert_eq!(
        row.runs,
        vec![
            (10, 16, FaceId::ReplaceOld.name().into()),
            (16, 19, FaceId::ReplaceNew.name().into())
        ]
    );
    assert_eq!(row.props[0].2, "drgnx-replace-box");
    assert_eq!(row.props[0].3["line"], 1);
    // no replacement: the match alone, in its own face
    let patches = greps
        .current(CONN, "s", |run| {
            run.replace = String::new();
            rebuild_patches(&mut s, CONN, "s", run)
        })
        .unwrap();
    let Op::Replace(rows) = &patches[0].ops[0] else {
        panic!()
    };
    assert_eq!(
        rows[0].runs,
        vec![(10, 16, FaceId::ReplaceMatch.name().into())]
    );
}

/// [D] The old and new tints cover the changed characters only: what the match and its replacement share at the
/// start and the end shows once, untinted.
#[test]
fn a_preview_tints_only_the_changed_characters() {
    let mt = m("/r/a.txt", 1, "let ", "needle", ";");
    let row = |new: &str| rows::match_row(&query(), new, "m:1:0".into(), &mt, None);
    let r = row("needles");
    assert_eq!(r.text, "  [x] let needles;");
    assert_eq!(r.runs, vec![(16, 17, FaceId::ReplaceNew.name().into())]);
    let r = row("noodle");
    assert_eq!(r.text, "  [x] let neeoodle;");
    assert_eq!(
        r.runs,
        vec![
            (11, 13, FaceId::ReplaceOld.name().into()),
            (13, 15, FaceId::ReplaceNew.name().into())
        ]
    );
    let r = row("need");
    assert_eq!(r.text, "  [x] let needle;");
    assert_eq!(r.runs, vec![(14, 16, FaceId::ReplaceOld.name().into())]);
}

#[test]
fn an_env_after_rows_gets_all_of_them_as_a_reset() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    // a new epoch: the next patch of the class is a reset of every row so far
    s.env(CONN, env("gui-1", 2));
    let (_, p) = greps
        .with(CONN, "s", id, |run| {
            batch_patches(
                &mut s,
                CONN,
                "s",
                run,
                "/r/a.txt".into(),
                vec![m("/r/a.txt", 1, "", "needle", "")],
                None,
            )
        })
        .unwrap();
    let Op::Reset(rows) = &p[0].ops[0] else {
        panic!("{:?}", p[0].ops)
    };
    assert_eq!(rows.len(), 2);
    assert_eq!(p[0].env_epoch, 2);
}

/// A search of 100 files holding 100 matches each, handed in file by file; the rows of every patch sent, counted.
fn ten_thousand(greps: &Greps, s: &mut Store, id: u64) -> usize {
    let mut sent = 0;
    for f in 0..100 {
        let file = format!("/r/f{f:03}.txt");
        let ms = (1..=100)
            .map(|l| m(&file, l, "a ", "needle", " in"))
            .collect();
        let (_, patches) = greps
            .with(CONN, "s", id, |run| {
                batch_patches(s, CONN, "s", run, file.clone(), ms, None)
            })
            .unwrap();
        for p in patches {
            for op in &p.ops {
                if let Op::Insert { rows, .. } = op {
                    sent += rows.len();
                }
            }
        }
    }
    sent
}

/// A 10,000-match search sends the window's rows and no more until the editor asks (`search/grep-look`); the model
/// still holds every match, and the totals are the search's.
#[test]
fn ten_thousand_matches_send_only_the_window_until_asked() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    let sent = ten_thousand(&greps, &mut s, id);
    assert!(sent <= WINDOW, "{sent} rows sent, the window is {WINDOW}");
    assert!(sent >= WINDOW - 1, "{sent}: the window is filled");
    greps
        .with(CONN, "s", id, |run| {
            assert_eq!(run.files.len(), 100);
            assert_eq!(run.files.iter().map(|f| f.ms.len()).sum::<usize>(), 10_000);
            // the model holds the matches beyond the window
            let d = grep_doc(&run.query.root, run.id, &run.files, None);
            assert_eq!(d.lists["order"].len(), 10_100);
        })
        .unwrap();
}

/// `more` sends the next window after the last row sent; `upto` a row beyond it (with a margin after it).
#[test]
fn look_sends_the_next_rows_and_the_row_asked_for() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    ten_thousand(&greps, &mut s, id);
    let rows_of = |ps: &[Patch]| -> Vec<(Option<String>, Vec<String>)> {
        ps.iter()
            .flat_map(|p| p.ops.iter())
            .filter_map(|op| match op {
                Op::Insert { after, rows } => Some((
                    after.clone(),
                    rows.iter().map(|r| r.key.clone()).collect::<Vec<_>>(),
                )),
                _ => None,
            })
            .collect()
    };
    let last = s
        .pairs
        .values()
        .next()
        .unwrap()
        .rows
        .last()
        .unwrap()
        .key
        .clone();
    let more = greps
        .current(CONN, "s", |run| {
            look_patches(&mut s, CONN, "s", run, Look::More)
        })
        .unwrap();
    let ins = rows_of(&more);
    assert_eq!(ins.len(), 1);
    assert_eq!(ins[0].0.as_deref(), Some(last.as_str()));
    assert_eq!(ins[0].1.len(), WINDOW);
    // a match 5,000 rows down (f050.txt's tenth): the window reaches it and a margin, nothing before is sent twice
    let key = match_id(id, 50 * 100 + 9);
    let upto = greps
        .current(CONN, "s", |run| {
            look_patches(&mut s, CONN, "s", run, Look::Upto(&key))
        })
        .unwrap();
    let ins = rows_of(&upto);
    let flat: Vec<&String> = ins.iter().flat_map(|(_, k)| k).collect();
    assert!(flat.contains(&&key));
    assert_eq!(flat.iter().filter(|k| ***k == key).count(), 1);
    let at = flat.iter().position(|k| **k == key).unwrap();
    assert_eq!(flat.len() - at - 1, MARGIN);
    // asking again for a row already sent sends nothing
    let again = greps
        .current(CONN, "s", |run| {
            look_patches(&mut s, CONN, "s", run, Look::Upto(&key))
        })
        .unwrap();
    assert!(again.is_empty());
}

/// The replacement's preview patches the rows sent, not the ones the window has not reached.
#[test]
fn replace_previews_the_window_only() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    ten_thousand(&greps, &mut s, id);
    let patches = greps
        .current(CONN, "s", |run| {
            run.replace = "pin".into();
            rebuild_patches(&mut s, CONN, "s", run)
        })
        .unwrap();
    let n: usize = patches
        .iter()
        .flat_map(|p| p.ops.iter())
        .map(|op| match op {
            Op::Replace(rows) => rows.len(),
            _ => 0,
        })
        .sum();
    assert!(n > 0 && n <= WINDOW, "{n}");
}

/// Every file sends a model, and what is sent in all is about one whole model, since a list that grew by appending goes
/// as a splice at its end.
#[test]
fn every_file_sends_a_model_and_all_of_them_cost_about_one_whole_model() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    every_batch(&greps, id);
    start_patches(&mut s, CONN, "s");
    let (mut sends, mut bytes) = (0, 0);
    for f in 0..100 {
        let file = format!("/r/f{f:03}.txt");
        let ms = (1..=100)
            .map(|l| m(&file, l, "a ", "needle", " in"))
            .collect();
        let (model, _) = greps
            .with(CONN, "s", id, |run| {
                batch_patches(&mut s, CONN, "s", run, file.clone(), ms, None)
            })
            .unwrap();
        if let Some(model) = model {
            sends += 1;
            bytes += model.model.to_string().len();
        }
    }
    assert_eq!(sends, 100, "{sends} models for 100 files");
    let whole = greps
        .current(CONN, "s", |run| {
            grep_doc(&run.query.root, run.id, &run.files, None)
                .reset()
                .to_string()
                .len()
        })
        .unwrap();
    assert!(
        bytes * 10 <= whole * 12,
        "{bytes} bytes sent, the whole model is {whole}"
    );
}

/// The model stream of a grow-by-appending search, as the hub writes it, is what Nidhogg's Sjá loads: the same JSON
/// file sits in Nidhogg's test tree (`sja/tests/fixtures/grep-append.json`), where a test applies it. `UPDATE_SJA_FIXTURES=1` rewrites it here;
/// copy it to Nidhogg's tree.
#[test]
fn the_model_stream_is_the_fixture_sja_loads() {
    let mut sent = super::super::model::Sent::default();
    let files = [
        (
            "/r/a.txt",
            vec![
                m("/r/a.txt", 1, "x ", "needle", " y"),
                m("/r/a.txt", 5, "", "needle", ""),
            ],
        ),
        ("/r/b.txt", vec![m("/r/b.txt", 2, "", "needle", " z")]),
        (
            "/r/c.txt",
            vec![
                m("/r/c.txt", 9, "p ", "needle", ""),
                m("/r/c.txt", 10, "", "needle", "q"),
            ],
        ),
    ];
    let mut held: Vec<(String, Vec<Match>)> = Vec::new();
    let mut steps = Vec::new();
    for (file, ms) in files {
        held.push((file.to_owned(), ms));
        let out = sent
            .publish(grep_doc(Path::new("/r"), RUN, &founds(held.clone()), None))
            .expect("a model per batch");
        steps.push(json!({"base": out.base, "version": out.version, "reset": out.reset, "model": out.model}));
    }
    let ids = grep_doc(Path::new("/r"), RUN, &founds(held), None).lists["order"].clone();
    let now = json!({"list": "order", "ids": ids, "steps": steps});
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/grep-append.json"
    );
    if std::env::var_os("UPDATE_SJA_FIXTURES").is_some() {
        eitri::fs::write(
            path,
            format!("{}\n", serde_json::to_string_pretty(&now).unwrap()),
        )
        .unwrap();
    }
    let have: Value = serde_json::from_str(&eitri::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(
        have, now,
        "the fixture is stale: UPDATE_SJA_FIXTURES=1 rewrites it"
    );
    // the second and third sends carry the appended ids as a splice at the end of the list, not the list
    for step in &steps[1..] {
        let ops = &step["model"];
        let list_ops: Vec<&Value> = ops["ops"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o.get("list").is_some() || o.get("splice").is_some())
            .collect();
        assert_eq!(list_ops.len(), 1);
        assert!(list_ops[0].get("splice").is_some(), "{list_ops:?}");
    }
}

/// Every file's batch sends a model, of that batch alone: its nodes and a splice at the end of `order`, built without
/// the whole model (SJA-MODEL-CADENCE-1: rebuilding and diffing the whole per batch cost the hub seconds at 10k
/// matches). What the editor then holds is the model whole.
#[test]
fn every_batch_sends_its_own_nodes_and_a_splice() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    every_batch(&greps, id);
    start_patches(&mut s, CONN, "s");
    let mut held = Vec::new();
    // past the rows' window, so the later batches bring no rows; lines 4, 8 and 12 sort apart from their order
    for f in 0..300 {
        let file = format!("/r/f{f:03}.txt");
        let ms: Vec<Match> = (1..=3)
            .map(|i| m(&file, i * 4, "a ", "needle", ""))
            .collect();
        held.push((file.clone(), ms.clone()));
        let (model, _) = greps
            .with(CONN, "s", id, |run| {
                batch_patches(&mut s, CONN, "s", run, file.clone(), ms, None)
            })
            .unwrap();
        let data = Store::model_data(model.expect("a model per batch"));
        let rel = format!("f{f:03}.txt");
        if f > 0 {
            let ops = data["model"]["ops"].as_array().unwrap();
            assert_eq!(ops.len(), 2, "{ops:?}");
            assert_eq!(ops[0]["nodes"].as_array().unwrap().len(), 4);
            let n = 3 * f;
            assert_eq!(
                ops[1]["splice"],
                json!({"name": "order", "at": 4 * f, "remove": 0,
                       "ids": [format!("f:{rel}"), match_id(id, n), match_id(id, n + 1), match_id(id, n + 2)]})
            );
        }
    }
    assert!(
        s.publish_model(
            CONN,
            "s",
            grep_doc(Path::new("/r"), id, &founds(held), None)
        )
        .is_none(),
        "the editor holds the model whole"
    );
}

/// RUN ID's models go out with every batch (no throttle window), as when batches come further apart than one.
fn every_batch(greps: &Greps, id: u64) {
    greps
        .with(CONN, "s", id, |run| {
            run.model_every = std::time::Duration::ZERO
        })
        .unwrap();
}

/// Within one of the editor's throttle windows the batches that bring no rows send nothing: their appends wait, and
/// the next send carries them all, one `nodes` op and one splice (the editor applies a model no row names a throttle
/// later anyway, and each line it reads costs it a redisplay pass). Rows name the model they were built from, so a
/// batch with rows sends at once.
#[test]
fn appends_within_a_throttle_window_go_in_one_send() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    greps
        .with(CONN, "s", id, |run| {
            run.model_every = std::time::Duration::from_secs(3600)
        })
        .unwrap();
    start_patches(&mut s, CONN, "s");
    let mut held = Vec::new();
    let mut sends = Vec::new();
    // 101 rows a file: the first two fill the rows' window
    for f in 0..10 {
        let file = format!("/r/f{f:03}.txt");
        let ms: Vec<Match> = (1..=100).map(|l| m(&file, l, "a ", "needle", "")).collect();
        held.push((file.clone(), ms.clone()));
        let (model, _) = greps
            .with(CONN, "s", id, |run| {
                batch_patches(&mut s, CONN, "s", run, file.clone(), ms, None)
            })
            .unwrap();
        sends.push(model.is_some());
    }
    assert_eq!(
        sends,
        [
            true, true, false, false, false, false, false, false, false, false
        ]
    );
    let m = greps
        .with(CONN, "s", id, |run| flush_model(&mut s, CONN, "s", run))
        .unwrap()
        .expect("the waiting appends");
    let ops = Store::model_data(m)["model"]["ops"].clone();
    let ops = ops.as_array().unwrap();
    assert_eq!(ops.len(), 2, "{ops:?}");
    assert_eq!(ops[0]["nodes"].as_array().unwrap().len(), 8 * 101);
    assert_eq!(ops[1]["splice"]["at"], json!(2 * 101));
    assert_eq!(ops[1]["splice"]["ids"].as_array().unwrap().len(), 8 * 101);
    assert!(
        greps
            .with(CONN, "s", id, |run| flush_model(&mut s, CONN, "s", run))
            .unwrap()
            .is_none(),
        "nothing waits"
    );
    assert!(
        s.publish_model(
            CONN,
            "s",
            grep_doc(Path::new("/r"), id, &founds(held), None)
        )
        .is_none(),
        "the editor holds the model whole"
    );
}

/// [D] A window move over the same search is the ops the whole model's diff would send, for every start (windows that
/// begin on a file, inside one, at the end), and builds only the nodes the editor does not hold.
#[test]
fn a_window_move_is_the_diff_of_the_whole() {
    let files = founds(
        (0..4)
            .map(|f| {
                let name = format!("/r/f{f}.txt");
                let ms = (1..=4).map(|l| m(&name, l, "", "needle", "")).collect();
                (name, ms)
            })
            .collect(),
    );
    for a in 0..14 {
        for b in 0..14 {
            let old = grep_doc_in(Path::new("/r"), RUN, &files, 6, Some(a));
            let mut sent = crate::view::model::Sent::default();
            sent.publish(old.clone()).unwrap();
            let new = grep_doc_in(Path::new("/r"), RUN, &files, 6, Some(b));
            let w = window_of(Path::new("/r"), RUN, &files, 6, Some(b));
            let mut built = 0;
            let m = crate::view::model::WindowMove {
                name: "order",
                window: (w.total, w.from),
                held: &w.held,
                order: w.order.clone(),
            };
            let out = sent.move_window(m, |i| {
                built += 1;
                w.node(i)
            });
            let diff = new.diff(&old);
            match out {
                Some(o) => assert_eq!(o.model, json!({ "ops": diff }), "from {a} to {b}"),
                None => assert!(
                    diff.is_empty(),
                    "from {a} to {b}: no move but a diff {diff:?}"
                ),
            }
            let fresh = new
                .nodes
                .keys()
                .filter(|k| !old.nodes.contains_key(*k))
                .count();
            assert_eq!(
                built, fresh,
                "from {a} to {b}: only the new nodes are built"
            );
        }
    }
}

/// [D] Moves one after another (a page each, the parents the last move left known, not scanned for) are each the ops the
/// whole model's diff would send from the model before, over every pair of starts in a row.
#[test]
fn successive_window_moves_are_the_diff_of_the_whole() {
    let files = founds(
        (0..4)
            .map(|f| {
                let name = format!("/r/f{f}.txt");
                let ms = (1..=4).map(|l| m(&name, l, "", "needle", "")).collect();
                (name, ms)
            })
            .collect(),
    );
    for a in 0..14 {
        let mut sent = crate::view::model::Sent::default();
        let mut prev = grep_doc_in(Path::new("/r"), RUN, &files, 6, Some(a));
        sent.publish(prev.clone()).unwrap();
        for b in (0..14).chain((0..14).rev()).chain([a, 13, 0, 7]) {
            let new = grep_doc_in(Path::new("/r"), RUN, &files, 6, Some(b));
            let w = window_of(Path::new("/r"), RUN, &files, 6, Some(b));
            let m = crate::view::model::WindowMove {
                name: "order",
                window: (w.total, w.from),
                held: &w.held,
                order: w.order.clone(),
            };
            let out = sent.move_window(m, |i| w.node(i));
            let diff = new.diff(&prev);
            match out {
                Some(o) => assert_eq!(o.model, json!({ "ops": diff }), "from {a}, to {b}"),
                None => assert!(diff.is_empty(), "from {a}, to {b}: no move but {diff:?}"),
            }
            prev = new;
        }
    }
}

/// [D] Replace All's leftovers (`search/grep-skipped`, SJA-SEARCH-1 (3)): the search lists only the skipped matches,
/// each with its reason after the text, under their files; the model holds them alone, and the search stops.
#[test]
fn skipped_leaves_the_skipped_matches_with_their_reasons() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    for file in ["/r/a.txt", "/r/b.txt"] {
        let ms = (1..=2).map(|i| m(file, i, "x ", "needle", " y")).collect();
        greps
            .with(CONN, "s", id, |run| {
                batch_patches(&mut s, CONN, "s", run, file.into(), ms, None)
            })
            .unwrap();
    }
    // b.txt's second match: the run's fourth
    let why = BTreeMap::from([(match_id(id, 3), "changed since the search".to_string())]);
    let (model, patches) = greps
        .current(CONN, "s", |run| skip_patches(&mut s, CONN, "s", run, why))
        .unwrap();
    assert!(model.is_some());
    assert!(!patches.is_empty());
    greps.current(CONN, "s", |run| {
        assert!(run.cancel.load(Ordering::Relaxed));
        let left: Vec<(&str, Vec<String>)> = run
            .files
            .iter()
            .map(|f| {
                (
                    f.file.as_str(),
                    f.ns.iter().map(|n| match_id(run.id, *n)).collect(),
                )
            })
            .collect();
        assert_eq!(left, [("/r/b.txt", vec![match_id(id, 3)])]);
        let doc = grep_doc(&run.query.root, run.id, &run.files, None);
        assert_eq!(doc.lists["order"], ["f:b.txt".to_string(), match_id(id, 3)]);
    });
    let rows = &s.pairs[&(CONN, "s".to_string(), "gui-1".to_string())].rows;
    assert_eq!(
        rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
        ["[x] b.txt", "  [x] x needle y  — changed since the search"]
    );
}

/// The keys of the rows the editor holds.
fn held(s: &Store) -> Vec<String> {
    s.pairs[&(CONN, "s".to_string(), "gui-1".to_string())]
        .rows
        .iter()
        .map(|r| r.key.clone())
        .collect()
}

/// [D] SJA-ROWS-FAR-1: a jump far past the rows sent (`upto` a match 29,000 rows on, of a 30,300-row search) sends the
/// rows around it after a gap row, well under 1 MiB, never every row before it (19,000 rows were over the hub's
/// 16 MiB per client); `more` grows the block, `upto` just before it grows it back, `fill` (the gap in sight) grows the
/// rows before the gap, and when they meet the block the gap goes.
#[test]
fn a_far_jump_sends_the_rows_around_it_after_a_gap() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    for f in 0..300 {
        let file = format!("/r/f{f:03}.txt");
        let ms = (1..=100)
            .map(|l| m(&file, l, "a ", "needle", " in"))
            .collect();
        greps
            .with(CONN, "s", id, |run| {
                batch_patches(&mut s, CONN, "s", run, file, ms, None)
            })
            .unwrap();
    }
    let look = |s: &mut Store, l: Look| {
        greps
            .current(CONN, "s", |run| look_patches(s, CONN, "s", run, l))
            .unwrap()
    };
    let size = |ps: &[Patch]| serde_json::to_string(ps).unwrap().len();
    // f287.txt:30 is row 287 * 101 + 30 = 29,017, the run's match 287 * 100 + 29
    let key = match_id(id, 287 * 100 + 29);
    let jump = look(&mut s, Look::Upto(&key));
    assert!(size(&jump) < 1 << 20, "{} bytes", size(&jump));
    let rows = held(&s);
    let at = rows
        .iter()
        .position(|k| *k == key)
        .expect("the row asked for");
    let gap = rows.iter().position(|k| k == "gap").expect("a gap row");
    assert_eq!(gap, WINDOW, "the first window, then the gap");
    assert_eq!(rows.len() - at - 1, MARGIN);
    assert_eq!(at - gap - 1, MARGIN);
    // more: the block grows at its end
    let n = rows.len();
    let more = look(&mut s, Look::More);
    assert!(size(&more) < 1 << 20);
    assert_eq!(held(&s).len(), n + WINDOW);
    // the match just before the block: the block grows back, the gap row stays
    let first = held(&s)[gap + 1].clone();
    let before = greps
        .current(CONN, "s", |run| {
            let i = row_index(run, &first).unwrap();
            rows_upto(run, i).pop().unwrap().key
        })
        .unwrap();
    look(&mut s, Look::Upto(&before));
    let rows = held(&s);
    assert!(rows.contains(&before));
    assert_eq!(rows.iter().filter(|k| *k == "gap").count(), 1);
    // fill until the rows before the gap reach the block: the gap goes, every row is there once, in order
    for _ in 0..200 {
        if !held(&s).iter().any(|k| k == "gap") {
            break;
        }
        let fill = look(&mut s, Look::Fill);
        assert!(size(&fill) < 1 << 20);
    }
    let rows = held(&s);
    assert!(!rows.iter().any(|k| k == "gap"));
    let all = greps
        .current(CONN, "s", |run| {
            rows_upto(run, rows.len())
                .into_iter()
                .map(|r| r.key)
                .collect::<Vec<_>>()
        })
        .unwrap();
    assert_eq!(rows, all);
}

/// [D] A window move of one step (2,000 entries) over the search-window workload's search names each file's path once,
/// in its file node's `path`: ids are relative to the root and a match node has no `file` (they were 44 % of the line,
/// 684 kB then). `--nocapture` prints the line's bytes.
#[test]
fn a_window_move_names_each_path_once() {
    let dir = "/tmp/drgnx-perf-needlesAb12Cd";
    let files = founds(
        (0..300)
            .map(|f| {
                let name = format!("{dir}/f{f:03}.txt");
                let ms = (1..=100)
                    .map(|l| {
                        m(
                            &name,
                            l,
                            "a ",
                            "needle",
                            " in the haystack, line after line",
                        )
                    })
                    .collect();
                (name, ms)
            })
            .collect(),
    );
    let root = Path::new(dir);
    let mut sent = crate::view::model::Sent::default();
    sent.publish(grep_doc(root, RUN, &files, Some(0))).unwrap();
    let w = window_of(root, RUN, &files, MODEL_WINDOW, Some(2000));
    let mv = crate::view::model::WindowMove {
        name: "order",
        window: (w.total, w.from),
        held: &w.held,
        order: w.order.clone(),
    };
    let out = sent.move_window(mv, |i| w.node(i)).unwrap();
    let line = serde_json::to_string(&out.model).unwrap();
    let ops = out.model["ops"].as_array().unwrap();
    let added_files = ops
        .iter()
        .filter_map(|op| op.get("nodes"))
        .flat_map(|n| n.as_array().unwrap())
        .filter(|n| n["kind"] == "file")
        .count();
    annall::err_line(&format!(
        "a window move of 2,000 entries: {} bytes",
        line.len()
    ));
    assert!(added_files > 0);
    assert_eq!(
        line.matches(dir).count(),
        added_files,
        "a path only in a file node's `path`"
    );
}

/// RUN's batch of FILE's MS (no snapshot), its patches dropped.
fn feed(greps: &Greps, s: &mut Store, run: u64, file: &str, ms: Vec<Match>) {
    greps
        .with(CONN, "s", run, |r| {
            batch_patches(s, CONN, "s", r, file.into(), ms, None)
        })
        .unwrap();
}

/// What run RUN's end names unticked.
fn off_at_end(greps: &Greps, run: u64) -> Vec<String> {
    greps.with(CONN, "s", run, |r| r.off()).unwrap()
}

/// [D] A match's id is its run's number and its own in the run, in the order found (`m:RUN:N`), never its place in
/// the file; a new run numbers from 0 again under its own number.
#[test]
fn match_ids_are_the_run_and_the_match_numbers() {
    let mut s = store();
    let greps = Greps::default();
    let a = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    feed(
        &greps,
        &mut s,
        a,
        "/r/x.txt",
        vec![m("/r/x.txt", 40, "", "needle", "")],
    );
    feed(
        &greps,
        &mut s,
        a,
        "/r/y.txt",
        vec![m("/r/y.txt", 2, "", "needle", "")],
    );
    assert_eq!(held(&s), ["f:x.txt", "m:1:0", "f:y.txt", "m:1:1"]);
    let b = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    feed(
        &greps,
        &mut s,
        b,
        "/r/y.txt",
        vec![m("/r/y.txt", 2, "", "needle", "")],
    );
    assert_eq!(held(&s), ["f:y.txt", "m:2:0"]);
}

/// [D] The user's untick reaches the next run by the match's remap key (its file, columns and the text around it):
/// the same match found again, two lines lower, comes back unticked under its new id, once; a run that found it
/// twice (two lines alike) gives neither the tick.
#[test]
fn an_untick_is_kept_across_a_run_when_one_match_has_its_key() {
    let mut s = store();
    let greps = Greps::default();
    let a = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    let two = |at: u32| {
        vec![
            m("/r/a.txt", at, "x ", "needle", " y"),
            m("/r/a.txt", at + 1, "z ", "needle", " w"),
        ]
    };
    feed(&greps, &mut s, a, "/r/a.txt", two(1));
    // the user unticked a's second match; the search runs again after two lines were added above
    let b = greps
        .start(CONN, "s", query(), String::new(), &[match_id(a, 1)])
        .0;
    feed(&greps, &mut s, b, "/r/a.txt", two(3));
    assert_eq!(off_at_end(&greps, b), [match_id(b, 1)]);
    assert!(off_at_end(&greps, b).is_empty(), "the carry is spent");
    // again with b's match unticked, and the line now there twice: neither comes back unticked
    let c = greps
        .start(CONN, "s", query(), String::new(), &[match_id(b, 1)])
        .0;
    let mut ms = two(3);
    ms.push(m("/r/a.txt", 9, "z ", "needle", " w"));
    feed(&greps, &mut s, c, "/r/a.txt", ms);
    assert!(off_at_end(&greps, c).is_empty());
    // another file's match with the same text is another match
    let d = greps
        .start(CONN, "s", query(), String::new(), &[match_id(c, 0)])
        .0;
    feed(
        &greps,
        &mut s,
        d,
        "/r/b.txt",
        vec![m("/r/b.txt", 3, "x ", "needle", " y")],
    );
    assert!(off_at_end(&greps, d).is_empty());
}

/// [D] A run a newer one stops before its end hands its carried unticks on: typing on through two searches keeps them.
#[test]
fn a_stopped_run_hands_its_unticks_to_the_next() {
    let mut s = store();
    let greps = Greps::default();
    let a = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    feed(
        &greps,
        &mut s,
        a,
        "/r/a.txt",
        vec![m("/r/a.txt", 1, "x ", "needle", " y")],
    );
    let b = greps
        .start(CONN, "s", query(), String::new(), &[match_id(a, 0)])
        .0;
    // b is stopped before it found anything; the editor's own unticks are none of b's
    let c = greps.start(CONN, "s", query(), String::new(), &[]).0;
    assert!(greps.with(CONN, "s", b, |_| ()).is_none());
    feed(
        &greps,
        &mut s,
        c,
        "/r/a.txt",
        vec![m("/r/a.txt", 1, "x ", "needle", " y")],
    );
    assert_eq!(off_at_end(&greps, c), [match_id(c, 0)]);
}

/// [D] The run records each file as it read it: size, change time, inode and the xxh3 of its bytes (none past
/// [`DIGEST_MAX`]); the batch keeps it with the file's matches.
#[test]
fn the_run_records_each_files_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let small = dir.path().join("a.txt");
    eitri::fs::write(&small, "a needle\n").unwrap();
    let snap = snapshot(&small).expect("a file it can read");
    let meta = std::fs::metadata(&small).unwrap();
    assert_eq!(snap.size, 9);
    assert_eq!(snap.xxh3, Some(xxhash_rust::xxh3::xxh3_64(b"a needle\n")));
    assert_eq!(snap.mtime, meta.modified().ok());
    assert_eq!(snap.inode, std::os::unix::fs::MetadataExt::ino(&meta));
    let big = dir.path().join("big.log");
    eitri::create_exclusive(&big, 0o666)
        .map_err(std::io::Error::from)
        .unwrap()
        .set_len(DIGEST_MAX + 1)
        .unwrap();
    let b = snapshot(&big).unwrap();
    assert_eq!((b.size, b.xxh3), (DIGEST_MAX + 1, None));
    assert!(snapshot(&dir.path().join("gone.txt")).is_none());
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    let file = small.to_string_lossy().into_owned();
    greps
        .with(CONN, "s", id, |r| {
            batch_patches(
                &mut s,
                CONN,
                "s",
                r,
                file.clone(),
                vec![m(&file, 1, "a ", "needle", "")],
                Some(read_of(snap.clone())),
            )
        })
        .unwrap();
    assert_eq!(
        greps
            .with(CONN, "s", id, |r| r.files[0].snap.clone())
            .unwrap(),
        Some(snap)
    );
}

/// RUN's FILE as PUT gives it, its patches dropped.
fn put(greps: &Greps, s: &mut Store, run: u64, file: &str, p: Put) {
    greps
        .with(CONN, "s", run, |r| {
            if put_file(r, file, p) {
                whole_patches(s, CONN, "s", r);
            }
        })
        .unwrap();
}

/// [D] A buffer's matches take the place of its file's: in the file's place, with new numbers after the run's
/// others (the ids already sent name no other match), its snapshot the buffer's; a buffer's file the search did
/// not list comes after the others; a buffer with no match takes its file away. The rows and the model follow, and
/// Next Match finds the new ids.
#[test]
fn a_buffers_matches_take_the_place_of_its_files() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    feed(
        &greps,
        &mut s,
        id,
        "/r/a.txt",
        vec![m("/r/a.txt", 1, "", "needle", "")],
    );
    feed(
        &greps,
        &mut s,
        id,
        "/r/b.txt",
        vec![m("/r/b.txt", 1, "", "needle", "")],
    );
    let text = "needle\ntwo needle\n";
    let snap = buffer_snap(7, text);
    assert_eq!(
        (snap.size, snap.xxh3, snap.tick),
        (
            18,
            Some(xxhash_rust::xxh3::xxh3_64(text.as_bytes())),
            Some(7)
        )
    );
    let two = vec![
        m("/r/a.txt", 1, "", "needle", ""),
        m("/r/a.txt", 2, "two ", "needle", ""),
    ];
    put(
        &greps,
        &mut s,
        id,
        "/r/a.txt",
        Put::Text(two, read_of(snap.clone())),
    );
    assert_eq!(held(&s), ["f:a.txt", "m:1:2", "m:1:3", "f:b.txt", "m:1:1"]);
    greps.current(CONN, "s", |run| {
        assert_eq!(run.files[0].snap, Some(snap.clone()));
        assert_eq!(row_index(run, "m:1:3"), Some(2));
        assert_eq!(row_index(run, "m:1:1"), Some(4));
        assert_eq!(row_index(run, "m:1:0"), None);
        let doc = grep_doc(&run.query.root, run.id, &run.files, None);
        assert_eq!(
            doc.lists["order"],
            ["f:a.txt", "m:1:2", "m:1:3", "f:b.txt", "m:1:1"].map(String::from)
        );
    });
    let c = vec![m("/r/c.txt", 3, "", "needle", "")];
    put(
        &greps,
        &mut s,
        id,
        "/r/c.txt",
        Put::Text(c, read_of(buffer_snap(1, "\n\nneedle\n"))),
    );
    assert_eq!(held(&s)[5..], ["f:c.txt", "m:1:4"]);
    put(
        &greps,
        &mut s,
        id,
        "/r/a.txt",
        Put::Text(vec![], read_of(buffer_snap(8, ""))),
    );
    assert_eq!(held(&s), ["f:b.txt", "m:1:1", "f:c.txt", "m:1:4"]);
    greps.current(CONN, "s", |run| {
        assert_eq!(row_index(run, "m:1:4"), Some(3));
    });
}

/// [D] A buffer too large to send keeps its file's matches on disk, and its header says the buffer is open in chunks.
#[test]
fn a_large_buffer_keeps_the_disk_matches_and_says_so() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    feed(
        &greps,
        &mut s,
        id,
        "/r/big.log",
        vec![m("/r/big.log", 9, "", "needle", "")],
    );
    put(&greps, &mut s, id, "/r/big.log", Put::Large);
    let rows = &s.pairs[&(CONN, "s".to_string(), "gui-1".to_string())].rows;
    assert_eq!(
        rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
        [
            "[x] big.log  open in chunks: searched on disk",
            "  [x] needle"
        ]
    );
}

/// [D] A view's buffers: a text stands for its file (the search drops the file's matches on disk), a large one does
/// not; none forgets it; another view's or connection's are its own, and the end of the connection forgets them.
#[test]
fn a_views_buffers_stand_for_their_files() {
    let greps = Greps::default();
    let text = |t: &str| {
        Some(Buffer {
            tick: 1,
            text: Some(t.into()),
        })
    };
    greps.put_buffer(CONN, "s", "/r/a.txt".into(), text("needle"));
    greps.put_buffer(
        CONN,
        "s",
        "/r/big.log".into(),
        Some(Buffer {
            tick: 2,
            text: None,
        }),
    );
    greps.put_buffer(CONN, "other", "/r/b.txt".into(), text("x"));
    assert!(!greps.disk_ok(CONN, "s", "/r/a.txt"));
    assert!(greps.disk_ok(CONN, "s", "/r/big.log"));
    assert!(greps.disk_ok(CONN, "s", "/r/b.txt"));
    assert!(greps.disk_ok(CONN + 1, "s", "/r/a.txt"));
    assert_eq!(
        greps
            .buffers_of(CONN, "s")
            .into_iter()
            .map(|(f, _)| f)
            .collect::<Vec<_>>(),
        ["/r/a.txt", "/r/big.log"]
    );
    greps.put_buffer(CONN, "s", "/r/a.txt".into(), None);
    assert!(greps.disk_ok(CONN, "s", "/r/a.txt"));
    greps.gone(CONN);
    assert!(greps.buffers_of(CONN, "other").is_empty());
}

/// [D] A buffer is searched when the search would search its file: the File scope's one file, else a file under the
/// root its ignore rules search.
#[test]
fn a_buffer_is_searched_where_its_file_would_be() {
    let mut q = query();
    assert!(in_scope(&q, "/r/a.txt"));
    assert!(in_scope(&q, "/r/sub/b.rs"));
    assert!(!in_scope(&q, "/elsewhere/a.txt"));
    assert!(!in_scope(&q, "/rr/a.txt"));
    assert!(!in_scope(&q, "/r/.env"));
    q.ignore = hrafn::grep::Ignore::Real;
    assert!(in_scope(&q, "/r/.env"));
    q.file = Some("/r/a.txt".into());
    assert!(in_scope(&q, "/r/a.txt"));
    assert!(!in_scope(&q, "/r/sub/b.rs"));
}

const CTX_RS: &str =
    "fn outer() {\n    needle();\n    needle();\n}\nuse needle;\nfn other() {\n    needle\n}\n";

/// CTX_RS's four matches of `needle`, as the searcher gives them in FILE.
fn ctx_matches(file: &str) -> Vec<Match> {
    vec![
        m(file, 2, "    ", "needle", "();"),
        m(file, 3, "    ", "needle", "();"),
        m(file, 5, "use ", "needle", ";"),
        m(file, 7, "    ", "needle", ""),
    ]
}

/// [D] Context labels: a dim label row (`ƒ name`, its full path of names on hover) goes above the first match of each
/// definition; the next matches in it follow without one; a top-level match gets none. A label is a row, not a node:
/// the model holds the files and matches only, and a match's place among the rows counts the labels before it.
#[test]
fn a_label_row_goes_above_each_definitions_first_match() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.rs");
    eitri::fs::write(&path, CTX_RS).unwrap();
    let file = path.to_string_lossy().into_owned();
    let ms = ctx_matches(&file);
    let read = run::read(&crate::parse_worker::test_set(), &path, &ms, true).expect("readable");
    let mut s = store();
    let greps = Greps::default();
    let q = Query {
        root: dir.path().to_path_buf(),
        ..query()
    };
    let id = greps.start(CONN, "s", q, String::new(), &[]).0;
    start_patches(&mut s, CONN, "s");
    greps
        .with(CONN, "s", id, |r| {
            batch_patches(&mut s, CONN, "s", r, file.clone(), ms, Some(read))
        })
        .unwrap();
    let rows = s.pairs[&(CONN, "s".to_string(), "gui-1".to_string())]
        .rows
        .clone();
    assert_eq!(
        rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        [
            "f:a.rs", "c:1:0", "m:1:0", "m:1:1", "m:1:2", "c:1:3", "m:1:3"
        ]
    );
    assert_eq!(rows[1].text, "  ƒ outer");
    assert_eq!(
        rows[1].runs,
        vec![(0, 9, FaceId::ReplaceCtx.name().to_string())]
    );
    assert!(
        rows[1]
            .props
            .iter()
            .any(|(_, _, name, v)| name == "help-echo" && v == "outer")
    );
    assert!(
        rows[1]
            .props
            .iter()
            .all(|(_, _, name, _)| name != "drgnx-work-id")
    );
    assert_eq!(rows[5].text, "  ƒ other");
    greps
        .with(CONN, "s", id, |r| {
            assert_eq!(row_index(r, "m:1:3"), Some(6));
            assert_eq!(row_index(r, "m:1:2"), Some(4));
            let d = grep_doc(&r.query.root, r.id, &r.files, None);
            assert_eq!(d.nodes.len(), 5);
            assert!(d.nodes.keys().all(|k| !k.starts_with("c:")));
        })
        .unwrap();
}

/// [D] No labels with context off (`drgnx-search-context`), for a language with no definitions (text), or for a file
/// that cannot be read; the snapshot is the file's either way.
#[test]
fn context_off_or_a_text_file_gives_no_labels() {
    let dir = tempfile::tempdir().unwrap();
    let rs = dir.path().join("a.rs");
    eitri::fs::write(&rs, CTX_RS).unwrap();
    let txt = dir.path().join("a.txt");
    eitri::fs::write(&txt, CTX_RS).unwrap();
    let set = crate::parse_worker::test_set();
    let off = run::read(&set, &rs, &ctx_matches(&rs.to_string_lossy()), false).unwrap();
    assert!(off.ctx.iter().all(Option::is_none));
    assert_eq!(Some(off.snap), snapshot(&rs));
    let text = run::read(&set, &txt, &ctx_matches(&txt.to_string_lossy()), true).unwrap();
    assert!(text.ctx.iter().all(Option::is_none));
    assert!(run::read(&set, &dir.path().join("gone.rs"), &[], true).is_none());
    let on = run::read(&set, &rs, &ctx_matches(&rs.to_string_lossy()), true).unwrap();
    let names: Vec<Option<&str>> = on
        .ctx
        .iter()
        .map(|c| c.as_deref().map(|d| d.name.as_str()))
        .collect();
    assert_eq!(names, [Some("outer"), Some("outer"), None, Some("other")]);
}

/// `git ARGS` in DIR, with no user or system configuration.
fn git_in(dir: &Path, args: &[&str]) {
    let out = crate::proc::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// A repository on BRANCH with FILES committed.
fn repo_of(branch: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    git_in(d.path(), &["init", "-q", "-b", branch]);
    for (f, text) in files {
        eitri::fs::write(d.path().join(f), text).unwrap();
    }
    git_in(d.path(), &["add", "-A"]);
    git_in(d.path(), &["commit", "-q", "-m", "base"]);
    d
}

fn git_scope(kind: ScopeKind, changed_lines: bool) -> scoped::GitScope {
    scoped::GitScope {
        kind,
        base: None,
        changed_lines,
    }
}

/// The git scopes' file lists at a checkout's size (spec §8): 5,000 files in 50 folders, a branch `work` off `main`
/// that changed 50 of them, 50 more staged and 50 more changed in the tree; 20 lists of each scope after one to warm
/// up, the p95 printed against its budget (Changed 60 ms, Staged 40 ms, Branch 120 ms). Reported, never failed: the
/// time is git's and the disk's. Ignored in normal runs; run optimized and alone on the perf island:
/// `cargo test --release -p ratatoskr --lib -- git_scope_lists_at_a_checkouts_size --ignored --nocapture`.
#[test]
#[ignore = "timing: the git scopes' p50/p95 at a checkout's size, against the spec's budgets"]
fn git_scope_lists_at_a_checkouts_size() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    git_in(root, &["init", "-q", "-b", "main"]);
    let body: String = (0..20).map(|i| format!("line {i} of the file\n")).collect();
    let file = |i: usize| format!("d{:02}/f{i:04}.rs", i % 50);
    for i in 0..5000 {
        let f = root.join(file(i));
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        eitri::fs::write(f, &body).unwrap();
    }
    git_in(root, &["add", "-A"]);
    git_in(root, &["commit", "-q", "-m", "base"]);
    git_in(root, &["switch", "-q", "-c", "work"]);
    let touch = |from: usize| {
        for i in (from..from + 50).map(|k| k * 7 % 5000) {
            eitri::fs::write(root.join(file(i)), format!("{body}changed\n")).unwrap();
        }
    };
    touch(0);
    git_in(root, &["commit", "-q", "-am", "work"]);
    touch(50);
    git_in(root, &["add", "-A"]);
    touch(100);
    for (kind, name, budget) in [
        (ScopeKind::Changed, "Changed", 60.0),
        (ScopeKind::Staged, "Staged", 40.0),
        (ScopeKind::Branch, "Branch", 120.0),
    ] {
        let g = scoped::GitScope {
            kind,
            base: Some("main".into()),
            changed_lines: false,
        };
        let files = scoped::find(root, &g).unwrap().files.len();
        let mut ms: Vec<f64> = (0..20)
            .map(|_| {
                let t = crate::clock::real_now();
                scoped::find(root, &g).unwrap();
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        annall::out_line(&format!(
            "git-scope {name}: {files} files, p50 {:.1} ms, p95 {:.1} ms (budget {budget} ms)",
            ms[10], ms[18]
        ));
    }
}

#[test]
fn a_changed_scope_lists_its_files_under_the_root_and_counts_the_rest() {
    let body = "one\ntwo\nthree\n";
    let d = repo_of("main", &[("a.txt", body), ("b.txt", body), ("c.txt", body)]);
    let root = d.path();
    eitri::fs::write(root.join("a.txt"), "one\nneedle\nthree\n").unwrap();
    std::fs::remove_file(root.join("c.txt")).unwrap();
    eitri::fs::write(root.join("new.txt"), "needle\n").unwrap();
    let s = scoped::find(root, &git_scope(ScopeKind::Changed, false)).unwrap();
    assert_eq!(s.files, [root.join("a.txt"), root.join("new.txt")]);
    assert_eq!(
        s.done,
        ScopeDone {
            files: 2,
            deleted: 1,
            ..ScopeDone::default()
        }
    );
    assert!(s.keep.is_none());
}

#[test]
fn changed_lines_keep_only_a_match_on_an_added_line() {
    let d = repo_of("main", &[("a.txt", "needle one\ntwo\nthree\n")]);
    let root = d.path();
    eitri::fs::write(root.join("a.txt"), "needle one\nneedle two\nthree\n").unwrap();
    let s = scoped::find(root, &git_scope(ScopeKind::Changed, true)).unwrap();
    let a = root.join("a.txt").to_string_lossy().into_owned();
    let mut ms = vec![
        m(&a, 1, "", "needle", " one"),
        m(&a, 2, "", "needle", " two"),
    ];
    scoped::kept(s.keep.as_ref(), &a, &mut ms);
    assert_eq!(ms.iter().map(|m| m.line).collect::<Vec<_>>(), [2]);
    let mut other = vec![m("/elsewhere/b.txt", 1, "", "needle", "")];
    scoped::kept(s.keep.as_ref(), "/elsewhere/b.txt", &mut other);
    assert!(
        other.is_empty(),
        "a file the scope does not list keeps nothing"
    );
}

#[test]
fn a_branch_with_no_base_asks_and_a_folder_outside_git_says_so() {
    let d = repo_of("work", &[("a.txt", "one\n")]);
    let (done, why) = scoped::find(d.path(), &git_scope(ScopeKind::Branch, false)).unwrap_err();
    assert!(done.needs_base.is_some(), "{done:?} {why}");
    let plain = tempfile::tempdir().unwrap();
    let (done, why) =
        scoped::find(plain.path(), &git_scope(ScopeKind::Changed, false)).unwrap_err();
    assert_eq!(
        (done.needs_base, why.as_str()),
        (None, "not in a git repository")
    );
}

#[test]
fn a_listed_query_takes_only_its_files_buffers() {
    let q = Query {
        files: Some(vec!["/r/a.txt".into()]),
        ..query()
    };
    assert!(in_scope(&q, "/r/a.txt"));
    assert!(!in_scope(&q, "/r/b.txt"));
}

/// [D] An index mode's rows: a definition's row is its kind's icon and its signature, the name lit as a match; a
/// Meaning hit's row is a score bar (its share of the best hit's, four cells; the score on hover) before the symbol,
/// and a hit whose lines moved since indexing says so. Both keep the match's tick box, its properties and its id.
#[test]
fn an_index_modes_rows_show_the_kind_the_signature_and_the_score() {
    let mut s = store();
    let greps = Greps::default();
    let id = greps.start(CONN, "s", query(), String::new(), &[]).0;
    start_patches(&mut s, CONN, "s");
    let read = Read {
        snap: buffer_snap(1, ""),
        ctx: vec![],
        marks: vec![
            Some(Mark::Def {
                kind: "function".into(),
                sig: "fn parse(s: &str)".into(),
            }),
            Some(Mark::Score {
                score: 0.5,
                share: 0.5,
                moved: true,
            }),
            None,
        ],
    };
    let ms = vec![
        m("/r/p.rs", 3, "fn ", "parse", "(s: &str) {"),
        m("/r/p.rs", 9, "", "retry", "  fn retry(op: Op) {"),
        m("/r/p.rs", 12, "    ", "parse", "(t)"),
    ];
    greps
        .with(CONN, "s", id, |r| {
            batch_patches(&mut s, CONN, "s", r, "/r/p.rs".into(), ms, Some(read))
        })
        .unwrap();
    let rows = s.pairs[&(CONN, "s".to_string(), "gui-1".to_string())]
        .rows
        .clone();
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["f:p.rs", "m:1:0", "m:1:1", "m:1:2"]);
    let run = |r: &Row, face: &str| -> Vec<(usize, usize)> {
        r.runs
            .iter()
            .filter(|(_, _, f)| f == face)
            .map(|(a, b, _)| (*a as usize, *b as usize))
            .collect()
    };
    assert_eq!(rows[1].text, "  [x] ƒ fn parse(s: &str)");
    assert_eq!(run(&rows[1], FaceId::ReplaceKind.name()), [(6, 7)]);
    assert_eq!(run(&rows[1], FaceId::ReplaceMatch.name()), [(11, 16)]);
    assert_eq!(
        rows[2].text,
        "  [x] ██   retry  fn retry(op: Op) {  (moved)"
    );
    assert_eq!(run(&rows[2], FaceId::ReplaceScore.name()), [(6, 8)]);
    assert_eq!(run(&rows[2], FaceId::ReplaceKind.name()), [(11, 16)]);
    assert!(
        rows[2]
            .props
            .iter()
            .any(|(_, _, name, v)| name == "help-echo" && v == "score 0.50")
    );
    // a use's row is a plain match row
    assert_eq!(rows[3].text, "  [x] parse(t)");
    for r in &rows[1..] {
        assert!(r.props.iter().any(|(_, _, n, _)| n == "drgnx-replace-box"));
        assert!(
            r.props
                .iter()
                .any(|(_, _, n, v)| n == "drgnx-work-id" && v == &json!(r.key))
        );
        assert!(
            r.props
                .iter()
                .any(|(_, _, n, _)| n == FaceId::ReplaceMatch.name())
        );
    }
}

/// The rows' keys of the model's `order` in DOC.
fn order_of(d: &crate::view::model::Doc) -> Vec<String> {
    d.lists["order"].clone()
}

/// Every row of RUN's search (its whole layout), keys and texts.
fn all_rows(greps: &Greps, id: u64) -> Vec<(String, String)> {
    greps
        .with(CONN, "s", id, |run| {
            rows_in(run, 0..rows_total(run))
                .into_iter()
                .map(|r| (r.key, r.text))
                .collect()
        })
        .unwrap()
}

/// [D] Folders: a tree of the files by path, folders before files, one-child chains joined (`b/c`), each folder with
/// its matches' count; a file under a folder shows no folder after its name; its matches one step in. The model's
/// nodes have the same parents (a match under its file, a file under its folder), so ticks cascade by the tree.
#[test]
fn folders_join_chains_and_count_their_matches() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    for (file, n) in [
        ("/r/top.rs", 1),
        ("/r/a/b/c/y.rs", 1),
        ("/r/a/z.rs", 1),
        ("/r/a/b/c/x.rs", 2),
    ] {
        let ms = (0..n).map(|i| m(file, i + 1, "x ", "needle", "")).collect();
        feed(&greps, &mut s, id, file, ms);
    }
    let (model, _) = greps
        .with(CONN, "s", id, |run| {
            regroup_patches(&mut s, CONN, "s", run, GrepGroup::Tree, None)
        })
        .unwrap();
    assert!(model.is_some(), "a regroup sends the model");
    let rows = all_rows(&greps, id);
    let keys: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        keys,
        [
            "d:a",
            "d:a/b/c",
            "f:a/b/c/x.rs",
            "m:1:3",
            "m:1:4",
            "f:a/b/c/y.rs",
            "m:1:1",
            "f:a/z.rs",
            "m:1:2",
            "f:top.rs",
            "m:1:0"
        ]
    );
    assert_eq!(rows[0].1, "▾ [x] a/  4");
    assert_eq!(rows[1].1, "  ▾ [x] b/c/  3");
    assert_eq!(rows[2].1, "    [x] x.rs");
    assert!(
        rows[3].1.starts_with("      [x] x needle"),
        "{:?}",
        rows[3].1
    );
    assert_eq!(rows[9].1, "[x] top.rs");
    let d = greps.with(CONN, "s", id, |run| run_doc(run, None)).unwrap();
    assert_eq!(order_of(&d), keys);
    assert_eq!(d.nodes["d:a/b/c"]["parent"], "d:a");
    assert_eq!(d.nodes["d:a/b/c"]["kind"], "folder");
    assert_eq!(d.nodes["f:a/b/c/x.rs"]["parent"], "d:a/b/c");
    assert_eq!(d.nodes["m:1:3"]["parent"], "f:a/b/c/x.rs");
    assert!(d.nodes["f:top.rs"].get("parent").is_none());
    // the rows reach a folder's and a match's key (Next Group, Next Match)
    greps
        .with(CONN, "s", id, |run| {
            assert_eq!(row_index(run, "d:a/b/c"), Some(1));
            assert_eq!(row_index(run, "m:1:2"), Some(8));
            assert_eq!(row_index(run, "f:top.rs"), Some(9));
        })
        .unwrap();
}

/// A definition of NAME over bytes START..END.
fn def(name: &str, start: u32, end: u32) -> Arc<crate::search::context::Def> {
    Arc::new(crate::search::context::Def {
        name: name.into(),
        kind: "function".into(),
        line_start: 1,
        line_end: 2,
        start,
        end,
        path: vec![name.into()],
    })
}

/// [D] Symbols: a file's matches under the definition each is in (`s:PATH:START:END:NAME`), the definitions in the
/// file's order, the matches outside any under "(top level)" last; no context labels. A match's node is the
/// definition's child, and the definition's `path` is its file's (Replace finds a match's file there).
#[test]
fn symbols_group_a_files_matches_by_definition() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    let (f, g) = (def("f", 10, 50), def("g", 60, 90));
    let ms = (1..=4).map(|l| m("/r/x.rs", l, "", "needle", "")).collect();
    let read = Read {
        snap: buffer_snap(1, "x"),
        ctx: vec![None, Some(g.clone()), Some(f.clone()), Some(f)],
        marks: vec![],
    };
    greps
        .with(CONN, "s", id, |r| {
            batch_patches(&mut s, CONN, "s", r, "/r/x.rs".into(), ms, Some(read))
        })
        .unwrap();
    greps
        .with(CONN, "s", id, |run| {
            regroup_patches(&mut s, CONN, "s", run, GrepGroup::Symbol, None)
        })
        .unwrap();
    let rows = all_rows(&greps, id);
    let keys: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        keys,
        [
            "f:x.rs",
            "s:x.rs:10:50:f",
            "m:1:2",
            "m:1:3",
            "s:x.rs:60:90:g",
            "m:1:1",
            "s:x.rs:top",
            "m:1:0"
        ]
    );
    assert_eq!(rows[1].1, "  [x] ƒ f  2");
    assert_eq!(rows[6].1, "  [x] (top level)  1");
    assert!(rows[2].1.starts_with("    [x] needle"), "{:?}", rows[2].1);
    let d = greps.with(CONN, "s", id, |run| run_doc(run, None)).unwrap();
    assert_eq!(d.nodes["s:x.rs:10:50:f"]["parent"], "f:x.rs");
    assert_eq!(d.nodes["s:x.rs:10:50:f"]["kind"], "symbol");
    assert_eq!(
        d.nodes["s:x.rs:10:50:f"]["fields"][1],
        json!(["path", "/r/x.rs"])
    );
    assert_eq!(d.nodes["m:1:2"]["parent"], "s:x.rs:10:50:f");
    // back to Files: the labels again, the same ids
    greps
        .with(CONN, "s", id, |run| {
            regroup_patches(&mut s, CONN, "s", run, GrepGroup::File, None)
        })
        .unwrap();
    let keys: Vec<String> = all_rows(&greps, id).into_iter().map(|r| r.0).collect();
    assert_eq!(
        keys,
        [
            "f:x.rs", "m:1:0", "c:1:1", "m:1:1", "c:1:2", "m:1:2", "m:1:3"
        ]
    );
}

/// [D] Sort by count: the files with the most matches first (then by path), in Files and in each folder.
#[test]
fn sort_by_count_puts_the_most_matches_first() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    for (file, n) in [("/r/a.rs", 1), ("/r/b.rs", 3), ("/r/c.rs", 3)] {
        let ms = (0..n).map(|i| m(file, i + 1, "", "needle", "")).collect();
        feed(&greps, &mut s, id, file, ms);
    }
    let files = |greps: &Greps| -> Vec<String> {
        all_rows(greps, id)
            .into_iter()
            .map(|r| r.0)
            .filter(|k| k.starts_with("f:"))
            .collect()
    };
    greps
        .with(CONN, "s", id, |run| {
            regroup_patches(
                &mut s,
                CONN,
                "s",
                run,
                GrepGroup::File,
                Some(GrepSort::Count),
            )
        })
        .unwrap();
    assert_eq!(files(&greps), ["f:b.rs", "f:c.rs", "f:a.rs"]);
    greps
        .with(CONN, "s", id, |run| {
            regroup_patches(
                &mut s,
                CONN,
                "s",
                run,
                GrepGroup::File,
                Some(GrepSort::Path),
            )
        })
        .unwrap();
    assert_eq!(files(&greps), ["f:a.rs", "f:b.rs", "f:c.rs"]);
}

/// [D] A grouped search's files stream as whole diffs at most once per throttle window, and the end sends what
/// waited; a regroup of the same grouping sends nothing; the run's matches (and so its ticks' ids) are untouched.
#[test]
fn grouped_batches_go_whole_once_per_window() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    greps
        .with(CONN, "s", id, |run| {
            run.group = GrepGroup::Tree;
            run.model_every = Duration::from_secs(3600);
        })
        .unwrap();
    let mut sends = 0;
    for f in ["/r/a/x.rs", "/r/b/y.rs", "/r/a/w.rs"] {
        let (model, patches) = greps
            .with(CONN, "s", id, |r| {
                batch_patches(
                    &mut s,
                    CONN,
                    "s",
                    r,
                    f.into(),
                    vec![m(f, 1, "", "needle", "")],
                    None,
                )
            })
            .unwrap();
        sends += usize::from(model.is_some() || !patches.is_empty());
    }
    assert_eq!(
        sends, 1,
        "the first file goes at once, the others wait for the window"
    );
    assert!(greps.with(CONN, "s", id, |r| r.stale).unwrap());
    let (model, patches) = greps
        .with(CONN, "s", id, |run| {
            run.stale = false;
            whole_patches(&mut s, CONN, "s", run)
        })
        .unwrap();
    assert!(model.is_some() && !patches.is_empty());
    let keys: Vec<String> = all_rows(&greps, id).into_iter().map(|r| r.0).collect();
    assert_eq!(
        keys,
        [
            "d:a", "f:a/w.rs", "m:1:2", "f:a/x.rs", "m:1:0", "d:b", "f:b/y.rs", "m:1:1"
        ]
    );
    let again = greps
        .with(CONN, "s", id, |run| {
            regroup_patches(&mut s, CONN, "s", run, GrepGroup::Tree, None)
        })
        .unwrap();
    assert!(again.0.is_none() && again.1.is_empty());
}

/// [D] A grouped model past its window holds the window's first entry's parents (outside `order`), outermost first.
#[test]
fn a_grouped_window_holds_its_first_entrys_parents() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    let ms = (1..=5)
        .map(|l| m("/r/a/b.rs", l, "", "needle", ""))
        .collect();
    feed(&greps, &mut s, id, "/r/a/b.rs", ms);
    greps
        .with(CONN, "s", id, |run| {
            run.group = GrepGroup::Tree;
            run.files_changed();
            let w = run_window(run, 3, Some(3));
            assert_eq!(w.held, ["d:a", "f:a/b.rs", "m:1:1", "m:1:2", "m:1:3"]);
            assert_eq!(w.order, 2..5);
            assert_eq!(w.total, 7);
            assert_eq!(w.node(2)["parent"], "f:a/b.rs");
        })
        .unwrap();
}

/// The length of the list `order` a model's ops set, wherever it is in V.
fn order_len(v: &Value) -> Option<usize> {
    match v {
        Value::Object(o) if o.get("name") == Some(&json!("order")) => {
            o.get("ids").and_then(Value::as_array).map(Vec::len)
        }
        Value::Object(o) => o.values().find_map(order_len),
        Value::Array(a) => a.iter().find_map(order_len),
        _ => None,
    }
}

/// A regroup sends the first window of the model (its rows come at once); the editor's `view/window` after they are
/// drawn brings the whole window.
#[test]
fn a_regroup_sends_the_first_window_and_the_editor_asks_the_rest() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    for f in 0..30 {
        let file = format!("/r/d{}/f{f}.rs", f % 3);
        let ms = (0..100)
            .map(|i| m(&file, i + 1, "", "needle", ""))
            .collect();
        feed(&greps, &mut s, id, &file, ms);
    }
    let entries = greps.with(CONN, "s", id, |run| run_entries(run)).unwrap();
    assert!(entries > FIRST_MODEL_WINDOW, "{entries}");
    let (model, patches) = greps
        .with(CONN, "s", id, |run| {
            regroup_patches(&mut s, CONN, "s", run, GrepGroup::Tree, None)
        })
        .unwrap();
    let model = model.expect("a regroup's model");
    assert!(!patches.is_empty(), "the first window's rows");
    assert_eq!(order_len(&model.model), Some(FIRST_MODEL_WINDOW));
    let rest = greps
        .with(CONN, "s", id, |run| window_model(&mut s, CONN, "s", run))
        .unwrap()
        .expect("the whole window");
    // the files and matches, and the three folders above them
    assert_eq!(order_len(&rest.model), Some(entries + 3));
    assert!(rest.version > model.version);
}

/// Regrouping 10,000 matches in 100 files: the time to the first window's rows and model (printed; the budget is
/// 50 ms p95, measured in a release build: `--ignored --nocapture`).
#[test]
#[ignore = "timing: the hub's part of a regroup of 10k matches (the workload search-regroup judges the 50 ms)"]
fn regroup_ten_thousand_time() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    ten_thousand(&greps, &mut s, id);
    for g in [
        GrepGroup::Tree,
        GrepGroup::Symbol,
        GrepGroup::File,
        GrepGroup::Tree,
    ] {
        let t = crate::clock::real_now();
        greps
            .with(CONN, "s", id, |run| {
                regroup_patches(&mut s, CONN, "s", run, g, None)
            })
            .unwrap();
        annall::out_line(&format!("regroup to {g:?}: {:?}", t.elapsed()));
    }
}

/// [D] Folders fold (`search/fold`): a folded folder's rows go (its own row stays, `▸`), the model keeps every node;
/// going to a match under it (`upto`) opens the folders above it; a regroup opens them all.
#[test]
fn a_folded_folder_hides_its_rows_until_a_match_under_it_is_reached() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    for (file, n) in [("/r/a/b/x.rs", 2), ("/r/a/y.rs", 1), ("/r/top.rs", 1)] {
        let ms = (0..n).map(|i| m(file, i + 1, "", "needle", "")).collect();
        feed(&greps, &mut s, id, file, ms);
    }
    greps
        .with(CONN, "s", id, |run| {
            regroup_patches(&mut s, CONN, "s", run, GrepGroup::Tree, None)
        })
        .unwrap();
    let patches = greps
        .with(CONN, "s", id, |run| {
            fold_patches(&mut s, CONN, "s", run, "d:a/b", false)
        })
        .unwrap();
    assert_eq!(patches.map(|p| p.len()), Some(1), "the rows go out again");
    let rows = all_rows(&greps, id);
    let keys: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        keys,
        ["d:a", "d:a/b", "f:a/y.rs", "m:1:2", "f:top.rs", "m:1:3"]
    );
    assert_eq!(rows[1].1, "  ▸ [x] b/  2");
    let d = greps.with(CONN, "s", id, |run| run_doc(run, None)).unwrap();
    assert!(
        d.nodes.contains_key("m:1:0"),
        "the model keeps a folded folder's matches"
    );
    // not a folder of this run, or not Folders: nothing
    let none = greps
        .with(CONN, "s", id, |run| {
            fold_patches(&mut s, CONN, "s", run, "d:nope", false)
        })
        .unwrap();
    assert!(none.is_none());
    // Next Match to a match under it: the folder opens
    greps
        .with(CONN, "s", id, |run| {
            look_patches(&mut s, CONN, "s", run, Look::Upto("m:1:1"))
        })
        .unwrap();
    let keys: Vec<String> = all_rows(&greps, id).into_iter().map(|r| r.0).collect();
    assert!(keys.contains(&"m:1:1".to_owned()), "{keys:?}");
    greps
        .with(CONN, "s", id, |run| {
            fold_patches(&mut s, CONN, "s", run, "d:a", false);
            regroup_patches(
                &mut s,
                CONN,
                "s",
                run,
                GrepGroup::Tree,
                Some(GrepSort::Count),
            );
            assert!(run.folded.is_empty());
        })
        .unwrap();
}

/// [D] Sort by rank: the files with the best rank in Hrafn's map first (a file it does not hold last, then by path),
/// and in Folders a folder by its files' ranks together.
#[test]
fn sort_by_rank_puts_the_central_files_first() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    for file in ["/r/a.rs", "/r/d/b.rs", "/r/d/c.rs", "/r/e.rs"] {
        feed(&greps, &mut s, id, file, vec![m(file, 1, "", "needle", "")]);
    }
    let ranks: HashMap<String, f64> = [
        ("a.rs", 0.1),
        ("d/b.rs", 0.15),
        ("d/c.rs", 0.1),
        ("e.rs", 0.3),
    ]
    .map(|(p, r)| (p.to_owned(), r))
    .into();
    let files = |greps: &Greps| -> Vec<String> {
        all_rows(greps, id)
            .into_iter()
            .map(|r| r.0)
            .filter(|k| !k.starts_with("m:"))
            .collect()
    };
    greps
        .with(CONN, "s", id, |run| {
            run.ranks = Some(Arc::new(ranks));
            regroup_patches(
                &mut s,
                CONN,
                "s",
                run,
                GrepGroup::File,
                Some(GrepSort::Rank),
            )
        })
        .unwrap();
    assert_eq!(files(&greps), ["f:e.rs", "f:d/b.rs", "f:a.rs", "f:d/c.rs"]);
    greps
        .with(CONN, "s", id, |run| {
            regroup_patches(
                &mut s,
                CONN,
                "s",
                run,
                GrepGroup::Tree,
                Some(GrepSort::Rank),
            )
        })
        .unwrap();
    // the folder d (0.25 together) before the top-level files' rows, which follow the folders
    assert_eq!(
        files(&greps),
        ["d:d", "f:d/b.rs", "f:d/c.rs", "f:e.rs", "f:a.rs"]
    );
}

/// [D] Ask an Agent: a handed-off match's row starts with the agent's colour bar (its name on hover) in place of its
/// first space; its file's row (and in Folders its file's row one step in) carries a chip per hand-off, in the agent's
/// colour: its mark, name, phase and how many of the group's handed-off matches are done, following the state.
#[test]
fn handed_rows_get_the_agents_bar_and_their_groups_a_chip() {
    let mut s = store();
    let greps = Greps::default();
    let id = run_of(&greps, "");
    start_patches(&mut s, CONN, "s");
    let file = "/r/a.rs";
    feed(
        &greps,
        &mut s,
        id,
        file,
        (0..3).map(|i| m(file, i + 1, "x ", "needle", "")).collect(),
    );
    greps
        .with(CONN, "s", id, |run| {
            for n in [0, 1] {
                run.handed.insert(
                    match_id(run.id, n),
                    AgentMark {
                        face: FaceId::Agent2.name().into(),
                        glyph: "◆".into(),
                        name: "Ada".into(),
                        handoff: "h:1".into(),
                    },
                );
            }
        })
        .unwrap();
    let row = |greps: &Greps, key: &str| {
        greps
            .with(CONN, "s", id, |run| {
                rows_in(run, 0..rows_total(run))
                    .into_iter()
                    .find(|r| r.key == key)
                    .unwrap()
            })
            .unwrap()
    };
    let m0 = row(&greps, "m:1:0");
    assert!(m0.text.starts_with("▎ [x] x needle"), "{:?}", m0.text);
    assert_eq!(m0.runs[0], (0, 1, FaceId::Agent2.name().to_owned()));
    assert!(m0.props.contains(&(0, 1, "help-echo".into(), json!("Ada"))));
    assert!(row(&greps, "m:1:2").text.starts_with("  [x]"));
    let head = row(&greps, "f:a.rs");
    assert_eq!(head.text, "[x] a.rs   ◆ Ada · sent 0/2 ");
    let (at, end) = (10, head.text.chars().count() as u32);
    // the row's own properties take the chip in
    assert!(
        head.props
            .iter()
            .any(|(s, e, n, _)| (*s, *e) == (0, end) && n == "drgnx-work-id")
    );
    assert!(
        head.runs
            .contains(&(at, end, FaceId::PillAgent.name().into()))
    );
    assert!(head.props.contains(&(
        at,
        end,
        "drgnx-search-agent".into(),
        json!(FaceId::Agent2.name())
    )));
    // the state moves: editing, one done
    greps
        .with(CONN, "s", id, |run| {
            run.progress.insert(
                "h:1".into(),
                Progress {
                    phase: HandoffPhase::Editing,
                    done: [match_id(run.id, 1)].into_iter().collect(),
                },
            );
        })
        .unwrap();
    assert!(row(&greps, "f:a.rs").text.ends_with("◆ Ada · editing 1/2 "));
    // Folders: the bar goes to the row's first column, past its indent
    greps
        .with(CONN, "s", id, |run| {
            regroup_patches(&mut s, CONN, "s", run, GrepGroup::Tree, None)
        })
        .unwrap();
    let m0 = row(&greps, "m:1:0");
    assert!(m0.text.starts_with("▎ "), "{:?}", m0.text);
    assert!(row(&greps, "f:a.rs").text.ends_with("◆ Ada · editing 1/2 "));
}

/// [D] A group row's chips go in after its name: a face that ends where they go (the name's) stays short of them, the
/// row's own properties take them in, and what follows (the count) moves along.
#[test]
fn chips_leave_the_names_face_short_of_them() {
    let greps = Greps::default();
    let id = run_of(&greps, "");
    let row = greps
        .with(CONN, "s", id, |run| {
            run.handed.insert(
                match_id(run.id, 0),
                AgentMark {
                    face: FaceId::Agent1.name().into(),
                    glyph: "●".into(),
                    name: "Ada".into(),
                    handoff: "h:1".into(),
                },
            );
            let mut b = rodd::RowBuilder::new("s:x");
            b.push("name", Some(FaceId::ReplaceSymbol.name()));
            let at = b.pos();
            b.push("  3", Some(FaceId::ReplaceDim.name()));
            let end = b.pos();
            b.prop(0, end, "drgnx-work-id", json!("s:x"));
            rows::with_chips(run, b.finish(), at, [match_id(run.id, 0)].into_iter())
        })
        .unwrap();
    assert_eq!(row.text, "name   ● Ada · sent 0/1   3");
    let n = row.text.chars().count() as u32;
    assert_eq!(row.runs[0], (0, 4, FaceId::ReplaceSymbol.name().to_owned()));
    assert_eq!(
        row.runs[1],
        (n - 3, n, FaceId::ReplaceDim.name().to_owned())
    );
    assert_eq!(
        row.props[0],
        (0, n, "drgnx-work-id".to_owned(), json!("s:x"))
    );
}
