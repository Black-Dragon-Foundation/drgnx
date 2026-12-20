//! Presentations (`mynd::Present`): an object shows in its type's presentation with its menu, and a later
//! registration of the type replaces the earlier one.
//! test-pattern: register a presentation, open a document that shows one object, read its text and its commands.

use crate::common;

use bod::CommandId;
use common::{File, at, engine, file};
use mynd::{Args, Commands, Documents, Form, Obj, Present, Ui};

impl Present for File {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.row(|ui| {
            ui.icon(|_| mynd::Icon("file"));
            ui.text(move |r| it.name(r).to_string());
        });
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("file.open").add("file.rename");
    }
}

fn one(docs: &mut Documents) {
    docs.register("one", |ui, a| {
        ui.show(a.obj::<File>(0)?);
        Ok(())
    });
}

#[test]
fn show_uses_the_types_presentation_and_its_default_command() {
    let (_sb, mut e) = engine();
    let f = file(&mut e, "main.rs");
    let mut docs = Documents::new();
    docs.present::<File>();
    one(&mut docs);
    let i = docs
        .open(&mut e, "one", Args::new().with_obj(f), at(400.0, 300.0))
        .expect("open");
    let root = docs.root(i);
    assert!(root.is_some(), "the instance has no root");
    let shown = docs.find(root.unwrap(), "show");
    assert_eq!(shown.len(), 1);
    let s = shown[0];
    assert_eq!(docs.text(&mut e, s), "main.rs");
    assert_eq!(docs.object(s), Some(f.erase()));
    assert_eq!(docs.default_command(s), Some(CommandId::from("file.open")));
    assert_eq!(
        docs.menu(s),
        vec![CommandId::from("file.open"), CommandId::from("file.rename")]
    );
    // the presentation's own blocks answer for the object too
    let inner = docs.find(s, "text")[0];
    assert_eq!(
        docs.default_command(inner),
        Some(CommandId::from("file.open"))
    );
}

#[test]
fn a_later_registration_replaces_a_presentation() {
    let (_sb, mut e) = engine();
    let f = file(&mut e, "main.rs");
    let mut docs = Documents::new();
    docs.present::<File>();
    let mut c = Commands::<File>::empty();
    c.default("file.peek");
    docs.present_with::<File>(
        |ui, it, _: Form| {
            ui.text(move |r| format!("[{}]", it.name(r)));
        },
        c,
    );
    one(&mut docs);
    let i = docs
        .open(&mut e, "one", Args::new().with_obj(f), at(400.0, 300.0))
        .expect("open");
    let root = docs.root(i);
    assert!(root.is_some(), "the instance has no root");
    let s = docs.find(root.unwrap(), "show")[0];
    assert_eq!(docs.text(&mut e, s), "[main.rs]");
    assert_eq!(docs.default_command(s), Some(CommandId::from("file.peek")));
    assert_eq!(docs.menu(s), vec![CommandId::from("file.peek")]);
}
