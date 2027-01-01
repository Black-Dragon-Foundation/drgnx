//! The panel of each window: which agent is selected, which groups are open, what it asks, and the models that its document
//! draws ([`super::list`]). All of it is written at the end of a turn ([`App::sync_agents`]) from the one copy of the
//! hub's rows ([`super::feed`]), so two windows never say different things of one agent.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use mynd::{Dot, Obj};
use runstav::methods::agent_rows::{AgentRow, RowHold, RowLife, RowLimit, RowRequest};
use skra::DocId;
use skra::places::{self, Kept};
use tafl::{AnyObj, Engine, List, Model};

use super::list::{self, AgentLine, Choice, CodeLine, Core, Page, ValueLine};
use super::rows::{self, Group, Line, RowState};
use super::{AskKey, Team, again, ask, earlier};
use crate::frame::{App, Changed};
use crate::models::Keep;

/// From more agents than this the list has groups.
const GROUP_AFTER: &str = "agents.panel.group-after";

/// What is selected in the list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Pick {
    /// The agent of this session.
    Agent(String),
    /// The heading of this group.
    Heading(Group),
}

/// What the panel of a window shows while it shows no conversation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Side {
    #[default]
    List,
    /// The form that starts an agent.
    New,
    /// The conversations that ended.
    Earlier,
    /// The short page of the selected agent, which runs in a program of its own.
    Outside,
}

pub(super) enum Open {
    /// The chat of the agent SESSION ends; NAME is what the question calls it.
    End {
        session: String,
        name: String,
        items: Vec<ask::Item>,
    },
    Raise {
        session: String,
        limit: RowLimit,
    },
    /// A saved conversation is deleted, and what the question says of it.
    Forget {
        session: String,
        says: String,
    },
    /// All saved conversations are, or those of the open project: how many each is.
    ForgetAll {
        all: u32,
        here: u32,
    },
    /// A conversation would be read by another service.
    OtherService {
        other: earlier::Other,
        folder: Option<String>,
        shows: bool,
    },
}

/// What a panel was made from, beside what the user did in it.
#[derive(Clone, Debug, PartialEq)]
struct Stamp {
    feed: Option<u64>,
    team: u64,
    tick: u64,
    away: bool,
    after: usize,
    shown: bool,
    /// It shows in the drawer of a narrow window.
    drawer: bool,
    ask_keys: bool,
}

/// What the conversations of a project keep, as the store has it: the line at the top of each one, and the document of each
/// message that is not sent.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Left {
    pub tops: Vec<(String, String)>,
    pub drafts: Vec<(String, DocId)>,
}

/// The panel of one window.
pub(super) struct View {
    pub core: Core,
    /// The project that it shows.
    root: PathBuf,
    /// Per project: what is selected, and the groups that the user opened.
    picks: BTreeMap<PathBuf, Pick>,
    open: BTreeMap<PathBuf, BTreeSet<Group>>,
    /// The place of the selected line: when it goes, the line that comes to its place is selected.
    at: usize,
    /// Per project: what was selected when the panel was left. It waits until the agents are read.
    back: BTreeMap<PathBuf, Pick>,
    /// Per project: what its conversations had when the panel was left. It waits until the project is followed.
    left: BTreeMap<PathBuf, Left>,
    /// The agent that was selected is gone since then: no line is selected before the user selects one.
    lost: bool,
    /// The list has to show the selection of `picks`.
    select: bool,
    /// The selected line comes into view: the user chose it, or the panel is new. When agents come, go or change their
    /// order, what the user looks at does not move.
    reveal: bool,
    /// The user did something in it.
    pub dirty: bool,
    pub side: Side,
    pub dialog: Option<Open>,
    /// The question that the card shows, and its choice.
    pub asked: Option<again::Asked>,
    /// The question whose card shows the values that it leaves out at first.
    pub opened: Option<AskKey>,
    /// The lines of those values.
    values: Vec<(u64, Obj<ValueLine>)>,
    /// The lines that are drawn, and their objects.
    items: Vec<Pick>,
    own: Vec<(u64, Obj<AgentLine>)>,
    code: Vec<(u64, Obj<CodeLine>)>,
    choices: Vec<(u64, Obj<Choice>)>,
    /// Since when the agents that are drawn are in their state.
    sinces: Vec<f64>,
    pub drawn: Page,
    stamp: Option<Stamp>,
}

impl View {
    fn new(core: Core) -> View {
        View {
            core,
            root: PathBuf::new(),
            picks: BTreeMap::new(),
            open: BTreeMap::new(),
            at: 0,
            back: BTreeMap::new(),
            left: BTreeMap::new(),
            lost: false,
            select: true,
            reveal: true,
            dirty: true,
            side: Side::List,
            dialog: None,
            asked: None,
            opened: None,
            values: Vec::new(),
            items: Vec::new(),
            own: Vec::new(),
            code: Vec::new(),
            choices: Vec::new(),
            sinces: Vec::new(),
            drawn: blank_page(),
            stamp: None,
        }
    }

