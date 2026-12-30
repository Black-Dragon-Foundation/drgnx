//! The rights: without one, the call is refused and reaches nothing; with it, it passes; a right holds in the projects
//! and for the files it names, for the next call after a change, and for an agent only where the agent may too.
//! test-pattern: a table of calls, one row for each right, through the real hosts and the real editor.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use bod::Origin;
use mal::rights::{Granted, Projects, Right};
use sattr::editor::Editor;
use sattr::luau::LuauHost;
use sattr::ports::Rights;
use sattr::{Asked, wasm};

use crate::common::LIMITS;
use crate::guest;
use crate::world::{A, B, Holder, Rig, all, asked, at, facts, place, rig, theme};

/// SRC run in the extension `x` at the tests' place: what went wrong, when it did.
fn script(rig: &Rig, origin: Origin, src: &str) -> Result<(), String> {
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    h.exec(at(origin), "test", src)
        .map_err(|e| format!("{:?}", e.detail()))
}

fn refused(call: &str) -> String {
    format!(
        "local v, e = {call}; assert(v == nil and e.kind == 'refused', tostring(v) .. ' ' .. tostring(e and e.kind))"
    )
}

fn passes(call: &str) -> String {
    format!("local v, e = {call}; assert(v ~= nil, e and e.message)")
}

