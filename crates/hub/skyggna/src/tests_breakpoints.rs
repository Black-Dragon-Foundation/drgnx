//! The breakpoint store, without sessions: operations by id, what the adapters made of them, persistence.

use super::breakpoints::{
    Change, Col, DataBp, InstrOp, Op, Store, chars_of, col_of, exception_args, fit,
};
use serde_json::{Value, json};

fn add(path: &str, line: u32) -> Op {
    Op::Add {
        path: path.into(),
        line,
        column: None,
        enabled: true,
        condition: None,
        hit: None,
        log: None,
    }
}

/// The store saved at FILE, opened on a blocking thread (a test on a runtime).
async fn opened(file: std::path::PathBuf) -> Store {
    crate::clock::blocking(move |b| Store::open(b, Some(file)))
        .await
        .unwrap()
}

fn ids(s: &Store, path: &str) -> Vec<u64> {
    s.view(path)["breakpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["id"].as_u64().unwrap())
        .collect()
}

fn bp(s: &Store, path: &str, id: u64) -> Value {
    s.view(path)["breakpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == id)
        .cloned()
        .unwrap()
}

#[test]
fn two_editors_toggling_one_file_never_undo_each_other() {
    saman::entry(|b| {
        let mut s = Store::open(b, None);
        let a = s.apply(add("/p/a.py", 5)).unwrap();
        assert_eq!(
            a,
            Change {
                path: "/p/a.py".into(),
                version: 1,
                id: Some(1)
            }
        );
        // the second editor adds the same line: the same breakpoint, nothing changes
        assert_eq!(s.apply(add("/p/a.py", 5)), None);
        assert_eq!(ids(&s, "/p/a.py"), vec![1]);
        // both remove it: the second removal is no change, not an error, and adds nothing back
        assert!(s.apply(Op::Remove { id: 1 }).is_some());
        assert_eq!(s.apply(Op::Remove { id: 1 }), None);
        assert!(ids(&s, "/p/a.py").is_empty());
        assert_eq!(s.version("/p/a.py"), 2);
        // an edit of a breakpoint another editor removed is no change either
        assert_eq!(
            s.apply(Op::Edit {
                id: 1,
                enabled: Some(false),
                condition: None,
                hit: None,
                log: None
            }),
            None
        );
    })
    .unwrap();
}

#[test]
fn edits_by_id_and_empty_clears() {
    saman::entry(|b2| {
        let mut s = Store::open(b2, None);
        s.apply(add("/p/a.py", 5));
        let c = s
            .apply(Op::Edit {
                id: 1,
                enabled: Some(false),
                condition: Some("x > 1".into()),
                hit: Some("3".into()),
                log: Some("x is {x}".into()),
            })
            .unwrap();
        assert_eq!(c.version, 2);
        let b = bp(&s, "/p/a.py", 1);
        assert_eq!(b["enabled"], false);
        assert_eq!(b["condition"], "x > 1");
        assert_eq!(b["hit"], "3");
        assert_eq!(b["log"], "x is {x}");
        s.apply(Op::Edit {
            id: 1,
            enabled: None,
            condition: Some(String::new()),
            hit: None,
            log: None,
        });
        let b = bp(&s, "/p/a.py", 1);
        assert!(b.get("condition").is_none_or(Value::is_null));
        assert_eq!(b["hit"], "3");
    })
    .unwrap();
}

#[test]
fn a_move_holds_the_saved_line() {
    saman::entry(|b| {
        let mut s = Store::open(b, None);
        s.apply(add("/p/a.py", 5));
        s.apply(Op::Move {
            id: 1,
            line: 9,
            column: None,
        });
        assert_eq!(bp(&s, "/p/a.py", 1)["line"], 9);
        // the editor's toggle on the saved line finds it
        assert_eq!(s.apply(add("/p/a.py", 9)), None);
    })
    .unwrap();
}

#[test]
fn only_enabled_breakpoints_are_sent_in_line_order() {
    saman::entry(|b| {
        let mut s = Store::open(b, None);
        s.apply(add("/p/a.py", 9));
        s.apply(add("/p/a.py", 3));
        s.apply(add("/p/a.py", 6));
        s.apply(Op::Edit {
            id: 3,
            enabled: Some(false),
            condition: None,
            hit: None,
            log: None,
        });
        let sent = s.send_list("d1", "/p/a.py");
        assert_eq!(sent, vec![json!({"line": 3}), json!({"line": 9})]);
    })
    .unwrap();
}

#[test]
fn verified_if_any_session_verified_and_the_adapter_moved_line() {
    saman::entry(|b2| {
        let mut s = Store::open(b2, None);
        s.apply(add("/p/a.py", 5));
        s.send_list("d1", "/p/a.py");
        s.send_list("d2", "/p/a.py");
        s.answer(
            "d1",
            "/p/a.py",
            &[json!({"id": 7, "verified": false, "message": "no code"})],
        );
        let b = bp(&s, "/p/a.py", 1);
        assert_eq!(b["verified"], false);
        assert_eq!(b["message"], "no code");
        s.answer(
            "d2",
            "/p/a.py",
            &[json!({"id": 3, "verified": true, "line": 6})],
        );
        let b = bp(&s, "/p/a.py", 1);
        assert_eq!(b["verified"], true);
        assert_eq!(b["bound_line"], 6);
        // a breakpoint event by the adapter's id, in the session it came from
        let changed = s.event(
            "d1",
            &json!({"reason": "changed", "breakpoint": {"id": 7, "verified": true, "line": 8}}),
        );
        assert_eq!(changed.as_deref(), Some("/p/a.py"));
        assert_eq!(bp(&s, "/p/a.py", 1)["verified"], true);
        assert_eq!(
            s.event(
                "d1",
                &json!({"reason": "changed", "breakpoint": {"id": 99}})
            ),
            None
        );
        // the sessions end: nothing verifies it any more
        s.ended("d1");
        s.ended("d2");
        assert_eq!(bp(&s, "/p/a.py", 1)["verified"], false);
    })
    .unwrap();
}

/// The editor applies a file's view when its version is at least the one it has; the `debug/breakpoints` answer (the
/// call connection) and the `debug-breakpoints` event (the events connection) can arrive in either order. So whatever
/// changes what `view` returns raises the version: a view taken before the change, arriving after the newer one, is
/// passed over instead of putting the grey (unverified) dots back.
#[test]
fn what_the_adapter_makes_of_a_breakpoint_raises_its_files_version() {
    saman::entry(|b| {
        fn shown(gutter: &mut Value, view: &Value) {
            if view["version"].as_u64() >= gutter["version"].as_u64() {
                *gutter = view.clone();
            }
        }
        let p = "/p/a.py";
        let mut s = Store::open(b, None);
        s.apply(add(p, 5));
        let mut gutter = s.view(p);
        // the answer to setBreakpoints verifies it; a view taken before arrives after the event's
        s.send_list("d1", p);
        let stale = s.view(p);
        s.answer("d1", p, &[json!({"id": 7, "verified": true})]);
        shown(&mut gutter, &s.view(p));
        shown(&mut gutter, &stale);
        assert_eq!(
            gutter["breakpoints"][0]["verified"], true,
            "answer: {gutter}"
        );
        // the adapter's breakpoint event moves it
        let stale = s.view(p);
        s.event(
            "d1",
            &json!({"reason": "changed", "breakpoint": {"id": 7, "verified": true, "line": 6}}),
        );
        shown(&mut gutter, &s.view(p));
        shown(&mut gutter, &stale);
        assert_eq!(gutter["breakpoints"][0]["bound_line"], 6, "event: {gutter}");
        // the session ends: nothing verifies it any more
        let stale = s.view(p);
        s.ended("d1");
        shown(&mut gutter, &s.view(p));
        shown(&mut gutter, &stale);
        assert_eq!(
            gutter["breakpoints"][0]["verified"], false,
            "ended: {gutter}"
        );
    })
    .unwrap();
}

#[test]
fn conditions_hits_and_logs_go_only_to_adapters_that_take_them() {
    saman::entry(|b| {
        let all =
            vec![json!({"line": 3, "condition": "x", "hitCondition": "2", "logMessage": "m"})];
        assert_eq!(fit(&all, &json!({})), vec![json!({"line": 3})]);
        assert_eq!(
            fit(
                &all,
                &json!({"supportsConditionalBreakpoints": true, "supportsLogPoints": true})
            ),
            vec![json!({"line": 3, "condition": "x", "logMessage": "m"})]
        );
        let mut s = Store::open(b, None);
        s.apply(Op::Add {
            path: "/p/a.py".into(),
            line: 3,
            column: None,
            enabled: true,
            condition: Some("x".into()),
            hit: None,
            log: Some("m".into()),
        });
        s.set_caps("d1", json!({"supportsLogPoints": true}));
        s.send_list("d1", "/p/a.py");
        assert_eq!(bp(&s, "/p/a.py", 1)["unsupported"], json!(["condition"]));
        // kept in the store all the same
        assert_eq!(bp(&s, "/p/a.py", 1)["condition"], "x");
    })
    .unwrap();
}

#[test]
fn run_to_cursor_is_one_sessions_until_its_next_stop() {
    saman::entry(|b| {
        let mut s = Store::open(b, None);
        s.apply(add("/p/a.py", 3));
        assert_eq!(s.add_temp("d1", "/p/a.py", 12), "/p/a.py");
        assert_eq!(
            s.send_list("d1", "/p/a.py"),
            vec![json!({"line": 3}), json!({"line": 12})]
        );
        assert_eq!(s.send_list("d2", "/p/a.py"), vec![json!({"line": 3})]);
        // never shown as the user's breakpoint
        assert_eq!(ids(&s, "/p/a.py").len(), 1);
        assert_eq!(s.stopped("d1"), vec!["/p/a.py".to_owned()]);
        assert_eq!(s.send_list("d1", "/p/a.py"), vec![json!({"line": 3})]);
        assert!(s.stopped("d1").is_empty());
        s.add_temp("d1", "/p/b.py", 4);
        assert_eq!(s.ended("d1"), vec!["/p/b.py".to_owned()]);
        assert!(s.send_list("d1", "/p/b.py").is_empty());
    })
    .unwrap();
}

#[test]
fn the_store_survives_the_hub_and_writes_atomically() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("bps.json");
        {
            let mut s = opened(file.clone()).await;
            s.apply(add("/p/a.py", 5));
            s.apply(Op::Edit {
                id: 1,
                enabled: None,
                condition: Some("x".into()),
                hit: None,
                log: None,
            });
            s.add_temp("d1", "/p/a.py", 8);
            s.apply(Op::AddFunction {
                name: "main".into(),
                condition: None,
            });
            s.set_filters("debugpy", vec!["raised".into()]);
            s.disk().unwrap().written().await;
        }
        let names: Vec<_> = eitri::fs::read_dir_async(dir.path())
            .await
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("bps.json")]);
        let mut s = opened(file).await;
        assert_eq!(bp(&s, "/p/a.py", 1)["condition"], "x");
        assert_eq!(
            s.send_list("d1", "/p/a.py"),
            vec![json!({"line": 5, "condition": "x"})]
        );
        assert_eq!(s.functions(), vec![json!({"name": "main"})]);
        assert_eq!(s.filters("debugpy", &json!({})), vec!["raised".to_owned()]);
        // ids go on from where they were
        assert_eq!(s.apply(add("/p/a.py", 6)).unwrap().id, Some(2));
    })
}

