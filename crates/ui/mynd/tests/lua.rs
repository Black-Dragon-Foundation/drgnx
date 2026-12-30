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
fn module(b: &saman::Blocking, sb: &raun::Sandbox, name: &str, src: &str) -> PathBuf {
    let p = sb.home().join(name);
    eitri::replace_file(b, &p, src.as_bytes()).expect("the module's file");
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

const HOST: &str = r#"
local ui = require "drgnx.ui"
ui.doc("host", function(ui)
  ui.column(function(ui)
    ui.label("head")
    ui.embed("nobody")
  end)
end)
"#;

#[test]
fn a_view_that_is_not_there_shows_why_in_its_place() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(b, &sb, "host.luau", HOST);
        l.load(b, &mut e, &mut docs, &p).expect("load");
        let i = docs
            .open(&mut e, "host", Args::new(), at(400.0, 100.0))
            .expect("open");
        let t = text(&docs, &mut e, i);
        assert!(t.starts_with("head "), "the host's own blocks stay: {t}");
        assert!(
            t.contains("The view `nobody` is not shown: There is no document `nobody` to embed."),
            "no reason in the place of the view: {t}"
        );
    })
    .unwrap();
}

const KEYS: &str = r#"
local ui = require "drgnx.ui"
ui.doc("keys", function(ui)
  ui.row(function(ui)
    ui.text("Page", { style = "display" })
    ui.keycap("Ctrl O")
  end)
end)
"#;

#[test]
fn a_keycap_and_a_page_title_are_forms_of_the_kit() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(b, &sb, "keys.luau", KEYS);
        l.load(b, &mut e, &mut docs, &p).expect("load");
        let i = docs
            .open(&mut e, "keys", Args::new(), at(400.0, 100.0))
            .expect("open");
        assert_eq!(text(&docs, &mut e, i), "Page Ctrl O");
    })
    .unwrap();
}

const CHIP: &str = r#"
local ui = require "drgnx.ui"
ui.doc("chip", function(ui)
  ui.row({ fill = "warn-tint", ring = "current", colour = "warn", round = "r-chip", pad = 6 }, function(ui)
    ui.text("Hub away", { colour = "warn" })
  end)
end)
"#;

/// The rings of THEME's frame of the `chip` document: their colours.
fn chip_rings(theme: &str) -> Vec<u32> {
    let mut rings = Vec::new();
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut w = win(theme);
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(b, &sb, "chip.luau", CHIP);
        l.load(b, &mut e, &mut docs, &p).expect("load");
        let i = docs
            .open(&mut e, "chip", Args::new(), at(400.0, 100.0))
            .expect("open");
        let commits = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        rings = common::content_prims(&commits)
            .into_iter()
            .filter_map(|p| match p {
                glitnir::prim::Prim::Ring { argb, .. } => Some(argb),
                _ => None,
            })
            .collect();
    })
    .unwrap();
    rings
}

#[test]
fn a_ring_of_the_current_colour_is_drawn_only_in_a_theme_that_has_such_rings() {
    let warn = |theme: &str| {
        mot::Theme::builtin()
            .into_iter()
            .find(|t| t.name() == theme)
            .expect("the theme")
            .colour(mot::Token::Warn)
            .to_argb()
    };
    // high contrast: a hairline in the item's own colour (the look's `currentColor`)
    assert!(
        chip_rings("high-contrast").contains(&warn("high-contrast")),
        "no ring in the chip's colour in high contrast"
    );
    // dark and light: the tint is the mark, no ring
    assert!(
        !chip_rings("dark").contains(&warn("dark")),
        "a ring of the chip's colour in the dark theme"
    );
    assert!(
        !chip_rings("light").contains(&warn("light")),
        "a ring of the chip's colour in the light theme"
    );
}

const ROOM: &str = r#"
local ui = require "drgnx.ui"
ui.doc("room", function(ui)
  ui.room({ 100, 200 }, function(ui, room)
    ui.text(function() return "steps " .. room.wide end)
    ui.when(function() return room.wide >= 2 end, function(ui) ui.text("wide") end)
  end, { width = "fill" })
end)
"#;