    /// What is selected.
    pub(super) fn pick(&self) -> Option<&Pick> {
        self.picks.get(&self.root)
    }

    /// PICK is selected from now on, and the list shows it.
    pub(super) fn choose(&mut self, pick: Pick) {
        self.took(pick);
        (self.select, self.reveal, self.dirty) = (true, true, true);
    }

    /// The panel shows SIDE from now on, with nothing over it.
    pub(super) fn turn_to(&mut self, side: Side) {
        if self.side != side {
            self.dialog = None;
            (self.side, self.select, self.reveal) = (side, true, true);
        }
        self.dirty = true;
    }

    /// PICK is what the user selected.
    fn took(&mut self, pick: Pick) {
        self.picks.insert(self.root.clone(), pick);
        self.back.remove(&self.root);
        self.lost = false;
    }

    /// What it keeps for the project ROOT. DRAWER: the panel lies open over the centre. NOW: what its conversations have,
    /// when ROOT is the project that they are of.
    fn kept(&self, root: &Path, drawer: bool, now: Option<Left>) -> Kept {
        let View {
            picks,
            open,
            back,
            left,
            // the rows and the questions are the hub's
            core: _,
            root: _,
            at: _,
            lost: _,
            select: _,
            reveal: _,
            dirty: _,
            items: _,
            own: _,
            code: _,
            choices: _,
            sinces: _,
            drawn: _,
            stamp: _,
            // they are of one moment. The panel starts with its list: "New agent" has its text in its own draft, and "Earlier
            // conversations" only a search. An open menu (`crate::menus`) is not kept either
            side: _,
            dialog: _,
            asked: _,
            opened: _,
            values: _,
        } = self;
        let left = left.get(root).cloned().or(now).unwrap_or_default();
        let of = |pick: &Pick| match pick {
            Pick::Agent(id) => places::Agent::Session(id.clone()),
            Pick::Heading(group) => places::Agent::Group(group.number()),
        };
        let open = open.get(root).into_iter().flatten();
        Kept::Agents(places::Agents {
            chosen: back.get(root).or(picks.get(root)).map(of),
            open: open.map(|g| g.number()).collect(),
            drawer,
            tops: left.tops,
            drafts: left.drafts,
        })
    }

    /// It had KEPT for the project ROOT when it was left.
    fn come_back(&mut self, root: &Path, kept: &places::Agents) {
        let pick = kept.chosen.as_ref().and_then(|c| match c {
            places::Agent::Session(id) => Some(Pick::Agent(id.clone())),
            places::Agent::Group(n) => Group::of(*n).map(Pick::Heading),
        });
        let root = root.to_path_buf();
        let open = kept.open.iter().filter_map(|n| Group::of(*n));
        self.open.insert(root.clone(), open.collect());
        self.picks.remove(&root);
        let left = Left {
            tops: kept.tops.clone(),
            drafts: kept.drafts.clone(),
        };
        self.left.insert(root.clone(), left);
        if let Some(pick) = pick {
            self.back.insert(root, pick);
        }
        (self.select, self.reveal, self.dirty) = (true, true, true);
    }

    /// The agents LINES are read: what was selected when the panel was left is selected again.
    fn take_back(&mut self, lines: &[Line]) {
        let Some(pick) = self.back.remove(&self.root) else {
            return;
        };
        let there = match &pick {
            Pick::Agent(id) => lines.iter().any(|l| l.row.id == *id),
            Pick::Heading(_) => true,
        };
        self.lost = !there && !lines.is_empty();
        if there {
            self.picks.insert(self.root.clone(), pick);
        }
        (self.select, self.reveal) = (true, true);
    }

    /// What the line of the object IT is.
    pub(super) fn item_of(&self, it: AnyObj) -> Option<Pick> {
        let it = it.downcast::<AgentLine>()?;
        let at = self.own.iter().position(|(_, o)| *o == it)?;
        self.items.get(at).cloned()
    }

    /// The object of the selected line.
    pub(super) fn picked(&self) -> Option<Obj<AgentLine>> {
        self.own.get(self.at).map(|(_, o)| *o)
    }

    /// The option of the answer that the object IT stands for.
    pub(super) fn option_of(&self, it: AnyObj) -> Option<usize> {
        let it = it.downcast::<Choice>()?;
        self.choices.iter().position(|(_, o)| *o == it)
    }

    /// Group GROUP opens, or closes; its heading is selected.
    pub(super) fn toggle(&mut self, group: Group) {
        if group == Group::NeedYou {
            return;
        }
        let open = self.open.entry(self.root.clone()).or_default();
        if !open.remove(&group) {
            open.insert(group);
        }
        self.choose(Pick::Heading(group));
    }

