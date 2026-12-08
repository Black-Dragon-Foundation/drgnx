//! mynd::lua (Task 12): Luau documents over the same engine as Rust's. Reads through proxies are tracked; a write in a
//! formula, a loop and a raw read raise in place and the formula keeps its old value; `ui.filter` over 10,000 items
//! raises where the native `ui.match` does not; a reload keeps states by name and a load error keeps the old
//! definition; a Luau presentation overrides the Rust one while it is loaded.
//! test-pattern: the modules are files in the sandbox's HOME; the engine is on the sandbox's virtual clock (the 8 ms
//! budget is real time: it bounds CPU work, not a wait).

mod common;

use std::path::PathBuf;
use std::time::Duration;

use common::{File, at, engine, file, files, frame, win};
use mynd::lua::{Lua, Trust};
use mynd::{Args, Documents, InstanceId, Present, TextEv, Ui};
use tafl::{Engine, Obj, Origin};

impl Present for File {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| format!("rust {}", it.name(r)));
    }
}

/// Module NAME with SRC, in the sandbox's HOME.
fn module(sb: &raun::Sandbox, name: &str, src: &str) -> PathBuf {
    let p = sb.home().join(name);
    eitri::replace_file(&p, src.as_bytes()).expect("the module's file");
    p
}

/// A Luau state for the user, with File exposed.
fn lua(e: &mut Engine, docs: &mut Documents) -> Lua {
    docs.expose::<File>();
    Lua::new(e, docs, Trust::User).expect("the Luau state")
}

/// Instance I's text projection.
fn text(docs: &Documents, e: &mut Engine, i: InstanceId) -> String {
    let root = docs.root(i).expect("the instance's root");
    docs.text(e, root)
}

/// The first block of KIND in instance I.
fn first(docs: &Documents, i: InstanceId, kind: &str) -> mynd::BlockId {
    let root = docs.root(i).expect("the instance's root");
    docs.find(root, kind)
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no {kind} block"))
}

const NAME: &str = r#"
local ui = require "drgnx.ui"
ui.doc("name", function(ui, f)
  ui.text(function() return f.name end)
end)
"#;

#[test]
fn a_luau_formula_tracks_reads_through_proxies() {
    let (sb, mut e) = engine();
    let mut docs = Documents::new();
    let mut l = lua(&mut e, &mut docs);
    let p = module(&sb, "name.luau", NAME);
    l.load(&mut e, &mut docs, &p).expect("load");
    let f = file(&mut e, "main.rs");
    let i = docs
        .open(&mut e, "name", Args::new().with_obj(f), at(400.0, 100.0))
        .expect("open");
    assert_eq!(text(&docs, &mut e, i), "main.rs");
    let runs = e.stats().runs;
    e.write(Origin::Model, |w| f.update(w, |v| v.dir = "crates".into()));
    assert_eq!(text(&docs, &mut e, i), "main.rs");
    assert_eq!(e.stats().runs, runs, "a dir patch re-ran a name reader");
    e.write(Origin::Model, |w| f.update(w, |v| v.name = "ui.rs".into()));
    assert_eq!(text(&docs, &mut e, i), "ui.rs", "the read was not tracked");
}

#[test]
fn writing_state_inside_a_formula_raises_in_place() {
    let (sb, mut e) = engine();
    let mut docs = Documents::new();
    let mut l = lua(&mut e, &mut docs);
    let p = module(
        &sb,
        "write.luau",
        r#"
local ui = require "drgnx.ui"
ui.doc("write", function(ui, f)
  local s = ui.state { n = 1 }
  ui.text(function()
    if f.name == "lib.rs" then s.n = 2 end
    return f.name .. " " .. s.n
  end)
end)
"#,
    );
    l.load(&mut e, &mut docs, &p).expect("load");
    let f = file(&mut e, "main.rs");
    let i = docs
        .open(&mut e, "write", Args::new().with_obj(f), at(400.0, 100.0))
        .expect("open");
    assert_eq!(text(&docs, &mut e, i), "main.rs 1");
    e.write(Origin::Model, |w| f.update(w, |v| v.name = "lib.rs".into()));
    assert_eq!(text(&docs, &mut e, i), "main.rs 1", "the old value went");
    let err = docs.error(&e, first(&docs, i, "text"));
    assert!(
        err.as_deref().is_some_and(|m| m.contains("write")),
        "no error in place: {err:?}"
    );
}

