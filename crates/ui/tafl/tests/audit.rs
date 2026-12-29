//! The sources of a cell (`Engine::sources`, what `ui.why` reads): what a formula read the last time it ran, by kind, and
//! for a model object the names of the fields.
//! test-pattern: an engine on the sandbox's clock; a formula over a state, an object and another formula; the answers are
//! read after a pull.

use crate::common;
use std::sync::Arc;

use tafl::{CellKind, Origin, Stage};

tafl::model! {
    pub struct File { pub name: Arc<str>, pub dir: Arc<str>, pub size: u64 }
}

#[test]
fn sources_name_the_cells_and_the_fields_a_formula_read() {
    let (_sb, mut e) = common::engine();
    let s = e.slab(common::key("files", &[]));
    let f = e.write(Origin::Model, |w| {
        w.insert(File {
            name: "main.rs".into(),
            dir: "src".into(),
            size: 10,
        })
    });
    let flag = e.state(s, true);
    let name = e.formula(s, Stage::Items, move |r| f.name(r));
    let label = e.formula(s, Stage::Items, move |r| {
        if flag.get(r) {
            format!("{} ({})", name.get(r), f.size(r))
        } else {
            String::new()
        }
    });
    assert_eq!(e.pull(label), "main.rs (10)");
    let up = e.sources(label.id());
    let kinds: Vec<CellKind> = up.iter().map(|u| u.kind).collect();
    assert_eq!(
        kinds,
        vec![CellKind::State, CellKind::Formula, CellKind::Object("File")],
        "the sources, in the order they were read: {up:?}"
    );
    assert_eq!(up[2].fields, vec!["size"], "only the field it read");
    assert_eq!(e.sources(name.id())[0].fields, vec!["name"]);
    assert!(e.sources(flag.id()).is_empty(), "a state reads nothing");
}

#[test]
fn a_branch_not_taken_is_no_source() {
    let (_sb, mut e) = common::engine();
    let s = e.slab(common::key("files", &[]));
    let f = e.write(Origin::Model, |w| {
        w.insert(File {
            name: "main.rs".into(),
            dir: "src".into(),
            size: 10,
        })
    });
    let flag = e.state(s, false);
    let label = e.formula(s, Stage::Items, move |r| {
        if flag.get(r) {
            f.name(r).to_string()
        } else {
            String::new()
        }
    });
    assert_eq!(e.pull(label), "");
    assert_eq!(e.sources(label.id()).len(), 1, "only the flag was read");
    e.write(Origin::User, |w| flag.set(w, true));
    assert_eq!(e.pull(label), "main.rs");
    let up = e.sources(label.id());
    assert_eq!(up.len(), 2);
    assert_eq!(up[1].fields, vec!["name"]);
}