    fn is_open(&self, group: Group) -> bool {
        let open = self.open.get(&self.root);
        group == Group::NeedYou || open.is_some_and(|o| o.contains(&group))
    }

    /// The lines of the list over the agents LINES; GROUPED: under the headings of their groups. The selected agent
    /// shows also in a group that is closed.
    fn items_of(&self, lines: &[Line], grouped: bool) -> Vec<(Pick, Option<usize>)> {
        let mut out = Vec::new();
        let mut over = None;
        for (i, line) in lines.iter().enumerate() {
            if grouped && over != Some(line.group) {
                over = Some(line.group);
                out.push((Pick::Heading(line.group), None));
            }
            let pick = Pick::Agent(line.row.id.clone());
            if !grouped || self.is_open(line.group) || self.pick() == Some(&pick) {
                out.push((pick, Some(i)));
            }
        }
        out
    }

    /// The selection is on one of ITEMS: where it is now, or, when it is gone, the agent at its place. READ: the agents
    /// are read; before that, the selection waits for them.
    fn settle(&mut self, items: &[(Pick, Option<usize>)], read: bool) {
        let at = self
            .pick()
            .and_then(|p| items.iter().position(|(i, _)| i == p));
        if let Some(at) = at {
            self.select |= at != self.at;
            self.at = at;
            return;
        }
        if self.lost {
            self.at = usize::MAX;
            self.picks.remove(&self.root);
            return;
        }
        let from = self.at.min(items.len().saturating_sub(1));
        let agent = |i: &usize| items[*i].1.is_some();
        let at = (from..items.len())
            .find(agent)
            .or_else(|| (0..from).rev().find(agent));
        self.at = at.unwrap_or(from);
        match items.get(self.at) {
            Some((pick, _)) => {
                self.picks.insert(self.root.clone(), pick.clone());
                self.select = true;
            }
            // the project has no agent now: the next one that comes is selected
            None if read => {
                self.picks.remove(&self.root);
            }
            None => {}
        }
    }
}

/// The models that no window uses now.
#[derive(Default)]
pub(super) struct Spare {
    cores: Vec<Core>,
    lines: Vec<Obj<AgentLine>>,
    code: Vec<Obj<CodeLine>>,
    values: Vec<Obj<ValueLine>>,
    choices: Vec<Obj<Choice>>,
}

impl Spare {
    fn core(&mut self, e: &mut Engine) -> Core {
        if let Some(core) = self.cores.pop() {
            return core;
        }
        Core {
            lines: e.list::<AgentLine>(),
            code: e.list::<CodeLine>(),
            values: e.list::<ValueLine>(),
            choices: e.list::<Choice>(),
            page: e.write(tafl::Origin::Model, |w| w.insert(blank_page())),
        }
    }
}

fn blank_line() -> AgentLine {
    AgentLine {
        heading: String::new(),
        link: String::new(),
        under: false,
        sign: String::new(),
        number: 0,
        dot: Keep(Dot::default()),
        name: String::new(),
        what: String::new(),
        time: String::new(),
        need: false,
        faded: false,
        says: String::new(),
    }
}

pub(super) fn blank_code() -> CodeLine {
    CodeLine {
        text: String::new(),
        prose: false,
    }
}

fn blank_value() -> ValueLine {
    ValueLine {
        name: String::new(),
        text: String::new(),
    }
}

fn blank_choice() -> Choice {
    Choice {
        option: String::new(),
        words: String::new(),
        command: String::new(),
    }
}

fn blank_page() -> Page {
    Page {
        side: Keep(Side::List),
        counts: String::new(),
        counts_narrow: String::new(),
        empty: false,
        away: String::new(),
        ended: Keep(None),
        notes: Keep(Vec::new()),
        ask: Keep(None),
        ask_keys: false,
        gone: String::new(),
        again: false,
        others: String::new(),
        dialog: Keep(None),
        low: false,
        badge: String::new(),
        shown: false,
        drawer: false,
        outside: Keep(None),
    }
}

/// LIST has the models WANT, each under its number; OWN is what it has now. An object that goes says nothing any more, and
/// waits in SPARE for the next one.
pub(crate) fn write_list<T: Model>(
    e: &mut Engine,
    list: List<T>,
    own: &mut Vec<(u64, Obj<T>)>,
    spare: &mut Vec<Obj<T>>,
    want: Vec<(u64, T)>,
    blank: fn() -> T,
) {
    let held: HashMap<u64, Obj<T>> = own.iter().copied().collect();
    let new = e.write(tafl::Origin::Model, |w| {
        let mut new = Vec::with_capacity(want.len());
        for (n, model) in want {
            let o = match held.get(&n).copied().or_else(|| spare.pop()) {
                Some(o) => {
                    o.update(w, |m| *m = model);
                    o
                }
                None => w.insert(model),
            };
            new.push((n, o));
        }
        crate::models::order(w, list, own, &new);
        let stays: HashSet<u64> = new.iter().map(|(n, _)| *n).collect();
        for (n, o) in own.iter() {
            if !stays.contains(n) {
                o.update(w, |m| *m = blank());
                spare.push(*o);
            }
        }
        new
    });
    *own = new;
}

