//! The terminals of this editor (docs/guide/terminal.md): a tab in a tile shows the screen of a program that the hub
//! runs. The hub is the one writer of the screen; the editor holds the rows that the hub sent, and sends keys, the
//! mouse and its size. A tab that closes ends its program; a window that closes leaves it running.

mod keys;
mod page;
mod pointer;
mod screen;

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::Arc;

use mynd::cells::{Cells, cell_size};
use runstav::methods::term::TEXT_MAX;
use serde_json::{Value, json};
use smidja::{How, OpenOpts, Ref, Side, TabFields, TabId};
use tidindi::{DedupTag, Level, Notice};

use self::page::Core;
use self::screen::{Found, Screen};
use crate::explorer::DEADLINE;
use crate::frame::{App, Changed, WindowAct};
use crate::link::Msg;
use crate::paste::{Clip, Pasted};
use crate::turn::Desktop;

/// The most bytes of one paste into a terminal.
const PASTE_MAX: usize = 8 << 20;

/// The kind of the page ([`crate::workbench::declarations`]).
pub(crate) const PAGE: &str = "terminal";
/// The setting: how many rows above the screen a terminal keeps.
const SCROLLBACK: &str = "terminal.scrollback-lines";
/// The setting: whether a program may write the clipboard.
const CLIPBOARD_WRITE: &str = "terminal.clipboard-write";
/// The setting: whether the tab closes when its program ends with no error.
const CLOSE_ON_EXIT: &str = "terminal.close-on-exit";

/// What the link tells the terminals.
#[derive(Clone, Debug, PartialEq)]
pub enum TermMsg {
    /// An event of the hub for this editor: its terminals' rows and what their programs say.
    Event { event: String, data: Value },
    /// `term/open` or `term/attach` answered, for window OS.
    Opened {
        os: u64,
        got: Arc<villa::Result<Value>>,
    },
    /// `term/list` answered; `open`: the terminals that wait are taken into window OS.
    Listed {
        os: u64,
        open: bool,
        got: Arc<villa::Result<Value>>,
    },
    /// The text of another program for a paste in window OS.
    Pasted {
        os: u64,
        got: Arc<villa::Result<String>>,
    },
}

/// One terminal of the hub that this editor holds.
#[derive(Default)]
struct Term {
    screen: Screen,
    title: String,
    /// What ended the program; none while it runs.
    ended: Option<String>,
    /// The size that the hub was told: columns, rows, and a cell's device pixels.
    size: (u16, u16, (u32, u32)),
    /// Grows at each change that shows.
    stamp: u64,
    /// What the hub was told: the keys are this terminal's; a window shows it.
    focused: bool,
    visible: bool,
}

/// The cells that the pointer marked: where it was pressed and where it is, each a row and a column.
type Selected = Option<((usize, u32), (usize, u32))>;

/// What was drawn last: the terminal's stamp, the scroll, the match, the selection and the keys.
type Drawn = (u64, usize, Option<Found>, Selected, bool);

/// The page of one tab.
struct View {
    os: u64,
    id: String,
    core: Core,
    /// How many rows the view is scrolled up.
    back: usize,
    /// The words of the search, its matches and the one that is marked.
    query: String,
    found: Vec<Found>,
    at: usize,
    selected: Selected,
    drawn: Option<Drawn>,
    title: String,
}

/// The terminals and their pages.
#[derive(Default)]
pub(crate) struct Terms {
    all: BTreeMap<String, Term>,
    open: BTreeMap<u64, View>,
    slab: Option<tafl::SlabId>,
    spare: Vec<Core>,
    /// The window whose command asks for the clipboard's text.
    paste: Option<u64>,
    /// Ends the read of another program's text when it is dropped.
    reading: Option<Box<dyn Any>>,
    /// The hub was asked which terminals wait.
    asked: bool,
    /// The tab whose cells the held pointer marks.
    drag: Option<u64>,
}

impl Terms {
    /// A tab of window OS that shows a terminal.
    pub(crate) fn tab_in(&self, os: u64) -> Option<u64> {
        let mine = self.open.iter().find(|(_, v)| v.os == os);
        mine.map(|(tab, _)| *tab)
    }