#[test]
fn a_damaged_file_starts_empty_and_is_kept_aside() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("bps.json");
        eitri::fs::write_async(&file, "{not json").await.unwrap();
        let mut s = opened(file.clone()).await;
        assert!(s.paths().is_empty());
        assert!(eitri::fs::present_async(&dir.path().join("bps.json.damaged")).await);
        s.apply(add("/p/a.py", 1));
        s.disk().unwrap().written().await;
        assert!(
            eitri::fs::read_to_string_async(&file)
                .await
                .unwrap()
                .contains("a.py")
        );
    })
}

/// Catches: a save that fails and is only in the log, so the user loses the breakpoint at the next start.
#[test]
fn a_save_that_does_not_reach_its_file_is_told() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let not_a_folder = dir.path().join("taken");
        eitri::fs::write_async(&not_a_folder, "x").await.unwrap();
        let mut s = opened(not_a_folder.join("bps.json")).await;
        let (told, heard) = tokio::sync::oneshot::channel();
        let told = std::sync::Mutex::new(Some(told));
        s.on_failed(move |why| {
            if let Some(told) = saman::lock(&told).take() {
                drop(told.send(why));
            }
        });
        s.apply(add("/p/a.py", 1));
        let why = stund::timeout(std::time::Duration::from_secs(10), heard).await;
        let why = why.expect("the failure is told").unwrap();
        assert!(why.contains("not saved"), "{why}");
    })
}

