//! The Luau binding's conformance against the Rust API (spec §5.2): each §5.3 sample, written once in Rust and once in
//! Luau, builds the same block tree (kinds, texts, modifiers' effects on the layout) and the same accessible names.
//! test-pattern: open each sample in its own Documents on the same objects, run a frame, and compare the projections.

#[path = "samples/models.rs"]
mod models;
#[path = "samples/docs.rs"]
mod samples;

use std::path::Path;
use std::sync::Arc;

use greidi::accesskit::{NodeId, TreeId};
use kvardi::{Lp, Scale};
use models::{Command, File, Message, Segment};
use mynd::lua::{Lua, Trust};
use mynd::{Args, BlockId, Documents, InstanceId, LpRect, Placement, WindowFrame};
use tafl::{Engine, List, Model, Obj, Origin, Splice};

/// An engine on the sandbox's virtual clock.
fn engine() -> (raun::Sandbox, Engine) {
    let sb = raun::Sandbox::new();
    let pool = Arc::new(saman::Executor::new(1).expect("the work pool"));
    let e = Engine::new(pool, Arc::new(sb.clock().clone()));
    (sb, e)
}

/// A collection of ITEMS.
fn list<T: Model>(e: &mut Engine, items: Vec<T>) -> List<T> {
    let l = e.list::<T>();
    e.write(Origin::Model, |w| {
        let items = items.into_iter().map(|v| w.insert(v).model_ref()).collect();
        l.splice(w, Splice::Insert { after: None, items });
    });
    l
}

fn obj<T: Model>(e: &mut Engine, v: T) -> Obj<T> {
    e.write(Origin::Model, |w| w.insert(v))
}

/// Documents with the sample types presented in Rust and exposed to Luau.
fn documents() -> Documents {
    let mut docs = Documents::new();
    docs.present::<File>();
    docs.present::<Message>();
    docs.present::<Command>();
    docs.present::<Segment>();
    docs.expose::<File>();
    docs.expose::<Message>();
    docs.expose::<Command>();
    docs.expose::<Segment>();
    docs
}

/// Block B's subtree, one line a block: its depth, kind, and a leaf's text.
fn shape(docs: &Documents, e: &mut Engine, b: BlockId, depth: usize, out: &mut Vec<String>) {
    let kids = docs.children(b);
    let kind = docs.kind(b).unwrap_or("?");
    if kids.is_empty() {
        out.push(format!(
            "{}{kind} {:?}",
            "  ".repeat(depth),
            docs.text(e, b)
        ));
    } else {
        out.push(format!("{}{kind}", "  ".repeat(depth)));
    }
    for k in kids {
        shape(docs, e, k, depth + 1, out);
    }
}

/// The accessible tree from NODE down: one line a node, its role and name.
fn names(t: &greidi::Tree, node: NodeId, depth: usize, out: &mut Vec<String>) {
    let Some(n) = t.node(TreeId::ROOT, node) else {
        return;
    };
    out.push(format!(
        "{}{:?} {:?}",
        "  ".repeat(depth),
        n.role(),
        n.label()
    ));
    for k in n.children() {
        names(t, *k, depth + 1, out);
    }
}

/// What instance I of DOCS projects after a frame: its block tree, its layout's sizes, and its accessible tree.
fn project(docs: &mut Documents, e: &mut Engine, i: InstanceId) -> (Vec<String>, Vec<String>) {
    let fonts = stafr::Fonts::open(&stafr::FontSettings::default()).expect("the fonts");
    let mut cache = stafr::LineCache::new(4096);
    let mut atlases = glitnir::atlas::Atlases::default();
    let theme = mot::Theme::builtin()
        .into_iter()
        .find(|t| t.name() == "dark")
        .expect("the theme");
    docs.frame(
        WindowFrame {
            engine: e,
            window: 1,
            scale: Scale::default(),
            fonts: &fonts,
            cache: &mut cache,
            atlases: &mut atlases,
            theme: &theme,
        },
        &[i],
    )
    .expect("the frame");
    let root = docs.root(i).expect("the root");
    let mut blocks = Vec::new();
    shape(docs, e, root, 0, &mut blocks);
    for b in all(docs, root) {
        if let Some(p) = docs.placed(b) {
            blocks.push(format!("{:?} {:?}", docs.kind(b), p.rect));
        }
    }
    let mut t = greidi::Tree::detached(1, true);
    docs.meaning(e, &mut t);
    let mut said = Vec::new();
    if let Some(r) = t.root(TreeId::ROOT) {
        names(&t, r, 0, &mut said);
    }
    (blocks, said)
}