pub(crate) fn numbered<T>(models: impl IntoIterator<Item = T>) -> Vec<(u64, T)> {
    (0..).zip(models).collect()
}

/// A stable number for the line OF: it keeps its object while it is in the list.
pub(super) fn number(of: &impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    of.hash(&mut h);
    h.finish()
}

/// N agents of a project need the user, in words.
pub(super) fn need(n: u64) -> String {
    if n == 1 {
        "1 needs you".to_owned()
    } else {
        format!("{n} need you")
    }
}

/// The limit that ROW waits for, when the user can raise it.
pub(super) fn limit_of(row: &AgentRow) -> Option<&RowLimit> {
    row.holds.iter().find_map(|h| match h {
        RowHold::Budget { limits, .. } => limits.first(),
        _ => None,
    })
}

impl Team {
    /// The questions of ROW that nobody answered here, the oldest first.
    pub(super) fn asked<'a>(&'a self, row: &'a AgentRow) -> impl Iterator<Item = &'a RowRequest> {
        let open = |q: &&RowRequest| !self.sent.contains_key(&super::key_of(row, q));
        row.requests.iter().filter(open)
    }

    /// Whether LIMIT was raised here, and the hub's row does not say so yet.
    pub(super) fn is_raised(&self, limit: &RowLimit) -> bool {
        self.raised.contains(&(limit.card, limit.limit.to_bits()))
    }

    /// Whether the question OPEN is still one.
    fn still(&self, open: &Open) -> bool {
        let row = |session: &str| self.row(session);
        match open {
            Open::End { session, .. } => {
                row(session).is_some_and(|r| !matches!(r.life, RowLife::Ended { .. }))
            }
            Open::Raise { session, limit } => {
                let now = row(session).and_then(limit_of);
                let now = now.filter(|l| !self.is_raised(l));
                now.is_some_and(|l| l.card == limit.card && l.limit == limit.limit)
            }
            // the hub looks at the number again
            Open::Forget { .. } | Open::ForgetAll { .. } | Open::OtherService { .. } => true,
        }
    }
}

impl App {
    /// Window OS has its panel: the dock, the strip and the drawer draw one of these.
    pub(crate) fn bind_agents(&mut self, os: u64) {
        let core = match self.team.views.get(&os) {
            Some(v) => v.core,
            None => {
                let core = self.team.spare.core(&mut self.engine);
                self.team.views.insert(os, View::new(core));
                core
            }
        };
        let parts = list::Parts {
            panel: core,
            talk: self.bind_dock(os),
            start: self.bind_start(os),
            shelf: self.bind_shelf(os),
        };
        list::install(self.docs.documents(), os, &parts);
    }

    /// What the panel of window OS keeps for the project ROOT.
    pub(crate) fn agents_kept(&self, os: u64, root: &Path, drawer: bool) -> Kept {
        let v = self.team.views.get(&os);
        let mine = self.feed_at(os).is_some_and(|f| f.root() == root);
        let now = mine.then(|| Left {
            tops: self.tops_kept(os),
            drafts: self.drafts_kept(),
        });
        v.map_or(Kept::Nothing, |v| v.kept(root, drawer, now))
    }

    /// The panel of window OS had KEPT for the project ROOT when it was left.
    pub(crate) fn agents_back(&mut self, os: u64, root: &Path, kept: &places::Agents) {
        if let Some(v) = self.team.views.get_mut(&os) {
            v.come_back(root, kept);
        }
    }

    /// Window OS is gone: its models say nothing any more.
    pub(crate) fn unbind_agents(&mut self, os: u64) {
        self.close_talks(os);
        self.unbind_start(os);
        self.unbind_shelf(os);
        let Some(mut v) = self.team.views.remove(&os) else {
            return;
        };
        self.write_agent_lists(&mut v, Vec::new(), None);
        let core = v.core;
        self.engine.write(tafl::Origin::Model, |w| {
            core.page.update(w, |m| *m = blank_page());
        });
        self.team.spare.cores.push(core);
    }

    /// The documents were made again: each panel is installed in the new ones.
    pub(crate) fn agents_again(&mut self) {
        self.starts_again();
        let windows: Vec<u64> = self.team.views.keys().copied().collect();
        for os in windows {
            if let Some(v) = self.team.views.get_mut(&os) {
                (v.select, v.reveal, v.dirty) = (true, true, true);
            }
            self.bind_agents(os);
        }
    }

