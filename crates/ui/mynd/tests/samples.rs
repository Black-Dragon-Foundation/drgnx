//! G8 (Rust): the spec's file list is at most 25 lines of plain Rust (no dependency lists, memos, hooks, effects or
//! signals), and it runs.
//! test-pattern: count the sample's lines, then open it on three files and read its text.

#[path = "../examples/files.rs"]
mod files;

use crate::common;

use std::sync::Arc;

use common::{at, engine};
use mynd::{Args, Documents};
use tafl::{Origin, Splice};

const SAMPLE: &str = include_str!("../examples/files.rs");

#[test]
fn the_rust_sample_fits_in_25_lines() {
    let lines = SAMPLE.lines().filter(|l| !l.trim().is_empty()).count();
    assert!(lines <= 25, "the sample has {lines} lines");
    for word in ["deps", "memo", "use_", "effect", "signal"] {
        assert!(!SAMPLE.contains(word), "the sample has `{word}`");
    }
    files::main();

    let (_sb, mut e) = engine();
    let l = e.list::<files::File>();
    e.write(Origin::Model, |w| {
        let items = ["main.rs", "lib.rs", "ui.rs"]
            .into_iter()
            .map(|n| w.insert(files::File { name: Arc::from(n) }).model_ref())
            .collect();
        l.splice(w, Splice::Insert { after: None, items });
    });
    let mut docs = Documents::new();
    docs.present::<files::File>();
    docs.register("files", files::files);
    let i = docs
        .open(&mut e, "files", Args::new().with_list(l), at(400.0, 300.0))
        .expect("open");
    let root = docs.root(i);
    assert!(root.is_some(), "the instance has no root");
    let root = root.unwrap();
    let list = docs.find(root, "list")[0];
    docs.set_window(&mut e, list, 0, 10);
    docs.sync(&mut e);
    let text = docs.text(&mut e, root);
    assert!(text.starts_with("3 of 3 files"), "{text:?}");
    assert!(text.contains("main.rs lib.rs ui.rs"), "{text:?}");
}
