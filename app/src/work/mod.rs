//! Work (docs/guide/work.md): the tasks of the open project as one tree, as a board, and one task with its acts.
//! The hub is the one writer of the tasks. [`feed`] holds the one copy of its outline, [`state`] says what the copy
//! means, [`page`] draws it, and this module is the one writer of what a surface shows: its open branches, its
//! selection, its filter and the field that asks. An act shows only when the hub wrote it.

mod feed;
mod keep;
mod page;
mod state;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use lykill::{KeyCode, KeyEvent, Named};
use runstav::methods::tasks::{OutlineAnswer, OutlineKind, TypeCount};
use serde_json::{Value, json};
use skra::places::{Kept, RANGES_MOST, WorkView};
use smidja::{How, OpenOpts, Ref, TabId, WinId};
use straumr::Delivery;
use tafl::{AnyObj, Obj};

use crate::explorer::DEADLINE;
use crate::frame::{App, Changed};
use crate::link::{Link, Msg};
use crate::side::SideView;
use feed::{Ask, Feed, Taken};
pub(crate) use keep::WORK_DRAFT;
use page::{Card, Core, DetailData, HeadData, Line};
use state::{COLUMNS, State, Tree};

/// The place of the left panel and the kind of the tab.
pub(crate) const PLACE: &str = "work";
pub(crate) const PAGE: &str = "work";

/// The number of the surface of the left panel; a tab's surface has the tab's number.
/// The panel of the first window; the panels of the others count down from the top ([`panel_key`]), so no tab has one of
/// these numbers.
const PANEL: u64 = 0;

/// The surface of the left panel of the window at PLACE.
fn panel_key(place: WinId) -> u64 {
    let own = SideView::Work.own(place);
    own.map_or(PANEL, |_| u64::MAX - place.0)
}

fn is_panel(key: u64) -> bool {
    key == PANEL || key > u64::MAX / 2
}

/// The name of the document of the panel surface KEY.
fn panel_doc(key: u64) -> String {
    if key == PANEL {
        PLACE.to_owned()
    } else {
        SideView::Work.doc(WinId(u64::MAX - key))
    }
}

/// So many acts can be taken back.
const UNDONE: usize = 20;

/// So many cards of a column show at most.
const CARDS: usize = 200;

/// What a call of the Work view told.
#[derive(Clone, Debug, PartialEq)]
pub struct Told(Got);

#[derive(Clone, Debug, PartialEq)]
enum Got {
    Changed(Vec<String>),
    Resync,
    Outline {
        number: u64,
        answer: Result<OutlineAnswer, String>,
    },
    Entity {
        id: String,
        answer: Result<Value, String>,
    },
    Wrote {
        key: u64,
        answer: Result<Value, String>,
        undo: Option<Undo>,
        /// The number of a write of the field's words: its yes closes that field.
        field: Option<u64>,
    },
}

/// The commands that open the field, or put other words in it.
fn opens_field(id: &str) -> bool {
    matches!(
        id,
        "work.new"
            | "work.part"
            | "work.type"
            | "work.title"
            | "work.note"
            | "work.move"
            | "work.state"
            | "work.label"
    )
}

/// What the field of a surface asks for.
#[derive(Clone, Debug, PartialEq)]
enum Asking {
    New { parent: Option<String> },
    Type { id: String },
    Title { id: String },
    Note { id: String },
    Move { id: String },
    State { id: String },
    Label { id: String },
}

impl Asking {
    fn label(&self) -> &'static str {
        match self {
            Asking::New { parent: None } => "New task",
            Asking::New { .. } => "New part",
            Asking::Type { .. } => "Type (empty: none)",
            Asking::Title { .. } => "Title",
            Asking::Note { .. } => "Note",
            Asking::Move { .. } => "Move under (title or id; empty: the top)",
            Asking::State { .. } => "State",
            Asking::Label { .. } => "Label (one that it has is taken off)",
        }
    }
}

/// The states that the user can set, with their words.
const STATES: [(&str, &str); 4] = [
    ("open", "Ready"),
    ("in-review", "Review"),
    ("done", "Done"),
    ("dropped", "Dropped"),
];

/// So many choices show at most; typed words narrow them.
const CHOICES: usize = 30;

/// What the field has when it opens for ASKING.
fn start_words(tree: &Tree, asking: &Asking) -> String {
    let words = match asking {
        Asking::Type { id } => tree.get(id).and_then(|r| r.word.clone()),
        Asking::Title { id } => tree.get(id).map(|r| r.title.clone()),
        _ => None,
    };
    words.unwrap_or_default()
}

/// The list to choose from for ASKING, narrowed by the words FILTER: of each line, the id is what it writes and the title
/// is what it says.
fn choices(tree: &Tree, types: &[TypeCount], asking: &Asking, filter: &str) -> Vec<Card> {
    let line = |value: &str, words: String| Card {
        id: value.to_owned(),
        title: words,
        ..Card::default()
    };
    let all: Vec<Card> = match asking {
        Asking::Type { .. } => std::iter::once(line("", "(no type)".to_owned()))
            .chain(types.iter().map(|t| line(&t.word, t.word.clone())))
            .collect(),
        Asking::Move { id } => std::iter::once(line("", "(the top)".to_owned()))
            .chain(
                tree.rows
                    .values()
                    .map(|(_, r)| r)
                    .filter(|r| r.kind == OutlineKind::Task && !r.from_file && r.id != *id)
                    .filter(|r| !tree.above(&r.id).contains(&id.as_str()))
                    .map(|r| line(&r.id, r.title.clone())),
            )
            .collect(),
        Asking::State { .. } => STATES
            .iter()
            .map(|(state, words)| line(state, (*words).to_owned()))
            .collect(),
        Asking::Label { id } => {
            let held = tree.get(id).into_iter().flat_map(|r| r.labels.iter());
            let held: BTreeSet<&String> = held.collect();
            let known = tree.rows.values().flat_map(|(_, r)| r.labels.iter());
            let known: BTreeSet<&String> = known.collect();
            known
                .into_iter()
                .map(|l| {
                    let words = if held.contains(l) {
                        format!("Take off {l}")
                    } else {
                        l.clone()
                    };
                    line(l, words)
                })
                .collect()
        }
        Asking::New { .. } | Asking::Title { .. } | Asking::Note { .. } => Vec::new(),
    };
    let filter = filter.to_lowercase();
    all.into_iter()
        .filter(|c| c.title.to_lowercase().contains(&filter))
        .take(CHOICES)
        .collect()
}

/// The act that takes another one back: it goes only while what that one wrote is still there.
#[derive(Clone, Debug, PartialEq)]
enum Undo {
    Field {
        id: String,
        field: &'static str,
        wrote: String,
        old: String,
    },
    Move {
        id: String,
        from: String,
        to: Option<String>,
    },
    Label {
        id: String,
        label: String,
        added: bool,
    },
}

/// The field's write: from when the user sends it until the hub takes it, or the user drops the field.
#[derive(Clone)]
struct Written {
    asking: Asking,
    /// The words that it was made from.
    words: String,
    /// What went to the hub, with its `req`.
    params: Value,
    undo: Option<Undo>,
    /// Its number (see [`Got::Wrote`]).
    field: u64,
    /// It went out and no answer came: the same words go again with the same `req`, so that the hub applies them once.
    lost: bool,
    /// Why it was not taken; empty while the hub did not answer.
    refused: String,
}

/// A field with words that the hub did not take, kept for its project while no surface shows it there.
struct Left {
    /// The surface that had it: it gets it back while it is there, else any surface of the project. One of the run
    /// before has no surface.
    key: u64,
    /// It was in a left panel.
    panel: bool,
    root: PathBuf,
    asking: Asking,
    /// What the field said when it was left.
    typed: String,
    /// What of it went to the hub.
    written: Option<Written>,
}

/// A `req` that no other write has had: of this run of the editor, the time and the field's number.
fn request_key(field: u64) -> String {
    let since = stund::wall().duration_since(std::time::UNIX_EPOCH);
    let nanos = since.map_or(0, |t| t.as_nanos());
    format!("{:x}-{nanos:x}-{field:x}", std::process::id())
}

/// The revision of the feed, the agents that ask, the version, the filter and the words of the field that asks.
type Stamp = (u64, BTreeSet<String>, u64, String, Option<String>);

