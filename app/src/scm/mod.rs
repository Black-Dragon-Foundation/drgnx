//! Source Control: the view of the left dock over the repository of a window's project (docs/guide/source-control.md).
//! The hub reads and writes the repository; this module holds what it answered, one writer ([`App::scm_told`]), and
//! makes the rows of it. It asks again when the Explorer's watch says that the project's folder changed, and after
//! each action of its own.

mod page;
mod rows;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use runstav::methods::scm::{Branches, Changes, Log};
use runstav::path_text;
use serde_json::{Value, json};
use skra::DocId;
use tafl::{List, Obj, Origin, State};

use crate::frame::{App, Changed};
use crate::link::Msg;
use crate::project::Project;
use crate::side::{FIRST, SideView};

use rows::{Data, ScmRow};

pub(crate) const DOC: &str = "source-control";
/// The tag of the view's list.
const LIST: &str = "scm-list";

/// Ask the hub METHOD with PARAMS for a TY; its answer comes back to [`App::scm_told`] for the project at ROOT, as
/// WRAP says. A macro, so that it borrows only the link.
macro_rules! ask {
    ($app:expr, $root:expr, $ty:ty, $method:expr, $params:expr, $deadline:expr, $wrap:expr) => {
        if let Some(link) = $app.link.as_ref() {
            let call = link.hub().call::<_, $ty>($method, &$params, $deadline);
            let link = link.clone();
            let pool = link.pool().clone();
            let wrap = $wrap;
            let root: PathBuf = $root;
            pool.spawn("app:scm", async move {
                let got = call.await.map_err(why);
                link.tell(Msg::Scm(Box::new((root, wrap(got)))));
            })
            .detach("a read or a command of Source Control ends with the hub's answer");
        }
    };
}

/// How many commits a page of the list has.
const GRAPH: &str = "scm.graph-commits";

/// A read or a short command.
const DEADLINE: Duration = Duration::from_secs(60);
/// A commit runs the user's hooks: the hub's own limit ends it, after ten minutes.
const COMMIT: Duration = Duration::from_secs(660);
/// A command that writes has no limit in the hub: the editor waits for its answer.
const WRITE: Duration = Duration::from_secs(3600);
/// How many branches a page has.
const BRANCHES: u32 = 100;

/// Why a call failed: the kind and the words of the error.
pub(crate) type Why = (villa::Kind, String);

fn why(e: villa::Error) -> Why {
    (e.kind(), e.message().to_owned())
}

/// What the hub answered.
#[derive(Clone, Debug, PartialEq)]
pub enum ScmMsg {
    Changes {
        asked: u64,
        more: bool,
        got: Box<Result<Changes, Why>>,
    },
    Log {
        asked: u64,
        more: bool,
        got: Box<Result<Log, Why>>,
    },
    Branches {
        more: bool,
        got: Box<Result<Branches, Why>>,
    },
    /// The files of the stage that ASK names were read: MARKED still have git's conflict marks.
    Marks {
        os: u64,
        ask: (String, String),
        marked: Vec<String>,
    },
    /// The command ID ended. MESSAGE: of a commit.
    Done {
        id: &'static str,
        os: u64,
        got: Box<Result<Value, Why>>,
        message: Option<String>,
    },
    /// The event `scm-remote`.
    Remote(Value),
}

tafl::model! {
    /// What stands over the rows.
    #[derive(Default)]
    pub struct Head {
        /// The branch with how far it is from the one it follows.
        pub branch: String,
        /// The button that goes to the remote; empty: there is nothing to send or fetch.
        pub sync: String,
        /// The command on the remote that runs (empty: none).
        pub running: String,
        /// The words of the commit button.
        pub commit: String,
        pub can_commit: bool,
        /// A command that writes runs.
        pub busy: bool,
        /// Why the last command or read failed (empty: it did not).
        pub error: String,
        /// The folder is no repository, or the first read is on its way: what to say in place of everything.
        pub none: String,
    }
}

/// The name of a commit message among the drafts has this before the folder of its project.
pub(crate) const MESSAGE_DRAFT: &str = "scm/";

fn message_draft(root: &Path) -> String {
    format!("{MESSAGE_DRAFT}{}", root.display())
}

/// The Source Control of one project.
pub(crate) struct Scm {
    root: PathBuf,
    data: Data,
    /// The head of the branch: name, ahead, behind, has an upstream.
    branch: (String, u32, u32, bool),
    /// The first read ended.
    read: bool,
    /// Why there is nothing to show.
    none: String,
    error: String,
    next_changes: Option<String>,
    next_log: Option<String>,
    next_branches: Option<String>,
    /// The number of the last read: an older answer is dropped.
    asked: u64,
    /// A read of the changes is on its way, and the folder changed again since.
    loading: bool,
    stale: bool,
    busy: bool,
    /// Its project is not held any more: it stays only until its command has ended.
    left: bool,
    /// The remote command that runs: its id and its words.
    remote: Option<(u64, String)>,
    head: Obj<Head>,
    message: State<String>,
    /// The draft that keeps the message, once its text was here.
    kept: Option<DocId>,
    list: List<ScmRow>,
    /// What the list holds.
    shown: Vec<(u64, Obj<ScmRow>)>,
}

