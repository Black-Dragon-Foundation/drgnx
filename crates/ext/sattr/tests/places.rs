//! The place of a call, and the numbers that come with it: a command gets its arguments and its place, an answer
//! brings the place back, and a document, a view or a pane that neither the place nor a right covers is not there.
//! test-pattern: the real hosts and the real editor over a world of documents that records what reached it.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bod::Origin;
use mal::rights::{Granted, Projects, Right};
use sattr::editor::{Editor, UiSurface};
use sattr::generated::drgnx_api_v0_2_0::entry::AnsweredHow;
use sattr::generated::drgnx_api_v0_2_0::types::Error;
use sattr::generated::drgnx_api_v0_2_0::ui::{FieldDef, ModelOp, PlacementIntent, Value};
use sattr::luau::LuauHost;
use sattr::{Asked, Place, wasm};

use crate::common::LIMITS;
use crate::guest;
use crate::world::{A, B, Rig, all, asked, at, facts, place, rig};

/// The script SRC in the extension `x`, at the tests' place.
fn script(rig: &Rig, asked: Asked, src: &str) {
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    h.exec(asked, "test", src)
        .unwrap_or_else(|e| panic!("{:?}", e.detail()));
}

/// The `run` of a component in the extension `x`, called as ASKED: BODY traps when what it sees is wrong.
fn component_run(
    rig: &Rig,
    called: Asked,
    imports: &str,
    data: &str,
    body: &str,
    args: &str,
) -> Result<(), String> {
    let engine = wasm::engine().expect("engine");
    let linker = wasm::linker::<Editor>(&engine).expect("links");
    let clock = wasm::ticker(&rig.ex, engine.clone());
    let component = guest::component(&engine, &guest::module(imports, data, "", body));
    let mut g =
        wasm::Guest::instantiate(&engine, &linker, &component, &rig.api, "x", LIMITS, &clock)
            .expect("instantiates");
    match g.run(called, "go", args) {
        Ok(Ok(())) => Ok(()),
        other => Err(format!("{other:?}")),
    }
}

/// An extension table with BODY as its `run`, called as ASKED: the script's assert says what is wrong.
fn run(rig: &Rig, called: Asked, body: &str) -> Result<(), String> {
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    let ext = h
        .load(
            Origin::User,
            "ext",
            &format!("return {{ run = function(name, args, call) {body} return true end }}"),
        )
        .expect("loads");
    match h.run(called, &ext, "go", r#"{"n":1}"#) {
        Ok(Ok(())) => Ok(()),
        other => Err(format!("{other:?}")),
    }
}

#[test]
fn a_command_gets_its_arguments_and_its_place() {
    let rig = rig(Vec::new());
    let ran = run(
        &rig,
        at(Origin::Agent("a1".into())),
        r#"local p = drgnx.places
           assert(name == 'go' and args == '{"n":1}', 'name and arguments: ' .. args)
           assert(p.window(call) == 1 and p.tile(call) == 2 and p.view(call) == 11, 'window, tile, view')
           assert(p.document(call) == 1 and p.project(call) == 1, 'document and project')
           local by = p.asked_by(call)
           assert(by.kind == 'agent' and by.value == 'a1', 'who asked: ' .. by.kind)"#,
    );
    assert_eq!(ran, Ok(()));
}

