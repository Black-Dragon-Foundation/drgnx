//! `graph/put-parsed` and `graph/record` (Urdr Task 15a; storage §5.6 door 1): every path a record carries checked
//! against the deny-list, the consistency of a source and its entities, the content compare, derived statuses, and
//! a collected key recorded once.  Personal notes are a fixture under a temp HOME; nothing here reads `~`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use norn::deny::DenyList;
use norn::parsed::{self, DENIED, PutAnswer, PutParsed, Record};
use norn::project::{ProjectCache, ProjectRef};
use norn::store::CoordDb;
use serde_json::{Value, json};
use urdr::Connection;
use urdr::graph::entity::{self, EntityNew, Origin};
use urdr::graph::guard::Guard;
use urdr::graph::schema::GRAPH_DDL;
use urdr::graph::{Class, Tx, TxMeta};

const CANARY: &str = "CANARY-15a-7f3e";

struct Fx {
    _dir: tempfile::TempDir,
    home: PathBuf,
    /// A plan file outside `~/org`.
    plan: String,
    /// A notes file outside `~/org`: the scan's file of todos and a step.
    file: String,
    deny: DenyList,
}

impl Fx {
    fn notes(&self) -> String {
        self.home
            .join("org/notes.org")
            .to_string_lossy()
            .into_owned()
    }
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join("org")).unwrap();
    crate::put_file(home.join("org/notes.org"), format!("* {CANARY} private\n"));
    let plans = dir.path().join("work/docs/plans");
    std::fs::create_dir_all(&plans).unwrap();
    let plan = plans.join("p.md");
    crate::put_file(&plan, "# P\n### Task 1: one\n- [ ] a\n");
    let file = dir.path().join("work/notes.md");
    crate::put_file(&file, "P\n- [ ] one\n  - [ ] a\n");
    let deny = DenyList::load(&home, &dir.path().join("config"));
    Fx {
        plan: plan.to_string_lossy().into_owned(),
        file: file.to_string_lossy().into_owned(),
        home,
        deny,
        _dir: dir,
    }
}

/// Schema 7's graph tables, and the two hub-owned tables a put writes (`parsed_file`, `kv`).
fn db() -> Connection {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch(GRAPH_DDL).unwrap();
    c.execute_batch(
        "create table parsed_file (path text primary key, mtime real);
         create table kv (key text primary key, value text);",
    )
    .unwrap();
    c
}

fn guard() -> Arc<Guard> {
    let mut g = Guard::default();
    norn::grants::register(&mut g);
    Arc::new(g)
}

fn scan() -> TxMeta {
    TxMeta::new("scan:/w", Class::System, "scan")
}

fn put(c: &mut Connection, deny: &DenyList, req: Value) -> PutAnswer {
    let req: PutParsed = serde_json::from_value(req).unwrap();
    let mut tx = Tx::for_test(c, scan(), guard());
    let a = parsed::put(&mut tx, deny, req).unwrap();
    tx.commit_for_test().unwrap();
    a
}

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// The notes file P as the scan reads it: the file, todo 2 and its step, with the step's parent and its link to the
/// todo.  (A plan file's plan and tasks are the records importer's, never the scan's.)
fn file_source(p: &str) -> Value {
    json!({
        "source": {"kind": "file", "path": p},
        "mtime": 10.0,
        "entities": [
            {"id": format!("file:{p}"), "kind": "file", "title": "P", "data": {"path": p, "line": 1}},
            {"id": format!("todo:{p}#2"), "kind": "todo", "title": "one", "status": "open",
             "data": {"path": p, "line": 2}},
            {"id": format!("step:{p}#2.1"), "kind": "step", "title": "a", "status": "open",
             "data": {"path": p, "line": 3, "parent": format!("todo:{p}#2"), "ord": 1}}
        ],
        "links": [{"src": format!("step:{p}#2.1"), "kind": "relates", "dst": format!("todo:{p}#2")}]
    })
}

/// What a scan from before the records importer stored of the plan file P (rows no put makes now, which an old store
/// still holds): the plan, task 1 and its step, `parent_of` from the plan to the task to the step.
fn legacy_scan(c: &mut Connection, p: &str) {
    let mut tx = Tx::for_test(c, scan(), guard());
    let mk = |tx: &mut Tx<'_>, id: String, kind: &str, title: &str, data: Value| {
        entity::create(
            tx,
            EntityNew {
                id,
                kind: kind.into(),
                project: None,
                title: Some(title.into()),
                status: Some("open".into()),
                body: None,
                priority: None,
                assignee: None,
                data,
                origin: Origin::Parsed,
                source: Some(p.to_string()),
            },
        )
        .unwrap()
        .n
    };
    let plan = mk(
        &mut tx,
        format!("plan:{p}"),
        "plan",
        "P",
        json!({"path": p, "line": 1}),
    );
    let task = mk(
        &mut tx,
        format!("task:{p}#1"),
        "task",
        "one",
        json!({"path": p, "line": 2, "parent": format!("plan:{p}"), "ord": 1}),
    );
    let step = mk(
        &mut tx,
        format!("step:{p}#1.1"),
        "step",
        "a",
        json!({"path": p, "line": 3, "parent": format!("task:{p}#1"), "ord": 1}),
    );
    for (from, to) in [(plan, task), (task, step)] {
        urdr::graph::link::add(
            &mut tx,
            from,
            "parent_of",
            to,
            None,
            Origin::Parsed,
            Some(p),
        )
        .unwrap();
    }
    tx.commit_for_test().unwrap();
}

/// Nothing anywhere in the store holds the canary or the notes' path.
fn nothing_of_the_notes(c: &Connection, f: &Fx) {
    let notes = f.notes();
    for needle in [CANARY, notes.as_str()] {
        let like = format!("%{needle}%");
        let n: i64 = c
            .query_row(
                "select (select count(*) from entity where id like ?1 or title like ?1 or data like ?1 or source like ?1) \
                      + (select count(*) from parsed_file where path like ?1) \
                      + (select count(*) from link where source like ?1)",
                [&like],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0, "{needle} is stored");
    }
}