    /// Whether a terminal of window OS has the keys, as the last turn saw it.
    pub(crate) fn focused_in(&self, os: u64) -> bool {
        let mut mine = self.open.values().filter(|v| v.os == os);
        mine.any(|v| self.all.get(&v.id).is_some_and(|t| t.focused))
    }

    fn core(&mut self, e: &mut tafl::Engine) -> Core {
        if let Some(core) = self.spare.pop() {
            return core;
        }
        let slab = *self.slab.get_or_insert_with(|| {
            e.slab(tafl::InstanceKey {
                doc: PAGE.into(),
                path: Arc::from(&[][..]),
            })
        });
        Core {
            grid: e.state(slab, Arc::new(Cells::default())),
            head: e.state(slab, String::new()),
            find: e.state(slab, String::new()),
            finding: e.state(slab, false),
        }
    }
}

impl App {
    fn term_setting<T: skipan::SettingValue>(&self, key: &str) -> Option<T> {
        let got = self.settings.skipan().get::<T>(key);
        got.inspect_err(|e| tracing::warn!("{key}: {e}")).ok()
    }

    /// Tell the hub METHOD; nothing waits for the answer.
    fn term_send(&self, method: &'static str, params: Value) {
        let Some(link) = self.link.as_ref() else {
            return;
        };
        let call = link.hub().call::<_, Value>(method, &params, DEADLINE);
        let pool = link.pool().clone();
        pool.spawn("app:term", async move {
            if let Err(e) = call.await {
                tracing::debug!("the hub did not take {method}: {e}");
            }
        })
        .detach("a call about a terminal ends with the hub's answer");
    }

