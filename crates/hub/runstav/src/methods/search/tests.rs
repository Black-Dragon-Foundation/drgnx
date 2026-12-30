//! What the types of `search/*` say on the wire and in words: the schemas, the typed states and the view's line.
//!
//! test-pattern: pure (D): values in, values and text out.

use super::*;

#[test]
fn the_serve_token_never_prints() {
    let t = ServeToken {
        token: hulda::Secret::new("tok-0123456789".into()),
    };
    for shown in [format!("{t:?}"), format!("{:#?}", t), t.token.to_string()] {
        assert!(!shown.contains("tok-0123456789"), "{shown}");
    }
    assert!(format!("{t:?}").contains(hulda::REDACTED));
    let wire = serde_json::to_value(&t).unwrap();
    assert_eq!(wire["token"], "tok-0123456789");
    let back: ServeToken = serde_json::from_value(wire).unwrap();
    assert_eq!(back.token.expose(), "tok-0123456789");
}

/// The kinds of the state in a schema of `search/status`'s or `search/list`'s answer: the values of the `kind`
/// property of the `IndexState` alternatives (a typed state lists each; a free string would list none).
fn state_kinds(method: &str) -> Vec<String> {
    let m = crate::registry::find(method).unwrap();
    let schema = serde_json::to_value((m.result)()).unwrap();
    let alternatives = schema["$defs"]["IndexState"]["oneOf"]
        .as_array()
        .unwrap_or_else(|| panic!("{method}: the state has no alternatives: {schema}"));
    alternatives
        .iter()
        .map(|a| {
            let kind = &a["properties"]["kind"];
            kind["const"]
                .as_str()
                .or_else(|| kind["enum"][0].as_str())
                .unwrap_or_else(|| panic!("{method}: an alternative has no kind: {a}"))
                .to_owned()
        })
        .collect()
}

#[test]
fn the_status_state_is_an_enum_in_the_schema() {
    for method in ["search/status", "search/list"] {
        assert_eq!(
            state_kinds(method),
            ["idle", "running", "paused", "stopped"],
            "{method}"
        );
    }
}

#[test]
fn a_state_the_enum_does_not_name_is_a_typed_error() {
    let bad = serde_json::json!({"kind": "napping"});
    assert!(serde_json::from_value::<IndexState>(bad).is_err());
    let no_reason = serde_json::json!({"kind": "paused", "text": "x"});
    assert!(serde_json::from_value::<IndexState>(no_reason).is_err());
    let ok = serde_json::json!({"kind": "paused", "why": "disk-floor", "text": "x"});
    assert_eq!(
        serde_json::from_value::<IndexState>(ok).unwrap(),
        IndexState::Paused {
            why: PauseWhy::DiskFloor,
            text: "x".into()
        }
    );
}

/// `search/export` as the wire sends it: the history goes into a pack only when the call says `history: true`.
#[test]
fn export_takes_the_history_only_when_asked() {
    let of = |v: serde_json::Value| -> bool {
        serde_json::from_value::<ExportParams>(v)
            .unwrap()
            .wants_history()
    };
    assert!(!of(serde_json::json!({"root": "/r"})), "absent: no history");
    assert!(!of(serde_json::json!({"root": "/r", "history": false})));
    assert!(of(serde_json::json!({"root": "/r", "history": true})));
}

fn view_of(worktree: Option<&str>, lags: Vec<QueryViewLag>) -> QueryView {
    QueryView {
        worktree: worktree.map(str::to_string),
        differing_files: 298,
        state: worktree.map_or("base", |_| "live").into(),
        at: worktree.map(|_| "9f863b648aa0".into()),
        base: Some("a96363f2d11e".into()),
        lags,
        unplaced: 0,
    }
}

/// The line says that the editor's unsaved text was not read, and how many unsaved texts name no file: that number
/// leaves an exact answer exact.
#[test]
fn the_view_line_tells_what_it_could_not_show_of_the_editor() {
    let unread = QueryViewLag {
        why: "editor-unread".into(),
        files: vec![],
        more: 0,
    };
    assert_eq!(
        view_of(None, vec![unread]).line(),
        "base at a96363f; lags: the editor's unsaved text could not be read, the saved text answers"
    );
    let of = |unplaced| QueryView {
        unplaced,
        ..view_of(None, vec![])
    };
    assert_eq!(
        of(1).line(),
        "base at a96363f; exact; the editor has 1 unsaved text that cannot be read and that names no file"
    );
    assert_eq!(
        of(2).line(),
        "base at a96363f; exact; the editor has 2 unsaved texts that cannot be read and that name no file"
    );
}

/// The line says the commits the view was made at, and `exact` only when nothing lags; a lag is named with its
/// paths, the rest counted. No view says "current".
#[test]
fn the_view_line_is_exact_or_names_the_lag() {
    assert_eq!(view_of(None, vec![]).line(), "base at a96363f; exact");
    assert_eq!(
        view_of(Some("standards"), vec![]).line(),
        "worktree standards at 9f863b6: 298 files differ from the base at a96363f (main checkout, with uncommitted files); exact"
    );
    let lag = QueryViewLag {
        why: "owed".into(),
        files: vec!["a.rs".into(), "b.rs".into()],
        more: 3,
    };
    let line = view_of(Some("standards"), vec![lag]).line();
    assert!(!line.contains("current"), "{line}");
    assert!(!line.contains("exact"), "{line}");
    assert!(
        line.ends_with("; lags: saved files not parsed yet: a.rs, b.rs (+3 more)"),
        "{line}"
    );
    let opens = QueryView {
        state: "seeding".into(),
        at: None,
        ..view_of(
            Some("standards"),
            vec![QueryViewLag {
                why: "seeding".into(),
                files: vec![],
                more: 0,
            }],
        )
    };
    assert_eq!(
        opens.line(),
        "base at a96363f in place of worktree standards; lags: the worktree is opened now and its first rows are \
         being made, the base answers"
    );
    let git = QueryViewLag {
        why: "git-locked".into(),
        files: vec![],
        more: 0,
    };
    assert!(
        view_of(None, vec![git])
            .line()
            .ends_with("; lags: git is writing the index, the last pass answered"),
    );
    let packs = QueryViewLag {
        why: "no-grammar".into(),
        files: vec!["go".into(), "rust".into()],
        more: 0,
    };
    assert!(view_of(None, vec![packs]).line().ends_with(
        "; lags: these packs' grammars are not built, their files read as text: go, rust"
    ));
    let closed = QueryViewLag {
        why: "unreadable".into(),
        files: vec!["a.rs".into()],
        more: 0,
    };
    assert!(view_of(None, vec![closed]).line().ends_with(
        "; lags: these files cannot be read now, what the index has of them can be old: a.rs"
    ));
}

/// A reason that this build does not know (a newer hub's) is still a lag with its files, and never an exact answer.
#[test]
fn a_reason_that_is_not_known_is_still_a_lag() {
    let lag: QueryViewLag = serde_json::from_value(
        serde_json::json!({"why": "a-later-reason", "files": ["a.rs"], "more": 2}),
    )
    .expect("the reason is a word of the wire, not a closed list");
    let line = view_of(None, vec![lag]).line();
    assert!(
        line.ends_with("; lags: a-later-reason: a.rs (+2 more)"),
        "{line}"
    );
}