/// One surface: the left panel or a tab.
struct Surface {
    /// The window of a tab.
    os: u64,
    /// The folder of the project whose tasks it shows: the one of its window.
    of: Option<PathBuf>,
    core: Core,
    open: BTreeSet<String>,
    /// The task that the list stands in ("go in").
    root: Option<String>,
    selected: Option<String>,
    board: bool,
    /// The selected task shows.
    detail: bool,
    asking: Option<Asking>,
    /// The write of the field's words that the hub did not answer yet. Until its yes the field and its words stay, and
    /// nothing is sent from it again.
    sent: Option<u64>,
    /// The write of the field that asks; see [`Written`].
    written: Option<Written>,
    refused: String,
    undo: Vec<Undo>,
    /// What it shows is from the run before, and its tasks are not read yet: one that is gone is said.
    back: bool,
    /// Another number after each change of what this surface holds.
    version: u64,
    /// What the models were made from: the revision of the feed, the agents that ask, the version and the filter.
    made: Option<Stamp>,
    head: HeadData,
    cards: Vec<Card>,
    columns: [Vec<Card>; 5],
    read: DetailData,
    words: Vec<Card>,
    choices: Vec<Card>,
    own_choices: Vec<(u64, Obj<Line>)>,
    own_words: Vec<(u64, Obj<Line>)>,
    own: Vec<(u64, Obj<Line>)>,
    own_columns: [Vec<(u64, Obj<Line>)>; 5],
}

impl Surface {
    /// It shows the tasks of the project at OF from now on: what was chosen in another one goes.
    fn show_project(&mut self, of: Option<PathBuf>) {
        if self.of == of {
            return;
        }
        if self.of.is_some() {
            (self.root, self.selected, self.detail, self.asking) = (None, None, false, None);
            (self.sent, self.written) = (None, None);
            self.open.clear();
            self.undo.clear();
            self.version += 1;
        }
        self.of = of;
    }

    /// What stays of it for the next start.
    fn kept(&self) -> WorkView {
        WorkView {
            board: self.board,
            detail: self.detail,
            chosen: self.selected.clone(),
            root: self.root.clone(),
            open: self.open.iter().take(RANGES_MOST).cloned().collect(),
        }
    }

    /// It had KEPT when it was left.
    fn come_back(&mut self, kept: &WorkView) {
        (self.board, self.detail) = (kept.board, kept.detail);
        self.selected.clone_from(&kept.chosen);
        self.root.clone_from(&kept.root);
        self.open = kept.open.iter().cloned().collect();
        self.back = true;
        self.version += 1;
    }

    /// The task or the project that it showed is not there: it shows the board, and SAYS so.
    fn lost(&mut self, says: &str) {
        (self.selected, self.root, self.detail) = (None, None, false);
        self.board = true;
        says.clone_into(&mut self.refused);
        self.back = false;
        self.version += 1;
    }
}

/// The tasks of one project.
#[derive(Default)]
struct Tasks {
    feed: Option<Feed>,
    /// The task that was read last with its links and notes.
    entity: Option<(String, Value)>,
    /// The ids of the tasks that are being read.
    reading: BTreeSet<String>,
    failed: String,
}

#[derive(Default)]
pub(crate) struct Work {
    /// The tasks of each project that a surface shows, by its folder.
    projects: BTreeMap<PathBuf, Tasks>,
    /// Follows the bus store of the tasks while there is a feed.
    watch: Option<saman::Task<()>>,
    last: u64,
    surfaces: BTreeMap<u64, Surface>,
    /// The fields that went from their surfaces with words that the hub did not take.
    left: Vec<Left>,
    /// The draft that keeps the fields of each project (see [`keep`]), once it was read.
    kept: BTreeMap<PathBuf, skra::DocId>,
    spare: Vec<Core>,
    spare_lines: Vec<Obj<Line>>,
    slab: Option<tafl::SlabId>,
    /// A picture put the tasks here: the view says nothing of the hub.
    pictured: bool,
}

impl Work {
    fn core(&mut self, e: &mut tafl::Engine) -> Core {
        if let Some(core) = self.spare.pop() {
            return core;
        }
        let slab = *self.slab.get_or_insert_with(|| {
            e.slab(tafl::InstanceKey {
                doc: "work-views".into(),
                path: std::sync::Arc::from(&[][..]),
            })
        });
        let head = e.write(tafl::Origin::Model, |w| {
            w.insert(page::Head {
                data: crate::models::Keep(HeadData::default()),
            })
        });
        let detail = e.write(tafl::Origin::Model, |w| {
            w.insert(page::Detail {
                data: crate::models::Keep(DetailData::default()),
            })
        });
        Core {
            head,
            detail,
            lines: e.list::<Line>(),
            columns: [
                e.list::<Line>(),
                e.list::<Line>(),
                e.list::<Line>(),
                e.list::<Line>(),
                e.list::<Line>(),
            ],
            words: e.state(slab, String::new()),
            entry: e.state(slab, String::new()),
            read: e.list::<Line>(),
            choices: e.list::<Line>(),
        }
    }

    fn surface(&mut self, e: &mut tafl::Engine, os: u64) -> Surface {
        Surface {
            os,
            of: None,
            core: self.core(e),
            open: BTreeSet::new(),
            root: None,
            selected: None,
            board: false,
            detail: false,
            asking: None,
            sent: None,
            written: None,
            refused: String::new(),
            undo: Vec::new(),
            version: 0,
            back: false,
            made: None,
            head: HeadData::default(),
            cards: Vec::new(),
            columns: Default::default(),
            read: DetailData::default(),
            words: Vec::new(),
            choices: Vec::new(),
            own_choices: Vec::new(),
            own_words: Vec::new(),
            own: Vec::new(),
            own_columns: Default::default(),
        }
    }
}

fn follow(link: &Link) -> saman::Task<()> {
    let link = link.clone();
    let pool = link.pool().clone();
    pool.spawn("app:work-follow", async move {
        let mut changes = link.hub().follow(&["records"]);
        while let Some(d) = changes.recv().await {
            let got = match d {
                Delivery::Change(c) => match c.delta {
                    straumr::Delta::Records { ids } => Got::Changed(ids.into_iter().collect()),
                    _ => continue,
                },
                Delivery::Resync(_) => Got::Resync,
            };
            link.tell(Msg::Work(Box::new(Told(got))));
        }
    })
}

/// The words of V: a text of the hub, or the `text` of one with its author.
fn text_of(v: &Value) -> String {
    let v = v.get("text").unwrap_or(v);
    v.as_str().unwrap_or_default().to_owned()
}

/// The word of a state for the acts.
fn status_words(state: &str) -> &str {
    match state {
        "needs-input" => "waits for your answer",
        "in-review" => "in review",
        other => other,
    }
}

/// Why an answer of `tasks/write` did not write.
fn refusal(answer: &Value) -> Option<String> {
    if answer.get("conflict").is_some() || answer.get("set_conflict").is_some() {
        return Some("Somebody changed it since. Look at it again.".to_owned());
    }
    if answer.get("lease_lost").is_some() {
        return Some("The claim on it was lost.".to_owned());
    }
    answer
        .get("proposed")
        .map(|_| "It waits as a card for your answer.".to_owned())
}

fn card_of(
    tree: &Tree,
    id: &str,
    asks: &BTreeSet<String>,
    strongest: &HashMap<String, State>,
) -> Card {
    let Some(r) = tree.get(id) else {
        return Card::default();
    };
    let holder = r.holder.as_ref().map(|h| h.name.clone());
    let sum = (r.below.all > 0).then(|| format!("{}/{}", r.below.done, r.below.all));
    let mut tail: Vec<String> = holder.into_iter().chain(sum).collect();
    if r.from_file {
        tail.push("file".to_owned());
    }
    Card {
        id: r.id.clone(),
        title: r.title.clone(),
        word: r.word.clone().unwrap_or_default(),
        tail: tail.join(" \u{b7} "),
        path: String::new(),
        level: 0,
        chevron: 0,
        state: Some(
            strongest
                .get(id)
                .copied()
                .unwrap_or_else(|| state::state_of(r, asks)),
        ),
        selected: false,
    }
}

impl App {
    /// The tasks of the projects that are open are read; those of the ones before them go.
    pub(crate) fn open_work(&mut self) {
        let held: BTreeSet<PathBuf> = self.open_projects.roots().map(Path::to_path_buf).collect();
        self.work.projects.retain(|root, _| held.contains(root));
        if self.work.projects.is_empty() {
            self.work.watch = None;
        }
        self.work_targets();
    }

    /// Each surface shows the project of its window.
    fn work_targets(&mut self) {
        let surfaces = self.work.surfaces.iter();
        let roots: Vec<(u64, Option<PathBuf>)> = surfaces
            .map(|(key, s)| (*key, self.root_at(s.os).map(Path::to_path_buf)))
            .collect();
        for (key, root) in roots {
            if self.work.surfaces.get(&key).is_some_and(|s| s.of != root) {
                self.keep_field(key);
            }
            if let Some(s) = self.work.surfaces.get_mut(&key) {
                s.show_project(root);
            }
        }
    }