fn refused_why(a: &PutAnswer) -> Vec<&str> {
    a.refused.iter().map(|r| r.why.as_str()).collect()
}

#[test]
fn rechecks_the_deny_list() {
    let f = fx();
    let mut c = db();
    let notes = f.notes();
    let a = put(
        &mut c,
        &f.deny,
        json!({"sources": [{
            "source": {"kind": "file", "path": notes}, "mtime": 1.0,
            "entities": [{"id": format!("todo:{notes}#1"), "kind": "todo", "title": CANARY, "data": {"path": notes}}]
        }]}),
    );
    assert_eq!(refused_why(&a), [DENIED]);
    assert_eq!(
        a.refused[0]
            .source
            .as_ref()
            .unwrap()
            .path
            .as_ref()
            .unwrap()
            .as_str(),
        notes
    );
    assert_eq!((a.changed, a.retired), (0, 0));
    assert_eq!(count(&c, "select count(*) from entity"), 0);
    nothing_of_the_notes(&c, &f);
}

#[test]
fn the_spec_form_is_checked_by_its_path() {
    let f = fx();
    let mut c = db();
    let notes = f.notes();
    // the spec source of a plan's `**Spec:**` naming ../../org/notes.org (schema 6's `"spec <path>"` source)
    let a = put(
        &mut c,
        &f.deny,
        json!({"sources": [{
            "source": {"kind": "spec", "path": notes},
            "entities": [{"id": format!("spec:{notes}"), "kind": "spec", "title": CANARY, "data": {"path": notes, "line": 1}}]
        }]}),
    );
    assert_eq!(refused_why(&a), [DENIED]);
    // a `..` form of the same file is the same file
    let dotted = format!("{}/../org/notes.org", f.home.join("org").display());
    let a = put(
        &mut c,
        &f.deny,
        json!({"sources": [{"source": {"kind": "spec", "path": dotted},
                            "entities": [{"id": format!("spec:{dotted}"), "kind": "spec"}]}]}),
    );
    assert_eq!(refused_why(&a), [DENIED]);
    nothing_of_the_notes(&c, &f);
}

