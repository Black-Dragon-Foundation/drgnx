//! Show markup (spec 9.9): a block's markup is the Luau module that defines its document, or inside a `show` the module
//! that presents the shown type; Rust code has none. A Rust presentation is overridden by a Luau stub that loads.
//! test-pattern: the modules are files in the sandbox's HOME; a Luau state loads them; the answers are read from the
//! documents.

mod common;

use std::path::PathBuf;

use bod::CommandId;
use common::{File, at, engine, file};
use mynd::lua::{Lua, Trust};
use mynd::{Args, Commands, Documents, Markup, Obj, Present, Subject, Ui};
use tafl::Engine;

impl Present for File {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| format!("rust {}", it.name(r)));
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("file.open").add("file.rename");
    }
}

const DOCS: &str = r#"
local ui = require "drgnx.ui"
ui.doc("luau_one", function(ui, f)
  ui.show(f)
end)
"#;

fn module(b: &saman::Blocking, sb: &raun::Sandbox, name: &str, src: &str) -> PathBuf {
    let p = sb.home().join(name);
    eitri::replace_file(b, &p, src.as_bytes()).expect("the module's file");
    p
}

fn lua(e: &mut Engine, docs: &mut Documents) -> Lua {
    docs.expose::<File>();
    docs.present::<File>();
    Lua::new(e, docs, Trust::User).expect("the Luau state")
}

#[test]
fn a_luau_document_has_its_module_as_markup_and_rust_has_none() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let f = file(&mut e, "main.rs");
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        docs.register("rust_one", |ui, a| {
            ui.show(a.obj::<File>(0)?);
            Ok(())
        });
        let p = module(b, &sb, "docs.luau", DOCS);
        l.load(b, &mut e, &mut docs, &p).expect("load");
        let luau = docs
            .open(
                &mut e,
                "luau_one",
                Args::new().with_obj(f),
                at(300.0, 100.0),
            )
            .expect("open");
        let rust = docs
            .open(
                &mut e,
                "rust_one",
                Args::new().with_obj(f),
                at(300.0, 100.0),
            )
            .expect("open");
        let root = docs.root(luau).expect("root");
        let col = docs.find(root, "show")[0];
        // the block of a Luau document: the module that defines the document...
        assert_eq!(
            docs.markup_of(root, &[&l]),
            Some(Markup::Luau {
                module: p.clone(),
                subject: Subject::Document("luau_one".into())
            })
        );
        // ...and inside a `show`, the presentation of the type: Rust code here
        assert_eq!(
            docs.markup_of(col, &[&l]),
            Some(Markup::Rust {
                subject: Subject::Type("File".into())
            })
        );
        let root = docs.root(rust).expect("root");
        assert_eq!(
            docs.markup_of(root, &[&l]),
            Some(Markup::Rust {
                subject: Subject::Document("rust_one".into())
            })
        );
        assert_eq!(
            docs.markup_of(root, &[&l])
                .and_then(|m| m.overridable().map(str::to_owned)),
            None,
            "a document is no type: only a type's look is overridden"
        );
        assert_eq!(
            docs.markup_of(col, &[&l])
                .and_then(|m| m.overridable().map(str::to_owned)),
            Some("File".to_owned())
        );
    })
    .unwrap();
}

#[test]
fn override_in_luau_writes_a_stub_that_loads() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let f = file(&mut e, "main.rs");
        let mut docs = Documents::new();
        let mut l = lua(&mut e, &mut docs);
        docs.register("rust_one", |ui, a| {
            ui.show(a.obj::<File>(0)?);
            Ok(())
        });
        let i = docs
            .open(
                &mut e,
                "rust_one",
                Args::new().with_obj(f),
                at(300.0, 100.0),
            )
            .expect("open");
        let root = docs.root(i).expect("root");
        assert_eq!(docs.text(&mut e, root), "rust main.rs");
        let stub = docs.override_stub("File").expect("the stub");
        let p = mynd::override_file(sb.home(), "File");
        assert_eq!(p, sb.home().join("file.luau"));
        eitri::replace_file(b, &p, stub.as_bytes()).expect("the stub's file");
        l.load(b, &mut e, &mut docs, &p)
            .unwrap_or_else(|err| panic!("the stub does not load: {err}\n{stub}"));
        // the Luau look shows the type's text fields, and the type keeps its commands
        assert_eq!(docs.text(&mut e, root), "main.rs src");
        let shown = docs.find(root, "show")[0];
        assert_eq!(
            docs.default_command(shown),
            Some(CommandId::from("file.open"))
        );
        assert_eq!(
            docs.menu(shown),
            vec![CommandId::from("file.open"), CommandId::from("file.rename")]
        );
        // and the module is the markup now
        assert_eq!(
            docs.markup_of(shown, &[&l]),
            Some(Markup::Luau {
                module: p,
                subject: Subject::Type("File".into())
            })
        );
    })
    .unwrap();
}

#[test]
fn a_type_that_is_not_exposed_has_no_stub() {
    let mut docs = Documents::new();
    let err = docs.override_stub("File").expect_err("File is not exposed");
    assert!(err.to_string().contains("not exposed"), "{err}");
    docs.expose::<File>();
    assert!(docs.override_stub("File").is_ok());
}
