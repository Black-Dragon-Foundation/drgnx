//! The conversations that the windows show (docs/develop/agents-panel.md, "A conversation"): the one in each panel, and the
//! one in each tab of a conversation. Each has its own place in the text and its own part of the conversation
//! ([`super::talks`]), so two of them never move each other. What the user writes is one text for each agent
//! ([`super::drafts`]), and each place has a view of it.
//!
//! All of it is written at the end of a turn ([`App::sync_chats`]). While a place does not show, it holds nothing in the hub
//! and has no blocks; where the user read is kept.

mod undo;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use kvardi::Lp;
use lykill::{KeyCode, KeyEvent, Named};
use mynd::view::ViewModel;
use mynd::{Anchor, Obj, Spot};
use runstav::methods::agent_rows::{AgentRow, RowHold, RowLife};
use runstav::methods::agent_talk::{AgentTalk, BlockBody, Inside, Talk as WireTalk};
use runstav::methods::agents::{ToolOutput, Transcript};
use runstav::methods::files::Privacy;
use serde_json::{Value, json};
use skra::DocId;
use skra::places::{self, Kept};
use smidja::{How, OpenOpts, Origin, Ref, TabFields, TabId};
use tafl::{AnyObj, Engine};

use super::earlier::Past;
use super::list::{self, CodeLine};
use super::rows::{self, RowState};
use super::select::Said;
use super::steps::{self, Content, Within};
use super::talk::{self, Bare, Core, Look, Next, Send, TalkLine, TalkPage, Who};
use super::talks::{Ask, Known, PAGE, Page, Talk, Want};
use super::view::{Pick, Side, write_list};
use super::{Got, Told, drafts};
use crate::explorer::DEADLINE;
use crate::frame::{App, Changed};
use crate::link::{Link, Msg};
use crate::models::Keep;
use crate::review;

pub(crate) use undo::{WORKS, last_turn};

/// The bytes of an output that are read at a time.
const OUTPUT: u64 = 64 << 10;

/// The icon of a tab of a conversation.
const ICON: &str = "bot";

/// The room that the line of earlier text takes: its gap and its height.
const EARLY_HIGH: f32 = 32.0;

/// Where a conversation shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Place {
    /// The panel of this window.
    Dock(u64),
    /// The tab with this number.
    Tab(u64),
}

impl Place {
    pub(super) fn name(self) -> String {
        match self {
            Place::Dock(os) => list::place(os),
            Place::Tab(tab) => format!("tab-{tab}"),
        }
    }
}

/// Where the user reads: the line at the top, and its place in the list.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Stand {
    /// None: an earlier run of the editor kept it ([`Talk::resume`]).
    epoch: Option<u64>,
    number: u64,
    offset: Lp,
}

impl Stand {
    /// As the store has it: two numbers.
    fn kept(self) -> String {
        format!("{}:{}", self.number, self.offset.0)
    }

    fn of_kept(text: &str) -> Option<Stand> {
        let (number, offset) = text.split_once(':')?;
        let offset: f32 = offset.parse().ok()?;
        offset.is_finite().then_some(Stand {
            epoch: None,
            number: number.parse().ok()?,
            offset: Lp(offset),
        })
    }
}

/// What the hub says of the session itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Info {
    model: Option<String>,
    /// How much of the context is used, in percent.
    context: Option<u32>,
}

impl Info {
    fn of(t: &Transcript) -> Info {
        let s = &t.session;
        let models = s.setup.as_ref().and_then(|v| v.get("models"));
        let named = models.and_then(|m| {
            let id = m.get("currentModelId")?;
            let all = m.get("availableModels")?.as_array()?;
            let model = all.iter().find(|a| a.get("modelId") == Some(id))?;
            Some(model.get("name")?.as_str()?.to_owned())
        });
        let used = s.usage.as_ref().and_then(|u| u.used.zip(u.size));
        let used = used.filter(|(_, size)| *size > 0.0);
        Info {
            model: named.or_else(|| s.model.clone()),
            context: used
                .map(|(used, size)| (used * 100.0 / size).round().clamp(0.0, 100.0) as u32),
        }
    }
}

/// A block that the user opened.
struct Opened {
    /// The block as it was when its inside was asked for.
    body: Arc<BlockBody>,
    asked: bool,
}

/// What the lines were made from.
#[derive(Clone, Debug, PartialEq)]
struct LinesOf {
    revision: u64,
    generation: u64,
    opened: u64,
    open: bool,
    works: bool,
    stopped: Option<bool>,
    name: String,
    /// The answer with the turns.
    turns: u64,
    /// `agents.panel.last-steps`, which the closed list shows.
    last_steps: usize,
}

/// The conversation in one place.
pub(super) struct Chat {
    os: u64,
    pub core: Core,
    /// The session of a tab; and of a panel, the one whose conversation has the whole of it.
    session: Option<String>,
    /// An earlier conversation in a panel: one that no agent of the list has.
    past: Option<Past>,
    /// The tab is the one that its group shows.
    shown: bool,
    talk: Option<Talk>,
    /// The name of this view for the hub.
    holder: String,
    /// The connection that it was asked for on.
    asked_on: Option<u64>,
    own: Vec<(u64, Obj<TalkLine>)>,
    /// What each line of `own` shows.
    looks: Vec<Look>,
    lines_of: Option<LinesOf>,
    opened: BTreeMap<u64, Within>,
    asks: BTreeMap<u64, Opened>,
    opened_rev: u64,
    generation: u64,
    /// Where the user reads; none: at the end. By session, where they read when they left it.
    stand: Option<Stand>,
    places: BTreeMap<String, Stand>,
    /// The place that the list goes to when its blocks are here.
    restore: Option<Stand>,
    /// The draft that the field shows.
    field_of: Option<(String, DocId)>,
    info: Info,
    info_of: Option<(String, u64, bool)>,
    /// The names that the next message tells the agent show.
    names_open: bool,
    names: Vec<(u64, Obj<CodeLine>)>,
    pub drawn: TalkPage,
}

/// The conversations of all windows, and what they share.
#[derive(Default)]
pub(super) struct Chats {
    all: BTreeMap<Place, Chat>,
    cores: Vec<Core>,
    lines: Vec<Obj<TalkLine>>,
    names: Vec<Obj<CodeLine>>,
    /// The last number of a field: another view in it has another one.
    field: u64,
    /// Quick open asks for a file for the message in this place.
    mention: Option<(u64, Place)>,
    /// The place with the keys of each window, as the hub was told.
    focus: BTreeMap<u64, String>,
    /// The conversations of a picture, which has no hub.
    made: BTreeMap<String, Made>,
}

/// A conversation that a picture makes up, in place of the hub's.
#[derive(Clone, Debug)]
pub(crate) struct Made {
    pub talk: WireTalk,
    pub model: Option<&'static str>,
    pub context: Option<u32>,
    /// What is inside each of its blocks.
    pub inside: MadeInside,
}

/// The inside of blocks, and an output with whether it goes on.
pub(crate) type MadeInside = BTreeMap<u64, (Inside, Option<(String, bool)>)>;

fn blank_line() -> TalkLine {
    TalkLine {
        look: Keep(Look::Blank),
        gap: 0,
    }
}

fn blank_page() -> TalkPage {
    TalkPage {
        open: false,
        who: Keep(Who::default()),
        away: String::new(),
        chips: Keep(Vec::new()),
        bare: Keep(Bare::No),
        section: String::new(),
        newer: String::new(),
        next: Keep(None),
        field: 0,
        hint: String::new(),
        send: Keep(Send::default()),
        unsure: false,
        foot: String::new(),
        go_on: false,
        asks: String::new(),
        changed: 0,
        tell: Keep(None),
    }
}

impl Chats {
    fn core(&mut self, e: &mut Engine) -> Core {
        if let Some(core) = self.cores.pop() {
            return core;
        }
        Core {
            lines: e.list::<TalkLine>(),
            names: e.list::<CodeLine>(),
            page: e.write(tafl::Origin::Model, |w| w.insert(blank_page())),
            field: Rc::default(),
        }
    }

    pub(super) fn get(&self, place: Place) -> Option<&Chat> {
        self.all.get(&place)
    }

