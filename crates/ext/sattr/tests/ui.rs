//! The `ui` interface behind the editor: an extension declares a model type, makes an object and patches it. A script's
//! patch is applied at once; a component's waits for the next frame; both are checked against the declared type first.
//! The fixture world with a variant and a resource, in both hosts, is `variants.rs`; here the editor's own rules run
//! through the generated `Api` trait.
//! test-pattern: call the generated `Api` of the real editor as each host would, over a UI that records what it was told.

use std::sync::{Arc, Mutex};

use bod::Origin;
use sattr::editor::{Editor, UiSurface};
use sattr::generated::drgnx_api_v0_2_0::types::{Error, ErrorKind};
use sattr::generated::drgnx_api_v0_2_0::ui::{
    Api, FieldDef, FieldKind, FieldSet, ModelOp, PlacementIntent, Value,
};
use sattr::{Caller, HostKind};

/// What the UI was told, in order.
type Told = Arc<Mutex<Vec<String>>>;

struct Recorder(Told);

impl UiSurface for Recorder {
    fn register_type(&mut self, name: &str, fields: &[FieldDef]) -> Result<(), Error> {
        saman::lock(&self.0).push(format!("type {name} {}", fields.len()));
        Ok(())
    }
    fn make(&mut self, name: &str) -> Result<u64, Error> {
        saman::lock(&self.0).push(format!("make {name}"));
        Ok(40)
    }
    fn patch(&mut self, id: u64, ops: &[ModelOp]) -> Result<(), Error> {
        saman::lock(&self.0).push(format!("patch {id} {}", ops.len()));
        Ok(())
    }
    fn forget(&mut self, id: u64) {
        saman::lock(&self.0).push(format!("forget {id}"));
    }
    fn show(&mut self, document: &str, _: &[Value], _: PlacementIntent) -> Result<u64, Error> {
        saman::lock(&self.0).push(format!("show {document}"));
        Ok(1)
    }
    fn read(&mut self, _: u64, _: u32, _: u32) -> Result<String, Error> {
        Ok(String::new())
    }
}

fn caller(extension: &str, host: HostKind) -> Caller {
    Caller {
        extension: extension.to_string(),
        origin: Origin::Extension(extension.to_string()),
        host,
        place: None,
        call: 0,
        via: Vec::new(),
    }
}

/// An editor with the type `todo` (text `title`, flag `done`) declared by extension `tasks`, and what its UI is told.
fn setup() -> (Editor, Told) {
    let ex = Arc::new(saman::Executor::new(1).expect("a pool"));
    let mut editor = Editor::new(ex, None);
    let told = Told::default();
    editor.set_ui(Box::new(Recorder(Arc::clone(&told))));
    let c = caller("tasks", HostKind::Luau);
    editor
        .register_type(
            &c,
            "todo".to_string(),
            vec![
                FieldDef {
                    name: "title".to_string(),
                    kind: FieldKind::String,
                },
                FieldDef {
                    name: "done".to_string(),
                    kind: FieldKind::Bool,
                },
            ],
        )
        .expect("registers");
    (editor, told)
}

fn set_title(v: &str) -> Vec<ModelOp> {
    vec![ModelOp::Set(FieldSet {
        name: "title".to_string(),
        value: Value::Text(v.to_string()),
    })]
}

#[test]
fn the_wit_has_no_row_type() {
    use wit_parser::{Resolve, UnresolvedPackageGroup};
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../mal");
    let group = UnresolvedPackageGroup::parse_dir(&dir).expect("the WIT parses");
    let mut r = Resolve::new();
    r.push_group(group).expect("the WIT resolves");
    let names: Vec<String> = r.types.iter().filter_map(|(_, t)| t.name.clone()).collect();
    assert!(
        names.iter().any(|n| n == "model-op"),
        "the ui types are here: {names:?}"
    );
    // a list on screen is a document over models: no type of the API is a row, a cell or an item of a list
    for bad in ["row", "cell", "item", "row-set", "list-row"] {
        assert!(
            !names.iter().any(|n| n == bad),
            "the API has a `{bad}` type: {names:?}"
        );
    }
}

#[test]
fn a_luau_patch_applies_at_once() {
    let (mut e, told) = setup();
    let c = caller("tasks", HostKind::Luau);
    let rep = e.model_new(&c, "todo".to_string());
    e.model_patch(&c, rep, set_title("write"))
        .expect("a valid patch");
    assert_eq!(
        *saman::lock(&told),
        vec!["type tasks.todo 2", "make tasks.todo", "patch 40 1"],
        "the script's patch reached the UI in the call"
    );
}

#[test]
fn a_wasm_patch_applies_at_the_next_frame() {
    let (mut e, told) = setup();
    let c = caller("tasks", HostKind::Wasm);
    let rep = e.model_new(&c, "todo".to_string());
    e.model_patch(&c, rep, set_title("write"))
        .expect("a valid patch");
    assert_eq!(
        *saman::lock(&told),
        vec!["type tasks.todo 2", "make tasks.todo"],
        "the component's patch waits"
    );
    assert!(e.apply_queued_patches().is_empty());
    assert_eq!(
        saman::lock(&told).last().map(String::as_str),
        Some("patch 40 1")
    );
    assert!(e.apply_queued_patches().is_empty(), "a patch applies once");
    assert_eq!(saman::lock(&told).len(), 3);
}

#[test]
fn a_patch_is_checked_against_the_declared_type_and_the_owner() {
    let (mut e, told) = setup();
    let c = caller("tasks", HostKind::Luau);
    let rep = e.model_new(&c, "todo".to_string());
    let no_field = vec![ModelOp::Set(FieldSet {
        name: "owner".to_string(),
        value: Value::Text("me".to_string()),
    })];
    let wrong_kind = vec![ModelOp::Set(FieldSet {
        name: "done".to_string(),
        value: Value::Number(1.0),
    })];
    for ops in [no_field, wrong_kind] {
        let e = e.model_patch(&c, rep, ops).expect_err("refused");
        assert_eq!(e.kind, ErrorKind::Invalid);
    }
    // another extension's handle is not theirs to patch, and a type of another extension is not theirs to make
    let other = caller("notes", HostKind::Luau);
    assert_eq!(
        e.model_patch(&other, rep, set_title("x"))
            .expect_err("not theirs")
            .kind,
        ErrorKind::NotFound
    );
    let stray = e.model_new(&other, "todo".to_string());
    assert_eq!(
        e.model_patch(&other, stray, set_title("x"))
            .expect_err("no such type")
            .kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        saman::lock(&told).len(),
        2,
        "nothing refused reached the UI: {:?}",
        saman::lock(&told)
    );
    e.model_dropped(&c, rep);
    assert_eq!(
        saman::lock(&told).last().map(String::as_str),
        Some("forget 40")
    );
}
