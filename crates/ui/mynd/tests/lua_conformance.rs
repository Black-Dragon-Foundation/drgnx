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
use models::{Command, File, Hunk, Mark, Message, Segment};
use mynd::lua::{Lua, Trust};
use mynd::view::{TextPos, ViewModel};
use mynd::{Args, BlockId, Documents, InstanceId, LpRect, Placement, WindowFrame};
use tafl::{Engine, List, Model, Obj, Origin, Splice};
use vefr::Bias;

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
    docs.expose::<ViewModel>();
    docs.expose_pairs::<Hunk>();
    docs.expose_ranged::<Mark>();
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
fn project(
    b2: &saman::Blocking,
    docs: &mut Documents,
    e: &mut Engine,
    i: InstanceId,
) -> (Vec<String>, Vec<String>) {
    let fonts = stafr::Fonts::open(&stafr::FontSettings::default()).expect("the fonts");
    let mut cache = stafr::LineCache::new(4096);
    let mut atlases = glitnir::atlas::Atlases::default();
    let theme = mot::Theme::builtin()
        .into_iter()
        .find(|t| t.name() == "dark")
        .expect("the theme");
    docs.frame(
        b2,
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

/// Sample NAME opened with ARGS (made on each side's engine and documents, files in the sandbox's HOME) in Rust and in
/// Luau: the two projections.
fn both(b: &saman::Blocking, name: &str, args: &MakeArgs) -> [(Vec<String>, Vec<String>); 2] {
    let rust = {
        let (sb, mut e) = engine();
        let mut docs = documents();
        let f = match name {
            "files" => samples::files,
            "message" => samples::message,
            "palette" => samples::palette,
            "diff" => samples::diff,
            _ => samples::status_bar,
        };
        docs.register(name, f);
        let a = args(b, &mut e, &mut docs, sb.home());
        let i = docs
            .open(&mut e, name, a, place())
            .expect("open the Rust sample");
        project(b, &mut docs, &mut e, i)
    };
    let luau = {
        let (sb, mut e) = engine();
        let mut docs = documents();
        let mut l = Lua::new(&mut e, &mut docs, Trust::User).expect("the Luau state");
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/samples")
            .join(format!("{name}.luau"));
        l.load(b, &mut e, &mut docs, &src)
            .expect("load the Luau sample");
        let a = args(b, &mut e, &mut docs, sb.home());
        let i = docs
            .open(&mut e, name, a, place())
            .expect("open the Luau sample");
        project(b, &mut docs, &mut e, i)
    };
    [rust, luau]
}

/// What makes a sample's arguments on an engine and its documents, with files under a folder.
type MakeArgs = Box<dyn Fn(&saman::Blocking, &mut Engine, &mut Documents, &Path) -> Args>;

/// The diff sample's arguments: two views of two files, the hunks, and a removed, an added and a commented range.
fn diff_args(b2: &saman::Blocking, e: &mut Engine, docs: &mut Documents, home: &Path) -> Args {
    let mut view = |name: &str, text: &str| {
        let p = home.join(name);
        eitri::replace_file(b2, &p, text.as_bytes()).expect("the file");
        let d = skjal::Document::open_file(b2, &p, false).expect("the document");
        let id = docs.open_text(d);
        (id, docs.open_view(e, id).expect("the view"))
    };
    let (old_doc, old) = view("old.rs", "fn a() {}\nfn b() {}\n");
    let (new_doc, new) = view("new.rs", "fn a() {}\nfn c() {}\nfn b() {}\n");
    let mark = |docs: &Documents, d, from, to| {
        docs.text_doc(d, |doc| {
            let b = doc.buffer();
            Mark {
                from: TextPos(b.anchor(from, Bias::Right)),
                to: TextPos(b.anchor(to, Bias::Left)),
            }
        })
        .expect("the document")
    };
    let removed = vec![mark(docs, old_doc, 10, 19)];
    let (added, comments) = (
        vec![mark(docs, new_doc, 10, 19)],
        vec![mark(docs, new_doc, 0, 4)],
    );
    let hunks = vec![
        Hunk { old: 0.0, new: 0.0 },
        Hunk {
            old: 20.0,
            new: 40.0,
        },
    ];
    Args::new()
        .with_obj(old)
        .with_obj(new)
        .with_list(list(e, hunks))
        .with_list(list(e, removed))
        .with_list(list(e, added))
        .with_list(list(e, comments))
}

#[test]
fn mynd_lua_matches_the_rust_api() {
    saman::entry(|b| {
        let file = |n: usize| File {
            name: Arc::from(format!("file-{n}.rs")),
            dir: Arc::from("src"),
        };
        let seg = |t: &str| Segment { text: Arc::from(t) };
        let cases: Vec<(&str, MakeArgs)> = vec![
            (
                "files",
                Box::new(move |_, e, _, _| {
                    Args::new().with_list(list(e, (0..5).map(file).collect()))
                }),
            ),
            ("diff", Box::new(diff_args)),
            (
                "message",
                Box::new(|_, e, _, _| {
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
                Box::new(|_, e, _, _| {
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
                Box::new(move |_, e, _, _| {
                    ["main", "hub ready", "Ln 1, Col 1", "Rust", "2 notices"]
                        .into_iter()
                        .fold(Args::new(), |a, t| a.with_obj(obj(e, seg(t))))
                }),
            ),
        ];
        for (name, args) in &cases {
            let [rust, luau] = both(b, name, args);
            assert!(!rust.0.is_empty(), "{name}: the Rust sample built nothing");
            assert_eq!(rust.0, luau.0, "{name}: the block trees differ");
            assert_eq!(rust.1, luau.1, "{name}: the accessible trees differ");
        }
    })
    .unwrap();
}