    /// The field of surface KEY is about to go (its window shows another project, or the surface closes): words that
    /// the hub did not take are kept for the project.
    fn keep_field(&mut self, key: u64) {
        let Some(s) = self.work.surfaces.get_mut(&key) else {
            return;
        };
        let (Some(root), Some(asking)) = (s.of.clone(), s.asking.clone()) else {
            return;
        };
        let typed = self.engine.peek(s.core.entry);
        if s.written.is_none() && typed.trim().is_empty() {
            return;
        }
        let written = s.written.take();
        (s.asking, s.sent) = (None, None);
        self.work.left.push(Left {
            key,
            panel: is_panel(key),
            root,
            asking,
            typed,
            written,
        });
    }

    /// A kept field comes back to a surface of its project that has no field open.
    fn give_back(&mut self) {
        if self.work.left.is_empty() {
            return;
        }
        // the surfaces that the user has before them: a hidden one takes no words
        let windows: Vec<u64> = self.wins.keys().copied().collect();
        let shown: Vec<u64> = (windows.iter())
            .filter_map(|os| self.work_at(*os))
            .collect();
        let mut at = 0;
        while let Some(left) = self.work.left.get(at) {
            let free = |s: &Surface| s.asking.is_none() && s.of.as_ref() == Some(&left.root);
            let to = match self.work.surfaces.get(&left.key) {
                // its own surface is there: it waits until that one shows the project again
                Some(s) => free(s).then_some(left.key),
                // one that was in a panel goes to a panel too, which a window shows beside what it has
                None => {
                    let panels = self.work.surfaces.keys().copied();
                    let panels = panels.filter(|key| left.panel && is_panel(*key));
                    (shown.iter().copied())
                        .chain(panels)
                        .find(|key| self.work.surfaces.get(key).is_some_and(free))
                }
            };
            let Some(s) = to.and_then(|key| self.work.surfaces.get_mut(&key)) else {
                at += 1;
                continue;
            };
            let left = self.work.left.remove(at);
            let written = left.written;
            s.asking = Some(left.asking);
            let unanswered = written.as_ref().filter(|w| w.refused.is_empty());
            s.sent = unanswered.map(|w| w.field);
            if let Some(w) = &written {
                s.refused.clone_from(&w.refused);
            }
            s.written = written;
            s.version += 1;
            let (entry, typed) = (s.core.entry, left.typed);
            self.engine.write(tafl::Origin::Model, |w| {
                entry.set(w, typed);
            });
        }
    }

    /// Each window has the surface of its left panel.
    fn work_panels(&mut self) {
        let mut places: Vec<(u64, WinId)> = self.wins.iter().map(|(os, w)| (*os, *w)).collect();
        if places.is_empty() {
            places.push((0, WinId(1)));
        }
        for (os, place) in places {
            let key = panel_key(place);
            if let Some(s) = self.work.surfaces.get_mut(&key) {
                s.os = os;
                continue;
            }
            let surface = self.work.surface(&mut self.engine, os);
            let name = panel_doc(key);
            page::install(self.docs.documents(), &name, key, surface.core);
            self.work.surfaces.insert(key, surface);
        }
    }

    /// The projects that the surfaces show get their feeds, once the hub's id of each is known.
    fn work_feeds(&mut self) {
        let Some(link) = self.link.clone() else {
            return;
        };
        let surfaces = self.work.surfaces.values();
        let roots: BTreeSet<PathBuf> = surfaces.filter_map(|s| s.of.clone()).collect();
        for root in roots {
            let has = self.work.projects.get(&root);
            if has.is_some_and(|t| t.feed.is_some()) {
                continue;
            }
            let Some(project) = self.agents_project(&root) else {
                continue;
            };
            let feed = Feed::new(project, link.connection_of_a_call());
            self.work.projects.entry(root).or_default().feed = Some(feed);
            if self.work.watch.is_none() {
                self.work.watch = Some(follow(&link));
            }
        }
    }

    /// The view shows ROWS as the hub would say them, for a picture: every branch open, PICKED selected, and with READ
    /// the page of that task; BOARD: the columns.
    pub(crate) fn scene_work(
        &mut self,
        rows: Vec<Value>,
        picked: &str,
        read: Option<Value>,
        board: bool,
    ) -> villa::Result<()> {
        self.work.pictured = true;
        self.work_targets();
        let root = self.open_projects.shown().map(|p| p.root().to_path_buf());
        let mut feed = Feed::new("project:made".to_owned(), 0);
        for row in rows {
            let row = serde_json::from_value(row).map_err(|e| {
                villa::Error::internal("The scene's row is not one.").with_source(e)
            })?;
            feed.tree.put(row);
        }
        feed.read = true;
        feed.revision = 1;
        let open: BTreeSet<String> = feed.tree.rows.keys().cloned().collect();
        let detail = read.is_some();
        let tasks = self
            .work
            .projects
            .entry(root.unwrap_or_default())
            .or_default();
        tasks.feed = Some(feed);
        tasks.entity = read.map(|v| (picked.to_owned(), v));
        for s in self.work.surfaces.values_mut() {
            s.open.clone_from(&open);
            s.board = board;
            s.detail = detail;
            s.selected = Some(picked.to_owned());
            s.version += 1;
        }
        self.sync_work();
        Ok(())
    }

    /// The hub is asked for what the feed wants, when it answers and no question is on its way.
    fn ask_work(&mut self) {
        let Some(link) = self.link.as_ref().filter(|l| l.connection().is_some()) else {
            return;
        };
        let work = &mut self.work;
        for feed in work.projects.values_mut().filter_map(|t| t.feed.as_mut()) {
            let Some(Ask {
                number,
                ids,
                cursor,
            }) = feed.next(&mut work.last)
            else {
                continue;
            };
            let mut params = json!({ "project": feed.project });
            if let Some(ids) = ids {
                params["ids"] = json!(ids);
            }
            if let Some(cursor) = cursor {
                params["cursor"] = json!(cursor);
            }
            let call = link
                .hub()
                .call::<_, OutlineAnswer>("tasks/outline", &params, DEADLINE);
            let link = link.clone();
            let pool = link.pool().clone();
            pool.spawn("app:work-outline", async move {
                let answer = call.await.map_err(|e| e.to_string());
                link.tell(Msg::Work(Box::new(Told(Got::Outline { number, answer }))));
            })
            .detach("a read of the tasks ends with the hub's answer");
        }
    }