#[test]
fn a_component_gets_its_arguments_and_its_place() {
    let rig = rig(Vec::new());
    // each check is a guest of its own, so a failure says which answer is wrong
    let window = r#"(import "drgnx:api/places@0.2.0" "window" (func $f (param i64 i32)))"#;
    let tile = r#"(import "drgnx:api/places@0.2.0" "tile" (func $f (param i64 i32)))"#;
    let document = r#"(import "drgnx:api/places@0.2.0" "document" (func $f (param i64 i32)))"#;
    let by = r#"(import "drgnx:api/places@0.2.0" "asked-by" (func $f (param i64 i32)))"#;
    // a result<u64, error>: the tag at 1024, the value at 1032
    let number = |n: u64| {
        format!(
            "(call $f (local.get 4) (i32.const 1024))
             (if (i32.ne (i32.load8_u (i32.const 1024)) (i32.const 0)) (then unreachable))
             (if (i64.ne (i64.load (i32.const 1032)) (i64.const {n})) (then unreachable))"
        )
    };
    // a result<asker, error>: the tag at 1024, the case of the asker at 1028 (1: an agent)
    let agent = "(call $f (local.get 4) (i32.const 1024))
                 (if (i32.ne (i32.load8_u (i32.const 1024)) (i32.const 0)) (then unreachable))
                 (if (i32.ne (i32.load8_u (i32.const 1028)) (i32.const 1)) (then unreachable))"
        .to_string();
    let checks = [
        (
            "the arguments",
            "",
            "(if (i32.ne (local.get 3) (i32.const 7)) (then unreachable))".to_string(),
        ),
        ("the window", window, number(1)),
        ("the tile", tile, number(2)),
        ("the document", document, number(1)),
        ("who asked", by, agent),
    ];
    let mut failures = Vec::new();
    for (name, import, body) in checks {
        let called = at(Origin::Agent("a1".into()));
        if let Err(e) = component_run(&rig, called, import, "", &body, r#"{"n":1}"#) {
            failures.push(format!("{name}: {e}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The place in the second window: another tile and view over the same document.
fn second_window() -> Place {
    Place {
        window: 7,
        tile: 3,
        view: 12,
        ..place()
    }
}

#[test]
fn two_windows_on_one_document_each_say_their_own() {
    let rig = rig(Vec::new());
    let check = |w: u64, t: u64| {
        format!(
            "assert(drgnx.places.window(call) == {w} and drgnx.places.tile(call) == {t}, 'window and tile')
             assert(drgnx.places.document(call) == 1, 'the same document')"
        )
    };
    assert_eq!(run(&rig, at(Origin::User), &check(1, 2)), Ok(()));
    let other = asked(Origin::User, second_window());
    assert_eq!(run(&rig, other, &check(7, 3)), Ok(()));
}

#[test]
fn a_moved_tile_says_the_window_that_it_is_in() {
    let rig = rig(Vec::new());
    rig.world.move_tile(2, 9);
    let ran = run(
        &rig,
        at(Origin::User),
        "assert(drgnx.places.window(call) == 9, 'the window of the tile now')",
    );
    assert_eq!(ran, Ok(()));
}

#[test]
fn a_document_that_changes_its_project_is_judged_in_the_new_one() {
    let in_a = Granted {
        projects: Projects::Only(BTreeSet::from([PathBuf::from(A)])),
        ..all(Right::ReadStarted)
    };
    let rig = rig(vec![in_a]);
    let read = "assert(drgnx.buffers.text(1, 0, 9, 0))";
    assert_eq!(run(&rig, at(Origin::User), read), Ok(()));
    rig.world
        .set_facts(1, facts(Some(B), Some("/work/b/main.rs"), false));
    let refused = "local v, e = drgnx.buffers.text(1, 0, 9, 0)
                   assert(v == nil and e.kind == 'refused', 'the project of the document now')";
    assert_eq!(run(&rig, at(Origin::User), refused), Ok(()));
}

#[test]
fn a_view_call_judges_the_document_that_the_view_shows_now() {
    let rig = rig(vec![all(Right::ReadStarted)]);
    rig.world.show(11, 3);
    let ran = run(
        &rig,
        at(Origin::User),
        "local c, e = drgnx.views.cursors(11)
         assert(c == nil and e.kind == 'not-found', 'the view shows another document')
         assert(drgnx.buffers.text(1, 0, 9, 0).text == 'doc 1', 'the call keeps its document')",
    );
    assert_eq!(ran, Ok(()));
    assert_eq!(rig.world.reached(), ["text 1"]);
}

/// The answers that are waiting, once the headless editor has given them.
fn answers(rig: &Rig) -> Vec<sattr::editor::Delivery> {
    rig.ex.block_on(std::future::poll_fn(|cx| {
        let got = saman::lock(&rig.api).poll_answers_with(cx);
        if got.is_empty() {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(got)
        }
    }))
}

const ASK: &str = "assert(drgnx.ask.choose('t', 'b', {'a'}, 'a', 1000))";

#[test]
fn an_answer_brings_the_place_back() {
    let rig = rig(vec![all(Right::Ask)]);
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    h.exec(at(Origin::User), "ask", ASK).expect("asks");
    let got = answers(&rig);
    assert_eq!(got[0].asked.place, Some(place()));
    assert_eq!(got[0].asked.origin, Origin::User);
    let ext = h
        .load(
            Origin::User,
            "ext",
            "return { event = function(call, what)
                 local p = drgnx.places
                 assert(what.kind == 'answered' and what.value.choice == 'a', 'the answer')
                 assert(p.window(call) == 1 and p.document(call) == 1, 'the place')
             end }",
        )
        .expect("loads");
    h.answered(
        got[0].asked.clone(),
        &ext,
        got[0].question,
        &got[0].choice,
        got[0].how,
    )
    .unwrap_or_else(|e| panic!("{:?}", e.detail()));
}

#[test]
fn an_answer_whose_place_is_gone_is_cancelled() {
    let rig = rig(vec![all(Right::Ask)]);
    let h = LuauHost::new(&rig.api, "x", LIMITS).expect("starts");
    h.exec(at(Origin::User), "ask", ASK).expect("asks");
    rig.world.close_window(1);
    let got = answers(&rig);
    assert_eq!(
        (
            got[0].how,
            got[0].choice.as_str(),
            got[0].asked.place.clone()
        ),
        (AnsweredHow::Cancelled, "", None)
    );
}

/// Project A's documents 1 and 2 are both open in it; 3 is project B's, in another window.
#[test]
fn a_document_of_another_window_is_not_found() {
    let rig = rig(vec![all(Right::ReadStarted), all(Right::ReadProject)]);
    script(
        &rig,
        at(Origin::User),
        "assert(drgnx.buffers.text(2, 0, 9, 0).text == 'doc 2', 'the same project')
         local t, e = drgnx.buffers.text(3, 0, 9, 0)
         assert(t == nil and e.kind == 'not-found', 'another project: ' .. tostring(t))
         local u, f = drgnx.buffers.text(99, 0, 9, 0)
         assert(u == nil and f.kind == 'not-found' and f.message == e.message, 'as a number that is not there')
         local c, g = drgnx.views.cursors(13)
         assert(c == nil and g.kind == 'not-found', 'its view')",
    );
    assert_eq!(rig.world.reached(), ["text 2"]);
}

#[test]
fn a_number_that_no_place_brought_is_not_found() {
    let rig = rig(vec![all(Right::ReadStarted)]);
    script(
        &rig,
        at(Origin::User),
        "assert(drgnx.buffers.text(1, 0, 9, 0).text == 'doc 1')
         assert(drgnx.views.cursors(11))
         for _, call in ipairs({
             function() return drgnx.buffers.text(2, 0, 9, 0) end,
             function() return drgnx.buffers.language(2) end,
             function() return drgnx.buffers.writers(2) end,
             function() return drgnx.views.cursors(12) end,
             function() return drgnx.views.projection(12, 0, 1) end,
         }) do
             local v, e = call()
             assert(v == nil and e.kind == 'not-found', tostring(v))
         end",
    );
    assert_eq!(rig.world.reached(), ["text 1", "cursors 11"]);
}

#[test]
fn a_component_does_not_read_a_number_that_no_place_brought() {
    let rig = rig(vec![all(Right::ReadStarted)]);
    // result<part, error>: the tag at 1024 (1: an error), the error's kind at 1032 (0: not-found)
    let body = "(call $f (i64.const 2) (i64.const 0) (i64.const 9) (i64.const 0) (i32.const 1024))
         (if (i32.ne (i32.load8_u (i32.const 1024)) (i32.const 1)) (then unreachable))
         (if (i32.ne (i32.load8_u (i32.const 1032)) (i32.const 0)) (then unreachable))";
    let ran = component_run(
        &rig,
        at(Origin::User),
        r#"(import "drgnx:api/buffers@0.2.0" "text" (func $f (param i64 i64 i64 i64 i32)))"#,
        "",
        body,
        "",
    );
    assert_eq!(ran, Ok(()));
    assert_eq!(rig.world.reached(), Vec::<String>::new());
}

#[test]
fn a_hidden_document_is_not_found_and_not_listed() {
    let rig = rig(vec![all(Right::ReadStarted), all(Right::ReadProject)]);
    script(
        &rig,
        at(Origin::User),
        "local t, e = drgnx.buffers.text(4, 0, 9, 0)
         assert(t == nil and e.kind == 'not-found', 'hidden')
         local l = assert(drgnx.buffers.open())
         assert(#l == 3 and l[1] == 1 and l[2] == 2 and l[3] == 6, 'the open documents of the project: ' .. #l)",
    );
}

/// A UI that records what it was told, and shows each document in pane 5.
struct Panes(Arc<Mutex<Vec<String>>>);

impl UiSurface for Panes {
    fn register_type(&mut self, _: &str, _: &[FieldDef]) -> Result<(), Error> {
        Ok(())
    }
    fn make(&mut self, _: &str) -> Result<u64, Error> {
        Ok(1)
    }
    fn patch(&mut self, _: u64, _: &[ModelOp]) -> Result<(), Error> {
        Ok(())
    }
    fn forget(&mut self, _: u64) {}
    fn show(&mut self, document: &str, _: &[Value], _: PlacementIntent) -> Result<u64, Error> {
        saman::lock(&self.0).push(format!("show {document}"));
        Ok(5)
    }
    fn read(&mut self, pane: u64, _: u32, _: u32) -> Result<String, Error> {
        saman::lock(&self.0).push(format!("read {pane}"));
        Ok("a pane".to_string())
    }
}

fn panes(rig: &Rig) -> Arc<Mutex<Vec<String>>> {
    let told = Arc::new(Mutex::new(Vec::new()));
    saman::lock(&rig.api).set_ui(Box::new(Panes(Arc::clone(&told))));
    told
}

#[test]
fn an_extension_reads_only_the_panes_it_opened() {
    let rig = rig(Vec::new());
    let told = panes(&rig);
    script(
        &rig,
        at(Origin::User),
        "local v, e = drgnx.ui.read(3, 0, 1)
         assert(v == nil and e.kind == 'not-found', 'a pane of another: ' .. tostring(v))
         local p = assert(drgnx.ui.show('list', {}, 'beside'))
         assert(drgnx.ui.read(p, 0, 1) == 'a pane')",
    );
    assert_eq!(
        saman::lock(&told).last().map(String::as_str),
        Some("read 5")
    );
    assert!(!saman::lock(&told).contains(&"read 3".to_string()));
}

#[test]
fn a_document_that_an_extension_shows_is_its_own() {
    let rig = rig(Vec::new());
    let told = panes(&rig);
    script(
        &rig,
        at(Origin::User),
        "assert(drgnx.ui.show('files', {}, 'beside'))",
    );
    assert_eq!(*saman::lock(&told), ["show ext/x/files"]);
}

#[test]
fn a_call_with_no_place_opens_nothing() {
    let rig = rig(vec![
        all(Right::ReadStarted),
        all(Right::ReadProject),
        all(Right::Ask),
    ]);
    let told = panes(&rig);
    script(
        &rig,
        Asked::from(Origin::User),
        "local p, e = drgnx.ui.show('list', {}, 'beside')
         assert(p == nil and e.kind == 'refused', 'show')
         local q, f = drgnx.ask.choose('t', 'b', {'a'}, 'a', 1000)
         assert(q == nil and f.kind == 'refused', 'ask')
         local t, g = drgnx.buffers.text(1, 0, 9, 0)
         assert(t == nil and g.kind == 'not-found', 'a document')",
    );
    assert_eq!(*saman::lock(&told), Vec::<String>::new());
    assert_eq!(rig.world.reached(), Vec::<String>::new());
}