/// Catches: an older drgnx that writes a newer file again without the fields that it does not know.
#[test]
fn a_file_of_a_newer_drgnx_is_left_as_it_is() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("bps.json");
        let newer = r#"{"format":99,"next":1,"files":{},"more":true}"#;
        eitri::fs::write_async(&file, newer).await.unwrap();
        let mut s = opened(file.clone()).await;
        s.apply(add("/p/a.py", 1));
        assert!(s.disk().is_none(), "nothing is queued for the file");
        assert_eq!(eitri::fs::read_to_string_async(&file).await.unwrap(), newer);
    })
}

#[test]
fn exception_filters_default_from_the_adapter_and_are_remembered_per_type() {
    saman::entry(|b| {
        let caps = json!({"exceptionBreakpointFilters": [
        {"filter": "raised", "label": "Raised"},
        {"filter": "uncaught", "label": "Uncaught", "default": true}]});
        let mut s = Store::open(b, None);
        assert_eq!(s.filters("debugpy", &caps), vec!["uncaught".to_owned()]);
        s.set_filters("debugpy", vec![]);
        assert!(s.filters("debugpy", &caps).is_empty());
        assert_eq!(s.filters("go", &caps), vec!["uncaught".to_owned()]);
    })
    .unwrap();
}

#[test]
fn an_exception_filter_with_a_condition_goes_as_an_option_where_the_adapter_takes_one() {
    saman::entry(|b| {
        let mut caps = json!({"supportsExceptionFilterOptions": true, "exceptionBreakpointFilters": [
            {"filter": "raised", "supportsCondition": true},
            {"filter": "uncaught"}]});
        let on = vec!["raised".to_owned(), "uncaught".to_owned()];
        let mut s = Store::open(b, None);
        s.set_filter_condition("debugpy", "raised", "n > 2");
        s.set_filter_condition("debugpy", "uncaught", "n > 2");
        let conditions = s.filter_conditions("debugpy");
        assert_eq!(
            exception_args(&on, &conditions, &caps),
            json!({"filters": ["uncaught"],
                   "filterOptions": [{"filterId": "raised", "condition": "n > 2"}]}),
        );
        caps["supportsExceptionFilterOptions"] = json!(false);
        assert_eq!(
            exception_args(&on, &conditions, &caps),
            json!({"filters": on}),
        );
        s.set_filter_condition("debugpy", "raised", "");
        assert_eq!(s.filter_conditions("debugpy").len(), 1);
    })
    .unwrap();
}