#[test]
fn a_luau_call_without_the_right_is_refused() {
    // what the extension has in both halves, the right of the row, and the call that needs it
    let rows: [(Vec<Granted>, Granted, &str); 7] = [
        (
            Vec::new(),
            all(Right::ReadStarted),
            "drgnx.buffers.text(1, 0, 9, 0)",
        ),
        (Vec::new(), all(Right::ReadProject), "drgnx.buffers.open()"),
        (
            vec![all(Right::ReadStarted)],
            all(Right::Change),
            "drgnx.buffers.edit(1, 1, {{ at = 0, del = 0, ins = 'x' }})",
        ),
        (
            Vec::new(),
            theme(Right::SettingsRead),
            "drgnx.settings.get('editor.theme')",
        ),
        (
            Vec::new(),
            theme(Right::SettingsSet),
            "drgnx.settings.set('editor.theme', '\"x\"', 'document', 'doc-1')",
        ),
        (
            Vec::new(),
            all(Right::AgentsRun),
            "drgnx.commands.register({ id = 't', title = 'T', doc = 'D', args = {}, exposure = 'agent' })",
        ),
        (
            Vec::new(),
            all(Right::Ask),
            "drgnx.ask.choose('t', 'b', {'a'}, 'a', 1000)",
        ),
    ];
    let mut failures = Vec::new();
    for (base, right, call) in rows {
        let rig = rig(base.clone());
        let name = right.right.name();
        if let Err(e) = script(&rig, Origin::User, &refused(call)) {
            failures.push(format!("{name}, without the right: {e}"));
        }
        rig.rights.set(base.into_iter().chain([right]).collect());
        if let Err(e) = script(&rig, Origin::User, &passes(call)) {
            failures.push(format!("{name}, with the right: {e}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// One call of a component: the import's name and core signature, its data, the call (its result at 1024), and where
/// the kind of the result's error lies.
struct Row {
    base: Vec<Granted>,
    right: Granted,
    import: &'static str,
    data: &'static str,
    call: &'static str,
    kind_at: u32,
}

fn component_rows() -> [Row; 7] {
    [
        Row {
            base: Vec::new(),
            right: all(Right::ReadStarted),
            import: r#"(import "drgnx:api/buffers@0.2.0" "text" (func $f (param i64 i64 i64 i64 i32)))"#,
            data: "",
            call: "(call $f (i64.const 1) (i64.const 0) (i64.const 9) (i64.const 0) (i32.const 1024))",
            // the result holds a u64, so its payload starts at 8
            kind_at: 1032,
        },
        Row {
            base: Vec::new(),
            right: all(Right::ReadProject),
            import: r#"(import "drgnx:api/buffers@0.2.0" "open" (func $f (param i32)))"#,
            data: "",
            call: "(call $f (i32.const 1024))",
            kind_at: 1028,
        },
        Row {
            base: vec![all(Right::ReadStarted)],
            right: all(Right::Change),
            import: r#"(import "drgnx:api/buffers@0.2.0" "edit" (func $f (param i64 i64 i32 i32 i32)))"#,
            data: r#"(data (i32.const 2080) "x")"#,
            // one change at 2048: at 0, del 0 (the memory is zero), the text of one byte at 2080
            call: "(i32.store (i32.const 2064) (i32.const 2080)) (i32.store (i32.const 2068) (i32.const 1))
                   (call $f (i64.const 1) (i64.const 1) (i32.const 2048) (i32.const 1) (i32.const 1024))",
            kind_at: 1032,
        },
        Row {
            base: Vec::new(),
            right: theme(Right::SettingsRead),
            import: r#"(import "drgnx:api/settings@0.2.0" "get" (func $f (param i32 i32 i32)))"#,
            data: r#"(data (i32.const 2048) "editor.theme")"#,
            call: "(call $f (i32.const 2048) (i32.const 12) (i32.const 1024))",
            kind_at: 1028,
        },
        Row {
            base: Vec::new(),
            right: theme(Right::SettingsSet),
            import: r#"(import "drgnx:api/settings@0.2.0" "set" (func $f (param i32 i32 i32 i32 i32 i32 i32 i32)))"#,
            data: r#"(data (i32.const 2048) "editor.theme") (data (i32.const 2080) "\22x\22") (data (i32.const 2096) "doc-1")"#,
            // the level `document` is the third case
            call: "(call $f (i32.const 2048) (i32.const 12) (i32.const 2080) (i32.const 3) (i32.const 2) (i32.const 2096) (i32.const 5) (i32.const 1024))",
            kind_at: 1028,
        },
        Row {
            base: Vec::new(),
            right: all(Right::AgentsRun),
            import: r#"(import "drgnx:api/commands@0.2.0" "register" (func $f (param i32 i32 i32 i32 i32 i32 i32 i32 i32 i32)))"#,
            data: r#"(data (i32.const 2048) "t")"#,
            // id, title and doc `t`, no arguments, the exposure `agent`
            call: "(call $f (i32.const 2048) (i32.const 1) (i32.const 2048) (i32.const 1) (i32.const 2048) (i32.const 1) (i32.const 0) (i32.const 0) (i32.const 1) (i32.const 1024))",
            kind_at: 1028,
        },
        Row {
            base: Vec::new(),
            right: all(Right::Ask),
            import: r#"(import "drgnx:api/ask@0.2.0" "choose" (func $f (param i32 i32 i32 i32 i32 i32 i32 i32 i32 i32)))"#,
            // the one choice is the string at 2048 of length 1
            data: r#"(data (i32.const 2048) "a") (data (i32.const 2064) "\00\08\00\00\01\00\00\00")"#,
            call: "(call $f (i32.const 2048) (i32.const 1) (i32.const 2048) (i32.const 1) (i32.const 2064) (i32.const 1) (i32.const 2048) (i32.const 1) (i32.const 1000) (i32.const 1024))",
            // the result holds a u64, so its payload starts at 8
            kind_at: 1032,
        },
    ]
}

/// The `run` of a guest that makes ROW's call, and traps unless it was refused (REFUSED) or passed.
fn component_call(rig: &Rig, row: &Row, refused: bool) -> Result<(), String> {
    let check = if refused {
        format!(
            "(if (i32.ne (i32.load8_u (i32.const 1024)) (i32.const 1)) (then unreachable))
             (if (i32.ne (i32.load8_u (i32.const {})) (i32.const 3)) (then unreachable))",
            row.kind_at
        )
    } else {
        "(if (i32.ne (i32.load8_u (i32.const 1024)) (i32.const 0)) (then unreachable))".to_string()
    };
    let engine = wasm::engine().expect("engine");
    let linker = wasm::linker::<Editor>(&engine).expect("links");
    let clock = wasm::ticker(&rig.ex, engine.clone());
    let body = format!("{} {check}", row.call);
    let component = guest::component(&engine, &guest::module(row.import, row.data, "", &body));
    let mut g =
        wasm::Guest::instantiate(&engine, &linker, &component, &rig.api, "x", LIMITS, &clock)
            .expect("instantiates");
    match g.run(at(Origin::User), "go", "") {
        Ok(Ok(())) => Ok(()),
        other => Err(format!("{other:?}")),
    }
}

#[test]
fn a_component_call_without_the_right_is_refused() {
    let mut failures = Vec::new();
    for row in component_rows() {
        let rig = rig(row.base.clone());
        let name = row.right.right.name();
        if let Err(e) = component_call(&rig, &row, true) {
            failures.push(format!("{name}, without the right: {e}"));
        }
        rig.rights.set(
            row.base
                .iter()
                .cloned()
                .chain([row.right.clone()])
                .collect(),
        );
        if let Err(e) = component_call(&rig, &row, false) {
            failures.push(format!("{name}, with the right: {e}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

fn only(right: Right, root: &str) -> Granted {
    Granted {
        projects: Projects::Only(BTreeSet::from([PathBuf::from(root)])),
        ..all(right)
    }
}

fn files(right: Right, pattern: &str) -> Granted {
    Granted {
        files: vec![pattern.to_string()],
        ..all(right)
    }
}

#[test]
fn a_right_is_limited_to_its_projects_and_files() {
    let read = "drgnx.buffers.text(1, 0, 9, 0)";
    let rows = [
        (
            "another project",
            only(Right::ReadStarted, B),
            refused(read),
        ),
        ("its project", only(Right::ReadStarted, A), passes(read)),
        (
            "other files",
            files(Right::ReadStarted, "*.md"),
            refused(read),
        ),
        (
            "its file",
            files(Right::ReadStarted, "src/**"),
            passes(read),
        ),
        (
            "a list holds the files of the pattern",
            files(Right::ReadProject, "*.md"),
            "local l = assert(drgnx.buffers.open()); assert(#l == 1 and l[1] == 2, #l)".to_string(),
        ),
    ];
    let mut failures = Vec::new();
    for (name, right, src) in rows {
        if let Err(e) = script(&rig(vec![right]), Origin::User, &src) {
            failures.push(format!("{name}: {e}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_right_taken_away_acts_at_the_next_call() {
    let rig = rig(vec![all(Right::ReadStarted)]);
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    let read = "drgnx.buffers.text(1, 0, 9, 0)";
    h.exec(at(Origin::User), "with", &passes(read))
        .expect("granted");
    rig.rights.set(Vec::new());
    h.exec(at(Origin::User), "without", &refused(read))
        .unwrap_or_else(|e| panic!("{:?}", e.detail()));
}

#[test]
fn an_agents_call_does_only_what_both_may() {
    let rig = rig(vec![
        all(Right::ReadStarted),
        all(Right::ReadProject),
        all(Right::Change),
        theme(Right::SettingsRead),
        all(Right::Ask),
    ]);
    // the agent may read document 1 and no other, change none, read no setting and ask nothing
    let agent = [
        "assert(drgnx.buffers.text(1, 0, 9, 0).text == 'doc 1')",
        "do local v, e = drgnx.buffers.text(2, 0, 9, 0); assert(v == nil and e.kind == 'not-found', 'another') end",
        "do local v, e = drgnx.buffers.edit(1, 1, {{ at = 0, del = 0, ins = 'x' }}); assert(v == nil and e.kind == 'refused', 'a change') end",
        "do local v, e = drgnx.settings.get('editor.theme'); assert(v == nil and e.kind == 'refused', 'a setting') end",
        "do local v, e = drgnx.ask.choose('t', 'b', {'a'}, 'a', 1000); assert(v == nil and e.kind == 'refused', 'a question') end",
    ]
    .join(" ");
    script(&rig, Origin::Agent("a1".into()), &agent).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(rig.world.reached(), ["text 1"]);
}

#[test]
fn a_setting_is_told_about_only_with_the_right_to_read_it() {
    let rig = rig(Vec::new());
    script(
        &rig,
        Origin::User,
        &refused("drgnx.settings.provenance('editor.theme')"),
    )
    .unwrap_or_else(|e| panic!("without the right: {e}"));
    // an empty list of names is none
    rig.rights.set(vec![all(Right::SettingsRead)]);
    script(
        &rig,
        Origin::User,
        &refused("drgnx.settings.get('editor.theme')"),
    )
    .unwrap_or_else(|e| panic!("no name: {e}"));
    rig.rights.set(vec![theme(Right::SettingsRead)]);
    script(
        &rig,
        Origin::User,
        &passes("drgnx.settings.provenance('editor.theme')"),
    )
    .unwrap_or_else(|e| panic!("with the right: {e}"));
}

#[test]
fn a_closed_setting_is_refused_whatever_the_user_grants() {
    let closed = ["agents.mcp", "sandbox.enabled", "extensions.max-failures"];
    let named = Granted {
        names: closed.iter().map(ToString::to_string).collect(),
        ..all(Right::SettingsSet)
    };
    let rig = rig(vec![named]);
    let mut failures = Vec::new();
    for key in closed {
        let call = format!("drgnx.settings.set('{key}', 'true', 'document', 'doc-1')");
        if let Err(e) = script(&rig, Origin::User, &refused(&call)) {
            failures.push(format!("{key}: {e}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A command of drgnx that is open to extensions, with NEEDS.
fn command(rig: &Rig, id: &str, needs: Option<Vec<bod::Need>>) {
    saman::lock(&rig.api)
        .change_registry(|r| {
            r.register(
                bod::Command {
                    id: bod::CommandId::from(id),
                    title: "T".to_string(),
                    doc: "D.".to_string(),
                    args: bod::ArgSpec::NONE,
                    source: bod::SourceLoc {
                        file: file!().to_string(),
                        line: line!(),
                    },
                    exposure: bod::Exposure::Extension,
                    needs,
                    group: None,
                },
                bod::handler(|_, _| Ok(serde_json::json!("ran"))),
            )
        })
        .expect("registers");
}

#[test]
fn a_command_with_no_declaration_is_closed_and_one_with_needs_is_checked() {
    let rig = rig(vec![all(Right::ReadStarted)]);
    command(&rig, "t.undeclared", None);
    command(&rig, "t.change", Some(vec![bod::Need::Change]));
    script(
        &rig,
        Origin::User,
        &refused("drgnx.commands.run('t.undeclared', '')"),
    )
    .unwrap_or_else(|e| panic!("no declaration: {e}"));
    script(
        &rig,
        Origin::User,
        &refused("drgnx.commands.run('t.change', '')"),
    )
    .unwrap_or_else(|e| panic!("without the right: {e}"));
    rig.rights
        .set(vec![all(Right::ReadStarted), all(Right::Change)]);
    script(
        &rig,
        Origin::User,
        &passes("drgnx.commands.run('t.change', '')"),
    )
    .unwrap_or_else(|e| panic!("with the right: {e}"));
}

#[test]
fn a_command_is_told_about_only_when_the_extension_may_run_it() {
    let rig = rig(Vec::new());
    let mut failures = Vec::new();
    for (name, src) in [
        (
            "describe",
            "local v, e = drgnx.commands.describe('buffer.save'); assert(v == nil and e.kind == 'not-found')",
        ),
        (
            "find-source",
            "local v, e = drgnx.commands.find_source('buffer.save'); assert(v == nil and e.kind == 'not-found')",
        ),
        ("an open one", "assert(drgnx.commands.describe('ext.ping'))"),
    ] {
        if let Err(e) = script(&rig, Origin::User, src) {
            failures.push(format!("{name}: {e}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_chain_is_judged_for_everyone_in_it() {
    // x may read nothing; y may read the project
    let rig = rig(Vec::new());
    let y_rights = Arc::new(Holder::default());
    y_rights.set(vec![all(Right::ReadProject)]);
    saman::lock(&rig.api).set_rights("y", Arc::clone(&y_rights) as Arc<dyn Rights>);
    let y = LuauHost::new(&rig.api, "y", LIMITS).expect("starts");
    y.exec(
        Origin::User,
        "register",
        "assert(drgnx.commands.register({ id = 'peek', title = 'T', doc = 'D', args = {}, exposure = 'extension' }))",
    )
    .expect("registers");
    script(
        &rig,
        Origin::User,
        "assert(drgnx.commands.run('ext/y/peek', ''))",
    )
    .unwrap_or_else(|e| panic!("x runs y's command: {e}"));
    let calls = saman::lock(&rig.api).take_invocations();
    assert_eq!(calls[0].asked.via, ["x"], "through x");
    let ext = y
        .load(
            Origin::User,
            "ext",
            "return { run = function() local v = drgnx.buffers.text(1, 0, 9, 0); assert(v == nil, 'x may not read') return true end }",
        )
        .expect("loads");
    let ran = y.run(calls[0].asked.clone(), &ext, &calls[0].id, "");
    assert_eq!(ran.map_err(|e| format!("{:?}", e.detail())), Ok(Ok(())));
}

#[test]
fn an_agent_runs_a_command_of_an_extension_and_drgnx_commands_stay_closed_to_it() {
    let rig = rig(vec![all(Right::AgentsRun)]);
    script(
        &rig,
        Origin::User,
        "assert(drgnx.commands.register({ id = 'go', title = 'T', doc = 'D', args = {}, exposure = 'agent' }))",
    )
    .unwrap_or_else(|e| panic!("registers: {e}"));
    saman::lock(&rig.api)
        .registry()
        .run(
            "ext/x/go",
            serde_json::Value::Null,
            &mut bod::Cx::agent("a1"),
        )
        .expect("the agent runs it");
    let calls = saman::lock(&rig.api).take_invocations();
    assert_eq!(calls[0].asked.origin, Origin::Agent("a1".into()));
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    let called = Asked {
        place: Some(place()),
        ..calls[0].asked.clone()
    };
    h.exec(
        called,
        "inside",
        &refused("drgnx.commands.run('ext.ping', '')"),
    )
    .unwrap_or_else(|e| panic!("{:?}", e.detail()));
}

/// A document at PATH in the project at ROOT, read by x with the right for all of its files.
fn read_file_at(root: &str, path: &str) -> Result<(), String> {
    let pattern = Granted {
        files: vec!["**".to_string()],
        ..all(Right::ReadStarted)
    };
    let rig = rig(vec![pattern]);
    rig.world.set_facts(1, facts(Some(root), Some(path), false));
    let called = asked(
        Origin::User,
        sattr::Place {
            project: Some(sattr::ProjectRef {
                number: 1,
                root: PathBuf::from(root),
            }),
            ..place()
        },
    );
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    h.exec(called, "read", &refused("drgnx.buffers.text(1, 0, 9, 0)"))
        .map_err(|e| format!("{:?}", e.detail()))
}

#[test]
fn a_path_that_leads_out_of_the_project_is_outside() {
    let sb = raun::Sandbox::new();
    let root = sb.home().join("project");
    let secret = sb.home().join("secret.txt");
    saman::entry(|b| {
        eitri::fs::create_dir_all(b, root.join("src")).expect("folders");
        eitri::replace_file(b, &secret, b"s").expect("a file");
        eitri::fs::symlink(b, &secret, root.join("link.txt")).expect("a link");
    })
    .expect("a thread");
    let root = root.to_str().expect("utf-8").to_string();
    let mut failures = Vec::new();
    for (name, path) in [
        ("outside", secret.to_str().expect("utf-8").to_string()),
        ("a link", format!("{root}/link.txt")),
        ("`..`", format!("{root}/src/../../secret.txt")),
    ] {
        if let Err(e) = read_file_at(&root, &path) {
            failures.push(format!("{name}: {e}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_document_with_no_file_matches_only_a_right_with_no_pattern() {
    let pattern = Granted {
        files: vec!["**".to_string()],
        ..all(Right::ReadStarted)
    };
    let rig = rig(vec![pattern]);
    rig.world.set_facts(1, facts(Some(A), None, false));
    script(
        &rig,
        Origin::User,
        &refused("drgnx.buffers.text(1, 0, 9, 0)"),
    )
    .unwrap_or_else(|e| panic!("with a pattern: {e}"));
    rig.rights.set(vec![all(Right::ReadStarted)]);
    script(
        &rig,
        Origin::User,
        &passes("drgnx.buffers.text(1, 0, 9, 0)"),
    )
    .unwrap_or_else(|e| panic!("with none: {e}"));
}

/// A setting is read where the call is: here a value set for the document of the place.
#[test]
fn a_setting_is_read_in_the_scope_of_the_place() {
    let rig = rig(vec![theme(Right::SettingsRead)]);
    let settings = {
        let ed = saman::lock(&rig.api);
        ed.settings.clone()
    };
    saman::entry(|b| {
        settings.set_by_extension(
            b,
            "x",
            "editor.theme",
            serde_json::json!("night"),
            skipan::Level::Document,
            "doc-1",
        )
    })
    .expect("a thread")
    .expect("sets");
    script(
        &rig,
        Origin::User,
        r#"assert(drgnx.settings.get('editor.theme') == '"night"', drgnx.settings.get('editor.theme'))"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));
}