// Proves: a Luau room has the blocks of the width that it is given, in the first frame.
#[test]
fn a_luau_room_says_how_many_of_its_widths_it_has_reached() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(b, &sb, "room.luau", ROOM);
        l.load(b, &mut e, &mut docs, &p).expect("load");
        for (width, says) in [
            (99.0, "steps 0"),
            (100.0, "steps 1"),
            (240.0, "steps 2 wide"),
        ] {
            let i = docs
                .open(&mut e, "room", Args::new(), at(width, 100.0))
                .expect("open");
            frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            assert_eq!(text(&docs, &mut e, i), says);
            docs.close(&mut e, i);
        }
    })
    .unwrap();
}

const HOST_WITH: &str = r#"
local ui = require "drgnx.ui"
ui.doc("host-with", function(ui, thing)
  ui.column(function(ui)
    ui.label("head")
    ui.embed("wants-a-file", thing)
  end)
end)
"#;

#[test]
fn a_view_gets_the_objects_its_host_gives_and_a_wrong_type_shows_its_error_in_place() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        docs.register("wants-a-file", |ui, a| {
            let f = a.obj::<File>(0)?;
            ui.text(move |r| format!("file {}", f.name(r)));
            Ok(())
        });
        let mut l = lua(&mut e, &mut docs);
        let p = module(b, &sb, "host-with.luau", HOST_WITH);
        l.load(b, &mut e, &mut docs, &p).expect("load");
        // a file: the view shows it
        let f = file(&mut e, "main.rs");
        let i = docs
            .open(
                &mut e,
                "host-with",
                Args::new().with_obj(f),
                at(400.0, 100.0),
            )
            .expect("open");
        assert_eq!(text(&docs, &mut e, i), "head file main.rs");
        // a folder: the view's own error is shown in its place, and the host's blocks stay
        let d = common::folder(&mut e, "src");
        let j = docs
            .open(
                &mut e,
                "host-with",
                Args::new().with_obj(d),
                at(400.0, 100.0),
            )
            .expect("open");
        let t = text(&docs, &mut e, j);
        assert!(t.starts_with("head "), "the host's own blocks stay: {t}");
        assert!(
            t.contains("The view `wants-a-file` is not shown: Argument 0 is not a"),
            "no reason in the place of the view: {t}"
        );
    })
    .unwrap();
}

#[test]
fn a_luau_formula_tracks_reads_through_proxies() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(b, &sb, "name.luau", NAME);
        l.load(b, &mut e, &mut docs, &p).expect("load");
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
    })
    .unwrap();
}

#[test]
fn writing_state_inside_a_formula_raises_in_place() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(
            b,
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
        l.load(b, &mut e, &mut docs, &p).expect("load");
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
    })
    .unwrap();
}

#[test]
fn a_luau_loop_is_stopped_at_8ms_and_shown_in_place() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(
            b,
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
        l.load(b, &mut e, &mut docs, &p).expect("load");
        let f = file(&mut e, "main.rs");
        let i = docs
            .open(&mut e, "loop", Args::new().with_obj(f), at(400.0, 100.0))
            .expect("open");
        assert_eq!(text(&docs, &mut e, i), "main.rs");
        e.write(Origin::Model, |w| f.update(w, |v| v.name = "loop".into()));
        // when the stop comes is `lua::proxy`'s own test: the wall clock here would measure the machine's load
        assert_eq!(text(&docs, &mut e, i), "main.rs", "the old value went");
        let err = docs.error(&e, first(&docs, i, "text"));
        assert!(
            err.as_deref().is_some_and(|m| m.contains("8 ms")),
            "no budget error in place: {err:?}"
        );
        // the next write still propagates
        e.write(Origin::Model, |w| f.update(w, |v| v.name = "ok.rs".into()));
        assert_eq!(text(&docs, &mut e, i), "ok.rs");
    })
    .unwrap();
}

#[test]
fn luau_rawget_on_a_proxy_raises_in_place() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(
            b,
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
        l.load(b, &mut e, &mut docs, &p).expect("load");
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
    })
    .unwrap();
}

#[test]
fn luau_filter_over_10k_raises_and_match_does_not() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(
            b,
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
        l.load(b, &mut e, &mut docs, &p).expect("load");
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
    })
    .unwrap();
}