#[test]
fn function_breakpoints_by_name() {
    saman::entry(|b| {
        let mut s = Store::open(b, None);
        s.apply(Op::AddFunction {
            name: "main".into(),
            condition: Some("n > 2".into()),
        });
        assert_eq!(
            s.apply(Op::AddFunction {
                name: "main".into(),
                condition: Some("n > 2".into())
            }),
            None
        );
        s.apply(Op::AddFunction {
            name: "run".into(),
            condition: None,
        });
        assert_eq!(
            s.functions(),
            vec![
                json!({"name": "main", "condition": "n > 2"}),
                json!({"name": "run"})
            ]
        );
        s.apply(Op::RemoveFunction {
            name: "main".into(),
        });
        assert_eq!(s.functions(), vec![json!({"name": "run"})]);
    })
    .unwrap();
}

#[test]
fn a_triggered_breakpoint_waits_for_its_trigger_in_each_session() {
    saman::entry(|b2| {
        let mut s = Store::open(b2, None);
        let a = s.apply(add("/p/a.py", 2)).unwrap().id.unwrap();
        let b = s.apply(add("/p/a.py", 4)).unwrap().id.unwrap();
        let c = s.apply(add("/p/b.py", 7)).unwrap().id.unwrap();
        assert!(s.apply(Op::Trigger { id: b, by: Some(a) }).is_some());
        assert!(s.apply(Op::Trigger { id: c, by: Some(a) }).is_some());
        // not by itself, nor by a breakpoint that is not there
        assert!(s.apply(Op::Trigger { id: a, by: Some(a) }).is_none());
        assert!(
            s.apply(Op::Trigger {
                id: a,
                by: Some(99)
            })
            .is_none()
        );
        // nor in a ring over others: B waits for A, so A cannot wait for B, nor for one that waits for B
        assert!(s.apply(Op::Trigger { id: a, by: Some(b) }).is_none());
        assert!(s.apply(Op::Trigger { id: c, by: Some(b) }).is_some());
        assert!(s.apply(Op::Trigger { id: a, by: Some(c) }).is_none());
        assert!(s.apply(Op::Trigger { id: c, by: Some(a) }).is_some());
        assert_eq!(s.send_list("d1", "/p/a.py"), vec![json!({"line": 2})]);
        assert!(s.send_list("d1", "/p/b.py").is_empty());
        assert_eq!(bp(&s, "/p/a.py", b)["triggered_by"], a);
        assert_eq!(bp(&s, "/p/a.py", b)["waiting"], true);
        assert_eq!(bp(&s, "/p/a.py", a)["waiting"], false);
        // d1's adapter knows A as its breakpoint 11, and d1 stops on it
        s.answer("d1", "/p/a.py", &[json!({"id": 11, "verified": true})]);
        let mut paths = s.hit("d1", &[11]);
        paths.sort();
        assert_eq!(paths, ["/p/a.py", "/p/b.py"]);
        assert_eq!(
            s.send_list("d1", "/p/a.py"),
            vec![json!({"line": 2}), json!({"line": 4})]
        );
        assert_eq!(s.send_list("d1", "/p/b.py"), vec![json!({"line": 7})]);
        assert_eq!(bp(&s, "/p/a.py", b)["waiting"], false);
        // another session still waits for its own stop there
        assert_eq!(s.send_list("d2", "/p/a.py"), vec![json!({"line": 2})]);
        assert!(s.hit("d1", &[11]).is_empty(), "armed once");
        assert!(
            s.hit("d1", &[42]).is_empty(),
            "not a breakpoint of the store"
        );
        // the session ends: the next one waits again
        s.ended("d1");
        assert_eq!(s.send_list("d1", "/p/a.py"), vec![json!({"line": 2})]);
        // cleared: a plain breakpoint again
        assert!(s.apply(Op::Trigger { id: b, by: None }).is_some());
        assert_eq!(
            s.send_list("d3", "/p/a.py"),
            vec![json!({"line": 2}), json!({"line": 4})]
        );
        // the trigger removed: what it held waits for nothing, and its file is touched to be sent again
        s.drain_touched();
        s.apply(Op::Remove { id: a });
        assert!(bp(&s, "/p/b.py", c).get("triggered_by").is_none());
        assert_eq!(s.send_list("d3", "/p/b.py"), vec![json!({"line": 7})]);
        let mut touched = s.drain_touched();
        touched.sort();
        assert_eq!(touched, ["/p/a.py", "/p/b.py"]);
    })
    .unwrap();
}