#[test]
fn a_luau_loop_is_stopped_at_8ms_and_shown_in_place() {
    let (sb, mut e) = engine();
    let mut docs = Documents::new();
    let mut l = lua(&mut e, &mut docs);
    let p = module(
        &sb,
        "loop.luau",
        r#"
local ui = require "drgnx.ui"
ui.doc("loop", function(ui, f)
  ui.text(function()
    if f.name == "loop" then while true do end end
    return f.name
  end)
end)
"#,
    );
    l.load(&mut e, &mut docs, &p).expect("load");
    let f = file(&mut e, "main.rs");
    let i = docs
        .open(&mut e, "loop", Args::new().with_obj(f), at(400.0, 100.0))
        .expect("open");
    assert_eq!(text(&docs, &mut e, i), "main.rs");
    e.write(Origin::Model, |w| f.update(w, |v| v.name = "loop".into()));
    let t0 = stund::real::Instant::now();
    assert_eq!(text(&docs, &mut e, i), "main.rs", "the old value went");
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "the loop ran {:?}",
        t0.elapsed()
    );
    let err = docs.error(&e, first(&docs, i, "text"));
    assert!(
        err.as_deref().is_some_and(|m| m.contains("8 ms")),
        "no budget error in place: {err:?}"
    );
    // the next write still propagates
    e.write(Origin::Model, |w| f.update(w, |v| v.name = "ok.rs".into()));
    assert_eq!(text(&docs, &mut e, i), "ok.rs");
}

#[test]
fn luau_rawget_on_a_proxy_raises_in_place() {
    let (sb, mut e) = engine();
    let mut docs = Documents::new();
    let mut l = lua(&mut e, &mut docs);
    let p = module(
        &sb,
        "raw.luau",
        r#"
local ui = require "drgnx.ui"
ui.doc("raw", function(ui, f)
  ui.text(function()
    if f.name == "raw" then return tostring(rawget(f, "name")) end
    return f.name
  end)
end)
"#,
    );
    l.load(&mut e, &mut docs, &p).expect("load");
    let f = file(&mut e, "main.rs");
    let i = docs
        .open(&mut e, "raw", Args::new().with_obj(f), at(400.0, 100.0))
        .expect("open");
    assert_eq!(text(&docs, &mut e, i), "main.rs");
    e.write(Origin::Model, |w| f.update(w, |v| v.name = "raw".into()));
    assert_eq!(text(&docs, &mut e, i), "main.rs", "rawget read the proxy");
    let err = docs.error(&e, first(&docs, i, "text"));
    assert!(
        err.as_deref().is_some_and(|m| m.contains("proxy")),
        "no error in place: {err:?}"
    );
}