    /// Whether the panel shows in window OS: in its dock, or in the drawer.
    pub(crate) fn agents_shown(&self, os: u64) -> bool {
        self.views.right_open(os) || self.docs.drawer_root(os).is_some()
    }

    /// The time of the panel, in seconds since the epoch.
    pub(crate) fn agents_now(&self) -> f64 {
        self.team.clock.unwrap_or_else(|| {
            let since = stund::wall().duration_since(std::time::UNIX_EPOCH);
            since.unwrap_or_default().as_secs_f64()
        })
    }

    /// Whether the hub does not answer. An app with no link has no hub to say anything of.
    pub(crate) fn agents_away(&self) -> bool {
        self.team.away || self.link.is_some() && !self.hub_state.words(&self.engine).away.is_empty()
    }

    /// Whether the keys of window OS are in the card of the question.
    pub(super) fn agents_in_card(&self, os: u64) -> bool {
        let docs = self.docs.docs();
        let tag = docs.focused(os).and_then(|b| docs.tag(b));
        let answers = |cmd: &str| {
            matches!(
                cmd,
                "agent.allow-once"
                    | "agent.allow-chat"
                    | "agent.allow-again"
                    | "agent.again-yes"
                    | "agent.again-back"
                    | "agent.again-chat"
                    | "agent.again-project"
                    | "agent.rule-wide"
                    | "agent.rule-exact"
                    | "agent.rule-history"
                    | "agent.rule-place-0"
                    | "agent.rule-place-1"
                    | "agent.rule-place-2"
                    | "agent.deny"
                    | "agent.answer"
                    | "agent.show-more"
                    | "agent.ask-values"
                    | "agent.values-more"
            )
        };
        tag.is_some_and(|t| *t == list::card(os) || *t == list::card_values(os))
            || docs.focus_press(os).is_some_and(|(cmd, _)| answers(&cmd.0))
    }

    /// Each panel shows what is so now. Only the windows whose panel changed draw again, and all of them when the number
    /// in the title rows changed.
    pub(crate) fn sync_agents(&mut self) -> Changed {
        let after: i64 = self.settings().get(GROUP_AFTER).unwrap_or(10);
        let after = after.max(1) as usize;
        let mut lines = BTreeMap::new();
        let mut changed = Changed::Nothing;
        let windows: Vec<u64> = self.team.views.keys().copied().collect();
        for os in windows {
            if let Some(mut v) = self.team.views.remove(&os) {
                let other = self.sync_agents_of(os, &mut v, after, &mut lines);
                let side = v.drawn.shown.then_some(v.side);
                self.team.views.insert(os, v);
                let start = self.sync_start(os, side == Some(Side::New));
                let shelf = self.sync_shelf(os, side == Some(Side::Earlier));
                if other || start || shelf {
                    let drawn = self.dirty(os);
                    if drawn.redraws() {
                        changed = drawn;
                    }
                }
            }
        }
        for os in self.sync_chats() {
            let drawn = self.dirty(os);
            if drawn.redraws() {
                changed = drawn;
            }
        }
        if self.agents_need() {
            changed = self.all_dirty();
        }
        self.agents_minute();
        changed
    }