#[test]
fn data_breakpoints_are_one_sessions_and_go_with_it() {
    saman::entry(|b| {
        let mut s = Store::open(b, None);
        let x = DataBp {
            data_id: "x1".into(),
            description: "count".into(),
            access_type: None,
        };
        assert!(s.data_add("d1", x.clone()));
        assert!(!s.data_add("d1", x.clone()), "once");
        assert!(s.data_add(
            "d1",
            DataBp {
                data_id: "x2".into(),
                description: "total".into(),
                access_type: Some("readWrite".into()),
            }
        ));
        assert_eq!(
            s.data_list("d1"),
            vec![
                json!({"dataId": "x1"}),
                json!({"dataId": "x2", "accessType": "readWrite"})
            ]
        );
        assert!(s.data_list("d2").is_empty());
        s.data_answer(
            "d1",
            &[
                json!({"verified": true}),
                json!({"verified": false, "message": "no room"}),
            ],
        );
        let shown = s.data_view();
        assert_eq!(shown.len(), 2);
        assert_eq!(
            shown[0],
            (
                "d1".to_owned(),
                json!({"data_id": "x1", "description": "count", "verified": true})
            )
        );
        assert_eq!(shown[1].1["message"], "no room");
        assert_eq!(shown[1].1["access_type"], "readWrite");
        assert!(s.data_remove("d1", "x1"));
        assert!(!s.data_remove("d1", "x1"));
        assert_eq!(s.data_list("d1").len(), 1);
        s.ended("d1");
        assert!(s.data_list("d1").is_empty());
        assert!(s.data_view().is_empty());
    })
    .unwrap();
}