    /// The task ID of the project at ROOT is read.
    fn read_task(&mut self, root: &Path, id: String) {
        let Some(link) = self.link.as_ref().filter(|l| l.connection().is_some()) else {
            return;
        };
        let tasks = self.work.projects.entry(root.to_path_buf()).or_default();
        if !tasks.reading.insert(id.clone()) {
            return;
        }
        let params = json!({ "id": id, "include": ["links", "notes"] });
        let call = link
            .hub()
            .call::<_, Value>("graph/entity", &params, DEADLINE);
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:work-task", async move {
            let answer = call.await.map_err(|e| e.to_string());
            link.tell(Msg::Work(Box::new(Told(Got::Entity { id, answer }))));
        })
        .detach("a read of a task ends with the hub's answer");
    }

    /// Sends one write of the surface KEY; whether it went out. FIELD: see [`Got::Wrote`].
    fn write_task(
        &mut self,
        key: u64,
        params: Value,
        undo: Option<Undo>,
        field: Option<u64>,
    ) -> bool {
        let Some(link) = self.link.as_ref().filter(|l| l.connection().is_some()) else {
            if let Some(s) = self.work.surfaces.get_mut(&key) {
                s.refused = "The hub is away, so nothing was changed.".to_owned();
                s.version += 1;
            }
            return false;
        };
        let call = link
            .hub()
            .call::<_, Value>("tasks/write", &params, DEADLINE);
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:work-write", async move {
            let answer = call.await.map_err(|e| e.to_string());
            let got = Got::Wrote {
                key,
                answer,
                undo,
                field,
            };
            link.tell(Msg::Work(Box::new(Told(got))));
        })
        .detach("a change of a task ends with the hub's answer");
        true
    }

    /// What a call of the Work view told; whether something that shows changed.
    pub(crate) fn work_told(&mut self, told: &Told) -> bool {
        match &told.0 {
            Got::Changed(ids) => {
                let mut stale = Vec::new();
                for (root, tasks) in &mut self.work.projects {
                    if let Some(feed) = tasks.feed.as_mut() {
                        feed.changed(ids.iter().cloned());
                    }
                    let read = tasks.entity.as_ref().map(|(id, _)| id);
                    if let Some(id) = read.filter(|id| ids.contains(*id)) {
                        stale.push((root.clone(), id.clone()));
                    }
                }
                for (root, id) in stale {
                    self.read_task(&root, id);
                }
                self.ask_work();
                false
            }
            Got::Resync => {
                for tasks in self.work.projects.values_mut() {
                    if let Some(feed) = tasks.feed.as_mut() {
                        feed.all();
                    }
                }
                self.ask_work();
                false
            }
            Got::Outline { number, answer } => {
                // the feed that asked takes it; the others say nothing
                for tasks in self.work.projects.values_mut() {
                    let Some(feed) = tasks.feed.as_mut() else {
                        continue;
                    };
                    match feed.answered(*number, answer) {
                        Taken::Rows => tasks.failed.clear(),
                        Taken::Failed(why) => tasks.failed = why,
                        _ => {}
                    }
                }
                self.ask_work();
                self.sync_work()
            }
            Got::Entity { id, answer } => {
                for tasks in self.work.projects.values_mut() {
                    if tasks.reading.remove(id)
                        && let Ok(entity) = answer
                    {
                        tasks.entity = Some((id.clone(), entity.clone()));
                        for s in self.work.surfaces.values_mut() {
                            s.version += 1;
                        }
                    }
                }
                self.sync_work()
            }
            Got::Wrote {
                key,
                answer,
                undo,
                field,
            } => {
                let refused = match answer {
                    Ok(a) => refusal(a),
                    Err(e) => Some(e.clone()),
                };
                // the answer goes where the field is now: in a surface, or kept for its project
                let of_field = |w: &Written| Some(w.field) == *field;
                let kept = |l: &Left| l.written.as_ref().is_some_and(of_field);
                if let Some(at) = self.work.left.iter().position(kept) {
                    match refused {
                        None => drop(self.work.left.remove(at)),
                        Some(why) => {
                            if let Some(w) = &mut self.work.left[at].written {
                                (w.lost, w.refused) = (answer.is_err(), why);
                            }
                        }
                    }
                    return self.sync_work();
                }
                let held = (self.work.surfaces.iter())
                    .find_map(|(at, s)| s.written.as_ref().is_some_and(of_field).then_some(*at));
                if let Some(s) = self.work.surfaces.get_mut(&held.unwrap_or(*key)) {
                    if refused.is_none()
                        && let Some(undo) = undo
                    {
                        s.undo.push(undo.clone());
                        if s.undo.len() > UNDONE {
                            s.undo.remove(0);
                        }
                    }
                    if field.is_some() && s.sent == *field {
                        s.sent = None;
                        if refused.is_none() {
                            s.asking = None;
                        }
                    }
                    if held.is_some() {
                        match &refused {
                            None => s.written = None,
                            Some(why) => {
                                if let Some(w) = &mut s.written {
                                    (w.lost, w.refused) = (answer.is_err(), why.clone());
                                }
                            }
                        }
                    }
                    s.refused = refused.unwrap_or_default();
                    s.version += 1;
                }
                self.sync_work()
            }
        }
    }

    /// Each open surface shows what the feed and the agents say now. Whether something changed.
    pub(crate) fn sync_work(&mut self) -> bool {
        self.work_panels();
        self.work_targets();
        self.give_back();
        self.work_panels_come();
        self.work_feeds();
        let now = self.link.as_ref().and_then(Link::connection);
        if let Some(now) = now {
            for tasks in self.work.projects.values_mut() {
                if let Some(feed) = tasks.feed.as_mut() {
                    feed.connected(now);
                }
            }
        }
        self.ask_work();
        let asks = self.agents_asking();
        let away = now.is_none() && !self.work.pictured;
        let mut changed = false;
        let keys: Vec<u64> = self.work.surfaces.keys().copied().collect();
        for key in keys {
            changed |= self.show_surface(key, &asks, away);
        }
        changed
    }

    fn show_surface(&mut self, key: u64, asks: &BTreeSet<String>, away: bool) -> bool {
        let Some(mut s) = self.work.surfaces.remove(&key) else {
            return false;
        };
        let words = self.engine.peek(s.core.words);
        let typed = s.asking.as_ref().map(|_| self.engine.peek(s.core.entry));
        // the left panel is of no one project: only a tab says what it lost
        let tab = !is_panel(key);
        if tab && s.back && self.has_no_folder(s.os) {
            s.lost("The folder of this project is not there, so this is its empty board.");
        }
        let root = s.of.clone().unwrap_or_default();
        let tasks = self.work.projects.get(&root);
        let feed = tasks.and_then(|t| t.feed.as_ref());
        let entity = tasks.and_then(|t| t.entity.as_ref());
        let revision = feed.map_or(0, |f| f.revision);
        let stamp = (
            revision,
            asks.clone(),
            s.version,
            words.clone(),
            typed.clone(),
        );
        let failed = tasks.map(|t| t.failed.clone()).unwrap_or_default();
        if s.made.as_ref() == Some(&stamp) && failed.is_empty() && !away {
            self.work.surfaces.insert(key, s);
            return false;
        }
        s.made = Some(stamp);
        let empty = Tree::default();
        let tree = feed.map_or(&empty, |f| &f.tree);
        if tab && s.back && feed.is_some_and(|f| f.read) {
            let gone = |id: &Option<String>| id.as_deref().is_some_and(|id| tree.get(id).is_none());
            if gone(&s.selected) || gone(&s.root) {
                s.lost("The task that this tab showed is gone, so it shows the board.");
            }
            s.back = false;
        }
        if s.selected
            .as_deref()
            .is_some_and(|id| tree.get(id).is_none())
            && !tree.rows.is_empty()
        {
            (s.selected, s.detail) = (None, false);
        }
        if s.root.as_deref().is_some_and(|id| tree.get(id).is_none()) && !tree.rows.is_empty() {
            s.root = None;
        }
        let strongest = state::strongest(tree, asks);
        let children = tree.children();
        let shown = if words.trim().is_empty() {
            state::lines(tree, &s.open, s.root.as_deref())
        } else {
            state::hits(tree, asks, &words)
        };
        let flat = !words.trim().is_empty();
        let cards: Vec<Card> = shown
            .iter()
            .map(|l| {
                let mut c = card_of(tree, &l.id, asks, &strongest);
                c.level = u32::try_from(l.level).unwrap_or(0);
                c.path.clone_from(&l.path);
                c.chevron = match children.get(l.id.as_str()) {
                    Some(_) if !flat => 1 + u32::from(s.open.contains(&l.id)),
                    _ => 0,
                };
                c.selected = s.selected.as_deref() == Some(l.id.as_str());
                c
            })
            .collect();
        let (columns, waiting) = state::board(tree, asks);
        let columns: [Vec<Card>; 5] = std::array::from_fn(|at| {
            columns[at]
                .iter()
                .take(CARDS)
                .map(|id| {
                    let mut c = card_of(tree, id, asks, &HashMap::new());
                    c.path = state::path_words(tree, id);
                    c.selected = s.selected.as_deref() == Some(id.as_str());
                    c
                })
                .filter(|c| words.trim().is_empty() || cards.iter().any(|h| h.id == c.id))
                .collect()
        });
        let needs = state::needs_you(tree, asks);
        let strip = needs
            .first()
            .and_then(|id| tree.get(id))
            .map(|r| {
                let more = needs.len() - 1;
                if more == 0 {
                    format!("Needs you: {}", r.title)
                } else {
                    format!("Needs you: {} and {more} more", r.title)
                }
            })
            .unwrap_or_default();
        let read = s.selected.clone().filter(|_| s.detail);
        let shown_task = read
            .as_ref()
            .map(|id| Self::detail_of(tree, entity, id, asks));
        let (detail, body) = shown_task.unzip();
        let need_read = read
            .clone()
            .filter(|id| entity.is_none_or(|(e, _)| e != id));
        let note = if s.of.is_none() {
            "No project is open.".to_owned()
        } else if away {
            "The hub is away. What shows is what it last said.".to_owned()
        } else if !failed.is_empty() {
            format!("The tasks cannot be read: {failed}")
        } else if feed.is_none_or(|f| !f.read) {
            "The tasks are read\u{2026}".to_owned()
        } else if tree.rows.is_empty() {
            "No tasks yet. Agents make tasks here too.".to_owned()
        } else if cards.is_empty() {
            "Nothing passes the filter.".to_owned()
        } else {
            String::new()
        };
        let types = feed.map_or(&[][..], |f| &f.types);
        let offered = s.asking.as_ref().map_or_else(Vec::new, |asking| {
            // the words that the field opened with narrow nothing
            let typed = typed.as_deref().unwrap_or_default();
            let typed = if typed == start_words(tree, asking) {
                ""
            } else {
                typed.trim()
            };
            choices(tree, types, asking, typed)
        });
        let head = HeadData {
            board: s.board,
            choosing: !offered.is_empty(),
            strip,
            note,
            input: s
                .asking
                .as_ref()
                .map_or_else(String::new, |a| a.label().to_owned()),
            refused: s.refused.clone(),
            columns: std::array::from_fn(|at| {
                let words = COLUMNS[at].words();
                format!("{words} ({})", columns[at].len())
            }),
            waiting: match waiting.len() {
                0 => String::new(),
                1 => "1 task waits for others.".to_owned(),
                n => format!("{n} tasks wait for others."),
            },
            detail: detail.is_some(),
        };
        let mut changed = false;
        if head != s.head {
            s.head.clone_from(&head);
            let obj = s.core.head;
            self.engine.write(tafl::Origin::Model, |w| {
                obj.update(w, |m| m.data = crate::models::Keep(head));
            });
            changed = true;
        }
        if let Some(detail) = detail.filter(|d| *d != s.read) {
            s.read.clone_from(&detail);
            let obj = s.core.detail;
            self.engine.write(tafl::Origin::Model, |w| {
                obj.update(w, |m| m.data = crate::models::Keep(detail));
            });
            changed = true;
        }
        if let Some(body) = body.filter(|b| *b != s.words) {
            s.words.clone_from(&body);
            s.own_words = write_cards(
                &mut self.engine,
                s.core.read,
                &s.own_words,
                body,
                &mut self.work.spare_lines,
            );
            changed = true;
        }
        if offered != s.choices {
            s.choices.clone_from(&offered);
            s.own_choices = write_cards(
                &mut self.engine,
                s.core.choices,
                &s.own_choices,
                offered,
                &mut self.work.spare_lines,
            );
            changed = true;
        }
        if cards != s.cards {
            s.cards.clone_from(&cards);
            s.own = write_cards(
                &mut self.engine,
                s.core.lines,
                &s.own,
                cards,
                &mut self.work.spare_lines,
            );
            changed = true;
        }
        for (at, column) in columns.into_iter().enumerate() {
            if column != s.columns[at] {
                s.columns[at].clone_from(&column);
                s.own_columns[at] = write_cards(
                    &mut self.engine,
                    s.core.columns[at],
                    &s.own_columns[at],
                    column,
                    &mut self.work.spare_lines,
                );
                changed = true;
            }
        }
        self.work.surfaces.insert(key, s);
        if let Some(id) = need_read {
            self.read_task(&root, id);
        }
        changed
    }

    /// What the page of task ID shows: the row of the outline, and what `graph/entity` said of it.
    fn detail_of(
        tree: &Tree,
        entity: Option<&(String, Value)>,
        id: &str,
        asks: &BTreeSet<String>,
    ) -> (DetailData, Vec<Card>) {
        let Some(r) = tree.get(id) else {
            return (DetailData::default(), Vec::new());
        };
        let mut meta = vec![state::state_of(r, asks).words().to_owned()];
        meta.push(status_words(&r.state).to_owned());
        meta.dedup();
        meta.extend(r.word.clone());
        meta.extend(r.holder.as_ref().map(|h| format!("held by {}", h.name)));
        meta.extend(r.priority.map(|p| format!("priority {p}")));
        meta.extend(r.labels.iter().cloned());
        let entity = entity.filter(|(e, _)| e == id).map(|(_, v)| v);
        let (mut text, mut accept) = (String::new(), String::new());
        let (mut links, mut notes) = (Vec::new(), Vec::new());
        if let Some(v) = entity {
            text = text_of(&v["entity"]["body"]);
            let data = &v["entity"]["data"];
            let data: Value = data
                .as_str()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_else(|| data.clone());
            accept = text_of(&data["acceptance"]);
            for l in v["links"].as_array().into_iter().flatten() {
                let other = ["src", "dst"]
                    .iter()
                    .filter_map(|k| l[*k].as_str())
                    .find(|o| *o != id);
                let (Some(other), Some(kind)) = (other, l["kind"].as_str()) else {
                    continue;
                };
                if kind == "parent_of" {
                    continue;
                }
                let title = tree.get(other).map_or(other, |r| r.title.as_str());
                links.push(format!("{kind}: {title}"));
            }
            for n in v["notes"].as_array().into_iter().flatten() {
                let words = ["body", "text", "title"].iter().map(|k| text_of(&n[*k]));
                notes.extend(words.into_iter().find(|w| !w.is_empty()));
            }
        }
        let children = tree.children();
        let parts = children.get(id).into_iter().flatten();
        let parts = parts.filter_map(|c| tree.get(c));
        let parts: Vec<String> = parts
            .map(|c| format!("{} \u{b7} {}", c.title, state::state_of(c, asks).words()))
            .collect();
        let mut body = Vec::new();
        let words = |title: &str, level: u32| Card {
            title: title.to_owned(),
            level,
            ..Card::default()
        };
        for (title, lines) in [
            ("", vec![text]),
            ("Acceptance", vec![accept]),
            ("Parts", parts),
            ("Links", links),
            ("Notes", notes),
        ] {
            if lines.iter().all(String::is_empty) {
                continue;
            }
            if !title.is_empty() {
                body.push(words(title, 1));
            }
            body.extend(lines.iter().map(|l| words(l, 0)));
        }
        let head = DetailData {
            crumbs: state::path_words(tree, id),
            title: r.title.clone(),
            meta: meta.join(" \u{b7} "),
            acts: !r.from_file && r.kind == OutlineKind::Task,
            held: r.holder.as_ref().is_some_and(|h| h.kind != "user"),
        };
        (head, body)
    }

    /// Tab TAB of window OS has the view, in the document NAME.
    pub(crate) fn bind_work(&mut self, tab: u64, os: u64, name: &str) {
        if let Some(s) = self.work.surfaces.get_mut(&tab) {
            s.os = os;
            return;
        }
        let surface = self.work.surface(&mut self.engine, os);
        page::install(self.docs.documents(), name, tab, surface.core);
        self.work.surfaces.insert(tab, surface);
        self.work_targets();
        if let Some(Kept::Work(kept)) = self.page_comes(tab)
            && let Some(s) = self.work.surfaces.get_mut(&tab)
        {
            s.come_back(&kept);
        }
        self.sync_work();
    }

    /// Tab TAB is gone, and its view with it.
    pub(crate) fn unbind_work(&mut self, tab: u64) {
        self.keep_field(tab);
        let Some(s) = self.work.surfaces.remove(&tab) else {
            return;
        };
        let core = s.core;
        let lines: Vec<_> = [
            (core.lines, s.own),
            (core.read, s.own_words),
            (core.choices, s.own_choices),
        ]
        .into_iter()
        .chain(core.columns.into_iter().zip(s.own_columns))
        .collect();
        self.engine.write(tafl::Origin::Model, |w| {
            for (list, own) in &lines {
                crate::models::order(w, *list, own, &[]);
                for (_, o) in own {
                    o.update(w, |m| *m = page::blank_line());
                }
            }
            core.words.set(w, String::new());
            core.entry.set(w, String::new());
        });
        let spare = lines.into_iter().flat_map(|(_, own)| own);
        self.work.spare_lines.extend(spare.map(|o| o.1));
        self.work.spare.push(core);
    }

    /// What the Work view of tab TAB keeps; none: the tab has none, or the user did nothing in it.
    pub(crate) fn work_kept(&self, tab: u64) -> Option<Kept> {
        let view = self
            .work
            .surfaces
            .get(&tab)
            .filter(|_| !is_panel(tab))?
            .kept();
        (view != WorkView::default()).then_some(Kept::Work(view))
    }

    /// What the Work view of the left panel of window OS keeps for the project ROOT.
    pub(crate) fn work_panel_kept(&self, os: u64, root: Option<&Path>) -> Kept {
        let key = self.wins.get(&os).map_or(PANEL, |w| panel_key(*w));
        let panel = self.work.surfaces.get(&key);
        let panel = panel.filter(|s| s.of.as_deref() == root);
        match panel.map(Surface::kept) {
            Some(view) if view != WorkView::default() => Kept::Work(view),
            _ => Kept::Nothing,
        }
    }

    /// Each left panel gets back what its window had.
    fn work_panels_come(&mut self) {
        let panels = self.work.surfaces.iter().filter(|(key, _)| is_panel(**key));
        let panels: Vec<(u64, u64, PathBuf)> = panels
            .filter_map(|(key, s)| Some((*key, s.os, s.of.clone()?)))
            .collect();
        for (key, os, root) in panels {
            if let Some(kept) = self.restore.work_of(os, &root)
                && let Some(s) = self.work.surfaces.get_mut(&key)
            {
                s.come_back(&kept);
            }
        }
    }

    /// The tabs that have the view.
    pub(crate) fn work_tabs(&self) -> Vec<u64> {
        let tabs = self.work.surfaces.keys().copied();
        tabs.filter(|k| !is_panel(*k)).collect()
    }

    /// Window OS closes: its tabs' views go, and its own panel. The bare `work` document stays.
    pub(crate) fn close_work(&mut self, os: u64) {
        let keys: Vec<u64> = self.work.surfaces.keys().copied().collect();
        for key in keys.into_iter().filter(|k| *k != PANEL) {
            if self.work.surfaces.get(&key).is_some_and(|s| s.os == os) {
                self.unbind_work(key);
            }
        }
    }

    /// The documents were made again: each view is installed in the new ones.
    pub(crate) fn work_again(&mut self, name: impl Fn(u64) -> String) {
        for (key, s) in &self.work.surfaces {
            let name = if is_panel(*key) {
                panel_doc(*key)
            } else {
                name(*key)
            };
            page::install(self.docs.documents(), &name, *key, s.core);
        }
    }

    /// Whether the keys of window OS are in surface KEY.
    pub(crate) fn has_work_keys(&self, os: u64, key: u64) -> bool {
        let docs = self.docs.docs();
        let mine = format!("work:{key}:");
        docs.focused(os)
            .and_then(|b| docs.tag(b))
            .is_some_and(|t| t.starts_with(&mine))
    }

    /// The surface of window OS that has the keys, else the tab that is shown there.
    pub(crate) fn work_at(&mut self, os: u64) -> Option<u64> {
        let keys: Vec<u64> = self.work.surfaces.keys().copied().collect();
        if let Some(key) = keys.iter().find(|k| self.has_work_keys(os, **k)) {
            return Some(*key);
        }
        let current = self.current_tab(os).map(|t| t.0);
        current.filter(|t| keys.contains(t))
    }

    /// The keys of window OS go to the filter of the view in tab TAB.
    pub(crate) fn keys_to_work(&mut self, os: u64, tab: TabId) {
        let docs = self.docs.documents();
        docs.focus_field(os, &page::filter(tab.0));
    }

    /// `work.open`: the Work view in a tab of window OS. A second use shows the tab that is open there.
    pub(crate) fn open_work_tab(&mut self, os: u64) -> villa::Result<u64> {
        let page_ref = Ref::Page {
            page_kind: PAGE.to_owned(),
            key: None,
        };
        self.intent(os, |d, w| {
            let opts = OpenOpts::default();
            d.open(w, page_ref, How::Pin, opts, smidja::Origin::User)
                .map(|_| ())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        let tab = self.current_tab(os);
        self.keys_to(os, tab);
        tab.map(|t| t.0)
            .ok_or_else(|| villa::Error::refused("The tab did not open."))
    }

    /// The command ID was run in window OS, on the line ARG.
    pub(crate) fn work_press(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> Changed {
        let done = if id == "work.open" {
            self.open_work_tab(os).map(|_| self.all_dirty())
        } else {
            self.work_act(os, id, arg)
        };
        done.unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    fn work_act(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> villa::Result<Changed> {
        // a row says its own surface
        let row = arg.and_then(|o| {
            self.work.surfaces.iter().find_map(|(key, s)| {
                let lists =
                    std::iter::once((&s.own, &s.cards)).chain(s.own_columns.iter().zip(&s.columns));
                let lists = lists.chain(std::iter::once((&s.own_choices, &s.choices)));
                for (own, cards) in lists {
                    if let Some(at) = own.iter().position(|(_, mine)| mine.erase() == o) {
                        return cards.get(at).map(|c| (*key, c.id.clone()));
                    }
                }
                None
            })
        });
        let key = match &row {
            Some((key, _)) => *key,
            None => self.work_at(os).ok_or_else(|| {
                villa::Error::invalid("The Work view is not open in this window.")
            })?,
        };
        let picked = row.map(|(_, id)| id);
        let asks = self.agents_asking();
        let Some(s) = self.work.surfaces.get_mut(&key) else {
            return Ok(Changed::Nothing);
        };
        if s.sent.is_some() {
            // one send at a time, and the words that are on their way are not written over
            if matches!(id, "work.input-ok" | "work.choose") {
                return Ok(Changed::Nothing);
            }
            if opens_field(id) {
                "Wait: the hub did not answer the last change yet.".clone_into(&mut s.refused);
                s.version += 1;
                self.sync_work();
                return Ok(self.all_dirty());
            }
        }
        let target = picked.clone().or_else(|| s.selected.clone());
        let empty = Tree::default();
        let tasks = s.of.as_ref().and_then(|r| self.work.projects.get(r));
        let feed = tasks.and_then(|t| t.feed.as_ref());
        let tree = feed.map_or(&empty, |f| &f.tree);
        let ver = |id: &str| tree.get(id).map_or(0, |r| r.ver);
        let mut write = None;
        // the write is of the field's words
        let mut of_field = false;
        let mut open_tab = false;
        // what the field's write was made from
        let mut said = None;
        s.refused.clear();
        match id {
            "work.pick" => {
                let Some(task) = picked else {
                    return Ok(Changed::Nothing);
                };
                if is_panel(key) {
                    open_tab = true;
                } else {
                    s.detail = true;
                }
                s.selected = Some(task);
            }
            "work.twisty" => {
                if let Some(task) = target
                    && !s.open.remove(&task)
                {
                    s.open.insert(task);
                }
            }
            "work.next" | "work.previous" => {
                let ids: Vec<&str> = s.cards.iter().map(|c| c.id.as_str()).collect();
                let at = s
                    .selected
                    .as_deref()
                    .and_then(|id| ids.iter().position(|i| *i == id));
                let next = match (at, id) {
                    (None, _) => 0,
                    (Some(at), "work.next") => (at + 1).min(ids.len().saturating_sub(1)),
                    (Some(at), _) => at.saturating_sub(1),
                };
                s.selected = ids.get(next).map(|i| (*i).to_owned());
            }
            "work.right" => {
                if let Some(task) = target
                    && tree.children().contains_key(task.as_str())
                {
                    // the second Right goes in
                    if !s.open.insert(task.clone()) {
                        s.open.remove(&task);
                        s.root = Some(task);
                        s.selected = None;
                    }
                }
            }
            "work.left" => match target {
                Some(task) if s.open.remove(&task) => {}
                Some(task) => match tree.parent(&task) {
                    Some(p) if Some(p) != s.root.as_deref() => s.selected = Some(p.to_owned()),
                    _ => {
                        s.selected.clone_from(&s.root);
                        s.root = s
                            .root
                            .as_deref()
                            .and_then(|r| tree.parent(r))
                            .map(str::to_owned);
                    }
                },
                None => s.root = None,
            },
            "work.enter" => {
                if is_panel(key) {
                    open_tab = target.is_some();
                } else {
                    s.detail = target.is_some();
                }
            }
            "work.back" => {
                if s.asking.take().is_some() {
                    (s.sent, s.written) = (None, None);
                } else if !std::mem::take(&mut s.detail) {
                    s.root = s
                        .root
                        .as_deref()
                        .and_then(|r| tree.parent(r))
                        .map(str::to_owned);
                }
            }
            "work.list" => s.board = false,
            "work.board" => s.board = true,
            "work.needs-you.jump" => {
                let needs = state::needs_you(tree, &asks);
                let at = s
                    .selected
                    .as_ref()
                    .and_then(|id| needs.iter().position(|n| n == id));
                let next = at.map_or(0, |at| (at + 1) % needs.len().max(1));
                if let Some(task) = needs.get(next) {
                    s.open
                        .extend(tree.above(task).into_iter().map(str::to_owned));
                    (s.root, s.selected) = (None, Some(task.clone()));
                    s.detail = !is_panel(key);
                }
            }
            "work.filter" => {
                let docs = self.docs.documents();
                docs.focus_field(os, &page::filter(key));
            }
            "work.new" => {
                s.asking = Some(Asking::New {
                    parent: s.root.clone(),
                })
            }
            "work.input-cancel" => (s.asking, s.sent, s.written) = (None, None, None),
            "work.choose" => {
                if let (Some(value), Some(asking)) = (picked, s.asking.clone()) {
                    match write_of(tree, &asking, &value, s.of.as_ref()) {
                        Ok(Some(w)) => {
                            (write, of_field, said) = (Some(w), true, Some((asking, value)));
                        }
                        Ok(None) => s.asking = None,
                        Err(why) => s.refused = why,
                    }
                }
            }
            "work.input-ok" => {
                let typed = self.engine.peek(s.core.entry).trim().to_owned();
                if let Some(asking) = s.asking.clone() {
                    match write_of(tree, &asking, &typed, s.of.as_ref()) {
                        Ok(Some(w)) => {
                            (write, of_field, said) = (Some(w), true, Some((asking, typed)));
                        }
                        Ok(None) => s.asking = None,
                        Err(why) => s.refused = why,
                    }
                }
            }
            "work.undo" => match s.undo.pop().map(|u| undo_of(tree, u)) {
                Some(Ok(params)) => write = Some((params, None)),
                Some(Err(why)) => s.refused = why,
                None => s.refused = "There is nothing to take back.".to_owned(),
            },
            _ => {
                let Some(task) = target else {
                    return Err(villa::Error::invalid("No task is selected."));
                };
                if tree.get(&task).is_none_or(|r| r.from_file) {
                    return Err(villa::Error::invalid(
                        "This task is not in the tracker, so it is changed where it comes from.",
                    ));
                }
                match id {
                    "work.part" => s.asking = Some(Asking::New { parent: Some(task) }),
                    "work.type" => s.asking = Some(Asking::Type { id: task }),
                    "work.title" => s.asking = Some(Asking::Title { id: task }),
                    "work.note" => s.asking = Some(Asking::Note { id: task }),
                    "work.move" => s.asking = Some(Asking::Move { id: task }),
                    "work.state" => s.asking = Some(Asking::State { id: task }),
                    "work.label" => s.asking = Some(Asking::Label { id: task }),
                    "work.take-back" => {
                        let params = json!({ "op": "reassign", "id": task, "ver": ver(&task),
                            "note": "Taken back by the user." });
                        write = Some((params, None));
                    }
                    "work.ready" | "work.review" | "work.done" | "work.drop" => {
                        let status = match id {
                            "work.ready" => "open",
                            "work.review" => "in-review",
                            "work.done" => "done",
                            _ => "dropped",
                        };
                        let old = tree
                            .get(&task)
                            .map_or_else(String::new, |r| r.state.clone());
                        let undo = Undo::Field {
                            id: task.clone(),
                            field: "status",
                            wrote: status.to_owned(),
                            old,
                        };
                        let params = set_of(&task, ver(&task), "status", status);
                        write = Some((params, Some(undo)));
                    }
                    _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
                }
            }
        }
        if s.asking.is_some() && opens_field(id) {
            s.written = None;
            let start = s
                .asking
                .as_ref()
                .map_or_else(String::new, |a| start_words(tree, a));
            let entry = s.core.entry;
            self.engine.write(tafl::Origin::User, |w| {
                entry.set(w, start);
            });
            self.docs.documents().focus_field(os, &page::entry(key));
        }
        let selected = s.selected.clone();
        s.version += 1;
        // what the view keeps for the next start may have changed
        self.mark_places(false);
        if let Some((mut params, mut undo)) = write {
            let field = of_field.then(|| {
                self.work.last += 1;
                self.work.last
            });
            let written = field.zip(said).map(|(field, (asking, words))| {
                let before = self.work.surfaces.get(&key);
                let before = before.and_then(|s| s.written.as_ref());
                // the same words for the same thing after a lost answer are the same write
                let again = before.filter(|w| w.lost && w.asking == asking && w.words == words);
                match again {
                    Some(w) => (params, undo) = (w.params.clone(), w.undo.clone()),
                    None => params["req"] = json!(request_key(field)),
                }
                Written {
                    lost: again.is_some(),
                    asking,
                    words,
                    params: params.clone(),
                    undo: undo.clone(),
                    field,
                    refused: String::new(),
                }
            });
            let went = self.write_task(key, params, undo, field);
            if let Some(s) = self.work.surfaces.get_mut(&key) {
                if went {
                    s.sent = field.or(s.sent);
                }
                if let Some(mut written) = written {
                    // nothing went out: it is refused at once, with what was said
                    if went {
                        written.lost = false;
                    } else {
                        written.refused.clone_from(&s.refused);
                    }
                    s.written = Some(written);
                }
            }
        }
        if open_tab {
            let tab = self.open_work_tab(os)?;
            if let Some(t) = self.work.surfaces.get_mut(&tab) {
                if let Some(task) = &selected {
                    let of = t.of.as_ref().and_then(|r| self.work.projects.get(r));
                    let tree = of.and_then(|p| p.feed.as_ref()).map(|f| &f.tree);
                    let above = tree.map(|t| t.above(task));
                    let above = above.into_iter().flatten().map(str::to_owned);
                    t.open.extend(above.collect::<Vec<_>>());
                }
                (t.selected, t.detail, t.root) = (selected, true, None);
                t.version += 1;
            }
        }
        self.sync_work();
        Ok(self.all_dirty())
    }

    /// The key EV in window OS, when its keys are in a Work view; none when the view does nothing of its own with it.
    pub(crate) fn work_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if self.palette.at.is_some() {
            return None;
        }
        let key = self.work_at(os)?;
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        if ev.ctrl && !ev.alt && ev.key == KeyCode::Char('z') {
            return Some(self.work_press(os, "work.undo", None));
        }
        let docs = self.docs.docs();
        let typing = docs.text_focused(os);
        let tag = docs
            .focused(os)
            .and_then(|b| docs.tag(b))
            .map(str::to_owned);
        if plain && typing {
            let asks = tag.as_deref() == Some(page::entry(key).as_str());
            return match ev.key {
                KeyCode::Named(Named::Enter) if asks => {
                    Some(self.work_press(os, "work.input-ok", None))
                }
                KeyCode::Named(Named::Escape) if asks => {
                    Some(self.work_press(os, "work.input-cancel", None))
                }
                _ => None,
            };
        }
        if !plain {
            return None;
        }
        let id = match ev.key {
            KeyCode::Named(Named::Down) => "work.next",
            KeyCode::Named(Named::Up) => "work.previous",
            KeyCode::Named(Named::Right) => "work.right",
            KeyCode::Named(Named::Left) => "work.left",
            KeyCode::Named(Named::Enter) => "work.enter",
            KeyCode::Named(Named::Backspace | Named::Escape) => "work.back",
            KeyCode::Char('/') => "work.filter",
            KeyCode::Char('n') => "work.new",
            KeyCode::Char('a') => "work.part",
            KeyCode::Char('y') => "work.type",
            KeyCode::Char('u') => "work.move",
            KeyCode::Char('m') => "work.list",
            KeyCode::Char('b') => "work.board",
            _ => return self.run_chord(b, os, ev),
        };
        Some(self.work_press(os, id, None))
    }
}

fn set_of(id: &str, ver: i64, field: &str, value: &str) -> Value {
    let mut item = json!({ "id": id, "ver": ver });
    item[field] = json!(value);
    json!({ "op": "set", "items": [item] })
}

/// The task that TYPED names: its id, else the one title that has these words.
fn named(tree: &Tree, typed: &str) -> Result<String, String> {
    if tree.get(typed).is_some() {
        return Ok(typed.to_owned());
    }
    let words = typed.to_lowercase();
    let all = tree.rows.values().map(|(_, r)| r);
    let hits: Vec<_> = all
        .filter(|r| r.title.to_lowercase().contains(&words))
        .collect();
    let whole: Vec<_> = hits
        .iter()
        .filter(|r| r.title.to_lowercase() == words)
        .collect();
    match (hits.len(), whole.len()) {
        (_, 1) => Ok(whole[0].id.clone()),
        (1, _) => Ok(hits[0].id.clone()),
        (0, _) => Err(format!("No task has \u{201c}{typed}\u{201d} in its title.")),
        (n, _) => Err(format!(
            "{n} tasks have these words: type more of the title."
        )),
    }
}

/// The `tasks/write` of what the field asked for, and how it is taken back; none: nothing to write.
fn write_of(
    tree: &Tree,
    asking: &Asking,
    typed: &str,
    root: Option<&PathBuf>,
) -> Result<Option<(Value, Option<Undo>)>, String> {
    let row = |id: &str| tree.get(id).ok_or_else(|| "The task is gone.".to_owned());
    let out = match asking {
        Asking::New { .. } | Asking::Title { .. } | Asking::Note { .. } | Asking::Label { .. }
            if typed.is_empty() =>
        {
            return Ok(None);
        }
        Asking::New { parent } => {
            let mut params = json!({ "op": "create", "title": typed });
            if let Some(parent) = parent {
                params["parent"] = json!(parent);
            }
            if let Some(root) = root {
                params["cwd"] = json!(root);
            }
            (params, None)
        }
        Asking::Type { id } => {
            let r = row(id)?;
            let old = r.word.clone().unwrap_or_default();
            let undo = Undo::Field {
                id: id.clone(),
                field: "type",
                wrote: typed.to_owned(),
                old,
            };
            (set_of(id, r.ver, "type", typed), Some(undo))
        }
        Asking::Title { id } => {
            let r = row(id)?;
            let undo = Undo::Field {
                id: id.clone(),
                field: "title",
                wrote: typed.to_owned(),
                old: r.title.clone(),
            };
            (set_of(id, r.ver, "title", typed), Some(undo))
        }
        Asking::Note { id } => (json!({ "op": "note", "id": id, "note": typed }), None),
        Asking::Move { id } => {
            let parent = (!typed.is_empty())
                .then(|| named(tree, typed))
                .transpose()?;
            let from = row(id)?.parent.clone().unwrap_or_default();
            let mut item = json!({ "id": id, "from": from });
            if let Some(parent) = &parent {
                item["parent"] = json!(parent);
            }
            let undo = Undo::Move {
                id: id.clone(),
                from: parent.unwrap_or_default(),
                to: row(id)?.parent.clone(),
            };
            (json!({ "op": "move", "moves": [item] }), Some(undo))
        }
        Asking::State { id } => {
            let (state, _) = STATES
                .iter()
                .find(|(state, words)| {
                    typed.eq_ignore_ascii_case(state) || typed.eq_ignore_ascii_case(words)
                })
                .ok_or_else(|| "The states are Ready, Review, Done and Dropped.".to_owned())?;
            let r = row(id)?;
            let undo = Undo::Field {
                id: id.clone(),
                field: "status",
                wrote: (*state).to_owned(),
                old: r.state.clone(),
            };
            (set_of(id, r.ver, "status", state), Some(undo))
        }
        Asking::Label { id } => {
            let r = row(id)?;
            let added = !r.labels.iter().any(|l| l == typed);
            let undo = Undo::Label {
                id: id.clone(),
                label: typed.to_owned(),
                added,
            };
            (label_of(id, r.ver, typed, added), Some(undo))
        }
    };
    Ok(Some(out))
}

/// The write that puts LABEL on a task, or takes it off.
fn label_of(id: &str, ver: i64, label: &str, add: bool) -> Value {
    let mut item = json!({ "id": id, "ver": ver });
    item[if add { "add" } else { "remove" }] = json!([label]);
    json!({ "op": "set", "items": [item] })
}

/// The write that takes UNDO back, when what it wrote is still there.
fn undo_of(tree: &Tree, undo: Undo) -> Result<Value, String> {
    let gone = || "The task is gone, so it cannot be taken back.".to_owned();
    match undo {
        Undo::Field {
            id,
            field,
            wrote,
            old,
        } => {
            let r = tree.get(&id).ok_or_else(gone)?;
            let now = match field {
                "status" => r.state.clone(),
                "type" => r.word.clone().unwrap_or_default(),
                _ => r.title.clone(),
            };
            if !now.eq_ignore_ascii_case(&wrote) {
                return Err("Somebody changed it since, so it stays.".to_owned());
            }
            Ok(set_of(&id, r.ver, field, &old))
        }
        Undo::Label { id, label, added } => {
            let r = tree.get(&id).ok_or_else(gone)?;
            if r.labels.contains(&label) != added {
                return Err("Somebody changed it since, so it stays.".to_owned());
            }
            Ok(label_of(&id, r.ver, &label, !added))
        }
        Undo::Move { id, from, to } => {
            tree.get(&id).ok_or_else(gone)?;
            let mut item = json!({ "id": id, "from": from });
            if let Some(to) = to {
                item["parent"] = json!(to);
            }
            Ok(json!({ "op": "move", "moves": [item] }))
        }
    }
}

fn write_cards(
    e: &mut tafl::Engine,
    list: tafl::List<Line>,
    old: &[(u64, Obj<Line>)],
    cards: Vec<Card>,
    spare: &mut Vec<Obj<Line>>,
) -> Vec<(u64, Obj<Line>)> {
    e.write(tafl::Origin::Model, |w| {
        let mut own = Vec::with_capacity(cards.len());
        for (i, card) in cards.into_iter().enumerate() {
            let held = old.get(i).map(|(_, o)| *o).or_else(|| spare.pop());
            let line = Line {
                card: crate::models::Keep(card),
            };
            let o = match held {
                Some(o) => {
                    o.update(w, |m| *m = line);
                    o
                }
                None => w.insert(line),
            };
            own.push((i as u64, o));
        }
        crate::models::order(w, list, old, &own);
        for (_, o) in old.iter().skip(own.len()) {
            o.update(w, |m| *m = page::blank_line());
            spare.push(*o);
        }
        own
    })
}

bod::command! {
    id: "work.focus",
    title: "Focus Work",
    doc: "Show the tasks of the project in the left panel and give them the keys.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::View, 1, 5).short("Work"),
    handler: |_cx, _args| Ok(json!({ "work": "focus" })),
}

bod::command! {
    id: "work.open",
    title: "Open Work in a tab",
    doc: "Open the tasks of the project as a list or a board, with one task beside it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::View, 1, 6).short("Work in a tab"),
    handler: |_cx, _args| Ok(json!({ "work": "open" })),
}

macro_rules! work_command {
    ($id:literal, $title:literal, $doc:literal) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::KeyOnly,
            handler: |_cx, _args| Ok(json!({ "work": $id })),
        }
    };
}

work_command!(
    "work.pick",
    "Read a task",
    "Show the task that was clicked."
);
work_command!(
    "work.twisty",
    "Open or close a task",
    "Show or hide the parts of a task."
);
work_command!("work.next", "Next task", "Select the task below.");
work_command!("work.previous", "Previous task", "Select the task above.");
work_command!(
    "work.right",
    "Open or go into a task",
    "Show the parts, and then go into the task."
);
work_command!(
    "work.left",
    "Close a task or go up",
    "Hide the parts, or go to the parent."
);
work_command!(
    "work.enter",
    "Read the selected task",
    "Show the selected task."
);
work_command!(
    "work.back",
    "Back",
    "Close the field or the task, or go up one level."
);
work_command!("work.list", "Show the list", "Show the tasks as a tree.");
work_command!(
    "work.board",
    "Show the board",
    "Show the tasks as cards in columns."
);
work_command!(
    "work.needs-you.jump",
    "Next task that needs you",
    "Select the next task that waits for you."
);
work_command!(
    "work.filter",
    "Filter the tasks",
    "Type to filter: words, type:, label:, held:, is:."
);
work_command!("work.new", "New task", "Make a task at this level.");
work_command!(
    "work.part",
    "Add a part",
    "Make a task below the selected one."
);
work_command!(
    "work.type",
    "Set the type",
    "Set the type of the selected task."
);
work_command!(
    "work.title",
    "Set the title",
    "Change the title of the selected task."
);
work_command!(
    "work.note",
    "Add a note",
    "Write a note on the selected task."
);
work_command!(
    "work.move",
    "Move under another task",
    "Make the selected task a part of another one."
);
work_command!(
    "work.state",
    "Set the state",
    "Set the state of the selected task from a list."
);
work_command!(
    "work.label",
    "Set a label",
    "Put a label on the selected task, or take one off."
);
work_command!(
    "work.choose",
    "Choose",
    "Take the line of the list of choices."
);
work_command!(
    "work.ready",
    "Set to ready",
    "Open the selected task again."
);
work_command!(
    "work.review",
    "Set to review",
    "Put the selected task into review."
);
work_command!("work.done", "Set to done", "Close the selected task.");
work_command!(
    "work.drop",
    "Drop the task",
    "The selected task is not done at all."
);
work_command!(
    "work.take-back",
    "Take the task back",
    "Take the task from the agent that holds it; the agent goes on until you stop it."
);
work_command!("work.input-ok", "OK", "Write what the field has.");
work_command!("work.input-cancel", "Cancel", "Close the field.");
work_command!(
    "work.undo",
    "Take back the last change in Work",
    "Take your last change of a task back."
);