    /// The place whose field is to be in VIEW.
    pub(super) fn place_of_field(&self, view: &Rc<Cell<Option<Obj<ViewModel>>>>) -> Option<Place> {
        let mut all = self.all.iter();
        let (place, _) = all.find(|(_, c)| Rc::ptr_eq(&c.core.field, view))?;
        Some(*place)
    }

    /// The conversation that the panel of window OS reads when no agent of its list has it.
    pub(super) fn past_in(&self, os: u64) -> Option<&Past> {
        self.get(Place::Dock(os))?.past.as_ref()
    }

    /// The panel of window OS reads PAST from now on.
    pub(super) fn read_past(&mut self, os: u64, past: Past) {
        if let Some(c) = self.all.get_mut(&Place::Dock(os)) {
            c.past = Some(past);
        }
    }

    /// It reads none any more.
    pub(super) fn drop_past(&mut self, os: u64) {
        if let Some(c) = self.all.get_mut(&Place::Dock(os))
            && c.past.take().is_some()
        {
            c.session = None;
        }
    }

    /// The place whose lines have the group GROUP.
    pub(super) fn place_of(&self, group: &str) -> Option<Place> {
        let mut all = self.all.keys();
        all.find(|p| talk::talk(&p.name()) == group).copied()
    }

    /// Whether the conversation has the whole panel of window OS.
    pub(super) fn reads(&self, os: u64) -> bool {
        self.get(Place::Dock(os)).is_some_and(|c| c.drawn.open)
    }

    /// The place whose menu the button with the tag TAG opens.
    pub(super) fn place_of_more(&self, tag: &str) -> Option<Place> {
        let mut all = self.all.keys();
        all.find(|p| talk::more(&p.name()) == tag).copied()
    }
}

impl Chat {
    fn new(os: u64, core: Core) -> Chat {
        Chat {
            os,
            core,
            session: None,
            past: None,
            shown: false,
            talk: None,
            holder: String::new(),
            asked_on: None,
            own: Vec::new(),
            looks: Vec::new(),
            lines_of: None,
            opened: BTreeMap::new(),
            asks: BTreeMap::new(),
            opened_rev: 0,
            generation: 0,
            stand: None,
            places: BTreeMap::new(),
            restore: None,
            field_of: None,
            info: Info::default(),
            info_of: None,
            names_open: false,
            names: Vec::new(),
            drawn: blank_page(),
        }
    }

    /// The texts of its lines that the user can select, from the top down.
    pub(super) fn words(&self) -> Vec<Said> {
        let lines = self.own.iter().zip(&self.looks);
        let texts = lines.flat_map(|((_, o), look)| {
            let (row, lead) = (o.key(), talk::lead(look));
            let texts = talk::texts(look).into_iter().enumerate();
            texts.map(move |(part, text)| Said {
                at: Spot { row, part, at: 0 },
                lead: lead.clone(),
                text,
            })
        });
        texts.collect()
    }

    /// The session that it shows now.
    fn now(&self) -> Option<&str> {
        self.talk.as_ref().map(|t| t.session.as_str())
    }

    /// Its conversations had TOPS when it was left.
    fn put_tops(&mut self, tops: &[(String, String)]) {
        let tops = tops.iter();
        self.places
            .extend(tops.filter_map(|(s, top)| Some((s.clone(), Stand::of_kept(top)?))));
    }

    /// Where the user reads is kept for the next time.
    fn keep_stand(&mut self) {
        let Some(session) = self.now().map(str::to_owned) else {
            return;
        };
        match self.restore.or(self.stand) {
            Some(s) => self.places.insert(session, s),
            None => self.places.remove(&session),
        };
        self.stand = None;
    }

    /// The conversation of SESSION is the one that shows from now on, at the place where the user read it last.
    fn enter(&mut self, session: &str, open: bool, holder: String) {
        let stand = self.places.get(session).copied().filter(|_| open);
        let at = stand.and_then(|s| Some((s, steps::block_of(s.number)?)));
        self.restore = at.map(|(s, _)| s);
        self.talk = Some(match at {
            Some((s, block)) => Talk::resume(session, s.epoch, block),
            None => Talk::new(session),
        });
        (self.holder, self.asked_on, self.generation) = (holder, None, 0);
    }

    /// The line of the object IT, as its block.
    fn block_of(&self, it: &AnyObj) -> Option<u64> {
        let line = self.own.iter().find(|(_, o)| o.erase() == *it)?;
        steps::block_of(line.0)
    }
}

/// The follow of the event `agent-talk`: each conversation that a view of this editor holds says what changed.
pub(crate) fn follow(link: &Link) -> Option<saman::Task<()>> {
    let mut told = match link.hub().take_directed() {
        Ok(told) => told,
        Err(e) => {
            tracing::warn!("the conversations of the agents are not followed: {e}");
            return None;
        }
    };
    let link = link.clone();
    let pool = link.pool().clone();
    Some(pool.spawn("app:agents-talk", async move {
        while let Some(arrived) = told.recv().await {
            let erindi::Directed::Other { event, data } = arrived.what else {
                tracing::trace!("an event of the hub that the editor does nothing with yet");
                continue;
            };
            // the rows of this editor's terminals, and what their programs say (`app::terminal`)
            if event == "view-patch" || event.starts_with("term/") {
                let event = event.to_string();
                let told = crate::terminal::TermMsg::Event { event, data };
                link.tell(Msg::Term(Box::new(told)));
                continue;
            }
            // how a push or a pull of Source Control goes (`app::scm`)
            if event == "scm-remote" {
                let root = data["root"].as_str().unwrap_or_default();
                let root = std::path::PathBuf::from(runstav::path_text::decode(root));
                let told = crate::scm::ScmMsg::Remote(data);
                link.tell(Msg::Scm(Box::new((root, told))));
                continue;
            }
            // what the debug sessions say (`app::debug`)
            if event.starts_with("debug-") {
                let event = event.to_string();
                let told = crate::debug::DebugMsg::Event { event, data };
                // an event names no project
                link.tell(Msg::Debug(Box::new((std::path::PathBuf::new(), told))));
                continue;
            }
            if event != "agent-talk" {
                tracing::trace!("the editor does nothing with {event} yet");
                continue;
            }
            match serde_json::from_value(data) {
                Ok(news) => {
                    let news = super::talks::News::of(news);
                    let got = Got::News(Box::new(news));
                    link.tell(Msg::Agents(Box::new(Told(got))));
                }
                Err(e) => tracing::warn!("the news of a conversation has another shape: {e}"),
            }
        }
    }))
}

impl App {
    /// The panel of window OS has a conversation: its models.
    pub(super) fn bind_dock(&mut self, os: u64) -> Core {
        let place = Place::Dock(os);
        if let Some(c) = self.team.chats.all.get(&place) {
            return c.core.clone();
        }
        let core = self.team.chats.core(&mut self.engine);
        let chat = Chat::new(os, core.clone());
        self.team.chats.all.insert(place, chat);
        core
    }

    /// Tab TAB of window OS shows the conversation of SESSION, in the document NAME.
    pub(crate) fn bind_talk(&mut self, tab: u64, os: u64, name: &str, session: &str) {
        let place = Place::Tab(tab);
        if let Some(c) = self.team.chats.all.get_mut(&place) {
            (c.os, c.shown) = (os, true);
            return;
        }
        let core = self.team.chats.core(&mut self.engine);
        talk::install(self.docs.documents(), name, &place.name(), &core);
        let mut chat = Chat::new(os, core);
        (chat.session, chat.shown) = (Some(session.to_owned()), true);
        if let Some(Kept::Agents(kept)) = self.page_comes(tab) {
            chat.put_tops(&kept.tops);
        }
        self.team.chats.all.insert(place, chat);
    }

    /// What the conversation in tab TAB keeps: the line at its top. None: it is no conversation, or it stands at its end.
    pub(crate) fn talk_kept(&self, tab: u64) -> Option<Kept> {
        let place = Place::Tab(tab);
        let c = self.team.chats.get(place)?;
        let session = c.session.as_deref()?;
        let top = self.top_of(place, c, session)?;
        Some(Kept::Agents(places::Agents {
            tops: vec![(session.to_owned(), top.kept())],
            ..places::Agents::default()
        }))
    }