#[test]
fn reload_keeps_state_by_name() {
    saman::entry(|b| {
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
        let p = module(b, &sb, "query.luau", &src("q="));
        l.load(b, &mut e, &mut docs, &p).expect("load");
        let i = docs
            .open(&mut e, "query", Args::new(), at(400.0, 100.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(docs.set_focus(1, first(&docs, i, "input")), "no focus");
        docs.text_input(b, &mut e, 1, TextEv::Commit("ab".into()));
        assert_eq!(text(&docs, &mut e, i), "ab q=ab");
        module(b, &sb, "query.luau", &src("Q:"));
        l.load(b, &mut e, &mut docs, &p).expect("reload");
        assert_eq!(
            text(&docs, &mut e, i),
            "ab Q:ab",
            "the reload lost the state or kept the old text"
        );
    })
    .unwrap();
}

#[test]
fn a_load_error_keeps_the_old_definition() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(
            b,
            &sb,
            "doc.luau",
            r#"
local ui = require "drgnx.ui"
ui.doc("doc", function(ui) ui.label("old") end)
"#,
        );
        l.load(b, &mut e, &mut docs, &p).expect("load");
        let i = docs
            .open(&mut e, "doc", Args::new(), at(400.0, 100.0))
            .expect("open");
        module(
            b,
            &sb,
            "doc.luau",
            "local ui = require \"drgnx.ui\"\nui.doc(\"doc\", function(ui) ui.label(",
        );
        assert!(
            l.load(b, &mut e, &mut docs, &p).is_err(),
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
    })
    .unwrap();
}

/// A module a program ships inside itself loads by its name, with no file: its document opens, and a reload of the
/// name changes it.
#[test]
fn a_module_loads_from_a_named_source() {
    let (_sb, mut e) = engine();
    let mut docs = Documents::new();
    let mut l = lua(&mut e, &mut docs);
    let name = std::path::Path::new("chrome/part.luau");
    let src = |word: &str| {
        format!(
            "local ui = require \"drgnx.ui\"\nui.doc(\"part\", function(ui) ui.label(\"{word}\") end)"
        )
    };
    l.load_source(&mut e, &mut docs, name, &src("one"))
        .expect("load");
    let i = docs
        .open(&mut e, "part", Args::new(), at(400.0, 100.0))
        .expect("open");
    assert_eq!(text(&docs, &mut e, i), "one");
    l.load_source(&mut e, &mut docs, name, &src("two"))
        .expect("reload");
    assert_eq!(text(&docs, &mut e, i), "two", "the reload did not rebuild");
    assert!(l.errors().is_empty(), "{:?}", l.errors());
}

/// A watch over a folder above the one that matters (it is not made yet) says what is on the way to it and what is inside
/// it, never another entry of the folder above: an idle editor wakes for none of them.
#[test]
fn a_watch_over_a_folder_above_says_only_the_way_to_the_folder() {
    use std::io::Read;
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let above = sb.home().to_path_buf();
        let only = above.join("config").join("chrome");
        let mut w = l
            .watch_dirs(b, std::slice::from_ref(&above), Some(&only))
            .expect("the watch");
        // the other entry is made first and the events come in order: a watch that does not filter says it first
        eitri::replace_file(b, &above.join("unrelated.txt"), b"x").expect("the other entry");
        eitri::fs::create_dir_all(b, &only).expect("the folders");
        let mut s =
            std::os::unix::net::UnixStream::from(w.fd().try_clone_to_owned().expect("the fd"));
        s.set_nonblocking(false).expect("blocking");
        // a watch that never says fails the test in seconds
        s.set_read_timeout(Some(Duration::from_secs(10)))
            .expect("the bound");
        s.read_exact(&mut [0u8; 1])
            .expect("the watch said nothing in 10 s");
        let said = w.changed();
        assert!(
            said.contains(&above.join("config")),
            "the way to the folder is not told: {said:?}"
        );
        assert!(
            !said.contains(&above.join("unrelated.txt")),
            "another entry of the folder above is told: {said:?}"
        );
    })
    .unwrap();
}