impl Scm {
    /// The head's words. CAN_COMMIT does not look at the message: the view does, as the user types.
    fn head_now(&self) -> Head {
        let (name, ahead, behind, upstream) = &self.branch;
        let mut branch = name.clone();
        if *behind > 0 {
            branch.push_str(&format!(" \u{2193}{behind}"));
        }
        if *ahead > 0 {
            branch.push_str(&format!(" \u{2191}{ahead}"));
        }
        let sync = match (upstream, ahead + behind) {
            _ if name.is_empty() => "",
            (false, _) => "Publish",
            (true, 0) => "",
            (true, _) => "Sync Changes",
        };
        let staged = self.staged();
        let conflicts = self.data.changes.iter().any(|c| c.conflict);
        let commit = match staged {
            0 if self.data.total > 0 => format!("Commit all {}", self.data.total),
            0 => "Commit".to_owned(),
            n => format!("Commit {n} staged"),
        };
        Head {
            branch,
            sync: sync.to_owned(),
            running: self
                .remote
                .as_ref()
                .map(|r| r.1.clone())
                .unwrap_or_default(),
            commit,
            can_commit: !self.busy && !conflicts && self.data.total > 0,
            busy: self.busy,
            error: sentence(&self.error),
            none: if !self.none.is_empty() {
                self.none.clone()
            } else if self.read {
                String::new()
            } else {
                "Reading the repository\u{2026}".to_owned()
            },
        }
    }

    /// How many files have a staged side: the hub's count over all of them, or the loaded rows' when it says less. The
    /// commit button says it, and the commit that it starts takes what it says.
    fn staged(&self) -> u64 {
        let loaded = self.data.changes.iter().filter(|c| c.staged.is_some());
        self.data.staged.max(loaded.count() as u64)
    }

    /// The root as the methods take it.
    fn params(&self, mut more: Value) -> Value {
        more["root"] = Value::String(path_text::encode(&self.root));
        more
    }
}

/// The question before a stage of MARKED, the files that still have git's conflict marks. ALL: the stage is of every
/// file; else of the one file that was asked about.
fn marks_words(marked: &[String], all: bool) -> String {
    let stage = if all { "Stage all?" } else { "Stage it?" };
    match marked {
        [one] => {
            let name = one.rsplit_once('/').map_or(one.as_str(), |(_, name)| name);
            format!("Conflict marks are left in {name}. {stage}")
        }
        many => format!("{} files still have conflict marks. {stage}", many.len()),
    }
}

/// WHY as a person reads it: a capital letter first and a full stop at the end.
fn sentence(why: &str) -> String {
    let mut rest = why.trim_end().chars();
    let Some(first) = rest.next() else {
        return String::new();
    };
    let mut said: String = first.to_uppercase().chain(rest).collect();
    if !said.ends_with(['.', '!', '?']) {
        said.push('.');
    }
    said
}

