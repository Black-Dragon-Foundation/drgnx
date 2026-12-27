//! An editor as the rights see it: two projects, a few documents, views and tiles, and a record of what reached a
//! document. Project A holds the documents 1 (`src/main.rs`, where the calls start), 2 (`notes.md`), 4 (`.env`,
//! hidden) and 6 (a large text); project B holds 3; the documents 5 and 9 have no project, and 5 no file. The views 11,
//! 12 and 13 show the documents 1, 2 and 3. The tiles 2 and 3 are in the windows 1 and 7. The calls start in window 1,
//! tile 2, view 11. The journal of a document can be held closed ([`World::hold`]).

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use bod::Origin;
use mal::rights::{Granted, Projects, Right, RightSet};
use sattr::editor::Editor;
use sattr::ports::{AgentAct, Change, DocFacts, Documents, Facts, Rights, TextSnapshot};
use sattr::{Asked, Place, ProjectRef, Stop};

use crate::common;

pub const A: &str = "/work/a";
pub const B: &str = "/work/b";

/// The chars of the large document.
pub const LARGE: usize = 600_000;

struct Doc {
    facts: DocFacts,
    text: String,
    version: u64,
}

/// A held journal: the test is told that a call waits in it, and lets it go.
struct Gate {
    doc: u64,
    inside: Sender<()>,
    open: Receiver<()>,
}

pub struct World {
    docs: Mutex<BTreeMap<u64, Doc>>,
    views: Mutex<BTreeMap<u64, u64>>,
    tiles: Mutex<BTreeMap<u64, u64>>,
    reached: Mutex<Vec<String>>,
    gate: Mutex<Option<Gate>>,
    stop_at_language: Mutex<Option<Stop>>,
    /// The windows that are closed.
    closed: Mutex<BTreeSet<u64>>,
}

pub fn facts(project: Option<&str>, path: Option<&str>, hidden: bool) -> DocFacts {
    DocFacts {
        project: project.map(PathBuf::from),
        path: path.map(PathBuf::from),
        hidden,
    }
}

fn doc(n: u64, facts: DocFacts) -> (u64, Doc) {
    let text = if n == 6 {
        "\u{e9}".repeat(LARGE)
    } else {
        format!("doc {n}")
    };
    (
        n,
        Doc {
            facts,
            text,
            version: 1,
        },
    )
}

impl Default for World {
    fn default() -> World {
        World {
            docs: Mutex::new(BTreeMap::from([
                doc(1, facts(Some(A), Some("/work/a/src/main.rs"), false)),
                doc(2, facts(Some(A), Some("/work/a/notes.md"), false)),
                doc(3, facts(Some(B), Some("/work/b/b.rs"), false)),
                doc(4, facts(Some(A), Some("/work/a/.env"), true)),
                doc(5, facts(None, None, false)),
                doc(6, facts(Some(A), Some("/work/a/large.txt"), false)),
                doc(9, facts(None, Some("/slow/nine.txt"), false)),
            ])),
            views: Mutex::new(BTreeMap::from([(11, 1), (12, 2), (13, 3)])),
            tiles: Mutex::new(BTreeMap::from([(2, 1), (3, 7)])),
            reached: Mutex::new(Vec::new()),
            gate: Mutex::new(None),
            stop_at_language: Mutex::new(None),
            closed: Mutex::new(BTreeSet::new()),
        }
    }
}

impl World {
    /// What reached a document or a view, in order.
    pub fn reached(&self) -> Vec<String> {
        saman::lock(&self.reached).clone()
    }

    pub fn close_window(&self, window: u64) {
        saman::lock(&self.closed).insert(window);
    }

    /// TILE goes to WINDOW.
    pub fn move_tile(&self, tile: u64, window: u64) {
        saman::lock(&self.tiles).insert(tile, window);
    }

    /// VIEW shows DOCUMENT from now on.
    pub fn show(&self, view: u64, document: u64) {
        saman::lock(&self.views).insert(view, document);
    }