    /// The line at the top of each conversation in the panel of window OS, but for those whose agent is gone.
    pub(super) fn tops_kept(&self, os: u64) -> Vec<(String, String)> {
        let place = Place::Dock(os);
        let (Some(c), Some(feed)) = (self.team.chats.get(place), &self.team.feed) else {
            return Vec::new();
        };
        let open = c.now().filter(|s| c.session.as_deref() == Some(*s));
        let mut all: BTreeSet<&str> = c.places.keys().map(String::as_str).collect();
        all.extend(open);
        let there = |s: &&str| !feed.read() || feed.row(s).is_some();
        let tops = all.into_iter().filter(there);
        tops.filter_map(|s| Some((s.to_owned(), self.top_of(place, c, s)?.kept())))
            .collect()
    }

    /// The conversations in the panel of window OS had TOPS when it was left.
    pub(super) fn tops_back(&mut self, os: u64, tops: &[(String, String)]) {
        if let Some(c) = self.team.chats.all.get_mut(&Place::Dock(os)) {
            c.put_tops(tops);
        }
    }

    /// Where the user reads in the conversation of SESSION, or where they read when they left it; none: at its end.
    fn top_of(&self, place: Place, c: &Chat, session: &str) -> Option<Stand> {
        let open = c.now() == Some(session) && c.session.as_deref() == Some(session);
        if !open {
            return c.places.get(session).copied();
        }
        c.restore.or_else(|| self.reads_at(place, c))
    }

    /// The line at the top of the list of PLACE, when it is not at its end.
    fn reads_at(&self, place: Place, c: &Chat) -> Option<Stand> {
        let talk = c.talk.as_ref()?;
        let group = talk::talk(&place.name());
        let a = self.docs.docs().place_in_list(c.os, &group)?;
        let line = c.own.iter().find(|(_, o)| o.key() == a.key)?;
        Some(Stand {
            epoch: Some(talk.epoch()),
            number: line.0,
            offset: a.offset,
        })
    }

    /// No tab of a conversation is known to show, until [`App::bind_talk`] says it.
    pub(crate) fn hide_talks(&mut self) {
        for (place, c) in &mut self.team.chats.all {
            if matches!(place, Place::Tab(_)) {
                c.shown = false;
            }
        }
    }

    /// The tabs that have a conversation.
    pub(crate) fn talk_tabs(&self) -> Vec<u64> {
        let places = self.team.chats.all.keys();
        let tab = |p: &Place| match p {
            Place::Tab(tab) => Some(*tab),
            Place::Dock(_) => None,
        };
        places.filter_map(tab).collect()
    }

    /// Tab TAB is gone, and its conversation with it.
    pub(crate) fn unbind_talk(&mut self, tab: u64) {
        self.unbind_chat(Place::Tab(tab));
    }

    /// Window OS closes: its conversations go.
    pub(crate) fn close_talks(&mut self, os: u64) {
        let all = self.team.chats.all.iter();
        let gone: Vec<Place> = all.filter(|(_, c)| c.os == os).map(|(p, _)| *p).collect();
        for place in gone {
            self.unbind_chat(place);
        }
        self.team.chats.focus.remove(&os);
    }

    fn unbind_chat(&mut self, place: Place) {
        let Some(mut c) = self.team.chats.all.remove(&place) else {
            return;
        };
        self.leave(&mut c);
        self.sync_names(&mut c);
        self.set_field(&mut c, None);
        self.write_talk(&mut c, Vec::new());
        let page = c.core.page;
        self.engine.write(tafl::Origin::Model, |w| {
            page.update(w, |m| *m = blank_page());
        });
        self.team.chats.cores.push(c.core);
    }

    /// Another project opens: what the panels showed of the one before it is let go.
    pub(super) fn close_chats(&mut self) {
        let places: Vec<Place> = self.team.chats.all.keys().copied().collect();
        for place in places {
            let Some(mut c) = self.team.chats.all.remove(&place) else {
                continue;
            };
            self.leave(&mut c);
            self.set_field(&mut c, None);
            // a tab has one conversation, and keeps its place in it
            if matches!(place, Place::Dock(_)) {
                c.places.clear();
                (c.session, c.past) = (None, None);
            }
            self.team.chats.all.insert(place, c);
        }
    }

    /// The documents were made again: the views of the old ones are gone. The texts are not, and each list goes back to
    /// where the user read.
    pub(crate) fn talks_again(&mut self, name: impl Fn(u64) -> String) {
        for (place, c) in &mut self.team.chats.all {
            c.core.field.set(None);
            c.field_of = None;
            c.restore = c.restore.or(c.stand);
            // the page has the number of a view that is gone
            c.drawn = blank_page();
            if let Place::Tab(tab) = place {
                let docs = self.docs.documents();
                talk::install(docs, &name(*tab), &place.name(), &c.core);
            }
        }
    }

    /// C shows no conversation now: the hub has no view for it, and where the user read is kept.
    fn leave(&mut self, c: &mut Chat) {
        c.keep_stand();
        let held = c.talk.take().is_some() && c.asked_on.is_some();
        if held {
            self.tell_hub("agents/talk/close", json!({ "holder": c.holder }));
        }
        c.restore = None;
        c.opened.clear();
        c.asks.clear();
        c.opened_rev += 1;
        c.names_open = false;
    }

    /// The hub is told METHOD with PARAMS; nothing depends on its answer.
    fn tell_hub(&self, method: &'static str, params: Value) {
        let link = self.link.as_ref().filter(|l| l.connection().is_some());
        let Some(link) = link else {
            return;
        };
        let call = link.hub().call::<_, Value>(method, &params, DEADLINE);
        link.pool()
            .spawn("app:agents-talk-tell", async move {
                if let Err(e) = call.await {
                    tracing::debug!("{method}: {e}");
                }
            })
            .detach("a word to the hub ends with its answer");
    }

    /// Each conversation shows what is so now. The windows that have to draw again.
    pub(super) fn sync_chats(&mut self) -> Vec<u64> {
        self.end_drafts();
        let places: Vec<Place> = self.team.chats.all.keys().copied().collect();
        let mut other = Vec::new();
        for place in places {
            let Some(mut c) = self.team.chats.all.remove(&place) else {
                continue;
            };
            if self.sync_chat(place, &mut c) {
                other.push(c.os);
            }
            self.team.chats.all.insert(place, c);
        }
        self.name_talks();
        self.tell_focus();
        other
    }

    /// Each tab of a conversation has the title of its agent, also a tab that does not show.
    fn name_talks(&mut self) {
        let snap = self.workbench.snapshot(&mut self.engine);
        let tabs = snap.parts().tabs.values().filter_map(|t| {
            let Ref::Session { id } = &t.r else {
                return None;
            };
            let title = self.talk_title(t.id, id);
            let title = title.unwrap_or_else(|| t.title.clone());
            (title != t.title || t.icon != ICON).then_some((t.id, title))
        });
        let tabs: Vec<(TabId, String)> = tabs.collect();
        // a title belongs to the tab, not to its window
        let Some(os) = self.wins.keys().next().copied() else {
            return;
        };
        for (tab, title) in tabs {
            let fields = TabFields {
                title: Some(title),
                icon: Some(ICON.to_owned()),
                ..TabFields::default()
            };
            let named = self.intent(os, |d, _| d.update_tab(tab, fields).map(|_| ()));
            if let Err(why) = named {
                tracing::debug!("the tab of a conversation has no name: {why}");
            }
        }
    }

    /// The title of the conversation of SESSION in tab TAB: what its agent does, else the agent's name. None: the agent is not
    /// known, and the tab does not show.
    fn talk_title(&self, tab: TabId, session: &str) -> Option<String> {
        if let Some(row) = self.team.feed.as_ref().and_then(|f| f.row(session)) {
            let task = rows::plain(row.task.as_deref().unwrap_or_default());
            return Some(if task.is_empty() {
                row.name.clone()
            } else {
                task
            });
        }
        let chat = self.team.chats.get(Place::Tab(tab.0));
        let name = &chat.filter(|c| c.shown)?.drawn.who.0.name;
        (!name.is_empty()).then(|| name.clone())
    }