/// A named source that does not load keeps the old one and the error is kept beside its name.
#[test]
fn a_broken_named_source_keeps_the_old_one() {
    let (_sb, mut e) = engine();
    let mut docs = Documents::new();
    let mut l = lua(&mut e, &mut docs);
    let name = std::path::Path::new("chrome/part.luau");
    l.load_source(
        &mut e,
        &mut docs,
        name,
        "local ui = require \"drgnx.ui\"\nui.doc(\"part\", function(ui) ui.label(\"good\") end)",
    )
    .expect("load");
    let i = docs
        .open(&mut e, "part", Args::new(), at(400.0, 100.0))
        .expect("open");
    let broken = l.load_source(&mut e, &mut docs, name, "ui.doc(");
    assert!(broken.is_err(), "a broken source loaded");
    assert_eq!(text(&docs, &mut e, i), "good");
    assert!(
        l.errors().iter().any(|(at, _)| at == name),
        "the error is not beside its name: {:?}",
        l.errors()
    );
}

#[test]
fn a_luau_overlay_wins_while_loaded_and_unloading_restores_rust() {
    saman::entry(|b| {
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
            b,
            &sb,
            "overlay.luau",
            r#"
local ui = require "drgnx.ui"
ui.present("File", function(ui, f)
  ui.text(function() return "luau " .. f.name end)
end)
"#,
        );
        l.load(b, &mut e, &mut docs, &p).expect("load");
        assert_eq!(text(&docs, &mut e, i), "luau main.rs", "the overlay lost");
        l.unload(&mut e, &mut docs, &p);
        assert_eq!(text(&docs, &mut e, i), "rust main.rs", "unloading kept it");
    })
    .unwrap();
}

#[test]
fn canvas_needs_its_label() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(
            b,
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
        l.load(b, &mut e, &mut docs, &p).expect("load");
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
    })
    .unwrap();
}

#[test]
fn a_luau_shared_state_is_one_for_every_instance() {
    saman::entry(|b2| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(
            b2,
            &sb,
            "shared.luau",
            r#"
local ui = require "drgnx.ui"
ui.doc("shared", function(ui)
  local s = ui.shared { q = "" }
  ui.input(s, "q", { hint = "Filter" })
  ui.text(function() return "q=" .. s.q end)
end)
"#,
        );
        l.load(b2, &mut e, &mut docs, &p).expect("load");
        let a = docs
            .open(&mut e, "shared", Args::new(), at(400.0, 100.0))
            .expect("open the first");
        let b = docs
            .open(&mut e, "shared", Args::new(), at(400.0, 100.0))
            .expect("open the second");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[a, b]);
        assert!(docs.set_focus(1, first(&docs, a, "input")));
        docs.text_input(b2, &mut e, 1, TextEv::Commit("rs".into()));
        assert!(
            text(&docs, &mut e, b).contains("q=rs"),
            "the other instance has its own state: {:?}",
            text(&docs, &mut e, b)
        );
    })
    .unwrap();
}

#[test]
fn luau_buttons_run_their_commands_and_are_named() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.command::<File>("file.touch", |wr, f| {
            f.update(wr, |v| v.dir = "touched".into());
            Ok(())
        });
        let mut l = lua(&mut e, &mut docs);
        let p = module(
            b,
            &sb,
            "tools.luau",
            r#"
local ui = require "drgnx.ui"
ui.doc("tools", function(ui, f)
  ui.row(function(ui)
    ui.button("file.touch", f)
    ui.icon_button("x", "Close", "file.close")
  end)
end)
"#,
        );
        l.load(b, &mut e, &mut docs, &p).expect("load");
        let f = file(&mut e, "main.rs");
        let i = docs
            .open(&mut e, "tools", Args::new().with_obj(f), at(400.0, 100.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let root = docs.root(i).expect("the root");
        let buttons = docs.find(root, "button");
        assert_eq!(buttons.len(), 2, "the buttons were not built");
        assert!(
            docs.unnamed_controls(&mut e, i).is_empty(),
            "a button has no name"
        );
        let r = docs.placed(buttons[0]).expect("the button's place").rect;
        let p = (
            kvardi::Lp(r.x.0 + r.w.0 / 2.0),
            kvardi::Lp(r.y.0 + r.h.0 / 2.0),
        );
        let button = mynd::Button::Primary;
        docs.pointer(
            &mut e,
            mynd::PointerEv::Down {
                window: 1,
                at: p,
                button,
            },
        );
        docs.pointer(
            &mut e,
            mynd::PointerEv::Up {
                window: 1,
                at: p,
                button,
            },
        );
        let dir = e.write(Origin::Model, |wr| {
            let mut d = String::new();
            f.update(wr, |v| d = v.dir.to_string());
            d
        });
        assert_eq!(
            dir, "touched",
            "the button did not run its command on its object"
        );
    })
    .unwrap();
}