    /// DOCUMENT is FACTS from now on (a `Save As`, or a move to another project).
    pub fn set_facts(&self, document: u64, facts: DocFacts) {
        if let Some(d) = saman::lock(&self.docs).get_mut(&document) {
            d.facts = facts;
        }
    }

    /// The next read of DOCUMENT waits, as one does while a journal opens: the first end says that a call waits, the
    /// second lets it go (a sent value, or the end of its sender).
    pub fn hold(&self, document: u64) -> (Receiver<()>, Sender<()>) {
        let (inside, waits) = channel();
        let (go, open) = channel();
        *saman::lock(&self.gate) = Some(Gate {
            doc: document,
            inside,
            open,
        });
        (waits, go)
    }

    /// The next `language` call sets STOP.
    pub fn stop_at_language(&self, stop: Stop) {
        *saman::lock(&self.stop_at_language) = Some(stop);
    }

    fn tell(&self, what: String) {
        saman::lock(&self.reached).push(what);
    }

    fn wait_for_the_journal(&self, document: u64) {
        let held = {
            let mut g = saman::lock(&self.gate);
            if g.as_ref().is_some_and(|gate| gate.doc == document) {
                g.take()
            } else {
                None
            }
        };
        if let Some(gate) = held {
            gate.inside.send(()).expect("the test listens");
            // the sender's end also lets the call go; ten seconds bounds a test that never does
            let _gone = saman::entry(|b| {
                saman::recv_timeout(b, &gate.open, std::time::Duration::from_secs(10))
            });
        }
    }
}

impl Facts for World {
    fn document(&self, doc: u64) -> Option<DocFacts> {
        saman::lock(&self.docs).get(&doc).map(|d| d.facts.clone())
    }

    fn view_document(&self, view: u64) -> Option<u64> {
        saman::lock(&self.views).get(&view).copied()
    }

    fn open_documents(&self, project: &Path) -> Vec<u64> {
        saman::lock(&self.docs)
            .iter()
            .filter(|(_, d)| d.facts.project.as_deref() == Some(project))
            .map(|(n, _)| *n)
            .collect()
    }

    fn window_of(&self, tile: u64) -> Option<u64> {
        let window = saman::lock(&self.tiles).get(&tile).copied()?;
        (!saman::lock(&self.closed).contains(&window)).then_some(window)
    }

    /// The agent `a1` may read document 1 and run commands, and no more.
    fn agent_may(&self, agent: &str, act: AgentAct<'_>) -> bool {
        agent == "a1" && matches!(act, AgentAct::Read(1) | AgentAct::Run(_))
    }

    fn scope(&self, place: &Place) -> skipan::Scope {
        skipan::Scope {
            document: Some(format!("doc-{}", place.document)),
            ..skipan::Scope::default()
        }
    }
}

struct Snapshot {
    version: u64,
    text: String,
}

impl TextSnapshot for Snapshot {
    fn version(&self) -> u64 {
        self.version
    }

    fn read(&self, start: usize, end: usize, max_bytes: usize) -> (usize, String) {
        let mut out = String::new();
        let mut next = start;
        for c in self
            .text
            .chars()
            .skip(start)
            .take(end.saturating_sub(start))
        {
            if out.len() + c.len_utf8() > max_bytes {
                break;
            }
            out.push(c);
            next += 1;
        }
        (next, out)
    }
}

fn gone() -> villa::Error {
    villa::Error::not_found("This document is not open.")
}

impl Documents for World {
    fn snapshot(&self, doc: u64) -> villa::Result<Arc<dyn TextSnapshot>> {
        self.wait_for_the_journal(doc);
        self.tell(format!("text {doc}"));
        let docs = saman::lock(&self.docs);
        let d = docs.get(&doc).ok_or_else(gone)?;
        Ok(Arc::new(Snapshot {
            version: d.version,
            text: d.text.clone(),
        }))
    }

    fn language(&self, doc: u64) -> villa::Result<String> {
        self.tell(format!("language {doc}"));
        if let Some(stop) = saman::lock(&self.stop_at_language).take() {
            stop.stop();
        }
        Ok("text".to_string())
    }

