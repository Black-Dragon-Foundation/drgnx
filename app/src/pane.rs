//! What the tabs show (docs/develop/text-pane.md): one table of the files that the tabs show, and the document of each
//! tab's place. The UI thread is the one writer of the table: [`App::sync_panes`] makes it match the tabs after each
//! change of the workbench, and [`App::take_read`] takes what a reading thread read. A file is read on a thread of its
//! own, never on the thread that draws, and only the files of the tabs that show are read: ten tabs of an earlier
//! session read one file before the first frame. A thread that a network folder does not answer stops no other one, and
//! its tab closes as any other.
//!
//! A tab's place is the document `source:<tab>`, which the window's card embeds. It shows the file's text in a view
//! block, nothing while the file is read, or the reason why there is no text.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc;

use mynd::view::ViewModel;
use skald::registry::Grammars;
use skra::DocId;
use smidja::{Ref, TabId};
use tafl::{Obj, Origin};

use crate::frame::{App, Changed};
use crate::link::Msg;

/// What a tab's place says when its tab is not a file.
const NOT_A_FILE: &str = "The editor cannot show this tab yet.";

/// How much of a file is looked at to tell whether it is text.
const SNIFF: usize = 8 * 1024;

tafl::model! {
    /// What one tab's place shows. `round` counts the changes, so that the place is built again after each one.
    pub struct Source {
        pub status: u64,
        pub round: u64,
        pub sentence: String,
    }
}

const LOADING: u64 = 0;
const READY: u64 = 1;
const FAILED: u64 = 2;

/// A file that a tab shows.
enum File {
    /// A thread reads it; only the answer with this number is taken.
    Loading(u64),
    Ready(DocId),
    Failed(String),
}

/// A tab's place.
struct Tab {
    /// The file it shows; none for a tab of another kind.
    path: Option<PathBuf>,
    model: Obj<Source>,
    /// The tab's own view of the document: its scroll and cursors.
    view: Rc<Cell<Option<Obj<ViewModel>>>>,
}

/// What a thread read.
enum Read {
    File {
        path: PathBuf,
        ticket: u64,
        doc: villa::Result<Box<skjal::Document>>,
    },
    Grammars(Box<Grammars>),
}

/// The table.
pub(crate) struct Panes {
    tabs: BTreeMap<u64, Tab>,
    files: BTreeMap<PathBuf, File>,
    tx: mpsc::Sender<Read>,
    rx: mpsc::Receiver<Read>,
    /// The number of the last read that was started.
    ticket: u64,
    /// The pool the parses run on: made with the grammars.
    parsers: Option<Arc<saman::Executor>>,
    /// What colours the views, once the grammars are loaded.
    highlighting: Option<mynd::Highlighting>,
    /// The models of closed tabs, for the next ones.
    spare: Vec<Obj<Source>>,
}

impl Panes {
    pub(crate) fn new() -> Panes {
        let (tx, rx) = mpsc::channel();
        Panes {
            tabs: BTreeMap::new(),
            files: BTreeMap::new(),
            tx,
            rx,
            ticket: 0,
            parsers: None,
            highlighting: None,
            spare: Vec::new(),
        }
    }
}

/// The lock and the folder of the grammars that ENV's folders name.
fn grammar_paths(env: &runstav::paths::Env) -> (PathBuf, PathBuf) {
    skald::registry::grammar_paths(
        &runstav::paths::config_dir(env),
        &runstav::paths::data_dir(env),
    )
}

/// The document of tab TAB's place.
fn source_name(tab: u64) -> String {
    format!("source:{tab}")
}

/// The file at PATH, read only. A file that is not text is refused with the reason.
fn read_file(b: &saman::Blocking, path: &Path) -> villa::Result<skjal::Document> {
    let doc = skjal::Document::view_file(b, path)?;
    let buf = doc.buffer();
    let head = buf.rope().bytes_in(0..buf.len_bytes().min(SNIFF))?;
    if head.contains(&0) {
        return Err(villa::Error::invalid("This file is not text."));
    }
    Ok(doc)
}