#[test]
fn luau_filter_over_10k_raises_and_match_does_not() {
    let (sb, mut e) = engine();
    let mut docs = Documents::new();
    let mut l = lua(&mut e, &mut docs);
    let p = module(
        &sb,
        "big.luau",
        r#"
local ui = require "drgnx.ui"
ui.doc("matched", function(ui, all)
  local s = ui.state { q = "9" }
  local hits = ui.match(all, "name", function() return s.q end)
  ui.text(function() return #hits .. " hits" end)
end)
ui.doc("filtered", function(ui, all)
  local hits = ui.filter(all, function(f) return true end)
  ui.text(function() return #hits .. " hits" end)
end)
"#,
    );
    l.load(&mut e, &mut docs, &p).expect("load");
    let (all, _) = files(&mut e, 12_000);
    let i = docs
        .open(
            &mut e,
            "matched",
            Args::new().with_list(all),
            at(400.0, 100.0),
        )
        .expect("ui.match over 12,000 items");
    // The first read starts the job on the pool (the old, empty result shows meanwhile); settling lands it.
    assert_eq!(text(&docs, &mut e, i), "0 hits");
    e.settle_blocking();
    let want = (0..12_000)
        .filter(|n| format!("file-{n}.rs").contains('9'))
        .count();
    assert_eq!(text(&docs, &mut e, i), format!("{want} hits"));
    let r = docs.open(
        &mut e,
        "filtered",
        Args::new().with_list(all),
        at(400.0, 100.0),
    );
    assert!(
        r.as_ref()
            .is_err_and(|err| err.message().contains("10,000")),
        "ui.filter over 12,000 items: {:?}",
        r.map(|_| ())
    );
}

#[test]
fn reload_keeps_state_by_name() {
    let (sb, mut e) = engine();
    let mut w = win("dark");
    let mut docs = Documents::new();
    let mut l = lua(&mut e, &mut docs);
    let src = |label: &str| {
        format!(
            r#"
local ui = require "drgnx.ui"
ui.doc("query", function(ui)
  local s = ui.state {{ q = "" }}
  ui.input(s, "q", {{ label = "Query" }})
  ui.text(function() return "{label}" .. s.q end)
end)
"#
        )
    };
    let p = module(&sb, "query.luau", &src("q="));
    l.load(&mut e, &mut docs, &p).expect("load");
    let i = docs
        .open(&mut e, "query", Args::new(), at(400.0, 100.0))
        .expect("open");
    frame(&mut docs, &mut e, &mut w, 1.0, &[i]);
    assert!(docs.set_focus(1, first(&docs, i, "input")), "no focus");
    docs.text_input(&mut e, 1, TextEv::Commit("ab".into()));
    assert_eq!(text(&docs, &mut e, i), "ab q=ab");
    module(&sb, "query.luau", &src("Q:"));
    l.load(&mut e, &mut docs, &p).expect("reload");
    assert_eq!(
        text(&docs, &mut e, i),
        "ab Q:ab",
        "the reload lost the state or kept the old text"
    );
}

#[test]
fn a_load_error_keeps_the_old_definition() {
    let (sb, mut e) = engine();
    let mut docs = Documents::new();
    let mut l = lua(&mut e, &mut docs);
    let p = module(
        &sb,
        "doc.luau",
        r#"
local ui = require "drgnx.ui"
ui.doc("doc", function(ui) ui.label("old") end)
"#,
    );
    l.load(&mut e, &mut docs, &p).expect("load");
    let i = docs
        .open(&mut e, "doc", Args::new(), at(400.0, 100.0))
        .expect("open");
    module(
        &sb,
        "doc.luau",
        "local ui = require \"drgnx.ui\"\nui.doc(\"doc\", function(ui) ui.label(",
    );
    assert!(
        l.load(&mut e, &mut docs, &p).is_err(),
        "a syntax error loaded"
    );
    assert_eq!(text(&docs, &mut e, i), "old");
    assert!(
        l.errors().iter().any(|(at, _)| at == &p),
        "the error is not beside its source: {:?}",
        l.errors()
    );
    let j = docs
        .open(&mut e, "doc", Args::new(), at(400.0, 100.0))
        .expect("the old definition opens");
    assert_eq!(text(&docs, &mut e, j), "old");
}

#[test]
fn a_luau_overlay_wins_while_loaded_and_unloading_restores_rust() {
    let (sb, mut e) = engine();
    let mut docs = Documents::new();
    docs.present::<File>();
    docs.register("one", |ui, a| {
        ui.show(a.obj::<File>(0)?);
        Ok(())
    });
    let f = file(&mut e, "main.rs");
    let i = docs
        .open(&mut e, "one", Args::new().with_obj(f), at(400.0, 100.0))
        .expect("open");
    assert_eq!(text(&docs, &mut e, i), "rust main.rs");
    let mut l = lua(&mut e, &mut docs);
    let p = module(
        &sb,
        "overlay.luau",
        r#"
local ui = require "drgnx.ui"
ui.present("File", function(ui, f)
  ui.text(function() return "luau " .. f.name end)
end)
"#,
    );
    l.load(&mut e, &mut docs, &p).expect("load");
    assert_eq!(text(&docs, &mut e, i), "luau main.rs", "the overlay lost");
    l.unload(&mut e, &mut docs, &p);
    assert_eq!(text(&docs, &mut e, i), "rust main.rs", "unloading kept it");
}

#[test]
fn canvas_needs_its_label() {
    let (sb, mut e) = engine();
    let mut docs = Documents::new();
    let mut l = lua(&mut e, &mut docs);
    let p = module(
        &sb,
        "canvas.luau",
        r#"
local ui = require "drgnx.ui"
ui.doc("canvas", function(ui)
  ui.canvas(function(pen) pen.rect(0, 0, 10, 10) end)
end)
ui.doc("labelled", function(ui)
  ui.canvas("Graph", function(pen) pen.rect(0, 0, 10, 10) end)
end)
"#,
    );
    l.load(&mut e, &mut docs, &p).expect("load");
    let r = docs.open(&mut e, "canvas", Args::new(), at(400.0, 100.0));
    assert!(
        r.as_ref().is_err_and(|err| err.message().contains("label")),
        "a canvas without its label: {:?}",
        r.map(|_| ())
    );
    assert!(
        docs.open(&mut e, "labelled", Args::new(), at(400.0, 100.0))
            .is_ok(),
        "a labelled canvas"
    );
}

const SAMPLE: &str = include_str!("../examples/files.luau");

#[test]
fn the_luau_sample_fits_in_25_lines() {
    let lines = SAMPLE.lines().filter(|l| !l.trim().is_empty()).count();
    assert!(lines <= 25, "the sample has {lines} lines");
    for word in ["deps", "memo", "use_", "effect", "signal"] {
        assert!(!SAMPLE.contains(word), "the sample has `{word}`");
    }
    let (sb, mut e) = engine();
    let mut docs = Documents::new();
    let mut l = lua(&mut e, &mut docs);
    let p = module(&sb, "files.luau", SAMPLE);
    l.load(&mut e, &mut docs, &p).expect("load");
    let (all, _) = files(&mut e, 3);
    let i = docs
        .open(
            &mut e,
            "files",
            Args::new().with_list(all),
            at(400.0, 300.0),
        )
        .expect("open");
    let list = first(&docs, i, "list");
    docs.set_window(&mut e, list, 0, 10);
    docs.sync(&mut e);
    e.settle_blocking();
    docs.sync(&mut e);
    let t = text(&docs, &mut e, i);
    assert!(t.starts_with("3 of 3 files"), "{t:?}");
    assert!(t.contains("file-0.rs file-1.rs file-2.rs"), "{t:?}");
}