    fn writers(&self, doc: u64) -> villa::Result<Vec<skra::WriterId>> {
        self.tell(format!("writers {doc}"));
        Ok(Vec::new())
    }

    fn edit(
        &self,
        _b: &saman::Blocking,
        doc: u64,
        expect: &DocFacts,
        version: u64,
        _by: skra::WriterId,
        changes: &[Change],
    ) -> villa::Result<u64> {
        let mut docs = saman::lock(&self.docs);
        let d = docs.get_mut(&doc).ok_or_else(gone)?;
        if d.version != version || d.facts != *expect {
            return Err(villa::Error::conflict("The document changed."));
        }
        let mut chars: Vec<char> = d.text.chars().collect();
        let mut ordered: Vec<&Change> = changes.iter().collect();
        ordered.sort_by_key(|c| std::cmp::Reverse(c.at));
        if ordered.iter().any(|c| c.at + c.del > chars.len()) {
            return Err(villa::Error::invalid("The change is past the end."));
        }
        for c in ordered {
            chars.splice(c.at..c.at + c.del, c.ins.chars());
        }
        d.text = chars.into_iter().collect();
        d.version += 1;
        self.tell(format!("edit {doc}"));
        Ok(d.version)
    }

    fn cursors(&self, view: u64) -> villa::Result<Vec<(usize, usize)>> {
        self.tell(format!("cursors {view}"));
        Ok(vec![(0, 0)])
    }

    fn projection(
        &self,
        view: u64,
        _rows: Range<usize>,
        _max_bytes: usize,
    ) -> villa::Result<String> {
        self.tell(format!("rows {view}"));
        Ok("row\n".to_string())
    }
}

/// The rights of the version that runs, which a test changes.
#[derive(Default)]
pub struct Holder(Mutex<Arc<RightSet>>);

impl Holder {
    pub fn set(&self, granted: Vec<Granted>) {
        *saman::lock(&self.0) = Arc::new(RightSet { granted });
    }
}

impl Rights for Holder {
    fn now(&self) -> Arc<RightSet> {
        Arc::clone(&saman::lock(&self.0))
    }
}

/// The right in all projects, with no other limit.
pub fn all(right: Right) -> Granted {
    Granted {
        right,
        projects: Projects::All,
        files: Vec::new(),
        names: Vec::new(),
    }
}

/// The right for the setting `editor.theme`.
pub fn theme(right: Right) -> Granted {
    Granted {
        names: vec!["editor.theme".to_string()],
        ..all(right)
    }
}

/// An editor over a world, and the rights of the extension `x`.
pub struct Rig {
    pub api: Arc<Mutex<Editor>>,
    pub world: Arc<World>,
    pub rights: Arc<Holder>,
    pub ex: Arc<saman::Executor>,
}

pub fn rig(granted: Vec<Granted>) -> Rig {
    let (api, ex) = common::editor();
    let world = Arc::new(World::default());
    let rights = Arc::new(Holder::default());
    rights.set(granted);
    {
        let mut e = saman::lock(&api);
        e.set_documents(Arc::clone(&world) as Arc<dyn Documents>);
        e.set_facts(Arc::clone(&world) as Arc<dyn Facts>);
        e.set_rights("x", Arc::clone(&rights) as Arc<dyn Rights>);
        e.assign_extension_writer("x", skra::WriterId([7; 16]));
    }
    Rig {
        api,
        world,
        rights,
        ex,
    }
}

/// The place that the calls of the tests start at.
pub fn place() -> Place {
    Place {
        window: 1,
        tile: 2,
        view: 11,
        document: 1,
        project: Some(ProjectRef {
            number: 1,
            root: PathBuf::from(A),
        }),
    }
}

pub fn at(origin: Origin) -> Asked {
    asked(origin, place())
}

pub fn asked(origin: Origin, place: Place) -> Asked {
    Asked {
        place: Some(place),
        ..Asked::from(origin)
    }
}