#[test]
fn an_id_path_into_org_is_refused() {
    let f = fx();
    let mut c = db();
    let notes = f.notes();
    // the source is an allowed file; one entity's id names the notes
    let mut src = file_source(&f.file);
    src["entities"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": format!("todo:{notes}#2"), "kind": "todo", "title": CANARY}));
    let a = put(&mut c, &f.deny, json!({"sources": [src]}));
    assert_eq!(refused_why(&a), [DENIED]);
    // the whole source: none of its entities is stored, nor its file's time
    assert_eq!(count(&c, "select count(*) from entity"), 0);
    assert_eq!(count(&c, "select count(*) from parsed_file"), 0);
    nothing_of_the_notes(&c, &f);
}

#[test]
fn data_path_into_org_is_refused() {
    let f = fx();
    let mut c = db();
    let notes = f.notes();
    // each refused by its own check: data.path through the record's paths, data.repo and data.worktree by name
    for (key, value) in [
        ("path", notes.clone()),
        ("repo", f.home.join("org").display().to_string()),
        ("worktree", f.home.join("org").display().to_string()),
    ] {
        let mut src = file_source(&f.file);
        src["entities"][1]["data"][key] = json!(value);
        let a = put(&mut c, &f.deny, json!({"sources": [src]}));
        assert_eq!(refused_why(&a), [DENIED], "data.{key}");
    }
    // a parent id into ~/org
    let mut src = file_source(&f.file);
    src["entities"][2]["data"]["parent"] = json!(format!("todo:{notes}#1"));
    let a = put(&mut c, &f.deny, json!({"sources": [src]}));
    assert_eq!(refused_why(&a), [DENIED]);
    assert_eq!(count(&c, "select count(*) from entity"), 0);
    nothing_of_the_notes(&c, &f);
}

#[test]
fn a_link_to_a_denied_id_is_refused() {
    let f = fx();
    let mut c = db();
    let notes = f.notes();
    let p = &f.file;
    let mut src = file_source(p);
    src["links"] =
        json!([{"src": format!("todo:{p}#2"), "kind": "relates", "dst": format!("spec:{notes}")}]);
    let a = put(&mut c, &f.deny, json!({"sources": [src]}));
    assert_eq!(refused_why(&a), [DENIED]);
    assert_eq!(count(&c, "select count(*) from entity"), 0);
    assert_eq!(count(&c, "select count(*) from link"), 0);
    nothing_of_the_notes(&c, &f);
}

#[test]
fn an_entity_path_unlike_its_source_is_refused() {
    let f = fx();
    let mut c = db();
    let p = &f.file;
    let other = format!("{}/q.md", Path::new(p).parent().unwrap().display());
    // an entity of another file
    let mut src = file_source(p);
    src["entities"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": format!("todo:{other}#1"), "kind": "todo"}));
    let a = put(&mut c, &f.deny, json!({"sources": [src]}));
    assert_eq!(a.refused.len(), 1);
    assert!(
        a.refused[0]
            .why
            .contains("does not carry its source's path"),
        "{a:?}"
    );
    // a data.path unlike its source's
    let mut src = file_source(p);
    src["entities"][0]["data"]["path"] = json!(other);
    let a = put(&mut c, &f.deny, json!({"sources": [src]}));
    assert!(a.refused[0].why.contains("data.path"), "{a:?}");
    // a spec is its own source: a file source holds none, and a spec source holds only its own spec
    let mut src = file_source(p);
    src["entities"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": format!("spec:{p}"), "kind": "spec"}));
    let a = put(&mut c, &f.deny, json!({"sources": [src]}));
    assert!(a.refused[0].why.contains("holds no spec"), "{a:?}");
    // a commit source carries no path
    let a = put(
        &mut c,
        &f.deny,
        json!({"sources": [{"source": {"kind": "commit", "path": p}}]}),
    );
    assert!(
        a.refused[0].why.contains("commit or branch source none"),
        "{a:?}"
    );
    assert_eq!(count(&c, "select count(*) from entity"), 0);
}

#[test]
fn unchanged_is_untouched() {
    let f = fx();
    let mut c = db();
    let a = put(&mut c, &f.deny, json!({"sources": [file_source(&f.file)]}));
    assert_eq!((a.changed, a.retired, a.refused.len()), (3, 0, 0));
    // the source's link (the step relates to its todo); a todo's data.parent makes no parent_of
    assert_eq!(
        count(&c, "select count(*) from link where kind = 'relates'"),
        1
    );
    assert_eq!(
        count(&c, "select count(*) from link where kind = 'parent_of'"),
        0
    );
    assert_eq!(
        count(&c, "select count(*) from parsed_file where mtime = 10.0"),
        1
    );
    let a = put(&mut c, &f.deny, json!({"sources": [file_source(&f.file)]}));
    assert_eq!((a.changed, a.retired, a.refused.len()), (0, 0, 0));
    assert_eq!(count(&c, "select count(*) from entity_hist"), 0);
    assert_eq!(count(&c, "select max(ver) from entity"), 1);
    assert_eq!(count(&c, "select count(*) from link"), 1);
    // a changed title is one new version, nothing else
    let mut src = file_source(&f.file);
    src["entities"][1]["title"] = json!("one, renamed");
    let a = put(&mut c, &f.deny, json!({"sources": [src]}));
    assert_eq!((a.changed, a.retired), (1, 0));
    assert_eq!(count(&c, "select count(*) from entity_hist"), 1);
}

#[test]
fn gone_retires() {
    let f = fx();
    let mut c = db();
    let p = &f.file;
    put(&mut c, &f.deny, json!({"sources": [file_source(p)]}));
    // the step left the file: retired, its link too
    let mut src = file_source(p);
    src["entities"].as_array_mut().unwrap().pop();
    src["links"] = json!([]);
    let a = put(&mut c, &f.deny, json!({"sources": [src]}));
    assert_eq!((a.changed, a.retired), (0, 1));
    assert_eq!(
        count(
            &c,
            "select count(*) from link where tx_to = 4611686018427387904"
        ),
        0
    );
    // it came back: the same entity again
    let a = put(&mut c, &f.deny, json!({"sources": [file_source(p)]}));
    assert_eq!((a.changed, a.retired), (1, 0));
    assert_eq!(
        count(&c, "select count(*) from entity where retired_tx is null"),
        3
    );
    // the file is gone: everything it held retired, its links, its row
    let a = put(
        &mut c,
        &f.deny,
        json!({"gone": [{"kind": "file", "path": p}]}),
    );
    assert_eq!(a.retired, 3);
    assert_eq!(
        count(&c, "select count(*) from entity where retired_tx is null"),
        0
    );
    assert_eq!(
        count(
            &c,
            "select count(*) from link where tx_to = 4611686018427387904"
        ),
        0
    );
    assert_eq!(count(&c, "select count(*) from parsed_file"), 0);
}

#[test]
fn refuses_non_parsed_kinds() {
    let f = fx();
    let mut c = db();
    let p = &f.file;
    for (id, kind) in [
        ("grant:x".to_string(), "grant"),
        (format!("decision:{p}"), "decision"),
        ("todo:abc-1x2y3".to_string(), "todo"),
        ("todo:J1#2".to_string(), "todo"),
    ] {
        let a = put(
            &mut c,
            &f.deny,
            json!({"sources": [{"source": {"kind": "file", "path": p}, "entities": [{"id": id, "kind": kind}]}]}),
        );
        assert_eq!(a.refused.len(), 1, "{id}");
    }
    let a = put(
        &mut c,
        &f.deny,
        json!({"sources": [{"source": {"kind": "commit"}, "entities": [{"id": "commit:/x/y", "kind": "commit"}]}]}),
    );
    assert_eq!(a.refused.len(), 1);
    // a branch source holds branches named `branch:NAME`
    let dir = Path::new(p).parent().unwrap().display().to_string();
    for e in [
        json!({"id": "branch:", "kind": "branch", "data": {"repo": dir}}),
        json!({"id": "commit:aaaa1111", "kind": "commit", "data": {"repo": dir}}),
    ] {
        let a = put(
            &mut c,
            &f.deny,
            json!({"sources": [{"source": {"kind": "branch"}, "entities": [e]}]}),
        );
        assert_eq!(a.refused.len(), 1, "{e}");
    }
    assert_eq!(count(&c, "select count(*) from entity"), 0);
    let a = put(
        &mut c,
        &f.deny,
        json!({"sources": [{"source": {"kind": "branch"}, "entities": [{"id": "branch:main", "kind": "branch", "data": {"repo": dir}}]}]}),
    );
    assert_eq!((a.changed, a.refused.len()), (1, 0), "{a:?}");
}

/// A repository's `.drgnx/settings.toml` (unified-settings Task 24): its shared settings come in as parsed options, the
/// content compare and the retiring as for any file; a global or private id there, an option of another file, a
/// malformed id or `data` beyond `value`, `file` and `line` refuses the source, which then stores nothing.
#[test]
fn a_repositorys_settings_file_brings_its_shared_options() {
    let f = fx();
    let mut c = db();
    let file = "/w/a/.drgnx/settings.toml";
    let shared = "option:shared/root-0123456789ab:fill-column";
    let source = |path: &str, id: &str, data: Value| {
        json!({"sources": [{"source": {"kind": "file", "path": path}, "mtime": 1.0,
                            "entities": [{"id": id, "kind": "option", "data": data}]}]})
    };
    let good = json!({"value": "80", "file": file, "line": 3});
    let a = put(&mut c, &f.deny, source(file, shared, good.clone()));
    assert_eq!((a.changed, a.refused.len()), (1, 0), "{a:?}");
    let e = entity::by_id(&c, shared).unwrap().unwrap();
    assert_eq!(
        (e.kind.as_str(), e.origin, e.project, e.data.clone()),
        ("option", Origin::Parsed, None, good.clone())
    );
    // The same file again writes nothing; a value only is enough; the file without it retires it.
    let a = put(&mut c, &f.deny, source(file, shared, good.clone()));
    assert_eq!((a.changed, a.retired), (0, 0));
    let a = put(
        &mut c,
        &f.deny,
        source(file, shared, json!({"value": "100"})),
    );
    assert_eq!((a.changed, a.refused.len()), (1, 0), "{a:?}");
    let a = put(
        &mut c,
        &f.deny,
        json!({"sources": [{"source": {"kind": "file", "path": file}, "entities": []}]}),
    );
    assert_eq!(a.retired, 1);
    let before = count(&c, "select count(*) from entity");
    for (path, id, data, why) in [
        (
            f.plan.as_str(),
            shared,
            good.clone(),
            "options come only from a repository's .drgnx/settings.toml",
        ),
        (
            "/w/a/not.drgnx/settings.toml",
            shared,
            good.clone(),
            "options come only from",
        ),
        (
            file,
            "option:global:fill-column",
            good.clone(),
            "holds only shared settings",
        ),
        (
            file,
            "option:global:mode/c-mode:fill-column",
            good.clone(),
            "holds only shared settings",
        ),
        (
            file,
            "option:private/root-0123456789ab:fill-column",
            good.clone(),
            "holds only shared settings",
        ),
        (
            file,
            "option:shared/:fill-column",
            good.clone(),
            "not an option id",
        ),
        (
            file,
            shared,
            json!({"value": "80", "repo": "/w/b"}),
            "an option's data is",
        ),
        (
            file,
            shared,
            json!({"value": "80", "path": file}),
            "an option's data is",
        ),
        (
            file,
            shared,
            json!({"value": "80", "file": "/w/b/.drgnx/settings.toml"}),
            "an option's data is",
        ),
        (file, shared, json!({"value": 80}), "an option's data is"),
        (
            file,
            shared,
            json!({"value": "80", "line": "3"}),
            "an option's data is",
        ),
    ] {
        let a = put(&mut c, &f.deny, source(path, id, data.clone()));
        assert_eq!((a.changed, a.refused.len()), (0, 1), "{id} {data}");
        assert!(a.refused[0].why.contains(why), "{id} {data}: {a:?}");
    }
    assert_eq!(count(&c, "select count(*) from entity"), before);
    assert_eq!(
        count(
            &c,
            "select count(*) from entity where kind = 'option' and retired_tx is null"
        ),
        0
    );
}

#[test]
fn updates_set_status_from_the_fixed_list() {
    let f = fx();
    let mut c = db();
    let p = &f.file;
    let task = format!("step:{p}#2.1");
    // folded into the request's own entity: made done at once, one version
    let a = put(
        &mut c,
        &f.deny,
        json!({"sources": [file_source(p)], "updates": [{"id": task, "status": "done", "data_patch": {"range-stale": true}}]}),
    );
    assert_eq!((a.changed, a.refused.len()), (3, 0));
    let t = entity::by_id(&c, &task).unwrap().unwrap();
    assert_eq!((t.status.as_deref(), t.ver), (Some("done"), 1));
    assert_eq!(t.data["range-stale"], json!(true));
    // the same derivation again writes nothing
    let a = put(
        &mut c,
        &f.deny,
        json!({"sources": [file_source(p)], "updates": [{"id": task, "status": "done", "data_patch": {"range-stale": true}}]}),
    );
    assert_eq!(a.changed, 0);
    // a later update on its own: a new version
    let a = put(
        &mut c,
        &f.deny,
        json!({"updates": [{"id": task, "data_patch": {"stale": true, "range-stale": null}}]}),
    );
    assert_eq!(a.changed, 1);
    let t = entity::by_id(&c, &task).unwrap().unwrap();
    assert_eq!(
        (t.data["stale"].clone(), t.data.get("range-stale")),
        (json!(true), None)
    );
    // a later update's status on its own: a new version with that status (URDR-MUT-RECORD-1, parsed.rs:734)
    let a = put(
        &mut c,
        &f.deny,
        json!({"updates": [{"id": task, "status": "open"}]}),
    );
    assert_eq!((a.changed, a.refused.len()), (1, 0), "{a:?}");
    let t = entity::by_id(&c, &task).unwrap().unwrap();
    assert_eq!(t.status.as_deref(), Some("open"));
    // a status off the list, or on a kind that takes none
    for (id, status) in [(task.clone(), "blocked"), (format!("todo:{p}#2"), "done")] {
        let a = put(
            &mut c,
            &f.deny,
            json!({"updates": [{"id": id, "status": status}]}),
        );
        assert_eq!(a.refused.len(), 1, "{status}");
    }
}

#[test]
fn updates_refuse_other_fields() {
    let f = fx();
    let mut c = db();
    let p = &f.file;
    let task = format!("step:{p}#2.1");
    put(&mut c, &f.deny, json!({"sources": [file_source(p)]}));
    for patch in [
        json!({"title": "x"}),
        json!({"path": "/elsewhere"}),
        json!({"gone": "yes"}),
    ] {
        let a = put(
            &mut c,
            &f.deny,
            json!({"updates": [{"id": task, "data_patch": patch}]}),
        );
        assert_eq!(a.refused.len(), 1, "{patch}");
    }
    // a path into ~/org through an update
    let a = put(
        &mut c,
        &f.deny,
        json!({"updates": [{"id": format!("file:{p}"), "data_patch": {"worktree": f.home.join("org").display().to_string()}}]}),
    );
    assert_eq!(refused_why(&a), [DENIED]);
    // an entity no scan made: a step with no file, and a parsed-looking id recorded by someone else
    {
        let mut tx = Tx::for_test(&mut c, TxMeta::new("user", Class::User, "test"), guard());
        for id in ["step:abc-1x2y3".to_string(), format!("step:{p}#9")] {
            entity::create(
                &mut tx,
                EntityNew {
                    id,
                    kind: "step".into(),
                    project: None,
                    title: Some("mine".into()),
                    status: Some("open".into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data: json!({}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )
            .unwrap();
        }
        tx.commit_for_test().unwrap();
    }
    for id in ["step:abc-1x2y3".to_string(), format!("step:{p}#9")] {
        let a = put(
            &mut c,
            &f.deny,
            json!({"updates": [{"id": id, "status": "done"}]}),
        );
        assert_eq!(a.refused.len(), 1, "{id}");
        assert!(a.refused[0].why.contains("not a parsed entity"), "{a:?}");
    }
    assert_eq!(
        count(&c, "select count(*) from entity where status = 'done'"),
        0
    );
}

#[test]
fn record_with_collected_is_idempotent() {
    saman::block_on_current(async {
        let f = fx();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("work.db");
        let db = CoordDb::spawn(&path);
        let w = db.graph_writer().unwrap().clone();
        let deny = Arc::new(f.deny);
        let p = f.file.clone();
        let req: PutParsed =
            serde_json::from_value(json!({"sources": [file_source(&p)], "collected": ["job j3"]}))
                .unwrap();
        let d = deny.clone();
        w.write(scan(), move |tx| parsed::put(tx, &d, req))
            .await
            .unwrap();
        let repo = Path::new(&p).parent().unwrap().display().to_string();
        let record = |key: &str| -> (TxMeta, Record) {
            let mut meta = TxMeta::new("hub", Class::System, "proto:graph/record");
            meta.req = Some(key.into());
            let req: Record = serde_json::from_value(json!({
                "task": format!("todo:{p}#2"), "repo": repo, "collected": key,
                "commits": [{"sha": "aaaa1111", "date": 2.0, "subject": "two", "seq": -1},
                            {"sha": "bbbb2222", "date": 1.0, "subject": "one", "seq": -2}]
            }))
            .unwrap();
            (meta, req)
        };
        let mut answers = Vec::new();
        for _ in 0..2 {
            let (meta, req) = record("job j1");
            let d = deny.clone();
            answers.push(
                w.write(meta, move |tx| {
                    parsed::record(tx, &d, &mut ProjectCache::default(), req)
                })
                .await
                .unwrap(),
            );
        }
        assert_eq!(answers[0].value.ids, ["commit:aaaa1111", "commit:bbbb2222"]);
        assert!(!answers[0].replayed);
        assert!(answers[1].replayed);
        assert_eq!(answers[1].value, answers[0].value);
        // a key the collector kept before (here through a put) writes nothing
        let (meta, req) = record("job j3");
        let d = deny.clone();
        let third = w
            .write(meta, move |tx| {
                parsed::record(tx, &d, &mut ProjectCache::default(), req)
            })
            .await
            .unwrap();
        assert!(third.value.ids.is_empty());
        let c = Connection::open(&path).unwrap();
        assert_eq!(
            count(&c, "select count(*) from entity where kind = 'commit'"),
            2
        );
        assert_eq!(
            count(
                &c,
                "select count(*) from link where kind = 'implements' and origin = 'recorded' and source = 'recorded'"
            ),
            2
        );
        assert_eq!(count(&c, "select count(*) from tx where req = 'job j1'"), 1);
        assert_eq!(
            count(
                &c,
                "select count(*) from kv where key in ('job j1', 'job j3') and value = 'collected'"
            ),
            2
        );
        // the Lisp collector's check reads the same key through the `meta` view
        assert_eq!(
            count(&c, "select count(*) from meta where key = 'job j1'"),
            1
        );
    })
}

#[test]
fn orphan_commits_and_unnamed_specs_are_retired() {
    let f = fx();
    let mut c = db();
    let p = &f.file;
    let dir = Path::new(p).parent().unwrap().display().to_string();
    // a spec no plan derives (no scanned plan can: a plan is the records importer's)
    let spec = format!("{dir}/s.md");
    let ledger = format!("{dir}/p.ledger.md");
    let task = format!("todo:{p}#2");
    let a = put(
        &mut c,
        &f.deny,
        json!({"sources": [
            file_source(p),
            {"source": {"kind": "spec", "path": spec}, "entities": [{"id": format!("spec:{spec}"), "kind": "spec", "data": {"path": spec}}]},
            {"source": {"kind": "commit"}, "entities": [{"id": "commit:aaaa1111", "kind": "commit", "data": {"sha": "aaaa1111", "repo": dir}}]},
            {"source": {"kind": "file", "path": ledger},
             "entities": [{"id": format!("file:{ledger}"), "kind": "file", "data": {"path": ledger}}],
             "links": [{"src": format!("file:{ledger}"), "kind": "ledger-of", "dst": format!("file:{p}")},
                       {"src": "commit:aaaa1111", "kind": "implements", "dst": task, "origin": "inferred"}]}
        ]}),
    );
    assert_eq!((a.changed, a.refused.len()), (6, 0), "{a:?}");
    assert_eq!(
        count(
            &c,
            "select count(*) from link where kind = 'relates' and json_extract(data, '$.was') = 'ledger-of'"
        ),
        1
    );
    assert_eq!(
        count(
            &c,
            "select count(*) from link where kind = 'implements' and origin = 'inferred'"
        ),
        1
    );
    // the ledger forgets the commit, and the spec is not sent again: both go at the end of the next put
    let a = put(
        &mut c,
        &f.deny,
        json!({"sources": [
            file_source(p),
            {"source": {"kind": "file", "path": ledger},
             "entities": [{"id": format!("file:{ledger}"), "kind": "file", "data": {"path": ledger}}],
             "links": [{"src": format!("file:{ledger}"), "kind": "ledger-of", "dst": format!("file:{p}")}]}
        ]}),
    );
    assert_eq!(a.retired, 2, "{a:?}");
    for id in ["commit:aaaa1111".to_string(), format!("spec:{spec}")] {
        assert!(
            entity::by_id(&c, &id)
                .unwrap()
                .unwrap()
                .retired_tx
                .is_some(),
            "{id}"
        );
    }
}

/// DIR as a project of its own (a made-up root commit, no git): the cache `put_with` and `record` are given.
fn projects_for(dir: &Path) -> ProjectCache {
    let sha = "0123456789abcdef0123456789abcdef01234567".to_string();
    let mut cache = ProjectCache::default();
    cache.insert(
        dir.to_path_buf(),
        Some(ProjectRef {
            id: format!("project:{}", &sha[28..]),
            root: dir.to_path_buf(),
            slug: "plans".into(),
            root_commit: Some(sha.clone()),
            roots: vec![sha],
        }),
    );
    cache
}

/// One `graph/record` of commit aaaa1111 with SUBJECT and DATE on todo 2 of the file P, its repository P's folder.
fn record_once(
    c: &mut Connection,
    deny: &DenyList,
    projects: &mut ProjectCache,
    p: &str,
    subject: &str,
    date: f64,
) -> Vec<String> {
    let req: Record = serde_json::from_value(json!({
        "task": format!("todo:{p}#2"),
        "repo": Path::new(p).parent().unwrap().display().to_string(),
        "commits": [{"sha": "aaaa1111", "date": date, "subject": subject, "seq": -1}]
    }))
    .unwrap();
    let mut tx = Tx::for_test(
        c,
        TxMeta::new("hub", Class::System, "proto:graph/record"),
        guard(),
    );
    let a = parsed::record(&mut tx, deny, projects, req).unwrap();
    tx.commit_for_test().unwrap();
    a.ids
}

/// An entity the scan sends again takes what it is now: its project (resolved meanwhile), status and data, beside
/// its title (Task 19's report-shape mutants of `apply_want`).
#[test]
fn a_re_put_brings_project_status_and_data_up_to_date() {
    let f = fx();
    let mut c = db();
    let p = &f.file;
    let dir = Path::new(p).parent().unwrap();
    let task = format!("todo:{p}#2");
    put(&mut c, &f.deny, json!({"sources": [file_source(p)]}));
    let t = entity::by_id(&c, &task).unwrap().unwrap();
    assert_eq!(
        (t.project, t.status.as_deref(), t.data["line"].clone()),
        (None, Some("open"), json!(2))
    );
    let mut src = file_source(p);
    src["entities"][1]["status"] = json!("done");
    src["entities"][1]["data"]["line"] = json!(4);
    let req: PutParsed = serde_json::from_value(json!({"sources": [src]})).unwrap();
    let mut projects = projects_for(dir);
    let mut tx = Tx::for_test(&mut c, scan(), guard());
    let a = parsed::put_with(&mut tx, &f.deny, &mut projects, req).unwrap();
    tx.commit_for_test().unwrap();
    // all three take the project; the todo its status and line too
    assert_eq!((a.changed, a.retired, a.refused.len()), (3, 0, 0), "{a:?}");
    let n = projects.project_n(dir).expect("registered");
    let t = entity::by_id(&c, &task).unwrap().unwrap();
    assert_eq!(
        (
            t.project,
            t.status.as_deref(),
            t.data["line"].clone(),
            t.title.as_deref(),
            t.ver
        ),
        (Some(n), Some("done"), json!(4), Some("one"), 2)
    );
    let file = entity::by_id(&c, &format!("file:{p}")).unwrap().unwrap();
    assert_eq!((file.project, file.status.as_deref()), (Some(n), None));
}

/// A commit recorded again takes its project (resolved meanwhile), its subject and its data as they are now (Task
/// 19's report-shape mutants of `record`).
#[test]
fn a_recorded_commit_again_takes_its_project_subject_and_data() {
    let f = fx();
    let mut c = db();
    let p = &f.file;
    let dir = Path::new(p).parent().unwrap();
    put(&mut c, &f.deny, json!({"sources": [file_source(p)]}));
    let ids = record_once(
        &mut c,
        &f.deny,
        &mut ProjectCache::default(),
        p,
        "first",
        1.0,
    );
    assert_eq!(ids, ["commit:aaaa1111"]);
    let first = entity::by_id(&c, "commit:aaaa1111").unwrap().unwrap();
    assert_eq!(
        (
            first.project,
            first.title.as_deref(),
            first.data["date"].clone()
        ),
        (None, Some("first"), json!(1.0))
    );
    let mut projects = projects_for(dir);
    let ids = record_once(&mut c, &f.deny, &mut projects, p, "first, amended", 2.0);
    assert_eq!(ids, ["commit:aaaa1111"]);
    let n = projects.project_n(dir).expect("registered");
    let again = entity::by_id(&c, "commit:aaaa1111").unwrap().unwrap();
    assert_eq!(
        (
            again.project,
            again.title.as_deref(),
            again.data["date"].clone(),
            again.ver
        ),
        (Some(n), Some("first, amended"), json!(2.0), 2)
    );
}

/// The refusal of one `graph/record` of commit aaaa1111 on TASK in REPO (the tx is dropped, never committed).
fn record_refusal(c: &mut Connection, deny: &DenyList, task: &str, repo: &str) -> String {
    let req: Record = serde_json::from_value(json!({
        "task": task, "repo": repo,
        "commits": [{"sha": "aaaa1111", "date": 1.0, "subject": "s", "seq": -1}]
    }))
    .unwrap();
    let mut tx = Tx::for_test(
        c,
        TxMeta::new("hub", Class::System, "proto:graph/record"),
        guard(),
    );
    match parsed::record(&mut tx, deny, &mut ProjectCache::default(), req) {
        Err(urdr::graph::WriteError::Refused(why)) => why,
        other => panic!("{task} in {repo}: not refused: {other:?}"),
    }
}

/// Door 1 of `graph/record`: a repository in `~/org` is refused with an allowed task, and a task whose id names the
/// notes with an allowed repository; either alone is enough (URDR-MUT-RECORD-1, parsed.rs's `||`).
#[test]
fn record_refuses_a_denied_repo_or_a_denied_task_alone() {
    let f = fx();
    let mut c = db();
    let p = &f.file;
    put(&mut c, &f.deny, json!({"sources": [file_source(p)]}));
    let org_repo = f.home.join("org/proj");
    std::fs::create_dir_all(&org_repo).unwrap();
    let task = format!("todo:{p}#2");
    let repo = Path::new(p).parent().unwrap().display().to_string();
    let notes_task = format!("todo:{}#1", f.notes());
    assert_eq!(
        record_refusal(&mut c, &f.deny, &task, &org_repo.display().to_string()),
        DENIED
    );
    assert_eq!(record_refusal(&mut c, &f.deny, &notes_task, &repo), DENIED);
    assert_eq!(
        count(&c, "select count(*) from entity where kind = 'commit'"),
        0
    );
    nothing_of_the_notes(&c, &f);
}

/// A commit is recorded only on a live task, step or todo: a retired todo and a live entity of another kind are
/// "no task" (URDR-MUT-RECORD-1, parsed.rs's `&&` of the task filter).
#[test]
fn record_needs_a_live_task_of_a_task_kind() {
    let f = fx();
    let mut c = db();
    let p = &f.file;
    put(&mut c, &f.deny, json!({"sources": [file_source(p)]}));
    let repo = Path::new(p).parent().unwrap().display().to_string();
    let file = format!("file:{p}");
    assert_eq!(
        record_refusal(&mut c, &f.deny, &file, &repo),
        format!("no task {file}")
    );
    let task = format!("todo:{p}#2");
    let n = entity::by_id(&c, &task).unwrap().unwrap().n;
    let mut tx = Tx::for_test(&mut c, scan(), guard());
    entity::retire(&mut tx, n).unwrap();
    tx.commit_for_test().unwrap();
    assert_eq!(
        record_refusal(&mut c, &f.deny, &task, &repo),
        format!("no task {task}")
    );
    // the step is still live: a commit on it is recorded
    let step = format!("step:{p}#2.1");
    let req: Record = serde_json::from_value(json!({
        "task": step, "repo": repo,
        "commits": [{"sha": "aaaa1111", "date": 1.0, "subject": "s", "seq": -1}]
    }))
    .unwrap();
    let mut tx = Tx::for_test(
        &mut c,
        TxMeta::new("hub", Class::System, "proto:graph/record"),
        guard(),
    );
    let a = parsed::record(&mut tx, &f.deny, &mut ProjectCache::default(), req).unwrap();
    assert_eq!(a.ids, ["commit:aaaa1111"]);
}

/// An importer's entity (`plan:rec-…`, its file in `data.records.file`), as `records/import` writes one.
fn importer_plan(c: &mut Connection, file: &str) {
    let mut tx = Tx::for_test(
        c,
        TxMeta::new("user", Class::User, "records/import"),
        guard(),
    );
    entity::create(
        &mut tx,
        EntityNew {
            id: "plan:rec-38377cd08b08-12cc5f9a0c03".into(),
            kind: "plan".into(),
            project: None,
            title: Some("P".into()),
            status: Some("open".into()),
            body: None,
            priority: None,
            assignee: None,
            data: json!({"records": {"file": file, "role": "head"}}),
            origin: Origin::Recorded,
            source: None,
        },
    )
    .unwrap();
    tx.commit_for_test().unwrap();
}

#[test]
fn a_plan_the_importer_holds_is_not_stored_again_from_the_scan() {
    let f = fx();
    let mut c = db();
    // the scanner's plan came first, as on an install from before the importer
    legacy_scan(&mut c, &f.plan);
    assert_eq!(
        count(
            &c,
            "select count(*) from entity where kind = 'plan' and retired_tx is null"
        ),
        1
    );
    importer_plan(&mut c, &f.plan);
    // the next scan: the scanner's plan, task and step are retired
    put(&mut c, &f.deny, json!({"sources": []}));
    let live: Vec<String> = c
        .prepare("select id from entity where kind = 'plan' and retired_tx is null")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(live, ["plan:rec-38377cd08b08-12cc5f9a0c03"]);
    // its task and step went with it, and a ledger's update of the task is dropped, not refused
    assert_eq!(
        count(
            &c,
            "select count(*) from entity where kind in ('task', 'step') and retired_tx is null"
        ),
        0
    );
    let a = put(
        &mut c,
        &f.deny,
        json!({"updates": [{"id": format!("task:{}#1", f.plan), "status": "done"}]}),
    );
    assert!(a.refused.is_empty(), "{a:?}");
}

fn live_links(c: &Connection) -> Vec<(String, String, String)> {
    let mut st = c
        .prepare(
            "select a.id, l.kind, b.id from link l join entity a on a.n = l.src join entity b on b.n = l.dst \
             where l.tx_to = ?1 and a.retired_tx is null and b.retired_tx is null order by 1, 2, 3",
        )
        .unwrap();
    st.query_map([urdr::graph::schema::SENTINEL], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

/// The copy-shaped case: the scanner's plan, task, a commit of its ledger, a branch and a ruling, with their links; then
/// the importer holds the file.  Every link of the scanner's entities is on the importer's after the next scan.
#[test]
fn the_links_of_the_scanners_entities_move_to_the_importers_before_they_retire() {
    let f = fx();
    let mut c = db();
    legacy_scan(&mut c, &f.plan);
    let ledger = format!("{}.ledger.md", f.plan.trim_end_matches(".md"));
    {
        let mut tx = Tx::for_test(&mut c, scan(), guard());
        let mk = |tx: &mut Tx<'_>, id: &str, kind: &str, data: Value| {
            entity::create(
                tx,
                EntityNew {
                    id: id.into(),
                    kind: kind.into(),
                    project: None,
                    title: Some(id.into()),
                    status: None,
                    body: None,
                    priority: None,
                    assignee: None,
                    data,
                    origin: Origin::Parsed,
                    source: Some(kind.into()),
                },
            )
            .unwrap()
            .n
        };
        let plan = entity::by_id(tx.sql(), &format!("plan:{}", f.plan))
            .unwrap()
            .unwrap()
            .n;
        let task = entity::by_id(tx.sql(), &format!("task:{}#1", f.plan))
            .unwrap()
            .unwrap()
            .n;
        let commit = mk(
            &mut tx,
            "commit:abc1234abc1234abc1234abc1234abc1234abcd",
            "commit",
            json!({}),
        );
        let branch = mk(&mut tx, "branch:/r/.git:feat", "branch", json!({}));
        let ruling = mk(&mut tx, "ruling:ledger#7", "ruling", json!({}));
        urdr::graph::link::add(
            &mut tx,
            commit,
            "implements",
            task,
            None,
            Origin::Inferred,
            Some(&ledger),
        )
        .unwrap();
        urdr::graph::link::add(
            &mut tx,
            plan,
            "on_branch",
            branch,
            None,
            Origin::Inferred,
            Some("branch"),
        )
        .unwrap();
        urdr::graph::link::add(
            &mut tx,
            task,
            "parent_of",
            ruling,
            None,
            Origin::Parsed,
            Some(&ledger),
        )
        .unwrap();
        tx.commit_for_test().unwrap();
    }
    let before = live_links(&c);
    let kinds = |ls: &[(String, String, String)], k: &str| ls.iter().filter(|l| l.1 == k).count();
    assert_eq!(kinds(&before, "implements"), 1);
    importer_plan(&mut c, &f.plan);
    {
        let mut tx = Tx::for_test(
            &mut c,
            TxMeta::new("user", Class::User, "records/import"),
            guard(),
        );
        entity::create(
            &mut tx,
            EntityNew {
                id: "task:rec-38377cd08b08-111111111111".into(),
                kind: "task".into(),
                project: None,
                title: Some("1 one".into()),
                status: Some("open".into()),
                body: None,
                priority: None,
                assignee: None,
                data: json!({"number": "1", "records": {"file": f.plan, "role": "task"}}),
                origin: Origin::Imported,
                source: None,
            },
        )
        .unwrap();
        tx.commit_for_test().unwrap();
    }
    put(&mut c, &f.deny, json!({"sources": []}));
    let after = live_links(&c);
    assert!(
        after.contains(&(
            "commit:abc1234abc1234abc1234abc1234abc1234abcd".into(),
            "implements".into(),
            "task:rec-38377cd08b08-111111111111".into()
        )),
        "{after:?}"
    );
    assert!(
        after.contains(&(
            "plan:rec-38377cd08b08-12cc5f9a0c03".into(),
            "on_branch".into(),
            "branch:/r/.git:feat".into()
        )),
        "{after:?}"
    );
    assert!(
        after.contains(&(
            "task:rec-38377cd08b08-111111111111".into(),
            "parent_of".into(),
            "ruling:ledger#7".into()
        )),
        "{after:?}"
    );
    for k in ["implements", "on_branch"] {
        assert_eq!(kinds(&after, k), kinds(&before, k), "{k}");
    }
}

/// Against a COPY of a real work.db (`DRGNX_WORKDB_COPY`, never the live one): one empty scan runs the migration, and
/// the live links by kind, plans, tasks and steps are printed before and after.  Nothing is lost when no kind of link
/// gets fewer.
#[test]
#[ignore = "needs a copy of a real work.db in DRGNX_WORKDB_COPY"]
fn a_copy_of_the_real_store_loses_no_link() {
    let path = std::env::var("DRGNX_WORKDB_COPY").expect("DRGNX_WORKDB_COPY");
    let mut c = Connection::open(path).unwrap();
    let snap = |c: &Connection| {
        let mut st = c
            .prepare(
                "select l.kind, count(*) from link l join entity a on a.n = l.src join entity b on b.n = l.dst \
                 where l.tx_to = ?1 and a.retired_tx is null and b.retired_tx is null group by 1 order by 1",
            )
            .unwrap();
        let links: Vec<(String, i64)> = st
            .query_map([urdr::graph::schema::SENTINEL], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let ents: Vec<(String, i64)> = c
            .prepare("select kind, count(*) from entity where retired_tx is null and kind in ('plan','spec','task','step') group by 1 order by 1")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        (links, ents)
    };
    let before = snap(&c);
    let deny = DenyList::load(Path::new("/nonexistent"), Path::new("/nonexistent"));
    let mut tx = Tx::for_test(&mut c, scan(), guard());
    parsed::put(
        &mut tx,
        &deny,
        serde_json::from_value(json!({"sources": []})).unwrap(),
    )
    .unwrap();
    tx.commit_for_test().unwrap();
    let after = snap(&c);
    annall::cli_out(&format!(
        "BEFORE links {:?}\nBEFORE entities {:?}\nAFTER links {:?}\nAFTER entities {:?}",
        before.0, before.1, after.0, after.1
    ))
    .unwrap();
    for (k, n) in &before.0 {
        let now = after.0.iter().find(|(a, _)| a == k).map_or(0, |x| x.1);
        if k != "parent_of" {
            assert!(now >= *n, "{k}: {n} -> {now}");
        }
    }
}
