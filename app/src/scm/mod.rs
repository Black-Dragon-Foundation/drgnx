//! Source Control: the view of the left dock over the repository of the open project (docs/guide/source-control.md).
//! The hub reads and writes the repository; this module holds what it answered, one writer ([`App::scm_told`]), and
//! makes the rows of it. It asks again when the Explorer's watch says that the project's folder changed, and after
//! each action of its own.

mod page;
mod rows;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use runstav::methods::scm::{Branches, Changes, Log};
use runstav::path_text;
use serde_json::{Value, json};
use tafl::{List, Obj, Origin, State};

use crate::frame::{App, Changed};
use crate::link::Msg;

use rows::{Data, Row};

pub(crate) const DOC: &str = "source-control";

/// Ask the hub METHOD with PARAMS for a TY; its answer comes back to [`App::scm_told`] as WRAP says. A macro, so that
/// it borrows only the link.
macro_rules! ask {
    ($app:expr, $ty:ty, $method:expr, $params:expr, $deadline:expr, $wrap:expr) => {
        if let Some(link) = $app.link.as_ref() {
            let call = link.hub().call::<_, $ty>($method, &$params, $deadline);
            let link = link.clone();
            let pool = link.pool().clone();
            let wrap = $wrap;
            pool.spawn("app:scm", async move {
                let got = call.await.map_err(why);
                link.tell(Msg::Scm(Box::new(wrap(got))));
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
    /// The remote command that runs: its id and its words.
    remote: Option<(u64, String)>,
    head: Obj<Head>,
    message: State<String>,
    list: List<Row>,
    /// What the list holds.
    shown: Vec<(u64, Obj<Row>)>,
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
        let staged = self.data.changes.iter().filter(|c| c.staged.is_some());
        let staged = staged.count();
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
            error: self.error.clone(),
            none: if !self.none.is_empty() {
                self.none.clone()
            } else if self.read {
                String::new()
            } else {
                "Reading the repository\u{2026}".to_owned()
            },
        }
    }

    /// The root as the methods take it.
    fn params(&self, mut more: Value) -> Value {
        more["root"] = Value::String(path_text::encode(&self.root));
        more
    }
}

/// Seconds since the epoch, for the ages of the commits.
fn now() -> i64 {
    let since = stund::wall().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl App {
    /// Source Control is made again for ROOT, the folder of the project that is open now, and reads it.
    pub(crate) fn open_scm(&mut self, root: Option<std::path::PathBuf>) {
        if self.scm.as_ref().map(|s| &s.root) == root.as_ref() {
            self.install_scm();
            return;
        }
        self.scm = None;
        let Some(root) = root else {
            return;
        };
        let e = &mut self.engine;
        let slab = e.slab(tafl::InstanceKey {
            doc: DOC.into(),
            path: Arc::from(&[][..]),
        });
        let message = e.durable(slab, String::new());
        let list = e.list::<Row>();
        let head = e.write(Origin::Model, |w| w.insert(Head::default()));
        self.scm = Some(Box::new(Scm {
            root,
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
            remote: None,
            head,
            message,
            list,
            shown: Vec::new(),
        }));
        self.install_scm();
        self.scm_refresh();
        self.sync_scm();
    }

    /// The view's document, presentations and commands are in the documents (after they were made again too).
    pub(crate) fn install_scm(&mut self) {
        if let Some(s) = &self.scm {
            page::install(self.docs.documents(), s.head, s.list, s.message);
        }
    }

    /// How many files changed, for the status bar.
    pub(crate) fn scm_changes(&self) -> u64 {
        self.scm.as_ref().map_or(0, |s| s.data.total)
    }

    fn scm_page_size(&self) -> u32 {
        let got = self.settings.skipan().get::<i64>(GRAPH);
        got.ok()
            .and_then(|n| u32::try_from(n).ok())
            .map_or(30, |n| n.clamp(1, runstav::methods::scm::LOG_MAX_LIMIT))
    }

    /// Read the repository again. While a read is on its way, one more follows it.
    pub(crate) fn scm_refresh(&mut self) {
        let page = self.scm_page_size();
        let Some(s) = self.scm.as_mut() else {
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
        ask!(self, Log, "git/log", log, DEADLINE, move |got| {
            ScmMsg::Log {
                asked,
                more: false,
                got: Box::new(got),
            }
        });
    }

    /// The folders DIRS changed (none: the link was away, so any may have).
    pub(crate) fn scm_changed(&mut self, dirs: Option<&[String]>) {
        let Some(s) = self.scm.as_ref() else {
            return;
        };
        let root = path_text::encode(&s.root);
        if dirs.is_none_or(|d| d.contains(&root)) {
            self.scm_refresh();
        }
    }

    /// What the hub told Source Control. True when the view or the status bar changed.
    pub(crate) fn scm_told(&mut self, told: &ScmMsg) -> bool {
        let Some(s) = self.scm.as_mut() else {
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
                        self.scm_refresh();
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
                        self.command_failed_in(*os, id, &villa::Error::new(e.0, e.1.clone()));
                    }
                }
                self.scm_refresh();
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
                    self.scm_refresh();
                }
            }
        }
        self.sync_scm();
        true
    }

    /// Write what the view shows: the head and the rows.
    pub(crate) fn sync_scm(&mut self) {
        let Some(s) = self.scm.as_mut() else {
            return;
        };
        let head = s.head_now();
        let want = if head.none.is_empty() {
            rows::plan(&s.data, now())
        } else {
            Vec::new()
        };
        let held: std::collections::HashMap<u64, Obj<Row>> = s.shown.iter().copied().collect();
        let (slot, list, before) = (s.head, s.list, &s.shown);
        let shown = self.engine.write(Origin::Model, |w| {
            slot.update(w, |m| *m = head);
            let objs: Vec<(u64, Obj<Row>)> = want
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

    /// Ctrl+Enter in the message commits; none: the key is not Source Control's.
    pub(crate) fn scm_key(&mut self, os: u64, ev: lykill::KeyEvent) -> Option<Changed> {
        use lykill::{KeyCode, Named};
        if self.scm.is_none() || !ev.ctrl || ev.key != KeyCode::Named(Named::Enter) {
            return None;
        }
        let docs = self.docs.docs();
        let block = docs.focused(os)?;
        if docs.tag(block).is_none_or(|t| t != "scm-message") {
            return None;
        }
        let done = self.scm_command(os, "scm.commit");
        Some(done.unwrap_or_else(|e| self.command_failed_in(os, "scm.commit", &e)))
    }

    /// The view PLACE of window OS's left dock shows and takes the keys. NAME: what a refusal calls it.
    pub(crate) fn show_left(&mut self, os: u64, place: &str, name: &str) -> villa::Result<()> {
        self.intent(os, |d, w| {
            let now = d.window(w).and_then(|win| win.left.place.clone());
            // to navigate to the place that shows already would hide the dock
            if now.as_deref().unwrap_or("files") != place {
                d.navigate(w, place, smidja::Origin::User)?;
            }
            d.side(
                w,
                smidja::Region::Left,
                smidja::Vis::Show,
                smidja::Origin::User,
            )?;
            if d.fold(w)
                .is_some_and(|f| f.left == smidja::SideFold::Folded)
            {
                return Err(smidja::Refusal::new(format!(
                    "The window is too narrow to show {name}."
                )));
            }
            let left = smidja::FocusTarget::Region(smidja::Region::Left);
            d.focus(w, left, smidja::Origin::User).map(|_| ())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))
    }

    /// A command of the view with no row: from the palette, a key or the head's buttons.
    pub(crate) fn scm_command(&mut self, os: u64, id: &str) -> villa::Result<Changed> {
        if id == "scm.focus" {
            return self.scm_focus(os);
        }
        if self.scm.is_none() {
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
            let s = self.scm.as_ref()?;
            let id = s.shown.iter().find(|(_, o)| o.erase() == a)?.0;
            rows::plan(&s.data, now()).into_iter().find(|r| r.id == id)
        });
        let done = self.scm_run(os, id, row);
        done.unwrap_or_else(|e| self.command_failed_in(os, id, &e))
    }

    /// The view of the left dock shows and takes the keys.
    fn scm_focus(&mut self, os: u64) -> villa::Result<Changed> {
        if self.scm.is_none() {
            return Err(villa::Error::invalid(
                "No project is open: there is no Source Control.",
            ));
        }
        self.show_left(os, DOC, "Source Control")?;
        self.docs.documents().want_list(os, DOC);
        Ok(self.all_dirty())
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
        let Some(s) = self.scm.as_mut() else {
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
        ask!(self, Value, method, params, deadline, move |got| {
            ScmMsg::Done {
                id,
                os,
                got: Box::new(got),
                message,
            }
        });
        Ok(())
    }

    fn scm_remote(&mut self, op: &str) {
        let Some(s) = self.scm.as_mut() else {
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
        let root = params["root"].clone();
        let op = op.to_owned();
        pool.spawn("app:scm-remote", async move {
            if let Err(e) = call.await {
                let told = json!({ "root": root, "op": op, "error": e.message() });
                link.tell(Msg::Scm(Box::new(ScmMsg::Remote(told))));
            }
        })
        .detach("a call ends with the hub's answer");
    }

    fn scm_run(&mut self, os: u64, id: &str, row: Option<Row>) -> villa::Result<Changed> {
        let Some(s) = self.scm.as_mut() else {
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
            "scm.refresh" => self.scm_refresh(),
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
                let params = s.params(json!({ "paths": paths }));
                self.scm_write(os, "scm.stage", "git/stage", params, None)?;
            }
            "scm.unstage" => {
                let params = s.params(json!({ "paths": paths }));
                self.scm_write(os, "scm.unstage", "git/unstage", params, None)?;
            }
            "scm.stage-all" => {
                let params = s.params(json!({ "paths": ["."] }));
                self.scm_write(os, "scm.stage-all", "git/stage", params, None)?;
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
                let all = !s.data.changes.iter().any(|c| c.staged.is_some());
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
                self.scm_remote(op);
            }
            "scm.fetch" => self.scm_remote("fetch"),
            "scm.pull" => self.scm_remote("pull"),
            "scm.push" => self.scm_remote("push"),
            "scm.remote-stop" => {
                if let Some((number, _)) = s.remote {
                    let params = json!({ "id": number });
                    let done = |got: Result<Value, Why>| {
                        if let Err(e) = got {
                            tracing::warn!("the remote command was not stopped: {}", e.1);
                        }
                        ScmMsg::Remote(Value::Null)
                    };
                    ask!(self, Value, "git/remote-stop", params, DEADLINE, done);
                }
            }
            "scm.branches" => {
                if s.data.branches.take().is_none() {
                    let params = s.params(json!({ "limit": BRANCHES }));
                    ask!(self, Branches, "git/branches", params, DEADLINE, |got| {
                        ScmMsg::Branches {
                            more: false,
                            got: Box::new(got),
                        }
                    });
                }
            }
            "scm.checkout" => {
                s.data.branches = None;
                let params = s.params(json!({ "branch": path }));
                self.scm_write(os, "scm.checkout", "git/checkout", params, None)?;
            }
            "scm.more" => self.scm_more(&side),
            _ => return Ok(Changed::Nothing),
        }
        self.sync_scm();
        Ok(self.all_dirty())
    }

    /// The next page of the section SIDE.
    fn scm_more(&mut self, side: &str) {
        let page = self.scm_page_size();
        let Some(s) = self.scm.as_ref() else {
            return;
        };
        let asked = s.asked;
        match side {
            "changes" => {
                let params = s.params(json!({ "cursor": s.next_changes }));
                ask!(self, Changes, "git/changes", params, DEADLINE, move |got| {
                    ScmMsg::Changes {
                        asked,
                        more: true,
                        got: Box::new(got),
                    }
                });
            }
            "graph" => {
                let params = s.params(json!({ "cursor": s.next_log, "limit": page }));
                ask!(self, Log, "git/log", params, DEADLINE, move |got| {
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
                ask!(self, Branches, "git/branches", params, DEADLINE, |got| {
                    ScmMsg::Branches {
                        more: true,
                        got: Box::new(got),
                    }
                });
            }
        }
    }
}

macro_rules! scm_command {
    ($id:literal, $title:literal, $doc:literal, $word:literal) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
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
    "focus"
);
scm_command!(
    "scm.refresh",
    "Git: refresh",
    "Read the project's repository again.",
    "refresh"
);
scm_command!(
    "scm.commit",
    "Git: commit",
    "Commit what is staged with the message of Source Control; with nothing staged, commit every change.",
    "commit"
);
scm_command!(
    "scm.undo-commit",
    "Git: undo the last commit",
    "Take the last commit back and keep its changes staged.",
    "undo-commit"
);
scm_command!(
    "scm.stage-all",
    "Git: stage all changes",
    "Stage every change of the repository.",
    "stage-all"
);
scm_command!(
    "scm.unstage-all",
    "Git: unstage all changes",
    "Take every change out of the index; the files stay.",
    "unstage-all"
);
scm_command!("scm.fetch", "Git: fetch", "Fetch from the remote.", "fetch");
scm_command!("scm.pull", "Git: pull", "Pull from the remote.", "pull");
scm_command!("scm.push", "Git: push", "Push to the remote.", "push");
scm_command!(
    "scm.sync",
    "Git: sync",
    "Pull, then push; a branch with no upstream is published.",
    "sync"
);
scm_command!(
    "scm.stash",
    "Git: stash",
    "Set every change aside, also the files git does not hold.",
    "stash"
);
scm_command!(
    "scm.stash-pop",
    "Git: pop the stash",
    "Bring back what was set aside last.",
    "stash-pop"
);
scm_command!(
    "scm.branches",
    "Git: switch branch",
    "List the branches in Source Control; a click on one checks it out.",
    "branches"
);
scm_command!(
    row
    "scm.open",
    "Open the changed file",
    "Show the changed file of the row in the preview tab.",
    "open"
);
scm_command!(row "scm.stage", "Stage", "Stage the file of the row.", "stage");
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