fn add_at(path: &str, line: u32, chars: u32, utf16: u32) -> Op {
    Op::Add {
        path: path.into(),
        line,
        column: Some(Col { chars, utf16 }),
        enabled: true,
        condition: None,
        hit: None,
        log: None,
    }
}

#[test]
fn breakpoints_at_two_columns_of_one_line_are_two_and_go_out_in_utf16() {
    saman::entry(|b2| {
        let mut s = Store::open(b2, None);
        let line = s.apply(add("/p/a.js", 3)).unwrap().id.unwrap();
        let a = s.apply(add_at("/p/a.js", 3, 5, 6)).unwrap().id.unwrap();
        let b = s.apply(add_at("/p/a.js", 3, 12, 13)).unwrap().id.unwrap();
        assert_eq!(ids(&s, "/p/a.js"), vec![line, a, b]);
        // the same column again is the same breakpoint
        assert_eq!(s.apply(add_at("/p/a.js", 3, 5, 6)), None);
        assert_eq!(s.at("/p/a.js", 3, Some(5)), Some(a));
        assert_eq!(s.at("/p/a.js", 3, None), Some(line));
        // the view gives the column in characters, never the adapter's units
        assert_eq!(bp(&s, "/p/a.js", a)["column"], 5);
        assert!(bp(&s, "/p/a.js", a).get("column_utf16").is_none());
        assert!(bp(&s, "/p/a.js", line).get("column").is_none());
        // the adapter gets UTF-16 columns (columnsStartAt1), the line breakpoint none
        assert_eq!(
            s.send_list("s1", "/p/a.js"),
            vec![
                json!({"line": 3}),
                json!({"line": 3, "column": 6}),
                json!({"line": 3, "column": 13})
            ]
        );
    })
    .unwrap();
}

#[test]
fn a_move_keeps_the_column_unless_it_gives_one() {
    saman::entry(|b| {
        let mut s = Store::open(b, None);
        let a = s.apply(add_at("/p/a.js", 3, 5, 5)).unwrap().id.unwrap();
        assert!(
            s.apply(Op::Move {
                id: a,
                line: 4,
                column: None
            })
            .is_some()
        );
        assert_eq!(
            (
                bp(&s, "/p/a.js", a)["line"].clone(),
                bp(&s, "/p/a.js", a)["column"].clone()
            ),
            (json!(4), json!(5))
        );
        assert!(
            s.apply(Op::Move {
                id: a,
                line: 4,
                column: Some(Col {
                    chars: 9,
                    utf16: 10
                })
            })
            .is_some()
        );
        assert_eq!(bp(&s, "/p/a.js", a)["column"], 9);
        assert_eq!(
            s.send_list("s1", "/p/a.js"),
            vec![json!({"line": 4, "column": 10})]
        );
    })
    .unwrap();
}