    fn sync_agents_of(
        &mut self,
        os: u64,
        v: &mut View,
        after: usize,
        lines: &mut BTreeMap<PathBuf, Rc<Vec<Line>>>,
    ) -> bool {
        let group = list::panel(os);
        let root = self.feed_at(os).map(|f| f.root().to_path_buf());
        let root = root.unwrap_or_default();
        if v.root != root {
            v.root = root;
            (v.at, v.select, v.reveal, v.dirty, v.lost) = (0, true, true, true, false);
            (v.dialog, v.side) = (None, Side::List);
        }
        if let Some(left) = v.left.remove(&v.root) {
            self.tops_back(os, &left.tops);
            self.drafts_back(&left.drafts);
        }
        if !v.select {
            let docs = self.docs.docs();
            let on = docs.selected_item(&mut self.engine, os, &group);
            if let Some(pick) = on.and_then(|o| v.item_of(o))
                && v.pick() != Some(&pick)
            {
                v.took(pick);
                v.dirty = true;
            }
        }
        let away = self.agents_away();
        let mut stamp = Stamp {
            feed: self.feed_at(os).map(|f| f.revision()),
            team: self.team.revision,
            tick: self.team.tick,
            away,
            after,
            shown: self.agents_shown(os),
            drawer: self.docs.drawer_root(os).is_some(),
            ask_keys: self.agents_in_card(os),
        };
        if !v.dirty && v.stamp.as_ref() == Some(&stamp) {
            return false;
        }
        let lines = lines.entry(v.root.clone()).or_insert_with(|| {
            let feed = self.team.feeds.get(&v.root);
            Rc::new(rows::in_order(feed.into_iter().flat_map(|f| f.rows())))
        });
        let lines = Rc::clone(lines);
        let read = self.team.feeds.get(&v.root).is_some_and(|f| f.read());
        if read {
            v.take_back(&lines);
        }
        let items = v.items_of(&lines, lines.len() > after);
        v.settle(&items, read);
        // the question goes when what it is about goes; the one of the budget names no agent, so it goes with its agent's
        // place in the panel too
        let gone = v.dialog.as_ref().is_some_and(|d| {
            let other = matches!(d, Open::Raise { session, .. }
                if v.pick() != Some(&Pick::Agent(session.clone())));
            away || other || !self.team.still(d)
        });
        if gone {
            v.dialog = None;
            if self.keys_free(os, self.agents_have_keys(os)) {
                self.agents_home_of(os, v.side);
            }
        }
        let line = items.get(v.at).and_then(|(_, i)| *i).map(|i| &lines[i]);
        // the agent of the page is gone
        if v.side == Side::Outside && !away && !line.is_some_and(|l| l.row.is_outside()) {
            v.turn_to(Side::List);
        }
        let question = line.filter(|_| stamp.shown && !away).and_then(|l| {
            let request = self.team.asked(&l.row).next()?;
            Some((&l.row, request))
        });
        self.follow_asked(&mut v.asked, os, question);
        let mut page = self.agents_page(v, &lines, line, &stamp);
        // the card that had the keys is another one now, or none: the keys leave it, so no key answers the next one
        let key = |p: &Page| p.ask.0.as_ref().map(|c| c.key.clone());
        if stamp.ask_keys && key(&page) != key(&v.drawn) {
            self.agents_home_of(os, v.side);
            (stamp.ask_keys, page.ask_keys) = (false, false);
        }
        let now = self.agents_now();
        let mut models = Vec::with_capacity(items.len());
        v.sinces.clear();
        for (pick, i) in &items {
            let model = match (pick, i) {
                (Pick::Heading(g), _) => AgentLine {
                    under: models
                        .last()
                        .is_some_and(|(_, m): &(u64, AgentLine)| m.heading.is_empty()),
                    ..heading(*g, &lines, v.is_open(*g))
                },
                (Pick::Agent(_), Some(i)) => {
                    v.sinces.push(lines[*i].row.since);
                    self.agent_model(&lines[*i], away, now)
                }
                (Pick::Agent(_), None) => blank_line(),
            };
            models.push((number(pick), model));
        }
        v.items = items.into_iter().map(|(p, _)| p).collect();
        self.write_agent_lists(v, models, line.filter(|_| !away));
        if std::mem::take(&mut v.select) {
            let docs = self.docs.documents();
            if let Some(o) = v.picked() {
                docs.select_in_group(os, &group, o.key());
                if std::mem::take(&mut v.reveal) {
                    docs.reveal_selection(&mut self.engine, os, &group);
                }
            } else if v.lost {
                docs.clear_group(os, &group);
            }
        }
        v.dirty = false;
        v.stamp = Some(stamp);
        if page != v.drawn {
            v.drawn = page.clone();
            let obj = v.core.page;
            self.engine
                .write(tafl::Origin::Model, |w| obj.update(w, |m| *m = page));
        }
        true
    }

    /// The lists of V: MODELS are the lines, and LINE is the selected agent.
    fn write_agent_lists(
        &mut self,
        v: &mut View,
        models: Vec<(u64, AgentLine)>,
        line: Option<&Line>,
    ) {
        let ask = line.and_then(|l| self.team.asked(&l.row).next());
        let opened = line
            .zip(ask)
            .filter(|(line, ask)| v.opened == Some(super::key_of(&line.row, ask)));
        let values = opened.map(|(_, ask)| rows::value_lines(&ask.unshown));
        let values = values.unwrap_or_default().into_iter();
        let values = numbered(values.map(|(name, text)| ValueLine { name, text }));
        let code = ask.map(rows::ask_lines).unwrap_or_default();
        let code = code
            .into_iter()
            .map(|(text, prose)| CodeLine { text, prose });
        let open = v
            .asked
            .as_ref()
            .and_then(|a| ask.and_then(|q| a.choosing(q)));
        let choices = match &open {
            // the open choice has its own two buttons
            Some(open) => {
                let yes = match open.project {
                    true => "Allow in this project",
                    false => "Allow in this chat",
                };
                [("agent.again-yes", yes), ("agent.again-back", "Back")]
                    .map(|(command, words)| Choice {
                        option: String::new(),
                        words: words.to_owned(),
                        command: command.to_owned(),
                    })
                    .into()
            }
            None => ask
                .map(rows::answers)
                .unwrap_or_default()
                .into_iter()
                .map(|a| {
                    // a yes for more than once opens the choice first
                    let again = a.command == "agent.allow-chat";
                    Choice {
                        option: a.option,
                        words: match again {
                            true => "Allow again\u{2026}".to_owned(),
                            false => a.words,
                        },
                        command: match again {
                            true => "agent.allow-again".to_owned(),
                            false => a.command.to_owned(),
                        },
                    }
                })
                .collect::<Vec<_>>(),
        };
        let (code, choices) = (numbered(code), numbered(choices));
        let (e, spare, core) = (&mut self.engine, &mut self.team.spare, v.core);
        write_list(
            e,
            core.lines,
            &mut v.own,
            &mut spare.lines,
            models,
            blank_line,
        );
        write_list(e, core.code, &mut v.code, &mut spare.code, code, blank_code);
        write_list(
            e,
            core.values,
            &mut v.values,
            &mut spare.values,
            values,
            blank_value,
        );
        write_list(
            e,
            core.choices,
            &mut v.choices,
            &mut spare.choices,
            choices,
            blank_choice,
        );
    }