/// Seconds since the epoch, for the ages of the commits.
fn now() -> i64 {
    let since = stund::wall().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl App {
    /// The project at ROOT has a Source Control and reads it (one that it has already stays); those of projects that are
    /// no longer held are dropped.
    pub(crate) fn open_scm(&mut self, root: Option<PathBuf>) {
        let held = &self.open_projects;
        // one whose commit still runs stays for the answer: the message goes only when git took it
        self.scm.retain(|r, s| {
            s.left = !(root.as_ref() == Some(r) || held.holding(r).is_some_and(|p| p.root() == r));
            s.busy || !s.left
        });
        let Some(root) = root.filter(|r| !self.scm.contains_key(r)) else {
            self.install_scm();
            return;
        };
        let e = &mut self.engine;
        let slab = e.slab(tafl::InstanceKey {
            doc: DOC.into(),
            path: Arc::from(&[][..]),
        });
        let message = e.durable(slab, String::new());
        let list = e.list::<ScmRow>();
        let head = e.write(Origin::Model, |w| w.insert(Head::default()));
        let scm = Box::new(Scm {
            root: root.clone(),
            data: Data::default(),
            branch: Default::default(),
            read: false,
            none: String::new(),
            error: String::new(),
            next_changes: None,
            next_log: None,
            next_branches: None,
            asked: 0,
            loading: false,
            stale: false,
            busy: false,
            left: false,
            remote: None,
            head,
            message,
            kept: None,
            list,
            shown: Vec::new(),
        });
        self.scm.insert(root.clone(), scm);
        self.install_scm();
        self.scm_refresh(&root);
        self.sync_scm(&root);
    }

    /// The commit message of each project is kept as the messages to agents are: in a draft, with a journal, which
    /// "Delete a text" looks into. The field holds what the user sees, and the draft follows it. Whether a field got
    /// its text of before now.
    pub(crate) fn keep_scm_messages(&mut self, b: &saman::Blocking) -> bool {
        let roots: Vec<PathBuf> = self.scm.values().map(|s| s.root.clone()).collect();
        let mut came = false;
        for root in roots {
            let Some(doc) = self.draft_doc(&message_draft(&root)) else {
                continue;
            };
            let Some(s) = self.scm.get_mut(&root) else {
                continue;
            };
            let (field, first) = (s.message, s.kept != Some(doc));
            s.kept = Some(doc);
            let typed = self.engine.peek(field);
            let held = self.draft_text(doc);
            if first && !held.is_empty() && !typed.starts_with(&held) {
                // what was typed before the text of before was read is under it
                let text = if typed.is_empty() {
                    held
                } else {
                    format!("{held}\n{typed}")
                };
                self.engine
                    .write(Origin::Model, |w| field.set(w, text.clone()));
                self.put_draft(b, doc, &text);
                came = true;
            } else if typed != held {
                self.put_draft(b, doc, &typed);
            }
            // its command has ended, and the draft has what the field had
            if self.scm.get(&root).is_some_and(|s| s.left && !s.busy) {
                self.scm.remove(&root);
            }
        }
        came
    }

    /// How many projects have a Source Control, for a test.
    pub fn scm_held(&self) -> usize {
        self.scm.len()
    }

    /// The commit message in the field of window OS, for a test.
    pub fn scm_message(&self, os: u64) -> Option<String> {
        let root = self.scm_root(os)?;
        Some(self.engine.peek(self.scm.get(&root)?.message))
    }

    /// The draft SESSION is deleted: a commit message of that name leaves its field, or the field would write it again.
    pub(crate) fn drop_scm_message(&mut self, session: &str) {
        let Some(s) = self
            .scm
            .values_mut()
            .find(|s| message_draft(&s.root) == session)
        else {
            return;
        };
        s.kept = None;
        let field = s.message;
        self.engine
            .write(Origin::Model, |w| field.set(w, String::new()));
    }

    /// The view's documents are in the documents (after they were made again too): the bare one for the first window,
    /// and one for each other window, each over the Source Control of the window's project.
    pub(crate) fn install_scm(&mut self) {
        let first = self
            .wins
            .iter()
            .find(|(_, w)| **w == FIRST)
            .map(|(os, _)| *os);
        let mut views = vec![(SideView::Scm.doc(FIRST), first)];
        for (&os, &place) in &self.wins {
            views.extend(SideView::Scm.own(place).map(|name| (name, Some(os))));
        }
        for (name, os) in views {
            let root = match os {
                Some(os) => self.root_at(os),
                None => self.open_projects.shown().map(Project::root),
            };
            match root.and_then(|r| self.scm.get(r)) {
                Some(s) => {
                    let (head, list, message) = (s.head, s.list, s.message);
                    page::install(self.docs.documents(), &name, head, list, message);
                }
                None => self.docs.documents().unregister(&name),
            }
        }
    }

    /// The root of window OS's project, when it has a Source Control.
    fn scm_root(&self, os: u64) -> Option<PathBuf> {
        let root = self.root_at(os)?;
        self.scm.contains_key(root).then(|| root.to_path_buf())
    }

    /// How many files changed in window OS's project, for its status bar.
    pub(crate) fn scm_changes(&self, os: u64) -> u64 {
        let scm = self.root_at(os).and_then(|r| self.scm.get(r));
        scm.map_or(0, |s| s.data.total)
    }

    fn scm_page_size(&self) -> u32 {
        let got = self.settings.skipan().get::<i64>(GRAPH);
        got.ok()
            .and_then(|n| u32::try_from(n).ok())
            .map_or(30, |n| n.clamp(1, runstav::methods::scm::LOG_MAX_LIMIT))
    }

    /// Read the repository at ROOT again. While a read is on its way, one more follows it.
    pub(crate) fn scm_refresh(&mut self, root: &Path) {
        let page = self.scm_page_size();
        let Some(s) = self.scm.get_mut(root) else {
            return;
        };
        if self.link.is_none() {
            return;
        }
        if s.loading {
            s.stale = true;
            return;
        }
        s.loading = true;
        s.asked += 1;
        let asked = s.asked;
        // the pages that the user opened stay
        let loaded = u32::try_from(s.data.changes.len()).unwrap_or(u32::MAX);
        let limit = loaded.clamp(
            runstav::methods::scm::CHANGES_DEFAULT_LIMIT,
            runstav::methods::scm::CHANGES_MAX_LIMIT,
        );
        let changes = s.params(json!({ "limit": limit }));
        let commits = u32::try_from(s.data.log.len()).unwrap_or(u32::MAX);
        let limit = commits.clamp(page, runstav::methods::scm::LOG_MAX_LIMIT);
        let log = s.params(json!({ "limit": limit }));
        ask!(
            self,
            root.to_path_buf(),
            Changes,
            "git/changes",
            changes,
            DEADLINE,
            move |got| {
                ScmMsg::Changes {
                    asked,
                    more: false,
                    got: Box::new(got),
                }
            }
        );
        ask!(
            self,
            root.to_path_buf(),
            Log,
            "git/log",
            log,
            DEADLINE,
            move |got| {
                ScmMsg::Log {
                    asked,
                    more: false,
                    got: Box::new(got),
                }
            }
        );
    }

    /// The folders DIRS changed (none: the link was away, so any may have).
    pub(crate) fn scm_changed(&mut self, dirs: Option<&[String]>) {
        let changed = |r: &&PathBuf| dirs.is_none_or(|d| d.contains(&path_text::encode(r)));
        let roots: Vec<PathBuf> = self.scm.keys().filter(changed).cloned().collect();
        for root in roots {
            self.scm_refresh(&root);
        }
    }

    /// What the hub told the Source Control of the project at ROOT. True when the view or the status bar changed.
    pub(crate) fn scm_told(&mut self, root: &Path, told: &ScmMsg) -> bool {
        let Some(s) = self.scm.get_mut(root) else {
            return false;
        };
        match told {
            ScmMsg::Changes { asked, more, got } => {
                if *asked != s.asked {
                    return false;
                }
                match got.as_ref() {
                    Ok(c) => {
                        if *more {
                            s.data.changes.extend(c.changes.iter().cloned());
                        } else {
                            s.data.changes.clone_from(&c.changes);
                        }
                        s.data.total = c.total;
                        s.data.staged = c.staged;
                        s.data.more_changes = c.next.is_some();
                        s.next_changes = c.next.as_ref().map(|c| c.as_str().to_owned());
                        let name = c.branch.clone().unwrap_or_default();
                        s.branch = (name, c.ahead, c.behind, c.upstream);
                        s.none = String::new();
                    }
                    Err(e) => {
                        s.data = Data::default();
                        s.branch = Default::default();
                        s.none.clone_from(&e.1);
                    }
                }
                s.read = true;
                if !*more {
                    s.loading = false;
                    if std::mem::take(&mut s.stale) {
                        self.scm_refresh(root);
                    }
                }
            }
            ScmMsg::Log { asked, more, got } => {
                if *asked != s.asked {
                    return false;
                }
                match got.as_ref() {
                    Ok(l) => {
                        if *more {
                            s.data.log.extend(l.commits.iter().cloned());
                        } else {
                            s.data.log.clone_from(&l.commits);
                        }
                        s.data.more_log = l.next.is_some();
                        s.next_log = l.next.as_ref().map(|c| c.as_str().to_owned());
                    }
                    // the changes' answer says why the folder has nothing
                    Err(e) => tracing::debug!("the commits were not read: {}", e.1),
                }
            }
            ScmMsg::Branches { more, got } => match got.as_ref() {
                Ok(b) => {
                    let page = b.branches.iter().map(|b| (b.name.clone(), b.current));
                    match s.data.branches.as_mut() {
                        Some(held) if *more => held.extend(page),
                        _ => s.data.branches = Some(page.collect()),
                    }
                    s.data.more_branches = b.next.is_some();
                    s.next_branches = b.next.as_ref().map(|c| c.as_str().to_owned());
                }
                Err(e) => s.error.clone_from(&e.1),
            },
            ScmMsg::Marks { os, ask, marked } => {
                if !marked.is_empty() {
                    let words = marks_words(marked, ask.1.is_empty());
                    s.data.marks = Some((ask.0.clone(), ask.1.clone(), words));
                } else if self.scm_root(*os).as_deref() == Some(root) {
                    let path = if ask.1.is_empty() { "." } else { &ask.1 };
                    let params = json!({ "root": path_text::encode(root), "paths": [path] });
                    if let Err(e) = self.scm_write(*os, "scm.stage", "git/stage", params, None) {
                        self.command_failed_in(*os, "scm.stage", &e);
                    }
                }
            }
            ScmMsg::Done {
                id,
                os,
                got,
                message,
            } => {
                s.busy = false;
                match got.as_ref() {
                    Ok(v) => {
                        if let Some(sent) = message {
                            let field = s.message;
                            // a message the user began meanwhile stays
                            if self.engine.peek(field) == *sent {
                                self.engine
                                    .write(Origin::Model, |w| field.set(w, String::new()));
                            }
                        }
                        if *id == "scm.commit"
                            && let Some(notice) = v["notice"].as_str()
                        {
                            self.notices.post(tidindi::Notice {
                                source: "git".into(),
                                level: tidindi::Level::Info,
                                text: notice.to_owned(),
                                ..tidindi::Notice::default()
                            });
                        }
                    }
                    Err(e) => {
                        s.error.clone_from(&e.1);
                        // said once: in the view while it shows this project, else in a notice
                        if self.views.left_view(*os) != Some(self.side_doc(*os, DOC))
                            || self.scm_root(*os).as_deref() != Some(root)
                        {
                            let why = villa::Error::new(e.0, sentence(&e.1));
                            self.command_failed_in(*os, id, &why);
                        }
                    }
                }
                self.scm_refresh(root);
            }
            ScmMsg::Remote(data) => {
                if data["root"].as_str() != Some(&path_text::encode(&s.root)) {
                    return false;
                }
                let op = data["op"].as_str().unwrap_or_default();
                if data["state"] == "running" {
                    let id = data["id"].as_u64().unwrap_or_default();
                    s.remote = Some((id, format!("git {op}\u{2026}")));
                } else {
                    s.remote = None;
                    s.error = data["error"].as_str().unwrap_or_default().to_owned();
                    self.scm_refresh(root);
                }
            }
        }
        self.sync_scm(root);
        true
    }

    /// Write what the views of the project at ROOT show: the head and the rows.
    pub(crate) fn sync_scm(&mut self, root: &Path) {
        let Some(s) = self.scm.get_mut(root) else {
            return;
        };
        let head = s.head_now();
        let want = if head.none.is_empty() {
            rows::plan(&s.data, now())
        } else {
            Vec::new()
        };
        let held: std::collections::HashMap<u64, Obj<ScmRow>> = s.shown.iter().copied().collect();
        let (slot, list, before) = (s.head, s.list, &s.shown);
        let shown = self.engine.write(Origin::Model, |w| {
            slot.update(w, |m| *m = head);
            let objs: Vec<(u64, Obj<ScmRow>)> = want
                .iter()
                .map(|row| match held.get(&row.id) {
                    Some(o) => {
                        o.update(w, |m| *m = row.clone());
                        (row.id, *o)
                    }
                    None => (row.id, w.insert(row.clone())),
                })
                .collect();
            crate::models::order(w, list, before, &objs);
            objs
        });
        s.shown = shown;
        self.sync_chrome();
        self.all_dirty();
    }

    /// Enter on a row of the list does what a press on the row does; Ctrl+Enter in the message commits; none: the key
    /// is not Source Control's.
    pub(crate) fn scm_key(&mut self, os: u64, ev: lykill::KeyEvent) -> Option<Changed> {
        use lykill::{KeyCode, Named};
        if ev.key != KeyCode::Named(Named::Enter) || self.scm_root(os).is_none() {
            return None;
        }
        let docs = self.docs.docs();
        let block = docs.focused(os)?;
        // a list runs a row's command through the documents, which reach no app code
        if !ev.ctrl && !ev.shift && !ev.alt && docs.tag(block) == Some(LIST) {
            if docs.focus_unseen(os) {
                return Some(Changed::Nothing);
            }
            let row = self
                .docs
                .documents()
                .chosen_item(&mut self.engine, os, DOC)?;
            let s = self.scm.get(self.root_at(os)?)?;
            let id = s.shown.iter().find(|(_, o)| o.erase() == row)?.0;
            let kind = rows::plan(&s.data, now())
                .into_iter()
                .find(|r| r.id == id)?
                .kind;
            let press = match kind.as_str() {
                "section" => "scm.fold",
                "file" => "scm.open",
                "branch" => "scm.checkout",
                "more" => "scm.more",
                _ => return None,
            };
            return Some(self.scm_press(os, press, Some(row)));
        }
        if !ev.ctrl {
            return None;
        }
        if docs.tag(block).is_none_or(|t| t != "scm-message") {
            return None;
        }
        let done = self.scm_command(os, "scm.commit");
        Some(done.unwrap_or_else(|e| self.command_failed_in(os, "scm.commit", &e)))
    }

    /// A command of the view with no row: from the palette, a key or the head's buttons.
    pub(crate) fn scm_command(&mut self, os: u64, id: &str) -> villa::Result<Changed> {
        if id == "scm.focus" {
            return self.scm_focus(os);
        }
        if self.scm_root(os).is_none() {
            return Err(villa::Error::invalid(
                "No project is open: there is no Source Control.",
            ));
        }
        self.scm_run(os, id, None)
    }

    /// A press on a row or a button of the view.
    pub(crate) fn scm_press(&mut self, os: u64, id: &str, arg: Option<tafl::AnyObj>) -> Changed {
        // the row under the press, made again from what the view holds
        let row = arg.and_then(|a| {
            let s = self.scm.get(self.root_at(os)?)?;
            let id = s.shown.iter().find(|(_, o)| o.erase() == a)?.0;
            rows::plan(&s.data, now()).into_iter().find(|r| r.id == id)
        });
        let done = self.scm_run(os, id, row);
        done.unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    /// The view of the left dock shows and takes the keys.
    fn scm_focus(&mut self, os: u64) -> villa::Result<Changed> {
        if self.scm_root(os).is_none() {
            return Err(villa::Error::invalid(
                "No project is open: there is no Source Control.",
            ));
        }
        self.go_to_view(os, DOC, true)
    }

    /// Read FILES of the repository at ROOT off this thread: the stage that ASK names (a row, or a section with an
    /// empty path) goes on, or asks first when one of them still has git's conflict marks.
    fn scm_read_marks(&mut self, os: u64, root: &Path, ask: (String, String), files: Vec<String>) {
        let (post, root) = (self.post.clone(), root.to_path_buf());
        self.io.run("app:scm-marks", move |b| {
            let mut marked = files;
            marked.retain(|f| {
                eitri::fs::read(b, root.join(path_text::decode(f))).is_ok_and(|bytes| {
                    !hlidskjalf::merge3::conflicts(&String::from_utf8_lossy(&bytes)).is_empty()
                })
            });
            let told = ScmMsg::Marks { os, ask, marked };
            post.send(Msg::Scm(Box::new((root, told))));
            Ok(())
        });
    }

    /// A command that writes, one at a time.
    fn scm_write(
        &mut self,
        os: u64,
        id: &'static str,
        method: &'static str,
        params: Value,
        message: Option<String>,
    ) -> villa::Result<()> {
        let Some(root) = self.scm_root(os) else {
            return Ok(());
        };
        let Some(s) = self.scm.get_mut(&root) else {
            return Ok(());
        };
        if s.busy {
            return Err(villa::Error::invalid("A git command of this view runs."));
        }
        s.busy = true;
        s.error = String::new();
        let deadline = if method == "git/commit" {
            COMMIT
        } else {
            WRITE
        };
        ask!(self, root, Value, method, params, deadline, move |got| {
            ScmMsg::Done {
                id,
                os,
                got: Box::new(got),
                message,
            }
        });
        Ok(())
    }

    fn scm_remote(&mut self, root: &Path, op: &str) {
        let Some(s) = self.scm.get_mut(root) else {
            return;
        };
        s.error = String::new();
        let params = s.params(json!({ "op": op }));
        let Some(link) = self.link.as_ref() else {
            return;
        };
        // the event says how it goes; the answer only when the hub refused
        let call = link.hub().call::<_, Value>("git/remote", &params, DEADLINE);
        let link = link.clone();
        let pool = link.pool().clone();
        let (root, named) = (root.to_path_buf(), params["root"].clone());
        let op = op.to_owned();
        pool.spawn("app:scm-remote", async move {
            if let Err(e) = call.await {
                let told = json!({ "root": named, "op": op, "error": e.message() });
                link.tell(Msg::Scm(Box::new((root, ScmMsg::Remote(told)))));
            }
        })
        .detach("a call ends with the hub's answer");
    }

    fn scm_run(&mut self, os: u64, id: &str, row: Option<ScmRow>) -> villa::Result<Changed> {
        let Some(root) = self.scm_root(os) else {
            return Ok(Changed::Nothing);
        };
        let Some(s) = self.scm.get_mut(&root) else {
            return Ok(Changed::Nothing);
        };
        let side = row.as_ref().map(|r| r.side.clone()).unwrap_or_default();
        let path = row.as_ref().map(|r| r.path.clone()).unwrap_or_default();
        // a section's row has no path: all its files
        let paths = if path.is_empty() {
            vec![".".to_owned()]
        } else {
            vec![path.clone()]
        };
        match id {
            "scm.refresh" => self.scm_refresh(&root),
            "scm.fold" => {
                if !s.data.folded.remove(&side) {
                    s.data.folded.insert(side);
                }
            }
            "scm.open" if !path.is_empty() => {
                let file = s.root.join(path_text::decode(&path));
                return self.open_for_user(os, &file, smidja::How::Preview);
            }
            "scm.stage" => {
                // "Mark as resolved": the file is read before git takes it as resolved
                if side == "merge" {
                    self.scm_read_marks(os, &root, (side, path.clone()), vec![path]);
                } else {
                    let params = s.params(json!({ "paths": paths }));
                    self.scm_write(os, "scm.stage", "git/stage", params, None)?;
                }
            }
            "scm.stage-yes" => {
                if s.data
                    .marks
                    .as_ref()
                    .is_some_and(|m| m.0 == side && m.1 == path)
                {
                    s.data.marks = None;
                    let params = s.params(json!({ "paths": paths }));
                    self.scm_write(os, "scm.stage-yes", "git/stage", params, None)?;
                }
            }
            "scm.stage-no" => s.data.marks = None,
            "scm.unstage" => {
                let params = s.params(json!({ "paths": paths }));
                self.scm_write(os, "scm.unstage", "git/unstage", params, None)?;
            }
            "scm.stage-all" => {
                let conflicts: Vec<String> = s
                    .data
                    .changes
                    .iter()
                    .filter(|c| c.conflict)
                    .map(|c| c.path.clone())
                    .collect();
                // the section that shows the question
                let at = if !conflicts.is_empty() {
                    "merge"
                } else if s.data.changes.iter().any(|c| c.unstaged.is_some()) {
                    "changes"
                } else {
                    "staged"
                };
                let at = (at.to_owned(), String::new());
                // a file that is not read here may have a conflict
                if s.data.total > s.data.changes.len() as u64 {
                    let words =
                        "Not all files are listed here, so conflict marks may be left. Stage all?";
                    s.data.marks = Some((at.0, at.1, words.to_owned()));
                } else if conflicts.is_empty() {
                    let params = s.params(json!({ "paths": ["."] }));
                    self.scm_write(os, "scm.stage-all", "git/stage", params, None)?;
                } else {
                    self.scm_read_marks(os, &root, at, conflicts);
                }
            }
            "scm.unstage-all" => {
                let params = s.params(json!({ "paths": ["."] }));
                self.scm_write(os, "scm.unstage-all", "git/unstage", params, None)?;
            }
            // nothing is lost by one press: the row asks first
            "scm.discard" => s.data.asking = Some((side, path)),
            "scm.discard-no" => s.data.asking = None,
            "scm.discard-yes" => {
                if s.data.asking.take() == Some((side, path)) {
                    let params = s.params(json!({ "paths": paths }));
                    self.scm_write(os, "scm.discard-yes", "git/discard", params, None)?;
                }
            }
            "scm.commit" => {
                let message = self.engine.peek(s.message);
                if message.trim().is_empty() {
                    return Err(villa::Error::invalid("Type a commit message first."));
                }
                // "all" is what the user saw: with no list read, they saw none
                if !s.read || !s.none.is_empty() {
                    return Err(villa::Error::invalid("The repository is not read yet."));
                }
                // as the button says; the hub asks git again and refuses "all" when something is staged
                let all = s.staged() == 0;
                let params = s.params(json!({ "message": message, "all": all }));
                self.scm_write(os, "scm.commit", "git/commit", params, Some(message))?;
            }
            "scm.undo-commit" => {
                let params = s.params(json!({}));
                self.scm_write(os, "scm.undo-commit", "git/undo-commit", params, None)?;
            }
            "scm.stash" | "scm.stash-pop" => {
                let op = if id == "scm.stash" { "push" } else { "pop" };
                let params = s.params(json!({ "op": op }));
                self.scm_write(os, "scm.stash", "git/stash", params, None)?;
            }
            "scm.sync" => {
                let op = if s.branch.3 { "sync" } else { "publish" };
                self.scm_remote(&root, op);
            }
            "scm.fetch" => self.scm_remote(&root, "fetch"),
            "scm.pull" => self.scm_remote(&root, "pull"),
            "scm.push" => self.scm_remote(&root, "push"),
            "scm.remote-stop" => {
                if let Some((number, _)) = s.remote {
                    let params = json!({ "id": number });
                    let done = |got: Result<Value, Why>| {
                        if let Err(e) = got {
                            tracing::warn!("the remote command was not stopped: {}", e.1);
                        }
                        ScmMsg::Remote(Value::Null)
                    };
                    ask!(
                        self,
                        root.clone(),
                        Value,
                        "git/remote-stop",
                        params,
                        DEADLINE,
                        done
                    );
                }
            }
            "scm.branches" => {
                if s.data.branches.take().is_none() {
                    let params = s.params(json!({ "limit": BRANCHES }));
                    let of = root.clone();
                    ask!(
                        self,
                        of,
                        Branches,
                        "git/branches",
                        params,
                        DEADLINE,
                        |got| {
                            ScmMsg::Branches {
                                more: false,
                                got: Box::new(got),
                            }
                        }
                    );
                }
            }
            "scm.checkout" => {
                s.data.branches = None;
                let params = s.params(json!({ "branch": path }));
                self.scm_write(os, "scm.checkout", "git/checkout", params, None)?;
            }
            "scm.more" => self.scm_more(&root, &side),
            _ => return Ok(Changed::Nothing),
        }
        self.sync_scm(&root);
        Ok(self.all_dirty())
    }

    /// The next page of the section SIDE.
    fn scm_more(&mut self, root: &Path, side: &str) {
        let page = self.scm_page_size();
        let Some(s) = self.scm.get(root) else {
            return;
        };
        let asked = s.asked;
        match side {
            "changes" => {
                let params = s.params(json!({ "cursor": s.next_changes }));
                let of = root.to_path_buf();
                ask!(
                    self,
                    of,
                    Changes,
                    "git/changes",
                    params,
                    DEADLINE,
                    move |got| {
                        ScmMsg::Changes {
                            asked,
                            more: true,
                            got: Box::new(got),
                        }
                    }
                );
            }
            "graph" => {
                let params = s.params(json!({ "cursor": s.next_log, "limit": page }));
                let of = root.to_path_buf();
                ask!(self, of, Log, "git/log", params, DEADLINE, move |got| {
                    ScmMsg::Log {
                        asked,
                        more: true,
                        got: Box::new(got),
                    }
                });
            }
            _ => {
                let cursor = s.next_branches.clone();
                let params = s.params(json!({ "cursor": cursor, "limit": BRANCHES }));
                let of = root.to_path_buf();
                ask!(
                    self,
                    of,
                    Branches,
                    "git/branches",
                    params,
                    DEADLINE,
                    |got| {
                        ScmMsg::Branches {
                            more: true,
                            got: Box::new(got),
                        }
                    }
                );
            }
        }
    }
}

macro_rules! scm_command {
    ($id:literal, $title:literal, $doc:literal, $word:literal $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
            $(group: $group,)?
            handler: |_cx, _args| Ok(json!({ "scm": $word })),
        }
    };
    (row $id:literal, $title:literal, $doc:literal, $word:literal) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::KeyOnly,
            handler: |_cx, _args| Ok(json!({ "scm": $word })),
        }
    };
}

