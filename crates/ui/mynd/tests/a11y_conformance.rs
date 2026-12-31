//! The accessibility standard's conformance (docs/develop/standards/accessibility.md): every control has a name, the
//! meaning costs nothing while no assistive technology listens, and a list row carries its place in the whole set.
//! test-pattern: build documents, run a frame, build the meaning into a detached `greidi::Tree` and read its nodes.

#[path = "../examples/files.rs"]
mod files;

mod common;

use std::cell::Cell;
use std::rc::Rc;

use common::{File, at, engine, files as many, frame, win};
use mynd::{Args, BlockId, Commands, Documents, Icon, Obj, Present, Ui};
use tafl::Origin;

impl Present for File {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| it.name(r).to_string());
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("file.open");
    }
}

#[test]
fn a_control_without_a_name_fails_the_check() {
    let (_sb, mut e) = engine();
    let bad = Rc::new(Cell::new(None::<BlockId>));
    let out = bad.clone();
    let mut docs = Documents::new();
    docs.register("bar", move |ui, _| {
        ui.icon_button(Icon("x"), "Close", "view.close");
        out.set(Some(ui.icon_button(Icon("gear"), "", "settings.open").id()));
        let q = ui.state("q", String::new());
        ui.input(q).hint("Filter");
        Ok(())
    });
    let i = docs
        .open(&mut e, "bar", Args::new(), at(400.0, 40.0))
        .expect("open");
    let b = bad.get().expect("the unnamed button");
    let key = docs.key_of(b);
    assert!(key.is_some(), "the button has no key");
    assert_eq!(docs.unnamed_controls(&mut e, i), vec![key.unwrap()]);
}

#[test]
fn every_builtin_document_names_its_controls() {
    // the Rust documents the editor ships (so far the spec's file list), each built in a harness
    files::main();
    let (_sb, mut e) = engine();
    let mut docs = Documents::new();
    docs.present::<files::File>();
    docs.register("files", files::files);
    let l = e.list::<files::File>();
    let i = docs
        .open(&mut e, "files", Args::new().with_list(l), at(400.0, 300.0))
        .expect("open");
    let root = docs.root(i);
    assert!(root.is_some(), "the instance has no root");
    assert_eq!(
        docs.find(root.unwrap(), "input").len(),
        1,
        "the sample was not built"
    );
    assert_eq!(docs.unnamed_controls(&mut e, i), vec![]);
}

/// A list of N files in a pane, row THIRD (index 2) focused; the list block.
fn focused_row(
    docs: &mut Documents,
    e: &mut tafl::Engine,
    n: usize,
) -> (mynd::InstanceId, BlockId, Vec<Obj<File>>) {
    let (l, objs) = many(e, n);
    let list = Rc::new(Cell::new(None::<BlockId>));
    let out = list.clone();
    docs.present::<File>();
    docs.register("list", move |ui, a| {
        let l = a.list::<File>(0)?;
        out.set(Some(
            ui.list(l, |ui, f| {
                ui.show(f);
            })
            .label("Files")
            .id(),
        ));
        Ok(())
    });
    let i = docs
        .open(e, "list", Args::new().with_list(l), at(400.0, 600.0))
        .expect("open");
    (i, list.get().expect("the list"), objs)
}

#[test]
fn meaning_costs_nothing_without_an_assistive_technology() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (i, _, objs) = focused_row(&mut docs, &mut e, 120);
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let mut quiet = greidi::Tree::detached(1, false);
        for k in 0..100 {
            e.write(Origin::User, |wr| {
                objs[0].update(wr, |f| f.name = format!("file-{k}.rs").into());
            });
            frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            docs.meaning(&mut e, &mut quiet);
        }
        assert_eq!(
            docs.meaning_runs(),
            0,
            "the meaning ran with no assistive technology"
        );
        assert!(quiet.is_empty());
        let mut heard = greidi::Tree::detached(1, true);
        docs.meaning(&mut e, &mut heard);
        assert!(docs.meaning_runs() > 0, "an active tree got no meaning");
        assert!(!heard.is_empty());
    })
    .unwrap();
}