fn all(docs: &Documents, b: BlockId) -> Vec<BlockId> {
    let mut out = vec![b];
    for k in docs.children(b) {
        out.extend(all(docs, k));
    }
    out
}

fn place() -> Placement {
    Placement {
        window: 1,
        rect: LpRect::new(Lp(0.0), Lp(0.0), Lp(800.0), Lp(400.0)),
    }
}

/// Sample NAME opened with ARGS (made on each side's engine) in Rust and in Luau: the two projections.
fn both(name: &str, args: impl Fn(&mut Engine) -> Args) -> [(Vec<String>, Vec<String>); 2] {
    let rust = {
        let (_sb, mut e) = engine();
        let mut docs = documents();
        let f = match name {
            "files" => samples::files,
            "message" => samples::message,
            "palette" => samples::palette,
            _ => samples::status_bar,
        };
        docs.register(name, f);
        let a = args(&mut e);
        let i = docs
            .open(&mut e, name, a, place())
            .expect("open the Rust sample");
        project(&mut docs, &mut e, i)
    };
    let luau = {
        let (_sb, mut e) = engine();
        let mut docs = documents();
        let mut l = Lua::new(&mut e, &mut docs, Trust::User).expect("the Luau state");
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/samples")
            .join(format!("{name}.luau"));
        l.load(&mut e, &mut docs, &src)
            .expect("load the Luau sample");
        let a = args(&mut e);
        let i = docs
            .open(&mut e, name, a, place())
            .expect("open the Luau sample");
        project(&mut docs, &mut e, i)
    };
    [rust, luau]
}

/// What makes a sample's arguments on an engine.
type MakeArgs = Box<dyn Fn(&mut Engine) -> Args>;

#[test]
fn mynd_lua_matches_the_rust_api() {
    let file = |n: usize| File {
        name: Arc::from(format!("file-{n}.rs")),
        dir: Arc::from("src"),
    };
    let seg = |t: &str| Segment { text: Arc::from(t) };
    let cases: Vec<(&str, MakeArgs)> = vec![
        (
            "files",
            Box::new(move |e| Args::new().with_list(list(e, (0..5).map(file).collect()))),
        ),
        (
            "message",
            Box::new(|e| {
                Args::new().with_obj(obj(
                    e,
                    Message {
                        author: Arc::from("agent"),
                        time: Arc::from("2 min ago"),
                        body: Arc::from("The build is green."),
                    },
                ))
            }),
        ),
        (
            "palette",
            Box::new(|e| {
                let cmds = ["Open file", "Close tab", "Split right"]
                    .into_iter()
                    .map(|l| Command {
                        label: Arc::from(l),
                    })
                    .collect();
                Args::new().with_list(list(e, cmds))
            }),
        ),
        (
            "status_bar",
            Box::new(move |e| {
                ["main", "hub ready", "Ln 1, Col 1", "Rust", "2 notices"]
                    .into_iter()
                    .fold(Args::new(), |a, t| a.with_obj(obj(e, seg(t))))
            }),
        ),
    ];
    for (name, args) in &cases {
        let [rust, luau] = both(name, args);
        assert!(!rust.0.is_empty(), "{name}: the Rust sample built nothing");
        assert_eq!(rust.0, luau.0, "{name}: the block trees differ");
        assert_eq!(rust.1, luau.1, "{name}: the accessible trees differ");
    }
}