    /// Ask the hub METHOD; its answer comes back as WRAP says.
    fn term_ask(
        &mut self,
        os: u64,
        method: &'static str,
        params: Value,
        wrap: impl FnOnce(Arc<villa::Result<Value>>) -> TermMsg + Send + 'static,
    ) {
        let Some(link) = self.link.as_ref() else {
            let gone = villa::Error::unavailable("The editor has no hub link.");
            self.command_failed_in(os, "term.new", &gone);
            return;
        };
        let call = link.hub().call::<_, Value>(method, &params, DEADLINE);
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:term", async move {
            let got = Arc::new(call.await);
            link.tell(Msg::Term(Box::new(wrap(got))));
        })
        .detach("a call about a terminal ends with the hub's answer");
    }

    /// A terminal of window OS's project, with the user's shell.
    pub(crate) fn term_new(&mut self, os: u64) {
        let dir = self
            .project_at(os)
            .map(|p| p.root().to_string_lossy().into_owned())
            .or_else(|| stig::Env::process().home().map(str::to_owned))
            .unwrap_or_else(|| "/".to_owned());
        let lines: i64 = self.term_setting(SCROLLBACK).unwrap_or(10_000);
        let write: bool = self.term_setting(CLIPBOARD_WRITE).unwrap_or(true);
        let params = json!({
            "dir": dir,
            "env": [],
            "cols": 80,
            "rows": 24,
            "class": "editor",
            "window": lines,
            "config": [["scrollback-lines", lines], ["clipboard-write", write]],
            "place": "editor",
        });
        self.term_ask(os, "term/open", params, move |got| TermMsg::Opened {
            os,
            got,
        });
    }

    /// The tab of window OS that shows a terminal and is in front of its tile, else any tab of the window that has
    /// one.
    fn term_tab(&mut self, os: u64) -> Option<u64> {
        let front = self.current_tab(os).map(|t| t.0);
        if let Some(tab) = front.filter(|t| self.terms.open.contains_key(t)) {
            return Some(tab);
        }
        let mine = self.terms.open.iter().find(|(_, v)| v.os == os);
        mine.map(|(tab, _)| *tab)
    }

    /// Show tab TAB of window OS and give it the keys.
    fn term_show(&mut self, os: u64, tab: u64) {
        self.work_in_tab(os, TabId(tab));
        self.docs.documents().clear_focus(os);
    }

    /// Terminal ID shows in a tab of window OS: in the tile that has a terminal, else in a new tile below.
    fn term_place(&mut self, os: u64, id: &str) -> villa::Result<()> {
        let beside = self.term_tab(os).map(TabId);
        let page = Ref::Page {
            page_kind: PAGE.to_owned(),
            key: Some(id.to_owned()),
        };
        self.intent(os, |d, w| {
            let group =
                beside.and_then(|t| d.groups(w).into_iter().find(|g| d.tabs_of(*g).contains(&t)));
            let opts = OpenOpts {
                group,
                ..OpenOpts::default()
            };
            d.open(w, page, How::Pin, opts, smidja::Origin::User)?;
            if group.is_none()
                && let Some(g) = d.window(w).map(|x| x.center.active_group)
                && let Err(why) = d.split(g, Side::Down, smidja::Origin::User)
            {
                tracing::debug!("the terminal has no tile of its own: {why}");
            }
            Ok(())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        self.docs.documents().clear_focus(os);
        Ok(())
    }

    /// Tab TAB of window OS has the page of terminal ID, in the document NAME.
    pub(crate) fn bind_term(&mut self, tab: u64, os: u64, name: &str, id: &str) {
        if let Some(v) = self.terms.open.get_mut(&tab) {
            v.os = os;
            return;
        }
        if !self.terms.all.contains_key(id) {
            page::gone(self.docs.documents(), name);
            return;
        }
        let core = self.terms.core(&mut self.engine);
        page::install(self.docs.documents(), name, id, core);
        let view = View {
            os,
            id: id.to_owned(),
            core,
            back: 0,
            query: String::new(),
            found: Vec::new(),
            at: 0,
            selected: None,
            drawn: None,
            title: String::new(),
        };
        self.terms.open.insert(tab, view);
    }

    /// The page of tab TAB goes; its core is kept for the next one.
    fn unbind_term(&mut self, tab: u64) -> Option<String> {
        let v = self.terms.open.remove(&tab)?;
        let core = v.core;
        self.engine.write(tafl::Origin::Model, |w| {
            core.grid.set(w, Arc::new(Cells::default()));
            core.head.set(w, String::new());
            core.find.set(w, String::new());
            core.finding.set(w, false);
        });
        self.terms.spare.push(core);
        Some(v.id)
    }

    /// The user closed tab TAB: its program ends, unless another tab shows it.
    pub(crate) fn end_term_tab(&mut self, tab: u64) {
        let Some(id) = self.unbind_term(tab) else {
            return;
        };
        if self.terms.open.values().any(|v| v.id == id) {
            return;
        }
        if let Some(t) = self.terms.all.remove(&id)
            && t.ended.is_none()
        {
            self.term_send("term/close", json!({ "id": id }));
        }
    }

    /// Window OS closes: its pages go, and the programs go on.
    pub(crate) fn close_terms(&mut self, os: u64) {
        let mine = self.terms.open.iter().filter(|(_, v)| v.os == os);
        for tab in mine.map(|(tab, _)| *tab).collect::<Vec<_>>() {
            self.unbind_term(tab);
        }
    }

    /// The tabs that have a terminal.
    pub(crate) fn term_tabs(&self) -> Vec<u64> {
        self.terms.open.keys().copied().collect()
    }

    /// The documents were made again: each page is installed in the new ones.
    pub(crate) fn terms_again(&mut self, name: impl Fn(u64) -> String) {
        for (tab, v) in &self.terms.open {
            page::install(self.docs.documents(), &name(*tab), &v.id, v.core);
        }
    }

    /// Take what the link told; whether something that shows changed.
    pub(crate) fn term_told(&mut self, told: &TermMsg) -> bool {
        match told {
            TermMsg::Event { event, data } => self.term_event(event, data),
            TermMsg::Opened { os, got } => {
                let id = match got.as_ref() {
                    Ok(v) => v["id"].as_str().unwrap_or_default().to_owned(),
                    Err(e) => {
                        self.command_failed_in(*os, "term.new", e);
                        return true;
                    }
                };
                if id.is_empty() || !self.windows.contains_key(os) {
                    return false;
                }
                self.terms.all.entry(id.clone()).or_default();
                if let Err(e) = self.term_place(*os, &id) {
                    self.command_failed_in(*os, "term.new", &e);
                }
                true
            }
            TermMsg::Listed { os, open, got } => self.term_listed(*os, *open, got),
            TermMsg::Pasted { os, got } => {
                self.terms.reading = None;
                match got.as_ref() {
                    Ok(text) => self.term_paste_text(*os, text),
                    Err(e) => {
                        self.command_failed_in(*os, "term.paste", e);
                    }
                }
                true
            }
        }
    }

    fn term_listed(&mut self, os: u64, open: bool, got: &villa::Result<Value>) -> bool {
        let list = match got {
            Ok(v) => v.as_array().cloned().unwrap_or_default(),
            Err(e) => {
                tracing::debug!("the hub did not list its terminals: {e}");
                return false;
            }
        };
        let waits = list.iter().filter(|t| {
            let left = t["orphaned"] == true || !t["detached_at"].is_null();
            left && t["old"] != true
        });
        let ids: Vec<String> = waits
            .filter_map(|t| t["id"].as_str().map(str::to_owned))
            .collect();
        if !open {
            if ids.is_empty() {
                return false;
            }
            let n = ids.len();
            let text = if n == 1 {
                "A terminal kept running after the editor closed.".to_owned()
            } else {
                format!("{n} terminals kept running after the editor closed.")
            };
            self.notices.post(Notice {
                source: "terminal".into(),
                level: Level::Info,
                text,
                command: Some("term.reattach".to_owned()),
                key: Some(DedupTag("term:kept".to_owned())),
                ..Notice::default()
            });
            return true;
        }
        // the ones that this editor holds and shows nowhere, then the ones of an editor that is gone
        let shown = &self.terms.open;
        let hidden: Vec<String> = self
            .terms
            .all
            .keys()
            .filter(|id| !shown.values().any(|v| v.id == **id))
            .cloned()
            .collect();
        if hidden.is_empty() && ids.is_empty() {
            let none = villa::Error::invalid("No terminal waits to be shown.");
            self.command_failed_in(os, "term.reattach", &none);
            return true;
        }
        for id in &hidden {
            if let Err(e) = self.term_place(os, id) {
                self.command_failed_in(os, "term.reattach", &e);
            }
        }
        for id in ids {
            let params = json!({ "id": id, "cols": 80, "rows": 24 });
            self.term_ask(os, "term/attach", params, move |got| TermMsg::Opened {
                os,
                got,
            });
        }
        true
    }

    /// An event of the hub: EVENT with DATA.
    fn term_event(&mut self, event: &str, data: &Value) -> bool {
        if event == "view-patch" {
            return self.term_patch(data);
        }
        let id = data["id"].as_str().unwrap_or_default().to_owned();
        let Some(t) = self.terms.all.get_mut(&id) else {
            return false;
        };
        let text = |name: &str| data[name].as_str().unwrap_or_default().to_owned();
        match event {
            "term/title" => t.title = text("title"),
            "term/exit" => {
                let code = data["code"].as_i64();
                let signal = data["signal"].as_i64();
                t.ended = Some(match (code, signal) {
                    (Some(c), _) => format!("The program ended with code {c}."),
                    (_, Some(s)) => format!("A signal ({s}) ended the program."),
                    _ => "The terminal's process is gone.".to_owned(),
                });
                t.stamp += 1;
                if code == Some(0) && self.term_setting(CLOSE_ON_EXIT) == Some(true) {
                    self.term_close_tabs(&id);
                }
            }
            "term/notify" => {
                let (title, body) = (text("title"), text("body"));
                self.notices.post(Notice {
                    source: "terminal".into(),
                    level: Level::Info,
                    title,
                    text: body,
                    ..Notice::default()
                });
            }
            "term/clipboard-write" => {
                let primary = data["primary"] == true;
                let words = text("data");
                let os = self.terms.open.values().find(|v| v.id == id).map(|v| v.os);
                if let Some(os) = os.filter(|_| !primary) {
                    let text = Arc::from(words);
                    self.shell_act(
                        os,
                        WindowAct::CopyText {
                            text,
                            secret: false,
                        },
                    );
                }
            }
            _ => return false,
        }
        true
    }

    /// The tabs of terminal ID are closed: its program ended well.
    fn term_close_tabs(&mut self, id: &str) {
        let tabs = self.terms.open.iter().filter(|(_, v)| v.id == id);
        let tabs: Vec<(u64, u64)> = tabs.map(|(tab, v)| (v.os, *tab)).collect();
        for (os, tab) in tabs {
            let closed = self.intent(os, |d, _| {
                d.close(TabId(tab), smidja::Origin::User).map(|_| ())
            });
            if let Err(why) = closed {
                tracing::debug!("the tab of an ended terminal stays: {why}");
            }
        }
    }

    fn term_patch(&mut self, data: &Value) -> bool {
        let patch: rodd::Patch = match serde_json::from_value(data.clone()) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("the rows of a terminal have another shape: {e}");
                return false;
            }
        };
        let Some(id) = patch.view.strip_prefix("term:").map(str::to_owned) else {
            return false;
        };
        let (view, class, version) = (patch.view.clone(), patch.class.clone(), patch.version);
        // rows may come before the answer to `term/open` does
        let t = self.terms.all.entry(id.clone()).or_default();
        let before = t.screen.len();
        if !t.screen.apply(patch) {
            let held = t.screen.version;
            let params = json!({ "view": view, "class": class, "version": held });
            self.term_send("view/resync", params);
            return false;
        }
        t.stamp += 1;
        let added = t.screen.len().saturating_sub(before);
        // a view that is scrolled up stays on its rows
        for v in self.terms.open.values_mut().filter(|v| v.id == id) {
            if v.back > 0 {
                v.back += added;
            }
        }
        // the hub holds the next rows until this: a fast program is drawn no faster than the editor takes it
        let params = json!({ "view": view, "class": class, "version": version });
        self.term_send("view/ack", params);
        true
    }

    /// The link to the hub changed: once for each time that it is ready, the hub is asked which terminals wait.
    pub(crate) fn terms_hub(&mut self) {
        let ready = self
            .link
            .as_ref()
            .is_some_and(|l| l.hub().state().is_ready());
        if ready && !self.terms.asked {
            let os = self.windows.keys().next().copied().unwrap_or_default();
            self.term_ask(os, "term/list", json!({}), move |got| TermMsg::Listed {
                os,
                open: false,
                got,
            });
        }
        self.terms.asked = ready;
    }

    /// What a command of the terminal does.
    pub(crate) fn term_command(&mut self, os: u64, id: &str) -> villa::Result<Changed> {
        match id {
            "term.new" => self.term_new(os),
            "term.focus" => match self.term_tab(os) {
                Some(tab) => self.term_show(os, tab),
                None => self.term_new(os),
            },
            "term.reattach" => {
                self.term_ask(os, "term/list", json!({}), move |got| TermMsg::Listed {
                    os,
                    open: true,
                    got,
                });
            }
            "term.paste" => self.terms.paste = Some(os),
            _ => {
                let Some(tab) = self.term_tab(os) else {
                    return Err(villa::Error::invalid(
                        "There is no terminal in this window.",
                    ));
                };
                return self.term_tab_command(os, tab, id);
            }
        }
        Ok(self.all_dirty())
    }

    fn term_tab_command(&mut self, os: u64, tab: u64, id: &str) -> villa::Result<Changed> {
        let Some(v) = self.terms.open.get_mut(&tab) else {
            return Ok(Changed::Nothing);
        };
        match id {
            "term.copy" => {
                let t = self.terms.all.get(&v.id);
                let text = t
                    .zip(v.selected)
                    .map(|(t, (a, b))| t.screen.text_between(a, b))
                    .filter(|t| !t.is_empty())
                    .ok_or_else(|| villa::Error::invalid("Nothing is marked in the terminal."))?;
                let text = Arc::from(text);
                return Ok(self.shell_act(
                    os,
                    WindowAct::CopyText {
                        text,
                        secret: false,
                    },
                ));
            }
            "term.find" => {
                let finding = v.core.finding;
                self.engine
                    .write(tafl::Origin::Model, |w| finding.set(w, true));
                self.term_show(os, tab);
                self.docs.documents().focus_field(os, "terminal-find");
            }
            "term.find-next" => self.term_step(tab, true),
            "term.find-previous" => self.term_step(tab, false),
            "term.find-close" => {
                let (finding, find) = (v.core.finding, v.core.find);
                (v.query, v.found, v.at) = (String::new(), Vec::new(), 0);
                v.drawn = None;
                self.engine.write(tafl::Origin::Model, |w| {
                    finding.set(w, false);
                    find.set(w, String::new());
                });
                self.docs.documents().clear_focus(os);
            }
            "term.scroll-up" => self.term_scroll_screen(tab, -1),
            "term.scroll-down" => self.term_scroll_screen(tab, 1),
            "term.scroll-top" => v.back = usize::MAX,
            "term.scroll-bottom" => v.back = 0,
            _ => return Err(villa::Error::unavailable("The editor cannot do this yet.")),
        }
        Ok(self.all_dirty())
    }

    /// Scroll tab TAB by one screen, down for DOWN 1 and up for -1.
    fn term_scroll_screen(&mut self, tab: u64, down: i64) {
        let Some(v) = self.terms.open.get(&tab) else {
            return;
        };
        let high = self.terms.all.get(&v.id).map_or(2, |t| t.size.1.max(2));
        self.term_scroll_by(tab, down * i64::from(high - 1));
    }

    /// Scroll tab TAB by ROWS, down when more than 0.
    fn term_scroll_by(&mut self, tab: u64, rows: i64) {
        let Some(v) = self.terms.open.get_mut(&tab) else {
            return;
        };
        let Some(t) = self.terms.all.get(&v.id) else {
            return;
        };
        let above = t.screen.above(usize::from(t.size.1.max(1)));
        let back = i64::try_from(v.back.min(above)).unwrap_or(0);
        v.back = usize::try_from(back.saturating_sub(rows).max(0))
            .unwrap_or(0)
            .min(above);
    }

    /// Mark the next older match of tab TAB for OLDER, else the next newer one, and bring it into the view.
    fn term_step(&mut self, tab: u64, older: bool) {
        let Some(v) = self.terms.open.get_mut(&tab) else {
            return;
        };
        let n = v.found.len();
        if n == 0 {
            return;
        }
        v.at = if older {
            (v.at + 1) % n
        } else {
            (v.at + n - 1) % n
        };
        self.term_reveal(tab);
    }

    /// The marked match of tab TAB is in the view.
    fn term_reveal(&mut self, tab: u64) {
        let Some(v) = self.terms.open.get_mut(&tab) else {
            return;
        };
        let Some((t, found)) = self.terms.all.get(&v.id).zip(v.found.get(v.at)) else {
            return;
        };
        let high = usize::from(t.size.1.max(1));
        let first = t.screen.first(high, v.back);
        if !(first..first + high).contains(&found.row) {
            let below = t.screen.len().saturating_sub(found.row + 1);
            v.back = below.saturating_sub(high / 2);
        }
    }

    /// The window whose command asked for a paste, once.
    pub(crate) fn take_term_paste(&mut self) -> Option<u64> {
        self.terms.paste.take()
    }

    /// The clipboard's text goes to the terminal of window OS.
    pub(crate) fn term_paste(&mut self, os: u64, desk: &mut dyn Desktop) -> Changed {
        let done = desk.paste().and_then(|got| {
            let Some(Pasted { clip, .. }) = got else {
                return Ok(());
            };
            match clip {
                Clip::Now(text) => self.term_paste_text(os, &text),
                Clip::Later { read, stop } => {
                    let post = self.post.clone();
                    let started = saman::spawn_thread("app:term-paste", move |b| {
                        let got = Arc::new(read(b));
                        post.send(Msg::Term(Box::new(TermMsg::Pasted { os, got })));
                    });
                    drop(started?);
                    self.terms.reading = Some(stop);
                }
            }
            Ok(())
        });
        match done {
            Ok(()) => self.all_dirty(),
            Err(e) => self.command_failed_in(os, "term.paste", &e),
        }
    }

    fn term_paste_text(&mut self, os: u64, text: &str) {
        let Some(tab) = self.term_tab(os) else {
            return;
        };
        let Some(v) = self.terms.open.get_mut(&tab) else {
            return;
        };
        v.back = 0;
        let id = v.id.clone();
        if text.len() > PASTE_MAX {
            let big = villa::Error::invalid("The terminal takes at most 8 MiB in one paste.");
            self.command_failed_in(os, "term.paste", &big);
            return;
        }
        // a line of the wire holds 128 KiB of it; the hub joins the pieces into one paste
        let mut rest = text;
        while !rest.is_empty() {
            let mut at = rest.len().min(TEXT_MAX);
            while !rest.is_char_boundary(at) {
                at -= 1;
            }
            let (piece, left) = rest.split_at(at);
            rest = left;
            let params = json!({ "id": id, "text": piece, "more": !rest.is_empty() });
            self.term_send("term/paste", params);
        }
    }

    /// Each page shows what is so now, and the hub hears of a new size or of the keys; whether something changed.
    pub(crate) fn sync_terms(&mut self, b: &saman::Blocking) -> bool {
        if self.terms.open.is_empty() {
            return false;
        }
        let mut changed = false;
        let mut titles = Vec::new();
        let mut boxes: BTreeMap<u64, Vec<mynd::BoxFact>> = BTreeMap::new();
        for tab in self.term_tabs() {
            let Some(mut v) = self.terms.open.remove(&tab) else {
                continue;
            };
            let os = v.os;
            let keys = self.term_has_keys(os, tab);
            let name = page::name(&v.id);
            let placed = boxes
                .entry(os)
                .or_insert_with(|| self.window_boxes(os))
                .iter()
                .find(|f| f.text == name)
                .map(|f| f.rect);
            self.term_tells(b, os, &v.id, placed, keys);
            changed |= self.sync_term_view(&mut v, keys);
            let title = self.terms.all.get(&v.id).map(|t| {
                if t.title.is_empty() {
                    "Terminal".to_owned()
                } else {
                    t.title.clone()
                }
            });
            if let Some(title) = title.filter(|t| *t != v.title) {
                v.title.clone_from(&title);
                titles.push((os, tab, title));
            }
            self.terms.open.insert(tab, v);
        }
        // after the loop: a change of a tab binds the page again, which must find it
        for (os, tab, title) in titles {
            let fields = TabFields {
                title: Some(title),
                ..TabFields::default()
            };
            let named = self.intent(os, |d, _| d.update_tab(TabId(tab), fields).map(|_| ()));
            if let Err(why) = named {
                tracing::debug!("the tab of a terminal has no name: {why}");
            }
        }
        changed
    }

    /// The hub is told what is new of terminal ID: its size in the box PLACED, whether a window shows it, and whether
    /// it has the keys.
    fn term_tells(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        id: &str,
        placed: Option<mynd::LpRect>,
        keys: bool,
    ) {
        let scale = self.displays.scale(os).unwrap_or_default();
        let size = placed.map(|rect| {
            let (wide, high) = cell_size(b, &self.fonts, &scale);
            let px = scale.effective();
            // a whole number of cells, and at least a few
            let cols = ((rect.w.0 * px / wide).floor() as u16).max(2);
            let rows = ((rect.h.0 * px / high as f32).floor() as u16).max(1);
            (cols, rows, (wide.round() as u32, high as u32))
        });
        let Some(t) = self.terms.all.get_mut(id) else {
            return;
        };
        let mut tell = Vec::new();
        if let Some(size @ (cols, rows, cell)) = size
            && t.size != size
        {
            t.size = size;
            t.stamp += 1;
            let params =
                json!({ "id": id, "cols": cols, "rows": rows, "cell_px": [cell.0, cell.1] });
            tell.push(("term/resize", params));
        }
        if placed.is_some() != t.visible {
            t.visible = placed.is_some();
            tell.push(("term/visible", json!({ "id": id, "visible": t.visible })));
        }
        if keys != t.focused {
            t.focused = keys;
            tell.push(("term/focus", json!({ "id": id, "in": keys })));
        }
        for (method, params) in tell {
            self.term_send(method, params);
        }
    }

    /// The letters in the grids of the terminal pages, one line for each row. The cells are painted, so the text of no
    /// block holds them (a test reads them).
    #[cfg(test)]
    pub(crate) fn term_grid_words(&mut self) -> String {
        let mut out = String::new();
        for v in self.terms.open.values() {
            for row in &self.engine.peek(v.core.grid).rows {
                out.extend(row.iter().map(|c| c.text.as_str()));
                out.push('\n');
            }
        }
        out
    }

    /// The page of V shows its terminal. KEYS: the keys are the terminal's.
    fn sync_term_view(&mut self, v: &mut View, keys: bool) -> bool {
        let query = self.engine.peek(v.core.find).clone();
        let Some(t) = self.terms.all.get(&v.id) else {
            return false;
        };
        let high = usize::from(if t.size.1 == 0 { 24 } else { t.size.1 });
        if query != v.query {
            v.found = t.screen.find(&query);
            v.query = query;
            v.at = 0;
            if let Some(found) = v.found.first()
                && found.row < t.screen.first(high, v.back)
            {
                let below = t.screen.len().saturating_sub(found.row + 1);
                v.back = below.saturating_sub(high / 2);
            }
        }
        v.back = v.back.min(t.screen.above(high));
        let mark = v.found.get(v.at).copied();
        let now = (t.stamp, v.back, mark, v.selected, keys);
        if v.drawn == Some(now) {
            return false;
        }
        v.drawn = Some(now);
        let grid = Arc::new(t.screen.grid(high, v.back, mark, v.selected, keys));
        let head = t.ended.clone().unwrap_or_default();
        let core = v.core;
        self.engine.write(tafl::Origin::Model, |w| {
            core.grid.set(w, grid);
            core.head.set(w, head);
        });
        true
    }

    /// Whether the keys of window OS are the terminal's of tab TAB: it is in front, and no field and no panel has
    /// them.
    fn term_has_keys(&mut self, os: u64, tab: u64) -> bool {
        if self.current_tab(os) != Some(TabId(tab)) {
            return false;
        }
        let docs = self.docs.docs();
        docs.focused(os).is_none() && docs.wanted_view(os).is_none()
    }
}