    /// The hub knows which view of a conversation has the keys: an agent's first call to the editor goes to its window.
    fn tell_focus(&mut self) {
        let windows: Vec<u64> = self.windows.keys().copied().collect();
        for os in windows {
            let place = self.chat_with_keys(os);
            let chat = place.and_then(|p| self.team.chats.get(p));
            let holder = chat.filter(|c| c.asked_on.is_some()).map(|c| &c.holder);
            let Some(holder) = holder.cloned() else {
                continue;
            };
            if self.team.chats.focus.get(&os) != Some(&holder) {
                self.tell_hub("agents/talk/focus", json!({ "holder": holder }));
                self.team.chats.focus.insert(os, holder);
            }
        }
    }

    /// The session whose conversation PLACE shows now.
    fn session_in(&self, place: Place, c: &Chat) -> Option<String> {
        match place {
            Place::Tab(_) => c.session.clone().filter(|_| c.shown),
            Place::Dock(os) => {
                let v = self.team.views.get(&os).filter(|_| self.agents_shown(os))?;
                if let Some(p) = &c.past {
                    return Some(p.kept.saved.session());
                }
                if v.side != Side::List {
                    return None;
                }
                let Some(Pick::Agent(id)) = v.pick() else {
                    return None;
                };
                let row = self.team.feed.as_ref()?.row(id)?;
                (!row.outside).then(|| id.clone())
            }
        }
    }

    fn sync_chat(&mut self, place: Place, c: &mut Chat) -> bool {
        let session = self.session_in(place, c);
        let tab = matches!(place, Place::Tab(_));
        // another agent is selected: the list shows, also when the first one is selected again
        if !tab && session.is_some() && c.session != session {
            c.session = None;
        }
        if c.now() != session.as_deref() {
            self.leave(c);
            if let Some(s) = &session {
                self.team.last += 1;
                let holder = format!("{}:{}", place.name(), self.team.last);
                let open = tab || c.session.as_ref() == Some(s);
                c.enter(s, open, holder);
            }
        }
        let open = session.is_some() && (tab || c.session == session);
        let row = session.as_ref();
        let row = row.and_then(|s| self.team.feed.as_ref()?.row(s)).cloned();
        self.read_talk(place, c, open);
        let mut changed = self.sync_lines(place, c, open, row.as_ref());
        if open && let Some(row) = &row {
            self.ask_info(place, c, row);
        }
        let mut page = self.talk_page(place, c, open, row.as_ref());
        if let Some(row) = row.as_ref().filter(|_| c.talk.is_some()) {
            self.undo_of_page(c, row, &mut page);
        }
        // the names are of a line that shows
        c.names_open &= page.tell.0.is_some();
        self.sync_names(c);
        let page = self.sync_field(c, page, row.as_ref());
        if page != c.drawn {
            c.drawn = page.clone();
            let obj = c.core.page;
            self.engine
                .write(tafl::Origin::Model, |w| obj.update(w, |m| *m = page));
            changed = true;
        }
        changed
    }

    /// What C has not read yet is asked for: the part of the conversation round the place where the user reads.
    fn read_talk(&mut self, place: Place, c: &mut Chat, open: bool) {
        let group = talk::talk(&place.name());
        let connection = self.link.as_ref().and_then(Link::connection);
        if open && c.restore.is_none() && c.drawn.open {
            c.stand = self.reads_at(place, c);
        }
        let Some(talk) = &mut c.talk else {
            return;
        };
        let mut at = None;
        if open {
            if let Some(s) = c.restore {
                at = steps::block_of(s.number);
            } else if c.drawn.open {
                let first = talk.blocks.front().map(|b| b.id);
                let block = |s: Stand| steps::block_of(s.number).or(first);
                at = c.stand.and_then(block);
            }
        }
        talk.reads(at);
        if let Some(now) = connection {
            if c.asked_on.is_some_and(|on| on != now) {
                talk.connected();
            }
            c.asked_on = Some(now);
            if let Some(ask) = talk.next(&mut self.team.last) {
                self.ask_talk(place, &c.holder, &talk.session, ask);
            }
        } else if let Some(made) = self.team.chats.made.get(&talk.session) {
            c.info = Info {
                model: made.model.map(str::to_owned),
                context: made.context,
            };
            // a page before it stays on its way
            if let Some(ask) = talk.next(&mut self.team.last)
                && ask.want == Want::Open
            {
                talk.answered(ask.number, Ok(Page::of(made.talk.clone())));
            }
        }
        if c.generation != talk.generation {
            c.generation = talk.generation;
            // the numbers mean other blocks
            c.restore = None;
            c.stand = None;
            c.places.remove(&talk.session);
            c.opened.clear();
            c.asks.clear();
            c.opened_rev += 1;
            self.docs.documents().go_to_end(c.os, &group);
        }
    }