    /// The name of the agent that manages ROW, when it is in the list.
    fn manager_of(&self, row: &AgentRow) -> Option<&str> {
        Some(self.team.row(row.parent.as_deref()?)?.name.as_str())
    }

    fn agent_model(&self, line: &Line, away: bool, now: f64) -> AgentLine {
        let row = &line.row;
        let what = rows::sentence(&line.state, self.manager_of(row));
        let time = if away {
            rows::clock(row.since)
        } else {
            rows::ago(row.since, now)
        };
        let says = [row.name.as_str(), &what, &time];
        let says = says.into_iter().filter(|s| !s.is_empty());
        AgentLine {
            says: says.collect::<Vec<_>>().join(", "),
            sign: row.sign.clone(),
            number: row.number,
            dot: Keep(rows::dot(&line.state)),
            name: row.name.clone(),
            what,
            time,
            need: line.group == Group::NeedYou && !away,
            faded: away,
            ..blank_line()
        }
    }

    /// What the panel V shows beside the agents LINES; LINE is the selected one.
    fn agents_page(&self, v: &View, lines: &[Line], line: Option<&Line>, now: &Stamp) -> Page {
        let team = &self.team;
        let needs = lines.iter().filter(|l| l.group == Group::NeedYou).count();
        let mut page = Page {
            side: Keep(v.side),
            shown: now.shown,
            drawer: now.drawer,
            badge: if needs == 0 || now.away {
                String::new()
            } else {
                needs.to_string()
            },
            ..blank_page()
        };
        if v.side == Side::Outside {
            let seen = line.filter(|l| l.row.is_outside());
            page.outside = Keep(seen.map(|l| super::outside::Seen::of(&l.row)));
        }
        if now.away {
            let lists = v.side == Side::List && !lines.is_empty();
            page.away = match team.lost.filter(|_| lists) {
                Some(at) => format!(
                    "Hub not connected. Agents keep running in the hub's jobs; this list is from {}.",
                    rows::clock(at)
                ),
                None => "Hub not connected. Agents keep running in the hub's jobs.".to_owned(),
            };
            return page;
        }
        page.counts = rows::counts(lines, false);
        page.counts_narrow = rows::counts(lines, true);
        let feed = team.feeds.get(&v.root);
        page.empty = lines.is_empty() && feed.is_some_and(|f| f.read());
        let others = feed.map(|f| f.others()).unwrap_or_default();
        if let Some(o) = others.first() {
            let name = std::path::Path::new(&o.folder).file_name();
            let name = name.map_or(o.folder.clone().into(), |n| n.to_string_lossy());
            let more = match others.len() - 1 {
                0 => String::new(),
                1 => ", and 1 more project".to_owned(),
                n => format!(", and {n} more projects"),
            };
            page.others = format!("{name}: {}{more}", need(u64::from(o.needs_you)));
        }
        page.low = v.side == Side::List && v.items_of(lines, now.after < lines.len()).len() > 1;
        page.dialog = Keep(v.dialog.as_ref().map(|open| match open {
            Open::End { name, items, .. } => ask::Dialog::End {
                name: name.clone(),
                items: items.clone(),
            },
            Open::Raise { limit, .. } => {
                let (says, yes) = rows::raise_words(limit);
                ask::Dialog::Raise { says, yes }
            }
            Open::Forget { says, .. } => ask::Dialog::Forget { says: says.clone() },
            Open::ForgetAll { all, here } => {
                let (says, here, all) = earlier::all_words(*all, *here);
                ask::Dialog::ForgetAll { says, here, all }
            }
            Open::OtherService { other, .. } => ask::Dialog::OtherService {
                says: other.says(),
                yes: other.yes(),
            },
        }));
        // the rest is about the selected agent, which no other side has
        let Some(line) = line.filter(|_| v.side == Side::List) else {
            return page;
        };
        let (row, state) = (&line.row, &line.state);
        if let RowLife::ProgramEnded { code, last } = &row.life {
            // the hub cuts them to `agents.panel.last-lines`
            let words = format!("The program ended with code {code}");
            page.ended = Keep(Some((words, last.clone())));
        }
        let mut notes = rows::notes(row, state, self.manager_of(row));
        if limit_of(row).is_some_and(|l| team.is_raised(l)) {
            for n in &mut notes {
                n.act = n.act.filter(|(id, _)| *id != "agent.raise-budget");
            }
        }
        page.notes = Keep(notes);
        page.ask = Keep(self.card_of(line, v.asked.as_ref(), v.opened.as_ref()));
        page.ask_keys = now.ask_keys;
        if let Some((_, words)) = team.gone.get(&row.id) {
            page.gone.clone_from(words);
        }
        // an ended one starts again from its menu, or from its conversation
        page.again = !matches!(state, RowState::Closed(_) | RowState::Ended(_))
            && rows::acts(row, state).contains(&rows::Act::StartAgain);
        page
    }