macro_rules! term_command {
    ($id:literal, $title:literal, $doc:literal $(, $group:expr)?) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
            $(group: $group,)?
            handler: |_cx, _args| Ok(json!({ "term": $id })),
        }
    };
}

term_command!(
    "term.new",
    "New terminal",
    "Start a shell in a new terminal.",
    bod::Group::at(bod::Menu::Run, 4, 1)
);
term_command!(
    "term.focus",
    "Go to the terminal",
    "Give the keys to the terminal of this window, and start one when there is none.",
    bod::Group::at(bod::Menu::View, 1, 4).short("Terminal")
);
term_command!(
    "term.reattach",
    "Show the terminals that wait",
    "Show the terminals that run with no tab: of a closed window, or of an editor that closed.",
    bod::Group::at(bod::Menu::Run, 4, 2)
);
term_command!(
    "term.paste",
    "Paste into the terminal",
    "Send the clipboard's text to the program in the terminal."
);
term_command!(
    "term.copy",
    "Copy from the terminal",
    "Put the marked text of the terminal on the clipboard."
);
term_command!(
    "term.find",
    "Find in the terminal",
    "Search the terminal's screen and the rows above it."
);
term_command!(
    "term.find-next",
    "Find the older match",
    "Mark the next match up in the terminal."
);
term_command!(
    "term.find-previous",
    "Find the newer match",
    "Mark the next match down in the terminal."
);
term_command!(
    "term.find-close",
    "Leave the terminal's search",
    "Close the search field of the terminal."
);
term_command!(
    "term.scroll-up",
    "Scroll the terminal up",
    "Show one screen of older rows."
);
term_command!(
    "term.scroll-down",
    "Scroll the terminal down",
    "Show one screen of newer rows."
);
term_command!(
    "term.scroll-top",
    "Scroll to the oldest row",
    "Show the oldest rows of the terminal."
);
term_command!(
    "term.scroll-bottom",
    "Scroll to the end",
    "Show the newest rows of the terminal."
);