    /// The hub is asked ASK for the conversation of SESSION in PLACE, whose view it knows as HOLDER.
    fn ask_talk(&self, place: Place, holder: &str, session: &str, ask: Ask) {
        let Some(link) = self.link.as_ref() else {
            return;
        };
        let (method, params) = match ask.want {
            Want::Open => (
                "agents/talk/open",
                json!({ "session": session, "holder": holder }),
            ),
            other => {
                let mut p = json!({ "session": session, "epoch": ask.epoch, "limit": PAGE });
                let (side, block) = match other {
                    Want::Before(first) => ("before", first),
                    Want::After(last) => ("after", last),
                    // a quarter of the page is before the place where the user reads
                    Want::Around(at) if at > 50 => ("after", at - 50),
                    Want::Around(at) => ("before", at + 151),
                    Want::Open => return,
                };
                p[side] = json!(block);
                ("agents/talk/page", p)
            }
        };
        let call = link.hub().call::<_, WireTalk>(method, &params, DEADLINE);
        let (link, holder, number) = (link.clone(), holder.to_owned(), ask.number);
        let pool = link.pool().clone();
        pool.spawn("app:agents-talk-read", async move {
            let answer = call.await.map(Page::of).map_err(|e| e.to_string());
            let got = Got::Talk {
                place,
                holder,
                number,
                answer,
            };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("a read of a conversation ends with the hub's answer");
    }

    /// The lines of C are those of its part of the conversation; whether another one shows.
    fn sync_lines(
        &mut self,
        place: Place,
        c: &mut Chat,
        open: bool,
        row: Option<&AgentRow>,
    ) -> bool {
        let Some(talk) = &c.talk else {
            let had = !c.own.is_empty();
            c.lines_of = None;
            if had {
                self.write_talk(c, Vec::new());
            }
            return had;
        };
        let stopped = row.and_then(|r| {
            r.holds.iter().find_map(|h| match h {
                RowHold::Stopped { pausing } => Some(*pausing),
                _ => None,
            })
        });
        let turns = review::Want::Turns(talk.session.clone());
        let turns = self.reviews.feed.peek(&turns);
        let of = LinesOf {
            revision: talk.revision,
            generation: talk.generation,
            opened: c.opened_rev,
            open,
            works: row.is_some_and(|r| r.working),
            stopped,
            name: row.map_or_else(|| "The agent".to_owned(), |r| r.name.clone()),
            turns: turns.revision,
            last_steps: self.fixed.last_steps,
        };
        let same = c.lines_of.as_ref() == Some(&of);
        if !same {
            self.ask_opened_again(place, c);
            let Some(talk) = &c.talk else {
                return false;
            };
            let lines = if open {
                let mut lines = steps::lines(talk, &c.opened, &of.name, of.works);
                if let Some(turns) = turns.turns() {
                    undo::add_turns(&mut lines, talk, &turns.turns);
                }
                lines
            } else {
                steps::last(talk, of.works, of.stopped, of.last_steps)
            };
            c.lines_of = Some(of);
            self.hold_place(place, c, &lines);
            self.write_talk(c, lines);
        }
        if open {
            self.go_back_to_stand(place, c);
        }
        !same
    }

    /// The first line says that there is earlier text, and the user looks at it: when that text comes in after it, the list
    /// stands on the line that was the next one, so nothing that is read moves.
    fn hold_place(&mut self, place: Place, c: &Chat, lines: &[steps::Line]) {
        let Some(s) = c.stand.filter(|s| s.number == steps::EARLY) else {
            return;
        };
        let Some((number, next)) = c.own.get(1) else {
            return;
        };
        let stays = lines.first().is_some_and(|l| l.0 == steps::EARLY)
            && lines.get(1).is_some_and(|l| l.0 == *number);
        if stays {
            return;
        }
        let anchor = Anchor {
            key: next.key(),
            offset: Lp(s.offset.0 + EARLY_HIGH),
        };
        let group = talk::talk(&place.name());
        self.docs.documents().put_list_at(c.os, &group, anchor);
    }

    /// The list of C goes to where the user read, once the blocks of that place are here.
    fn go_back_to_stand(&mut self, place: Place, c: &mut Chat) {
        let (Some(s), Some(talk)) = (c.restore, &c.talk) else {
            return;
        };
        let Some(first) = talk.blocks.front().map(|b| b.id) else {
            return;
        };
        let block = steps::block_of(s.number).unwrap_or(first);
        let same = s.epoch.is_none_or(|e| e == talk.epoch());
        if same && block < first && talk.earlier {
            return;
        }
        c.restore = None;
        if !same {
            return;
        }
        let epoch = Some(talk.epoch());
        let lines = c.own.iter().filter(|(n, _)| *n != steps::EARLY);
        let line = lines.take_while(|(n, _)| *n <= s.number).last();
        if let Some((number, o)) = line {
            let (key, offset) = (o.key(), s.offset);
            // the user reads there from now on: the conversation can go before the next look at its list
            c.stand = Some(Stand {
                epoch,
                number: *number,
                offset,
            });
            let group = talk::talk(&place.name());
            let docs = self.docs.documents();
            docs.put_list_at(c.os, &group, Anchor { key, offset });
        }
    }

    fn write_talk(&mut self, c: &mut Chat, lines: Vec<steps::Line>) {
        c.looks = lines.iter().map(|(_, look, _)| look.clone()).collect();
        let models = lines.into_iter().map(|(number, look, gap)| {
            let look = Keep(look);
            (number, TalkLine { look, gap })
        });
        write_list(
            &mut self.engine,
            c.core.lines,
            &mut c.own,
            &mut self.team.chats.lines,
            models.collect(),
            blank_line,
        );
    }

    /// The model and the context of the session of C are asked for when it shows, and when its turn began or ended.
    fn ask_info(&mut self, place: Place, c: &mut Chat, row: &AgentRow) {
        let of = (row.id.clone(), row.turn, row.working);
        let link = self.link.as_ref().filter(|l| l.connection().is_some());
        let Some(link) = link.filter(|_| c.info_of.as_ref() != Some(&of)) else {
            return;
        };
        if c.info_of.as_ref().is_none_or(|i| i.0 != of.0) {
            c.info = Info::default();
        }
        c.info_of = Some(of);
        let params = json!({ "id": row.id, "limit": 1 });
        let call = link
            .hub()
            .call::<_, Transcript>("agents/get", &params, DEADLINE);
        let (link, holder) = (link.clone(), c.holder.clone());
        let pool = link.pool().clone();
        pool.spawn("app:agents-info", async move {
            match call.await {
                Ok(t) => {
                    let info = Info::of(&t);
                    let got = Got::Info {
                        place,
                        holder,
                        info,
                    };
                    link.tell(Msg::Agents(Box::new(Told(got))));
                }
                Err(e) => tracing::debug!("the model of an agent is not known: {e}"),
            }
        })
        .detach("a read of an agent ends with the hub's answer");
    }

    /// What C shows beside its lines, but for the field.
    fn talk_page(&self, place: Place, c: &Chat, open: bool, row: Option<&AgentRow>) -> TalkPage {
        let mut page = blank_page();
        let Some(talk) = &c.talk else {
            return page;
        };
        let away = self.agents_away();
        page.open = open;
        let known = self.team.feed.as_ref().is_some_and(|f| f.read());
        let row = row.filter(|_| c.past.is_none());
        let Some(row) = row else {
            page.who = Keep(match &c.past {
                Some(Past { kept, when }) => Who {
                    sign: kept.sign.clone(),
                    number: kept.number,
                    // of one that nobody knows the agent of, its first words
                    name: match kept.name.as_str() {
                        "" => kept.title.clone(),
                        name => name.to_owned(),
                    },
                    task: when.clone(),
                    past: true,
                    ..Who::default()
                },
                None => Who {
                    past: true,
                    name: "Conversation".to_owned(),
                    ..Who::default()
                },
            });
            page.bare = Keep(bare(talk));
            page.newer = newer(talk);
            if away {
                page.away = "Hub not connected. You see what was read before.".to_owned();
            } else if known {
                (page.foot, page.go_on) = (ENDED.to_owned(), true);
            }
            return page;
        };
        let state = rows::row_state(row);
        let task = rows::plain(row.task.as_deref().unwrap_or_default());
        if !open {
            if !away {
                page.section = if task.is_empty() {
                    row.name.clone()
                } else {
                    format!("{} \u{b7} {task}", row.name)
                };
            }
            page.who = Keep(Who {
                name: row.name.clone(),
                ..Who::default()
            });
        } else {
            page.who = Keep(Who {
                sign: row.sign.clone(),
                number: row.number,
                name: row.name.clone(),
                task,
                state: rows::sentence(&state, None),
                past: false,
            });
            page.bare = Keep(bare(talk));
            page.newer = newer(talk);
            let mut chips = Vec::new();
            chips.extend(c.info.model.clone().map(|m| (None, m)));
            let branch = row.branch.clone().map(|b| (Some("git-branch"), b));
            chips.extend(branch);
            let context = c.info.context.map(|n| (None, format!("{n} % context")));
            chips.extend(context);
            page.chips = Keep(chips);
            if let Some(at) = self.team.lost.filter(|_| away) {
                let name = &row.name;
                let at = rows::clock(at);
                page.away = format!(
                    "Hub not connected. {name} keeps running in the hub's jobs. You see its text of {at}."
                );
            }
            if matches!(state, RowState::Ended(_)) {
                (page.foot, page.go_on) = (ENDED.to_owned(), !away);
            }
        }
        if matches!(place, Place::Tab(_))
            && !away
            && let Some(ask) = self.team.asked(row).next()
        {
            page.asks = rows::ask_title(&row.name, ask);
        }
        if !away && let Some(first) = row.queue.first() {
            page.next = Keep(Some(Next {
                words: rows::plain(&first.text),
                more: row.queue.len() - 1,
            }));
        }
        page
    }

    /// PAGE with the field of C: a view of the draft for the agent ROW, when it takes a message.
    fn sync_field(&mut self, c: &mut Chat, mut page: TalkPage, row: Option<&AgentRow>) -> TalkPage {
        let row = row.filter(|r| c.talk.is_some() && c.past.is_none() && drafts::takes_text(r));
        let Some(row) = row else {
            self.set_field(c, None);
            return page;
        };
        let doc = self.draft_doc(&row.id);
        let of = doc.map(|d| (row.id.clone(), d));
        let had = self.has_field_keys(c);
        let moved = c.field_of != of;
        if moved {
            self.set_field(c, of);
        }
        let state = rows::row_state(row);
        let name = &row.name;
        let away = self.agents_away();
        page.field = if c.core.field.get().is_some() {
            c.drawn.field
        } else {
            0
        };
        if moved && c.core.field.get().is_some() {
            self.team.chats.field += 1;
            page.field = self.team.chats.field;
        }
        page.hint = match state {
            RowState::StoppedByYou | RowState::PausedBy(_) => {
                format!("Tell {name} to go on, or give a new instruction\u{2026}")
            }
            _ => format!("Tell {name}\u{2026}"),
        };
        let dead = matches!(
            row.life,
            RowLife::ProgramEnded { .. } | RowLife::DidNotStart { .. }
        );
        let sending = self.team.drafts.sending(&row.id);
        page.unsure = sending.is_some_and(|s| s.unsure);
        page.send = Keep(if dead && page.open {
            Send {
                words: "Start again".to_owned(),
                command: "agent.resume".to_owned(),
                on: !away,
                stop: false,
            }
        } else {
            Send {
                words: "Send".to_owned(),
                command: "agent.send".to_owned(),
                on: !away && !dead && sending.is_none_or(|s| s.unsure),
                stop: row.working && !away,
            }
        });
        // the field is built again under the keys: they stay in it
        let built =
            page.field != c.drawn.field || page.hint != c.drawn.hint || page.open != c.drawn.open;
        if had && built && page.field > 0 {
            let docs = self.docs.documents();
            docs.focus_view(c.os, Rc::clone(&c.core.field));
        }
        page
    }

    /// The field of C shows the draft OF (none: it has no field).
    fn set_field(&mut self, c: &mut Chat, of: Option<(String, DocId)>) {
        let docs = self.docs.documents();
        if let Some(old) = c.core.field.take() {
            docs.close_view(old);
        }
        c.field_of = None;
        let Some((session, doc)) = of else {
            return;
        };
        match docs.open_words(&mut self.engine, doc) {
            Ok(v) => {
                c.core.field.set(Some(v));
                c.field_of = Some((session, doc));
            }
            Err(e) => tracing::warn!("a message field has no text: {e}"),
        }
    }

    /// Whether the keys of the window of C are in its field.
    fn has_field_keys(&self, c: &Chat) -> bool {
        let view = c.core.field.get();
        view.is_some() && self.docs.docs().keys_view(c.os) == view
    }

    /// The conversation of window OS that has the keys: its lines, its field or one of its buttons.
    pub(super) fn chat_with_keys(&self, os: u64) -> Option<Place> {
        if self.palette.at.is_some() {
            return None;
        }
        let docs = self.docs.docs();
        let tag = docs.focused(os).and_then(|b| docs.tag(b));
        let press = docs.focus_press(os).and_then(|(_, arg)| arg);
        let mut all = self.team.chats.all.iter();
        let has = |p: Place, c: &Chat| {
            let name = p.name();
            let mine = [talk::talk(&name), talk::field(&name)];
            tag.is_some_and(|t| mine.iter().any(|m| m == t))
                || self.has_field_keys(c)
                || press.as_ref().is_some_and(|a| c.has(a))
        };
        all.find(|(p, c)| c.os == os && has(**p, c))
            .map(|(p, _)| *p)
    }

    /// The tab of the conversation that has the keys of window OS.
    pub(crate) fn talk_at(&self, os: u64) -> Option<u64> {
        match self.chat_with_keys(os)? {
            Place::Tab(tab) => Some(tab),
            Place::Dock(_) => None,
        }
    }

    /// The tab of the conversation whose field is VIEW.
    pub(crate) fn tab_of_field(&self, view: Obj<ViewModel>) -> Option<TabId> {
        let mut all = self.team.chats.all.iter();
        let (place, _) = all.find(|(_, c)| c.core.field.get() == Some(view))?;
        match place {
            Place::Tab(tab) => Some(TabId(*tab)),
            Place::Dock(_) => None,
        }
    }

    /// The tab of the conversation whose field is to be in VIEW.
    pub(crate) fn tab_of_field_cell(
        &self,
        view: &Rc<Cell<Option<Obj<ViewModel>>>>,
    ) -> Option<TabId> {
        let mut all = self.team.chats.all.iter();
        let (place, _) = all.find(|(_, c)| Rc::ptr_eq(&c.core.field, view))?;
        match place {
            Place::Tab(tab) => Some(TabId(*tab)),
            Place::Dock(_) => None,
        }
    }

    /// Whether VIEW is the field of a message to an agent, which is no file.
    pub(crate) fn is_field(&self, view: Obj<ViewModel>) -> bool {
        let mut all = self.team.chats.all.values();
        all.any(|c| c.core.field.get() == Some(view)) || self.team.starts.has_field(view)
    }

    /// The keys of window OS go to the conversation in tab TAB.
    pub(crate) fn keys_to_talk(&mut self, tab: u64) {
        self.keys_to_chat(Place::Tab(tab));
    }

    /// The keys go to the field of PLACE, or to its lines when it has none.
    pub(super) fn keys_to_chat(&mut self, place: Place) {
        let session = self.session_at(place);
        let row = session.and_then(|s| self.team.feed.as_ref()?.row(&s));
        // its text can still be on its way from the disk
        let writes = row.is_some_and(drafts::takes_text);
        let Some(c) = self.team.chats.all.get(&place) else {
            return;
        };
        let docs = self.docs.documents();
        if writes {
            docs.focus_view(c.os, Rc::clone(&c.core.field));
        } else {
            docs.want_list(c.os, &talk::talk(&place.name()));
        }
    }

    /// The keys of window OS go to its panel: to the conversation that has the whole of it, else to the list.
    pub(super) fn agents_home(&mut self, os: u64) {
        if self.team.chats.reads(os) {
            self.keys_to_chat(Place::Dock(os));
        } else {
            let side = self.team.views.get(&os).map(|v| v.side);
            self.keys_to_side(os, side.unwrap_or_default());
        }
    }

    /// [`App::agents_home`] while the view of window OS, which shows SIDE, is being written.
    pub(super) fn agents_home_of(&mut self, os: u64, side: Side) {
        if self.team.chats.reads(os) {
            self.keys_to_chat(Place::Dock(os));
        } else {
            self.keys_to_side(os, side);
        }
    }

    fn keys_to_side(&mut self, os: u64, side: Side) {
        match side {
            Side::List => self.docs.documents().want_list(os, &list::panel(os)),
            Side::New => self.keys_to_start(os),
            // its button takes them
            Side::Outside => self.docs.documents().clear_focus(os),
            Side::Earlier => {
                let group = super::earlier::group(os);
                self.docs.documents().want_list(os, &group);
            }
        }
    }

    /// The place that a command in window OS with the object ARG is about: the one of the button, else the one with the
    /// keys, else the panel.
    pub(super) fn chat_at(&self, os: u64, arg: Option<&AnyObj>) -> Place {
        let mut all = self.team.chats.all.iter();
        let of = match arg {
            Some(a) => all.find(|(_, c)| c.has(a)).map(|(p, _)| *p),
            None => self.chat_with_keys(os),
        };
        of.unwrap_or(Place::Dock(os))
    }

    /// Whether the conversation of SESSION has the whole panel of a window.
    pub(super) fn talk_is_open(&self, session: &str) -> bool {
        let mut all = self.team.chats.all.iter();
        all.any(|(p, c)| {
            matches!(p, Place::Dock(_)) && c.drawn.open && c.session.as_deref() == Some(session)
        })
    }

    /// The session that PLACE is about.
    pub(super) fn session_at(&self, place: Place) -> Option<String> {
        let c = self.team.chats.get(place)?;
        self.session_in(place, c)
    }

    /// The command ID of a conversation in window OS, on the object ARG.
    pub(super) fn chat_act(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<&AnyObj>,
    ) -> villa::Result<()> {
        let place = self.chat_at(os, arg);
        let none = || villa::Error::invalid("Show the agents first and select one.");
        let session = self.session_at(place).ok_or_else(none)?;
        match id {
            "agent.open" => self.open_talk(os, &session),
            "agent.back" => self.close_talk(os),
            "agent.open-tab" => return self.open_talk_tab(os, &session),
            "agent.send" => return self.send_draft(os, &session),
            "agent.queue-edit" | "agent.queue-drop" => {
                return self.unqueue(os, &session, id == "agent.queue-edit");
            }
            "agent.mention" => {
                self.palette_open(os, crate::palette::Mode::Files);
                self.team.chats.mention = Some((os, place));
            }
            "agent.show-question" => {
                self.show_agent(os, &session)?;
                self.keys_to_question(os);
            }
            "agent.to-end" => {
                let group = talk::talk(&place.name());
                self.docs.documents().go_to_end(os, &group);
                if let Some(c) = self.team.chats.all.get_mut(&place) {
                    (c.restore, c.stand) = (None, None);
                    if let Some(t) = &mut c.talk {
                        t.go_to_end();
                    }
                }
            }
            "agent.read-again" => {
                let c = self.team.chats.all.get_mut(&place);
                if let Some(t) = c.and_then(|c| c.talk.as_mut()) {
                    t.try_again();
                }
            }
            _ => {
                let Some(mut c) = self.team.chats.all.remove(&place) else {
                    return Ok(());
                };
                let block = arg.and_then(|a| c.block_of(a));
                let done = block.map_or(Ok(()), |b| self.block_act(place, &mut c, id, b));
                self.team.chats.all.insert(place, c);
                return done;
            }
        }
        Ok(())
    }

    /// The command ID on the block BLOCK of C.
    fn block_act(&mut self, place: Place, c: &mut Chat, id: &str, block: u64) -> villa::Result<()> {
        let Some(talk) = &c.talk else {
            return Ok(());
        };
        let held = talk.blocks.iter().find(|b| b.id == block);
        let Some(body) = held.map(|h| Arc::clone(&h.body)) else {
            return Ok(());
        };
        match id {
            "agent.open-file" => {
                let BlockBody::Edit { path, .. } = body.as_ref() else {
                    return Ok(());
                };
                let row = self.team.feed.as_ref().and_then(|f| f.row(&talk.session));
                let folder = row.map(|r| Path::new(&r.folder).to_path_buf());
                let path = folder.unwrap_or_default().join(path);
                self.open_for_user(c.os, &path, How::Pin)?;
            }
            // a second click closes it
            "agent.step" if c.opened.remove(&block).is_some() => {
                c.asks.remove(&block);
                c.opened_rev += 1;
            }
            _ => self.ask_inside(place, c, block, body)?,
        }
        Ok(())
    }

    /// What is inside BLOCK of C is asked for, or the next part of its output.
    fn ask_inside(
        &mut self,
        place: Place,
        c: &mut Chat,
        block: u64,
        body: Arc<BlockBody>,
    ) -> villa::Result<()> {
        if c.asks.get(&block).is_some_and(|a| a.asked) {
            return Ok(());
        }
        let Some(talk) = &c.talk else {
            return Ok(());
        };
        let you = matches!(body.as_ref(), BlockBody::You { .. });
        let shows = steps::Shows {
            around: self.fixed.change_lines,
            shown: self.fixed.output_lines,
        };
        let made = self.team.chats.made.get(&talk.session);
        if let Some((inside, output)) = made.and_then(|m| m.inside.get(&block)) {
            let mut content = Content::of(inside, you, shows);
            if let Some((text, goes)) = output {
                content.add_output("", 0, text, *goes, shows.shown);
            }
            c.opened.insert(block, Within::Here(content));
            c.opened_rev += 1;
            return Ok(());
        }
        let link = self.link.as_ref().filter(|l| l.connection().is_some());
        let link = link.ok_or_else(|| villa::Error::unavailable("The hub is not connected."))?;
        let same = c.asks.get(&block).is_some_and(|a| a.body == body);
        let here = match c.opened.get(&block) {
            Some(Within::Here(content)) if same && content.more.is_some() => Some(content.clone()),
            _ => None,
        };
        if !matches!(c.opened.get(&block), Some(Within::Here(_))) {
            c.opened.insert(block, Within::Reads);
        }
        c.asks.insert(block, Opened { body, asked: true });
        c.opened_rev += 1;
        let (session, epoch) = (talk.session.clone(), talk.epoch());
        let (link, holder) = (link.clone(), c.holder.clone());
        let pool = link.pool().clone();
        pool.spawn("app:agents-inside", async move {
            let hub = link.hub();
            let read = async {
                let (mut content, output) = match here {
                    Some(content) => {
                        let more = content.more.clone();
                        (content, more)
                    }
                    None => {
                        let params = json!({ "session": session, "epoch": epoch, "block": block });
                        let inside: Inside =
                            hub.call("agents/talk/block", &params, DEADLINE).await?;
                        let output = inside.output.clone().map(|call| (call, 0));
                        (Content::of(&inside, you, shows), output)
                    }
                };
                if let Some((call, from)) = output {
                    let params = json!({
                        "id": session, "tool_call": call, "from": from, "to": from + OUTPUT,
                    });
                    let out: ToolOutput = hub.call("agents/tool-output", &params, DEADLINE).await?;
                    let goes = from + (out.text.len() as u64) < out.total_bytes;
                    content.add_output(&call, from, &out.text, goes, shows.shown);
                }
                villa::Result::Ok(content)
            };
            let within = match read.await {
                Ok(content) => Within::Here(content),
                Err(e) => Within::Failed(e.to_string()),
            };
            let got = Got::Inside {
                place,
                holder,
                block,
                within,
            };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("a read of a step ends with the hub's answer");
        Ok(())
    }

    /// The blocks of C that are open and are other ones now are read again; what is inside of them stays until then.
    fn ask_opened_again(&mut self, place: Place, c: &mut Chat) {
        let Some(talk) = &c.talk else {
            return;
        };
        let mut other = Vec::new();
        let mut gone = Vec::new();
        for (block, a) in &c.asks {
            match talk.blocks.iter().find(|b| b.id == *block) {
                Some(h) if !a.asked && h.body != a.body => other.push((*block, h.body.clone())),
                Some(_) => {}
                None => gone.push(*block),
            }
        }
        for block in gone {
            c.asks.remove(&block);
            c.opened.remove(&block);
        }
        for (block, body) in other {
            if let Err(e) = self.ask_inside(place, c, block, body) {
                tracing::debug!("an open step stays as it was: {e}");
            }
        }
    }

    /// The conversation of SESSION has the whole panel of window OS, and its field has the keys.
    pub(super) fn open_talk(&mut self, os: u64, session: &str) {
        let place = Place::Dock(os);
        let Some(c) = self.team.chats.all.get_mut(&place) else {
            return;
        };
        // the one that was read before it goes
        c.past.take_if(|p| p.kept.saved.session() != session);
        if c.session.as_deref() != Some(session) {
            c.session = Some(session.to_owned());
            let stand = c.places.get(session).copied();
            let block = stand.and_then(|s| steps::block_of(s.number));
            let has = |t: &Talk| {
                let first = t.blocks.front().map(|b| b.id);
                first.is_some_and(|f| block.is_some_and(|b| b >= f))
            };
            match (stand, block) {
                (Some(s), Some(b)) if !c.talk.as_ref().is_some_and(has) => {
                    // it is far from the end that the panel has
                    c.talk = Some(Talk::resume(session, s.epoch, b));
                    (c.generation, c.restore) = (0, Some(s));
                }
                (stand, _) => c.restore = stand,
            }
        }
        self.sync_chats();
        self.keys_to_chat(place);
    }

    /// The list that the conversation came from is back in the panel of window OS, with the keys.
    pub(super) fn close_talk(&mut self, os: u64) {
        let Some(c) = self.team.chats.all.get_mut(&Place::Dock(os)) else {
            return;
        };
        c.keep_stand();
        (c.session, c.past, c.restore) = (None, None, None);
        // the steps under the list are the last ones
        if let Some(t) = c.talk.as_mut().filter(|t| t.later) {
            t.go_to_end();
        }
        let side = self.team.views.get(&os).map(|v| v.side);
        self.keys_to_side(os, side.unwrap_or_default());
    }

    /// The conversation of SESSION in a tab of window OS, or the tab that has it already.
    fn open_talk_tab(&mut self, os: u64, session: &str) -> villa::Result<()> {
        let id = session.to_owned();
        let opened = self.intent(os, |d, w| {
            let of = Ref::Session { id };
            d.open(w, of, How::Pin, OpenOpts::default(), Origin::User)
        });
        opened.map_err(|r| villa::Error::refused(r.to_string()))?;
        self.sync_chats();
        let tab = self.current_tab(os);
        self.keys_to(os, tab);
        Ok(())
    }

    /// The first message that waits in the queue of SESSION does not wait any more; EDIT: it goes back into the field.
    fn unqueue(&self, os: u64, session: &str, edit: bool) -> villa::Result<()> {
        let row = self.team.feed.as_ref().and_then(|f| f.row(session));
        let Some(first) = row.and_then(|r| r.queue.first()) else {
            return Ok(());
        };
        let link = self.link.as_ref().filter(|l| l.connection().is_some());
        let link = link.ok_or_else(|| villa::Error::unavailable("The hub is not connected."))?;
        let params = json!({ "id": session, "op": "unqueue", "item": first.item });
        let call = link.hub().call::<_, Value>("agents/do", &params, DEADLINE);
        let text = edit.then(|| first.text.clone());
        let (link, session) = (link.clone(), session.to_owned());
        let pool = link.pool().clone();
        pool.spawn("app:agents-unqueue", async move {
            let result = Arc::new(call.await);
            let got = Got::Unqueued {
                os,
                session,
                text,
                result,
            };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("an act on a message ends with the hub's answer");
        Ok(())
    }

    /// The answer to a question of PLACE, whose view was HOLDER then: DO is what it does there.
    pub(super) fn chat_told(&mut self, place: Place, holder: &str, act: impl FnOnce(&mut Chat)) {
        let c = self.team.chats.all.get_mut(&place);
        if let Some(c) = c.filter(|c| c.holder == holder && c.talk.is_some()) {
            act(c);
        }
    }

    /// NEWS of a conversation goes to each place that shows it.
    pub(super) fn chats_news(&mut self, news: &super::talks::News) {
        for c in self.team.chats.all.values_mut() {
            if let Some(t) = c.talk.as_mut().filter(|t| t.session == news.session) {
                t.news(news.clone());
            }
        }
    }

    /// Quick open closes: no message waits for a file of it. The place that waited.
    pub(crate) fn end_mention(&mut self) -> Option<Mention> {
        self.team.chats.mention.take().map(Mention)
    }

    /// The user picked the file PATH for the message of MENTION. The hub says first whether it is a private one.
    pub(crate) fn mention_file(&mut self, mention: Mention, path: &Path) -> Changed {
        let Mention((os, place)) = mention;
        if let Place::Dock(os) = place
            && !self.agents_shown(os)
            && let Err(e) = self.show_agents(os)
        {
            return self.command_failed_in(os, "agent.mention", &e);
        }
        self.keys_to_chat(place);
        let Some(link) = self.link.clone() else {
            return self.all_dirty();
        };
        let path = path.to_path_buf();
        let pool = link.pool().clone();
        pool.spawn("app:agents-mention", async move {
            let word = crate::private::word_of(&link, path.clone()).await;
            let got = Got::Mention {
                os,
                place,
                path,
                word,
            };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("the word on a file ends with the hub's answer");
        self.all_dirty()
    }

    /// The hub's WORD on the file PATH, which the message in PLACE names.
    pub(super) fn mention_told(
        &mut self,
        b: &saman::Blocking,
        (os, place): (u64, Place),
        path: &Path,
        word: Option<Privacy>,
    ) {
        let why = match word {
            Some(Privacy::Denied) => "This file is on your list of private files.",
            Some(_) => "",
            None => "The hub did not say whether this file is private.",
        };
        if !why.is_empty() {
            let why = villa::Error::refused(why);
            self.command_failed_in(os, "agent.mention", &why);
            return;
        }
        let root = self.project_at(os).map(|p| p.root().to_path_buf());
        let shown = root.and_then(|r| path.strip_prefix(r).ok()).unwrap_or(path);
        let words = format!("@{} ", shown.display());
        let field = self.team.chats.get(place).and_then(|c| c.core.field.get());
        let Some(view) = field else {
            return;
        };
        let docs = self.docs.documents();
        if let Err(e) = docs.type_text(b, &mut self.engine, view, &words, true) {
            self.command_failed_in(os, "agent.mention", &e);
        }
    }

    /// The key EV of window OS in the conversation of PLACE; none when it does nothing of its own with it.
    pub(super) fn chat_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        place: Place,
        ev: KeyEvent,
    ) -> Option<Changed> {
        if let Some(did) = self.words_key(os, place, ev) {
            return Some(did);
        }
        let plain = !ev.ctrl && !ev.alt && !ev.sup;
        let KeyCode::Named(key) = ev.key else {
            return None;
        };
        let c = self.team.chats.get(place).filter(|_| plain)?;
        let held = self.team.press.as_ref().is_some_and(|p| p.held);
        // the names go first, whatever part of the conversation has the keys
        if key == Named::Escape && !ev.shift && c.names_open {
            self.close_names(os);
            return Some(self.all_dirty());
        }
        if !self.has_field_keys(c) {
            return None;
        }
        match key {
            Named::Enter if ev.shift => Some(self.run_id(b, os, "edit.newline", Value::Null)),
            // a held key sends one message at most
            Named::Enter if held => Some(Changed::Nothing),
            Named::Enter => Some(self.agents_do(os, "agent.send")),
            Named::Tab => {
                self.docs.documents().walk_focus(os, ev.shift);
                Some(self.all_dirty())
            }
            Named::Escape if !ev.shift => {
                match place {
                    Place::Dock(_) if c.drawn.open => return None,
                    Place::Dock(_) => self.agents_home(os),
                    Place::Tab(_) => {
                        let group = talk::talk(&place.name());
                        self.docs.documents().want_list(os, &group);
                    }
                }
                Some(self.all_dirty())
            }
            _ => None,
        }
    }

    /// The tags of the conversations in the tabs of window OS.
    pub(super) fn talk_tags(&self, os: u64) -> Vec<String> {
        let all = self.team.chats.all.iter();
        let tabs = all.filter(|(p, c)| c.os == os && matches!(p, Place::Tab(_)));
        tabs.map(|(p, _)| talk::whole(&p.name())).collect()
    }

    /// The conversation of SESSION is MADE: a picture's own.
    pub(crate) fn hold_made_talk(&mut self, session: &str, made: Made) {
        self.team.chats.made.insert(session.to_owned(), made);
    }

    /// The conversation of a picture went on, as the hub says it.
    pub(crate) fn made_news(&mut self, news: AgentTalk) {
        self.chats_news(&super::talks::News::of(news));
        self.sync_agents();
    }

    /// The block BLOCK in the panel of window OS opens, for a picture.
    pub(crate) fn open_made_step(&mut self, os: u64, block: u64) -> villa::Result<()> {
        let chat = self.team.chats.get(Place::Dock(os));
        let line = chat.and_then(|c| c.own.iter().find(|l| l.0 == steps::first_of(block)));
        let line = line.map(|(_, o)| o.erase());
        self.agents_command(os, "agent.step", line).map(|_| ())
    }

    /// Whether a conversation has the whole panel of window OS (a test reads it).
    pub fn agents_reads(&self, os: u64) -> bool {
        self.team.chats.reads(os)
    }

    /// The text of the message field for SESSION (a test reads it).
    pub fn agents_draft(&self, session: &str) -> Option<String> {
        let doc = self.team.drafts.doc(session)?;
        let docs = self.docs.docs();
        docs.text_doc(doc, |d| {
            d.buffer().slice(0..d.buffer().len_chars()).to_string()
        })
        .ok()
    }

    /// How many blocks the conversation in the panel of window OS holds, and the number of the first one (a test reads it).
    pub fn agents_holds(&self, os: u64) -> (usize, u64) {
        let talk = self.team.chats.get(Place::Dock(os));
        let blocks = talk.and_then(|c| c.talk.as_ref()).map(|t| &t.blocks);
        blocks.map_or((0, 0), |b| (b.len(), b.front().map_or(0, |b| b.id)))
    }
}

/// The place of a message that waits for a file of quick open.
pub(crate) struct Mention((u64, Place));

impl Chat {
    /// Whether the object IT is one of its own.
    fn has(&self, it: &AnyObj) -> bool {
        self.core.page.erase() == *it || self.own.iter().any(|(_, o)| o.erase() == *it)
    }

    pub(super) fn takes(&mut self, number: u64, answer: &Result<Page, String>) {
        if let Some(t) = &mut self.talk {
            t.answered(number, answer.clone());
        }
    }

    pub(super) fn takes_info(&mut self, info: &Info) {
        self.info.clone_from(info);
    }

    pub(super) fn takes_inside(&mut self, block: u64, within: &Within) {
        let Some(a) = self.asks.get_mut(&block) else {
            // the user closed it
            return;
        };
        a.asked = false;
        self.opened.insert(block, within.clone());
        self.opened_rev += 1;
    }
}

/// What stands in place of the lines of a conversation that has none.
fn bare(talk: &Talk) -> Bare {
    match &talk.known {
        Known::Unread(why) => Bare::Unread(why.clone()),
        Known::Nothing => Bare::Nothing,
        Known::Here if talk.blocks.is_empty() && !talk.earlier && !talk.later => Bare::Nothing,
        Known::Reads => Bare::Reads,
        Known::Here if talk.blocks.is_empty() => Bare::Reads,
        Known::Here => Bare::No,
    }
}

fn newer(talk: &Talk) -> String {
    match talk.newer() {
        Some(n) if n > 0 => format!("{n} newer"),
        _ => String::new(),
    }
}

const ENDED: &str = "This conversation has ended.";