scm_command!(
    "scm.focus",
    "Source Control",
    "Show Source Control in the left dock and move the focus to it.",
    "focus",
    bod::Group::at(bod::Menu::View, 1, 2)
);
scm_command!(
    "scm.refresh",
    "Git: refresh",
    "Read the project's repository again.",
    "refresh",
    bod::Group::at(bod::Menu::File, 2, 21).short("Refresh")
);
scm_command!(
    "scm.commit",
    "Git: commit",
    "Commit what is staged with the message of Source Control; with nothing staged, commit every change.",
    "commit",
    bod::Group::at(bod::Menu::File, 2, 10).short("Commit")
);
scm_command!(
    "scm.undo-commit",
    "Git: undo the last commit",
    "Take the last commit back and keep its changes staged.",
    "undo-commit",
    bod::Group::at(bod::Menu::File, 2, 11).short("Undo the last commit")
);
scm_command!(
    "scm.stage-all",
    "Git: stage all changes",
    "Stage every change of the repository.",
    "stage-all",
    bod::Group::at(bod::Menu::File, 2, 12).short("Stage all changes")
);
scm_command!(
    "scm.unstage-all",
    "Git: unstage all changes",
    "Take every change out of the index; the files stay.",
    "unstage-all",
    bod::Group::at(bod::Menu::File, 2, 13).short("Unstage all changes")
);
scm_command!(
    "scm.fetch",
    "Git: fetch",
    "Fetch from the remote.",
    "fetch",
    bod::Group::at(bod::Menu::File, 2, 17).short("Fetch")
);
scm_command!(
    "scm.pull",
    "Git: pull",
    "Pull from the remote.",
    "pull",
    bod::Group::at(bod::Menu::File, 2, 14).short("Pull")
);
scm_command!(
    "scm.push",
    "Git: push",
    "Push to the remote.",
    "push",
    bod::Group::at(bod::Menu::File, 2, 15).short("Push")
);
scm_command!(
    "scm.sync",
    "Git: sync",
    "Pull, then push; a branch with no upstream is published.",
    "sync",
    bod::Group::at(bod::Menu::File, 2, 16).short("Sync")
);
scm_command!(
    "scm.stash",
    "Git: stash",
    "Set every change aside, also the files git does not hold.",
    "stash",
    bod::Group::at(bod::Menu::File, 2, 19).short("Stash")
);
scm_command!(
    "scm.stash-pop",
    "Git: pop the stash",
    "Bring back what was set aside last.",
    "stash-pop",
    bod::Group::at(bod::Menu::File, 2, 20).short("Pop the stash")
);
scm_command!(
    "scm.branches",
    "Git: switch branch",
    "List the branches in Source Control; a click on one checks it out.",
    "branches",
    bod::Group::at(bod::Menu::File, 2, 18).short("Switch the branch\u{2026}")
);
scm_command!(
    row
    "scm.open",
    "Open the changed file",
    "Show the changed file of the row in the preview tab.",
    "open"
);
scm_command!(row "scm.stage", "Stage", "Stage the file of the row.", "stage");
scm_command!(row "scm.stage-yes", "Stage anyway", "Stage the text that the row asked about, with its conflict marks.", "stage-yes");
scm_command!(row "scm.stage-no", "Cancel", "Stage nothing: the row asked about conflict marks.", "stage-no");
scm_command!(row "scm.unstage", "Unstage", "Take the file of the row out of the index.", "unstage");
scm_command!(
    row
    "scm.discard",
    "Discard changes",
    "Ask whether the changes of the row go back to the text in the index.",
    "discard"
);
scm_command!(row "scm.discard-yes", "Discard", "Discard the changes the row asked about.", "discard-yes");
scm_command!(row "scm.discard-no", "Keep", "Keep the changes the row asked about.", "discard-no");
scm_command!(row "scm.fold", "Fold the section", "Fold or unfold a section of Source Control.", "fold");
scm_command!(row "scm.more", "Show more", "Load the next page of the section.", "more");
scm_command!(row "scm.checkout", "Check out", "Check out the branch of the row.", "checkout");
scm_command!(row "scm.remote-stop", "Stop", "Stop the command that talks to the remote.", "remote-stop");