#[test]
fn the_focused_row_carries_its_name_and_its_place_in_the_set() {
    saman::entry(|b| {
        // what Orca reads for the focused File row: "file-2.rs, 3 of 120" (the AT-SPI row of Task 7b reads it in the GUI image)
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (i, list, objs) = focused_row(&mut docs, &mut e, 120);
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(docs.set_focus(1, list), "the list takes no focus");
        docs.select(list, objs[2].key());
        let mut t = greidi::Tree::detached(1, true);
        docs.meaning(&mut e, &mut t);
        let n = t.focused_node();
        assert!(n.is_some(), "no node has the focus");
        let n = n.unwrap();
        assert_eq!(n.label(), Some("file-2.rs"));
        assert_eq!((n.position_in_set(), n.size_of_set()), (Some(3), Some(120)));
    })
    .unwrap();
}

#[test]
fn a_drop_down_and_a_number_say_name_value_and_refusal() {
    use greidi::accesskit::Role;
    use lykill::{KeyCode, KeyEvent, Named};
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("values", |ui, _| {
            ui.drop_down(
                "Theme",
                &[("dark", "Dark")],
                |_| "dark".to_owned(),
                "a.theme",
                None,
            );
            let bounds = mynd::Bounds {
                min: Some(1.0),
                max: Some(8.0),
                whole: true,
            };
            ui.number_field("Tab size", |_| 4.0, bounds, "columns", "a.size", None);
            Ok(())
        });
        let i = docs
            .open(&mut e, "values", Args::new(), at(600.0, 400.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(docs.unnamed_controls(&mut e, i), vec![]);
        let focused = |docs: &mut Documents, e: &mut tafl::Engine| {
            let mut t = greidi::Tree::detached(1, true);
            docs.meaning(e, &mut t);
            let n = t.focused_node().expect("a node has the focus");
            (n.role(), n.label().unwrap_or_default().to_owned())
        };
        docs.walk_focus(1, false);
        assert_eq!(
            focused(&mut docs, &mut e),
            (Role::ComboBox, "Theme: Dark".to_owned())
        );
        docs.walk_focus(1, false);
        assert_eq!(focused(&mut docs, &mut e).1, "Tab size");
        let field = docs.focused(1).expect("the field");
        assert!(docs.field_select_all(&e, field));
        docs.text_input(b, &mut e, 1, mynd::TextEv::Commit("99".to_owned()));
        docs.key(b, &mut e, 1, KeyEvent::plain(KeyCode::Named(Named::Enter)));
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let said = docs.boxes(docs.root(i).expect("a root"));
        assert!(
            said.iter()
                .any(|x| x.text == "Type a whole number from 1 to 8."),
            "{said:?}"
        );
    })
    .unwrap();
}

#[test]
fn an_item_is_called_what_its_row_says() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let (l, objs) = many(&mut e, 5);
        let list = Rc::new(Cell::new(None::<BlockId>));
        let out = list.clone();
        docs.register("list", move |ui, a| {
            let l = a.list::<File>(0)?;
            let rows = ui.list(l, |ui, f| {
                ui.label("Today");
                ui.item_row(
                    move |r| format!("The file {}", f.name(r)),
                    |ui| {
                        ui.label("a row");
                    },
                );
            });
            out.set(Some(rows.id()));
            Ok(())
        });
        let i = docs
            .open(&mut e, "list", Args::new().with_list(l), at(400.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let list = list.get().expect("the list");
        assert!(docs.set_focus(1, list), "the list takes no focus");
        docs.select(list, objs[1].key());
        let mut t = greidi::Tree::detached(1, true);
        docs.meaning(&mut e, &mut t);
        let n = t.focused_node().expect("no node has the focus");
        assert_eq!(n.label(), Some("The file file-1.rs"));
        assert_eq!((n.position_in_set(), n.size_of_set()), (Some(2), Some(5)));
    })
    .unwrap();
}