/// A formula that touches 600 objects one after the other leaves no slot behind for the ones no proxy names: the
/// slots stay flat as the proxies come and go (a sweep after a full collection), and a sweep asked for leaves the one
/// list the document holds.
#[test]
fn touched_objects_do_not_pile_up_in_the_state() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(
            b,
            &sb,
            "touch.luau",
            r#"
local ui = require "drgnx.ui"
ui.doc("touch", function(ui, all)
  ui.text(function()
    local n = 0
    for i = 1, #all do n = n + #all[i].name end
    return tostring(n)
  end)
end)
"#,
        );
        l.load(b, &mut e, &mut docs, &p).expect("load");
        // 600 touches: more than two sweeps' worth, and few enough to run inside the formula's 8 ms of Luau
        let (all, _) = files(&mut e, 600);
        let i = docs
            .open(
                &mut e,
                "touch",
                Args::new().with_list(all),
                at(400.0, 100.0),
            )
            .expect("open");
        let want: usize = (0..600).map(|n| format!("file-{n}.rs").len()).sum();
        assert_eq!(text(&docs, &mut e, i), want.to_string());
        assert!(
            l.live_handles() < 400,
            "{} slots after 600 touches",
            l.live_handles()
        );
        l.sweep_handles().expect("the sweep");
        assert!(
            l.live_handles() <= 4,
            "{} slots after a sweep: the objects' proxies are gone",
            l.live_handles()
        );
    })
    .unwrap();
}

/// A view of 20 rows over a list of 10,000 items reads 20 rows: the formula's sources are a few cells, not thousands,
/// and a change to an item no row shows runs nothing again.
#[test]
fn a_view_of_20_rows_reads_20_rows() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(
            b,
            &sb,
            "page.luau",
            r#"
local ui = require "drgnx.ui"
ui.doc("page", function(ui, all)
  ui.text(function()
    local out = {}
    for i = 1, 20 do out[#out + 1] = all[i].name end
    return table.concat(out, ",")
  end)
end)
"#,
        );
        l.load(b, &mut e, &mut docs, &p).expect("load");
        let (all, items) = files(&mut e, 10_000);
        let before = e.stats();
        let i = docs
            .open(&mut e, "page", Args::new().with_list(all), at(400.0, 100.0))
            .expect("open");
        let want: Vec<String> = (0..20).map(|n| format!("file-{n}.rs")).collect();
        assert_eq!(text(&docs, &mut e, i), want.join(","));
        let after = e.stats();
        assert!(
            after.edges - before.edges <= 60,
            "{} sources for 20 rows",
            after.edges - before.edges
        );
        assert!(
            after.item_visits - before.item_visits <= 100,
            "{} items visited for 20 rows",
            after.item_visits - before.item_visits
        );
        let runs = e.stats().runs;
        e.write(Origin::Model, |w| {
            items[5_000].update(w, |v| v.name = "far.rs".into())
        });
        assert_eq!(text(&docs, &mut e, i), want.join(","));
        assert_eq!(
            e.stats().runs,
            runs,
            "a change to a row nobody shows ran the view"
        );
    })
    .unwrap();
}

const SAMPLE: &str = include_str!("../examples/files.luau");

#[test]
fn the_luau_sample_fits_in_25_lines() {
    saman::entry(|b| {
        let lines = SAMPLE.lines().filter(|l| !l.trim().is_empty()).count();
        assert!(lines <= 25, "the sample has {lines} lines");
        for word in ["deps", "memo", "use_", "effect", "signal"] {
            assert!(!SAMPLE.contains(word), "the sample has `{word}`");
        }
        let (sb, mut e) = engine();
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        let p = module(b, &sb, "files.luau", SAMPLE);
        l.load(b, &mut e, &mut docs, &p).expect("load");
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
    })
    .unwrap();
}