#[test]
fn columns_turn_between_characters_and_utf16_units() {
    // U+1D465 is two UTF-16 units, é one
    let text = "\u{1D465}é = f(y)";
    assert_eq!(col_of(Some(text), 1), Col { chars: 1, utf16: 1 });
    assert_eq!(col_of(Some(text), 2), Col { chars: 2, utf16: 3 });
    assert_eq!(col_of(Some(text), 5), Col { chars: 5, utf16: 6 });
    // past the line's end (or no text) each character counts one unit
    assert_eq!(
        col_of(Some(text), 12),
        Col {
            chars: 12,
            utf16: 13
        }
    );
    assert_eq!(col_of(None, 7), Col { chars: 7, utf16: 7 });
    assert_eq!(chars_of(Some(text), 1), 1);
    assert_eq!(chars_of(Some(text), 3), 2);
    assert_eq!(chars_of(Some(text), 6), 5);
    assert_eq!(chars_of(Some(text), 20), 19);
    assert_eq!(chars_of(None, 4), 4);
}

/// A save that waits on the disk (here a held path, `eitri::fs::disk`) holds no async worker: the
/// operation answers at once and the file lands once the disk does.
#[test]
fn a_save_that_waits_on_the_disk_holds_no_worker() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("bps.json");
        let path = file.clone();
        let mut store = opened(file.clone()).await;
        // the disk is held from here: the load is done, the save waits
        let slow = eitri::fs::disk::slow(&file);
        let applied = crate::clock::spawn("debug:test-save", async move {
            store.apply(add("/p/a.py", 7)).is_some()
        });
        let answered = crate::clock::timeout(std::time::Duration::from_secs(10), applied).await;
        assert!(
            matches!(answered, Ok(Ok(true))),
            "the operation waited for the disk on a worker"
        );
        // the disk answers: the write waiting on it goes on and the file lands
        slow.reached();
        slow.release();
        let written = crate::clock::blocking(move |b| {
            skuld::wait_until("the file lands", 30, || {
                eitri::fs::read_to_string(b, &path).ok()
            })
        })
        .await
        .unwrap();
        assert!(written.contains("a.py"), "{written}");
    })
}

#[test]
fn instruction_breakpoints_are_one_sessions_sent_when_enabled_and_go_with_it() {
    saman::entry(|b| {
        let mut s = Store::open(b, None);
        let caps = json!({"supportsConditionalBreakpoints": true});
        let add = |at: &str, c: Option<&str>| InstrOp::Add {
            instruction: at.into(),
            offset: None,
            condition: c.map(str::to_owned),
            hit: None,
        };
        s.instr_op("d1", add("0x10", Some("x > 1"))).unwrap();
        s.instr_op("d1", add("0x20", None)).unwrap();
        s.instr_op(
            "d1",
            InstrOp::Edit {
                n: 1,
                enabled: Some(false),
                condition: None,
                hit: Some("3".into()),
            },
        )
        .unwrap();
        assert_eq!(
            s.instr_list("d1", &caps),
            vec![json!({"instructionReference": "0x20"})],
            "only the enabled one; no hit counts without the capability"
        );
        s.instr_answer("d1", &[json!({"verified": true})]);
        let v = s.instr_view("d1");
        assert_eq!(v["session"], "d1");
        assert_eq!(v["breakpoints"][0]["id"], "i:d1:1");
        assert_eq!(v["breakpoints"][0]["condition"], "x > 1");
        assert_eq!(v["breakpoints"][0]["verified"], false);
        assert_eq!(v["breakpoints"][1]["verified"], true);
        let before = v["version"].as_u64().unwrap();
        assert!(s.instr_op("d1", InstrOp::Remove { n: 7 }).is_err());
        s.instr_op("d1", InstrOp::Remove { n: 2 }).unwrap();
        assert!(s.instr_view("d1")["version"].as_u64().unwrap() > before);
        assert!(s.instr_list("d2", &caps).is_empty());
        s.ended("d1");
        assert_eq!(s.instr_view("d1")["breakpoints"], json!([]));
    })
    .unwrap();
}