/// The document of a tab's place: the view of its file; nothing while the file is read; else the kit's empty state
/// with the reason.
fn install(
    docs: &mut mynd::Documents,
    tab: u64,
    model: Obj<Source>,
    view: Rc<Cell<Option<Obj<ViewModel>>>>,
) {
    docs.register(&source_name(tab), move |ui, _| {
        let view = view.clone();
        ui.column(move |ui| {
            ui.switch(
                move |r| {
                    let s = model.get(r);
                    s.round * 4 + s.status
                },
                move |ui, key| match (key % 4, view.get()) {
                    (READY, Some(v)) => {
                        ui.view(v)
                            .line_numbers()
                            .read_only()
                            .width(mynd::Size::Fill(1.0))
                            .height(mynd::Size::Fill(1.0));
                    }
                    (FAILED, _) => {
                        ui.empty_state("file", "", move |r| model.get(r).sentence, |_| {});
                    }
                    _ => {}
                },
            );
        })
        // the look's `.code`: 4 px above and below the lines
        .pad(mynd::Pad::xy(0.0, 4.0))
        .width(mynd::Size::Fill(1.0))
        .height(mynd::Size::Fill(1.0));
        Ok(())
    });
}

impl App {
    /// Load the grammars that ENV's folders name, on a thread of their own: the views have their colours from the frame
    /// after they came.
    pub fn load_grammars(&mut self, env: &runstav::paths::Env) -> villa::Result<()> {
        self.panes.parsers = Some(Arc::new(saman::Executor::new(1)?));
        let (lock, grammars) = grammar_paths(env);
        let (tx, post) = (self.panes.tx.clone(), self.post.clone());
        drop(saman::spawn_thread(
            "app:grammars",
            move |b| match Grammars::load_lock(b, &lock, &grammars) {
                Ok(g) => {
                    saman::delivered(tx.send(Read::Grammars(Box::new(g))), "the grammars");
                    post.send(Msg::Pane);
                }
                Err(e) => {
                    tracing::warn!("the grammars were not loaded, so text has no colour: {e}")
                }
            },
        )?);
        Ok(())
    }

    /// Load the grammars now, on this thread, for a picture: WAKE is what a finished parse calls. Whether they loaded;
    /// with none, the text of the picture has no colour.
    pub(crate) fn load_grammars_now(
        &mut self,
        b: &saman::Blocking,
        env: &runstav::paths::Env,
        wake: mynd::view::Wake,
    ) -> villa::Result<bool> {
        let (lock, grammars) = grammar_paths(env);
        match Grammars::load_lock(b, &lock, &grammars) {
            Ok(g) => {
                self.panes.parsers = Some(Arc::new(saman::Executor::new(1)?));
                self.colour_with(g, wake);
                Ok(true)
            }
            Err(e) => {
                tracing::warn!("the grammars were not loaded, so the picture has no colour: {e}");
                Ok(false)
            }
        }
    }

    /// The table holds DOC as the file PATH, with no read: a made-up state of a picture, put in before its tab opens.
    pub(crate) fn hold_made(&mut self, path: PathBuf, doc: skjal::Document) {
        let id = self.docs.documents().open_text(doc);
        self.panes.files.insert(path, File::Ready(id));
    }

    /// Open the file that the editor was started with (`drgnx PATH`) in a tab of window OS, when it was a file.
    pub fn open_named_file(&mut self, os: u64) -> villa::Result<Changed> {
        match self.project.as_ref().and_then(|p| p.file()) {
            Some(file) => {
                let file = file.to_path_buf();
                self.open_tab(os, &file, smidja::How::Pin)
            }
            None => Ok(Changed::Nothing),
        }
    }