    /// The card of the question that the agent of LINE asks now; ASKED is what the window knows of it, OPENED the
    /// question whose card shows all its values.
    fn card_of(
        &self,
        line: &Line,
        asked: Option<&again::Asked>,
        opened: Option<&AskKey>,
    ) -> Option<ask::Card> {
        let row = &line.row;
        let open: Vec<&RowRequest> = self.team.asked(row).collect();
        let ask = open.first()?;
        let answers = rows::answers(ask);
        let key = |command: &str, key: &str, words: &str| {
            let there = answers.iter().any(|a| a.command == command);
            there.then(|| (key.to_owned(), words.to_owned()))
        };
        let choosing = asked.and_then(|a| a.choosing(ask));
        let chord = |command: &str| self.chord_of(command).replace("Enter", "\u{21b5}");
        let keys = match &choosing {
            Some(_) => vec![
                ("\u{2191}\u{2193}".to_owned(), "choose".to_owned()),
                (chord("agent.again-yes"), "allow".to_owned()),
                (chord("agent.again-back"), "back".to_owned()),
            ],
            None => [
                key("agent.allow-once", &chord("agent.allow-once"), "allow once"),
                key("agent.deny", &self.chord_of("agent.deny"), "deny"),
            ]
            .into_iter()
            .flatten()
            .collect(),
        };
        let reason = match asked.and_then(again::Asked::before) {
            _ if choosing.is_some() => String::new(),
            Some(before) => before.to_owned(),
            None => asked
                .and_then(|a| a.reason(ask))
                .unwrap_or_else(|| rows::ask_reason(ask)),
        };
        Some(ask::Card {
            key: super::key_of(row, ask),
            title: rows::ask_title(&row.name, ask),
            place: match open.len() {
                1 => String::new(),
                n => format!("1 of {n}"),
            },
            reason,
            more: rows::more_values(ask),
            all: opened == Some(&super::key_of(row, ask)),
            outside_sandbox: ask.outside_sandbox.as_deref().map(rows::value_lines),
            then: open.get(1).map_or_else(String::new, |next| {
                rows::sentence(
                    &RowState::NeedsYou {
                        first: rows::plain(&next.title),
                    },
                    None,
                )
            }),
            keys,
            open: choosing,
        })
    }

    /// The question that the panel of window OS draws now.
    pub(crate) fn agents_asks(&self, os: u64) -> Option<AskKey> {
        let v = self.team.views.get(&os)?;
        let card = v.drawn.ask.0.as_ref().filter(|_| v.drawn.shown);
        card.map(|c| c.key.clone())
    }

    /// Since when the agents that the windows show are in their state.
    pub(super) fn agents_sinces(&self) -> Vec<f64> {
        let shown = |v: &&View| v.drawn.shown && v.drawn.away.is_empty();
        let views = self.team.views.values().filter(shown);
        views.flat_map(|v| v.sinces.iter().copied()).collect()
    }
}

/// The heading of GROUP over the agents LINES.
fn heading(group: Group, lines: &[Line], open: bool) -> AgentLine {
    let n = lines.iter().filter(|l| l.group == group).count();
    let heading = group.heading(n);
    // those that need the user always show
    let link = match (group, open) {
        (Group::NeedYou, _) => "",
        (_, true) => "Hide",
        (_, false) => "Show",
    };
    AgentLine {
        says: heading.clone(),
        heading,
        link: link.to_owned(),
        ..blank_line()
    }
}