    /// How the table holds the file PATH: `loading`, `ready` or `failed`; none for a file no tab showed.
    pub fn pane_state(&self, path: &Path) -> Option<&'static str> {
        self.panes.files.get(path).map(|f| match f {
            File::Loading(_) => "loading",
            File::Ready(_) => "ready",
            File::Failed(_) => "failed",
        })
    }

    /// The table matches the tabs: a tab that is gone takes its view, and its file when no other tab shows it; the
    /// tab that shows in each group has its place, and its file is read.
    pub(crate) fn sync_panes(&mut self) {
        let snap = self.workbench.snapshot(&mut self.engine);
        let parts = snap.parts();
        let gone: Vec<u64> = self
            .panes
            .tabs
            .keys()
            .copied()
            .filter(|id| !parts.tabs.contains_key(&TabId(*id)))
            .collect();
        let shown: Vec<(u64, Option<PathBuf>)> = parts
            .groups
            .values()
            .filter_map(|g| g.active)
            .filter_map(|id| {
                let path = match &parts.tabs.get(&id)?.r {
                    Ref::File { path, .. } => Some(PathBuf::from(path)),
                    _ => None,
                };
                Some((id.0, path))
            })
            .collect();
        for id in gone {
            self.unbind_tab(id);
        }
        for (id, path) in shown {
            self.bind_tab(id, path);
        }
    }

    /// The view of tab TAB, once its file is ready.
    pub(crate) fn view_of_tab(&self, tab: TabId) -> Option<Obj<ViewModel>> {
        self.panes.tabs.get(&tab.0)?.view.get()
    }

    /// The document of the file of tab TAB, once it is ready.
    pub(crate) fn doc_of_tab(&self, tab: TabId) -> Option<DocId> {
        match self
            .panes
            .files
            .get(self.panes.tabs.get(&tab.0)?.path.as_ref()?)?
        {
            File::Ready(doc) => Some(*doc),
            _ => None,
        }
    }

    /// Every place and file is let go: the documents were made again, and the views of the old ones are gone with them.
    pub(crate) fn reset_panes(&mut self) {
        let old = std::mem::take(&mut self.panes.tabs);
        self.panes.spare.extend(old.into_values().map(|t| t.model));
        self.panes.files.clear();
        if let Some(h) = self.panes.highlighting.clone() {
            self.docs.documents().set_highlighting(h);
        }
    }

    fn unbind_tab(&mut self, id: u64) {
        let Some(t) = self.panes.tabs.remove(&id) else {
            return;
        };
        let docs = self.docs.documents();
        if let Some(v) = t.view.take() {
            docs.close_view(v);
        }
        docs.unregister(&source_name(id));
        self.panes.spare.push(t.model);
        self.release(t.path);
    }

    /// The file PATH is let go when no tab shows it. A read that still runs for it is dropped when it answers.
    fn release(&mut self, path: Option<PathBuf>) {
        let Some(path) = path else {
            return;
        };
        if self
            .panes
            .tabs
            .values()
            .any(|o| o.path.as_ref() == Some(&path))
        {
            return;
        }
        if let Some(File::Ready(doc)) = self.panes.files.remove(&path) {
            self.docs.documents().close_text(doc);
        }
    }

    /// Tab ID, which shows PATH, has its place; its file is read when no read has started. A preview tab that shows
    /// another file now keeps its place (the window's view holds it) and lets the old view go.
    fn bind_tab(&mut self, id: u64, path: Option<PathBuf>) {
        match self.panes.tabs.get_mut(&id) {
            Some(t) if t.path != path => {
                let old = std::mem::replace(&mut t.path, path.clone());
                let (model, view) = (t.model, t.view.take());
                if let Some(v) = view {
                    self.docs.documents().close_view(v);
                }
                self.clear_place(model);
                self.release(old);
            }
            Some(_) => {}
            None => {
                let model = match self.panes.spare.pop() {
                    Some(m) => {
                        self.clear_place(m);
                        m
                    }
                    None => self.engine.write(Origin::Model, |w| {
                        w.insert(Source {
                            status: LOADING,
                            round: 0,
                            sentence: String::new(),
                        })
                    }),
                };
                let view = Rc::new(Cell::new(None));
                install(self.docs.documents(), id, model, view.clone());
                let tab = Tab {
                    path: path.clone(),
                    model,
                    view,
                };
                self.panes.tabs.insert(id, tab);
            }
        }
        if let Some(path) = &path
            && !self.panes.files.contains_key(path)
        {
            self.start_read(path.clone());
        }
        self.show_tab(id);
    }

    /// The place MODEL holds nothing of the file before: its next round.
    fn clear_place(&mut self, model: Obj<Source>) {
        self.engine.write(Origin::Model, |w| {
            model.update(w, |s| {
                s.status = LOADING;
                s.round += 1;
                s.sentence = String::new();
            });
        });
    }

    /// A thread reads PATH; [`App::take_read`] takes its answer.
    fn start_read(&mut self, path: PathBuf) {
        self.panes.ticket += 1;
        let ticket = self.panes.ticket;
        self.panes.files.insert(path.clone(), File::Loading(ticket));
        let (tx, post, at) = (self.panes.tx.clone(), self.post.clone(), path.clone());
        let started = saman::spawn_thread("app:open-file", move |b| {
            let doc = read_file(b, &at).map(Box::new);
            let read = Read::File {
                path: at,
                ticket,
                doc,
            };
            saman::delivered(tx.send(read), "a file that was read");
            post.send(Msg::Pane);
        });
        match started {
            Ok(thread) => drop(thread),
            Err(e) => {
                let why = format!("The file could not be read: {e}");
                self.panes.files.insert(path, File::Failed(why));
            }
        }
    }

    /// Tab ID's place says what its file is now.
    fn show_tab(&mut self, id: u64) {
        let Some(t) = self.panes.tabs.get(&id) else {
            return;
        };
        let (model, view) = (t.model, t.view.clone());
        let file = t.path.as_ref().map(|p| self.panes.files.get(p));
        let (status, sentence) = match file {
            None => (FAILED, NOT_A_FILE.to_owned()),
            Some(None | Some(File::Loading(_))) => (LOADING, String::new()),
            Some(Some(File::Failed(why))) => (FAILED, why.clone()),
            Some(Some(File::Ready(doc))) => {
                let doc = *doc;
                if view.get().is_none() {
                    let docs = self.docs.documents();
                    match docs.open_view(&mut self.engine, doc) {
                        Ok(v) => {
                            // the cursor starts at the first character: its line has a surface
                            let at = skjal::Sel { anchor: 0, head: 0 };
                            let me = docs.user_writer();
                            if let Err(e) = docs.set_cursors(&mut self.engine, v, me, &[at]) {
                                tracing::warn!("the cursor of a view was not set: {e}");
                            }
                            view.set(Some(v));
                        }
                        Err(e) => tracing::warn!("a view of a file was not opened: {e}"),
                    }
                }
                (READY, String::new())
            }
        };
        self.engine.write(Origin::Model, |w| {
            model.update(w, |s| {
                if s.status != status || s.sentence != sentence {
                    s.status = status;
                    s.sentence = sentence;
                    s.round += 1;
                }
            });
        });
    }

    /// Take what the reading threads read (never waits). An answer for a file that was closed meanwhile is dropped.
    pub(crate) fn take_read(&mut self) {
        while let Ok(read) = self.panes.rx.try_recv() {
            match read {
                Read::Grammars(g) => {
                    let post = self.post.clone();
                    self.colour_with(*g, Arc::new(move || post.send(Msg::Pane)));
                }
                Read::File { path, ticket, doc } => {
                    if !matches!(self.panes.files.get(&path), Some(File::Loading(t)) if *t == ticket)
                    {
                        continue;
                    }
                    let file = match doc {
                        Ok(doc) => File::Ready(self.docs.documents().open_text(*doc)),
                        Err(e) => File::Failed(e.to_string()),
                    };
                    self.panes.files.insert(path.clone(), file);
                    let tabs: Vec<u64> = self
                        .panes
                        .tabs
                        .iter()
                        .filter(|(_, t)| t.path.as_ref() == Some(&path))
                        .map(|(id, _)| *id)
                        .collect();
                    for id in tabs {
                        self.show_tab(id);
                    }
                }
            }
        }
    }

    fn colour_with(&mut self, grammars: Grammars, wake: mynd::view::Wake) {
        let Some(pool) = self.panes.parsers.as_ref().map(|p| p.handle()) else {
            return;
        };
        let limit = self
            .settings()
            .get::<i64>("view.highlight-above")
            .map_or(0, |n| u64::try_from(n).unwrap_or(0));
        let h = mynd::Highlighting {
            grammars: Arc::new(grammars),
            pool,
            limit,
            wake,
        };
        self.panes.highlighting = Some(h.clone());
        self.docs.documents().set_highlighting(h);
    }
}
