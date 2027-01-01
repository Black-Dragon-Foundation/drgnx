//! "Earlier conversations" (docs/guide/agents-panel.md, docs/develop/agents-panel.md): the conversations that ended, those that
//! drgnx saved and those of Claude Code and Codex, the newest first. The user reads one, goes on with it, or deletes one or
//! all of what drgnx saved. Only the user can: no agent has a way to any of this, and drgnx deletes none by itself.
//!
//! Each window has its own page with its own search. The page holds what the hub said while it shows, and nothing after it.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use kvardi::Lp;
use lykill::{KeyCode, KeyEvent, Named};
use mot::Token as T;
use mynd::kit::{Tone, size};
use mynd::{BlockId, Dot, Icon, Obj, Pad, Role, Size, Style, Ui};
use runstav::methods::agent_rows::{Conversation, Conversations, Deleted, RefusalData};
use runstav::methods::past::{PastHit, PastHits};
use runstav::types::Cursor;
use serde_json::{Value, json};
use tafl::{AnyObj, Engine, List, State};

use super::chat::Place;
use super::list;
use super::view::{Open, Pick, Side, write_list};
use super::{Got, Told, rows, talk};
use crate::explorer::DEADLINE;
use crate::frame::{App, Changed};
use crate::link::{Link, Msg};
use crate::models::Keep;
use crate::parts::plural;

/// Which conversation it is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Saved {
    /// One of drgnx: its session.
    Own(String),
    /// One of another program: its word, and the id that it gave the conversation.
    Cli(String, String),
}

/// What the hub did when a conversation was to go on.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Went {
    /// It runs in this session.
    Session(String),
    /// Nothing started: the user is asked first who may read it.
    Asks(Other),
}

/// A conversation that another service would read, and the call that the yes repeats.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Other {
    params: Value,
    from: String,
    pub(super) to: String,
    profile: String,
    /// The question is about a folder that is gone: the folder here that it goes on in, on a yes.
    into: Option<String>,
}

impl Other {
    /// Who wrote it, and who reads it from now on.
    pub(super) fn says(&self) -> String {
        let Other { from, to, .. } = self;
        if self.into.is_some() {
            return "Its folder is gone.".to_owned();
        }
        match from.is_empty() {
            true => format!(
                "The file does not say which service wrote this conversation. {to} will read all of it."
            ),
            false => {
                format!("This conversation was written with {from}. {to} will read all of it.")
            }
        }
    }
}

impl Other {
    /// The words of the button that says yes.
    pub(super) fn yes(&self) -> String {
        let name = |p: &str| {
            let name = std::path::Path::new(p).file_name();
            name.map_or_else(|| p.to_owned(), |n| n.to_string_lossy().into_owned())
        };
        match &self.into {
            Some(into) => format!("Go on in {}", name(into)),
            None => "Go on".to_owned(),
        }
    }
}

impl Saved {
    /// The session that the hub reads it as.
    pub(super) fn session(&self) -> String {
        match self {
            Saved::Own(id) => id.clone(),
            Saved::Cli(word, id) => format!("{word}:{id}"),
        }
    }
}

/// A conversation that ended.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Kept {
    pub saved: Saved,
    pub sign: String,
    pub number: u32,
    /// The agent; empty: nobody knows it any more.
    pub name: String,
    pub title: String,
    /// When it was last written (seconds since the epoch).
    pub at: f64,
    pub project: Option<String>,
    pub folder: Option<String>,
}

impl Kept {
    fn of_ours(c: &Conversation) -> Kept {
        let title = c.task.as_deref().filter(|t| !t.trim().is_empty());
        Kept {
            saved: Saved::Own(c.session.clone()),
            sign: c.sign.clone().unwrap_or_default(),
            number: c.number.unwrap_or_default(),
            name: c.name.clone().unwrap_or_default(),
            title: rows::plain(title.unwrap_or(&c.title)),
            at: c.at,
            project: c.project.clone(),
            folder: c.folder.clone(),
        }
    }

    fn of_hit(h: &PastHit) -> Kept {
        let s = &h.session;
        let at = s.updated.as_deref().or(s.started.as_deref());
        Kept {
            saved: Saved::Cli(s.program.word.clone(), s.id.clone()),
            sign: s.program.sign.clone(),
            number: 1,
            name: s.program.name.clone(),
            title: rows::plain(&s.title),
            at: at.and_then(stund::parse_rfc3339).unwrap_or_default() as f64,
            project: None,
            folder: s.cwd.clone(),
        }
    }

    /// drgnx saved it with no word of whose it is.
    fn is_loose(&self) -> bool {
        matches!(self.saved, Saved::Own(_)) && self.name.is_empty()
    }

    fn has(&self, word: &str) -> bool {
        let texts = [&self.name, &self.title];
        texts.iter().any(|t| t.to_lowercase().contains(word))
    }
}

/// When something was, beside NOW: the group of the list, the time of its row, and its day in a sentence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct When {
    pub group: &'static str,
    pub time: String,
    day: String,
    clock: String,
}

impl When {
    pub(super) fn of(at: f64, now: f64) -> When {
        const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let clock = rows::clock(at);
        if clock.is_empty() {
            return When {
                group: "Older",
                time: String::new(),
                day: String::new(),
                clock,
            };
        }
        let (day, today) = (stund::local(at as u64).day, stund::local(now as u64).day);
        let (year, month, date) = stund::civil_from_days(day);
        let (group, time, day) = match today - day {
            ..=0 => ("Today", clock.clone(), "today".to_owned()),
            1 => ("Yesterday", clock.clone(), "yesterday".to_owned()),
            2..=7 => {
                // day 0 of the epoch is a Thursday
                let word = DAYS[day.rem_euclid(7) as usize].to_owned();
                ("Last week", word.clone(), word)
            }
            _ => {
                let month = MONTHS[(month.clamp(1, 12) - 1) as usize];
                let this = stund::civil_from_days(today).0 == year;
                let word = if this {
                    format!("{date} {month}")
                } else {
                    format!("{date} {month} {year}")
                };
                ("Older", word.clone(), word)
            }
        };
        When {
            group,
            time,
            day,
            clock,
        }
    }

    /// The day and the time with BETWEEN them; empty when nobody knows them.
    pub(super) fn long(&self, between: &str) -> String {
        if self.day.is_empty() {
            return String::new();
        }
        format!("{}{between}{}", self.day, self.clock)
    }
}

/// The conversations of drgnx in OURS and of the other programs in HITS, as the list has them for the search QUERY: the
/// newest first, and those of which nobody knows the agent after all others. One that did not end is in the list of agents.
fn in_order(ours: &[Conversation], hits: &[PastHit], query: &str) -> Vec<Kept> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let ours = ours.iter().filter(|c| !c.lives).map(Kept::of_ours);
    let ours = ours.filter(|k| words.iter().all(|w| k.has(w)));
    let theirs = hits.iter().filter(|h| h.session.live.is_none());
    let mut all: Vec<Kept> = ours.chain(theirs.map(Kept::of_hit)).collect();
    all.sort_by(|a, b| {
        let newest = b.at.total_cmp(&a.at);
        a.is_loose().cmp(&b.is_loose()).then(newest)
    });
    all
}

tafl::model! {
    /// A line of the list: a conversation, with the title of its group over the first one.
    pub struct KeptLine {
        pub heading: String,
        pub sign: String,
        pub number: u32,
        pub name: String,
        pub title: String,
        pub time: String,
        /// What a screen reader says for it.
        pub says: String,
    }
}

impl mynd::Present for KeptLine {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        line(ui, it);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        // no agent and no extension reads the conversations of the user
        c.user_only();
    }
}

/// What stands in place of the list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Shows {
    #[default]
    Reads,
    Rows,
    /// There is none at all.
    Nothing,
    /// The search found none.
    NoMatch,
}

tafl::model! {
    pub struct ShelfPage {
        pub shows: Keep<Shows>,
        /// Why a part of them was not read.
        pub failed: String,
        /// There is one that can be deleted.
        pub all: bool,
        /// The other programs have more of them.
        pub more: bool,
    }
}

fn blank_page() -> ShelfPage {
    ShelfPage {
        shows: Keep(Shows::Reads),
        failed: String::new(),
        all: false,
        more: false,
    }
}

fn blank_line() -> KeptLine {
    KeptLine {
        heading: String::new(),
        sign: String::new(),
        number: 0,
        name: String::new(),
        title: String::new(),
        time: String::new(),
        says: String::new(),
    }
}

/// The models of the page of one window. They stay when the window closes, for the next one.
#[derive(Clone, Copy)]
pub(super) struct Core {
    pub page: Obj<ShelfPage>,
    pub lines: List<KeptLine>,
    pub words: State<String>,
}

/// The page of one window.
struct Shelf {
    core: Core,
    /// What drgnx saved, and why it was not read.
    ours: Option<Conversations>,
    ours_why: String,
    ours_flight: Option<u64>,
    /// They are read (again) when the hub can say it.
    ours_want: bool,
    /// Those of the other programs that the search THEIRS_OF found, and where the next page of them begins.
    theirs: Vec<PastHit>,
    theirs_of: Option<String>,
    theirs_why: String,
    theirs_flight: Option<u64>,
    next: Option<Cursor>,
    /// The user wants the next page.
    more: bool,
    connection: Option<u64>,
    /// The question about all of them waits for their number.
    asks_all: bool,
    kept: Vec<Kept>,
    own: Vec<(u64, Obj<KeptLine>)>,
    drawn: ShelfPage,
    /// What the lines were made for: the search and the day.
    made_for: Option<(String, i64)>,
    dirty: bool,
}

impl Shelf {
    fn new(core: Core) -> Shelf {
        Shelf {
            core,
            ours: None,
            ours_why: String::new(),
            ours_flight: None,
            ours_want: true,
            theirs: Vec::new(),
            theirs_of: None,
            theirs_why: String::new(),
            theirs_flight: None,
            next: None,
            more: false,
            connection: None,
            asks_all: false,
            kept: Vec::new(),
            own: Vec::new(),
            drawn: blank_page(),
            made_for: None,
            dirty: true,
        }
    }

    /// Nothing of the user's conversations stays here.
    fn forget(&mut self) {
        let own = std::mem::take(&mut self.own);
        let drawn = self.drawn.clone();
        let core = self.core;
        *self = Shelf {
            own,
            drawn,
            ..Shelf::new(core)
        };
    }

    fn holds(&self) -> bool {
        !self.own.is_empty() || self.ours.is_some() || self.theirs_of.is_some()
    }

    /// How many of drgnx's can be deleted, and how many of them are of the project PROJECT.
    fn counts(&self, project: Option<&str>) -> (u32, u32) {
        let Some(ours) = &self.ours else {
            return (0, 0);
        };
        let ended = ours.conversations.iter().filter(|c| !c.lives);
        let here = ended.filter(|c| project.is_some() && c.project.as_deref() == project);
        let lives = ours.conversations.iter().filter(|c| c.lives).count() as u32;
        (ours.count.saturating_sub(lives), here.count() as u32)
    }
}

/// The pages of all windows.
#[derive(Default)]
pub(super) struct Shelves {
    all: BTreeMap<u64, Shelf>,
    cores: Vec<Core>,
    lines: Vec<Obj<KeptLine>>,
    slab: Option<tafl::SlabId>,
}

impl Shelves {
    fn core(&mut self, e: &mut Engine) -> Core {
        if let Some(core) = self.cores.pop() {
            return core;
        }
        let slab = *self.slab.get_or_insert_with(|| {
            e.slab(tafl::InstanceKey {
                doc: "agents-earlier".into(),
                path: Arc::from(&[][..]),
            })
        });
        Core {
            page: e.write(tafl::Origin::Model, |w| w.insert(blank_page())),
            lines: e.list::<KeptLine>(),
            words: e.state(slab, String::new()),
        }
    }
}

/// The group and the tag of the list and of its search in window OS.
pub(super) fn group(os: u64) -> String {
    format!("agents-earlier:{os}")
}

/// The tag of the button that opens the menu of all of them in window OS.
pub(super) fn more(os: u64) -> String {
    format!("agents-earlier-more:{os}")
}

/// The page of window OS over CORE, with the panel's page P.
pub(super) fn page(ui: &mut Ui, core: &Core, p: Obj<list::Page>, os: u64) {
    let (s, words, lines) = (core.page, core.words, core.lines);
    ui.pane_head(move |ui| {
        ui.icon_button(Icon("arrow-left"), "Back to the agents", "agent.back");
        ui.label("Earlier conversations")
            .style(Style::Strong)
            .role(Role::Heading)
            .width(Size::Fill(1.0))
            .cut();
        ui.when(
            move |r| s.all(r),
            move |ui| {
                let what = "What you can do with all of them";
                ui.icon_button(Icon("ellipsis"), what, "menu.open")
                    .tag(&more(os));
            },
        );
        list::hide_button(ui);
    })
    .width(Size::Fill(1.0));
    talk::away(ui, move |r| p.away(r));
    ui.row(move |ui| {
        ui.field_box(move |ui| {
            ui.icon(|_| Icon("search"))
                .width(Lp(size::CHEVRON))
                .colour(T::Subtle);
            ui.input(words)
                .label("Search your conversations")
                .hint("Search your conversations")
                .group(&group(os))
                .tag(&group(os))
                .plain()
                .width(Size::Fill(1.0));
        })
        .width(Size::Fill(1.0));
    })
    .pad(Pad {
        left: size::S2,
        top: size::CHOICE_GAP,
        right: size::S2,
        bottom: size::S2,
    })
    .width(Size::Fill(1.0));
    ui.switch(move |r| s.shows(r).0, instead);
    ui.column(move |ui| {
        ui.list(lines, line)
            .label("Earlier conversations")
            .group(&group(os))
            .tag(&group(os))
            .letters_to_field()
            .thumb()
            .gap(Lp(size::CHOICE_GAP))
            .width(Size::Fill(1.0))
            .shrink();
    })
    .pad(Pad {
        left: size::TREE_PAD,
        top: 0.0,
        right: size::TREE_PAD,
        bottom: size::S1 - size::CHOICE_GAP,
    })
    .width(Size::Fill(1.0))
    .shrink();
    ui.when(
        move |r| s.more(r),
        |ui| {
            ui.row(|ui| {
                ui.label("Show more")
                    .style(Style::Link)
                    .press("agent.more-earlier", None);
            })
            .pad(Pad::xy(size::CHEVRON, 0.0))
            .height(Lp(size::STEP))
            .centre();
        },
    );
    ui.when(
        move |r| !s.failed(r).is_empty(),
        move |ui| {
            ui.row(move |ui| {
                ui.notice_with(
                    "triangle-alert",
                    Tone::Warn,
                    move |r| s.failed(r),
                    |ui| {
                        ui.label("Try again")
                            .style(Style::Link)
                            .press("agent.read-earlier", None);
                    },
                )
                .width(Size::Fill(1.0));
            })
            .pad(Pad::all(size::S2))
            .width(Size::Fill(1.0));
        },
    );
}

/// What there is in place of the list.
fn instead(ui: &mut Ui, shows: &Shows) {
    match shows {
        Shows::Rows => {}
        Shows::Reads => {
            ui.row(|ui| {
                ui.label("The conversations are on their way")
                    .style(Style::Small)
                    .role(Role::Status);
            })
            .pad(Pad::xy(size::CHEVRON, 0.0))
            .height(Lp(size::STEP))
            .centre()
            .width(Size::Fill(1.0));
        }
        Shows::Nothing => {
            ui.empty_state(
                "clock",
                "No earlier conversation",
                |_| "A conversation comes here when it ends.".to_owned(),
                |_| {},
            );
        }
        Shows::NoMatch => {
            ui.empty_state(
                "search",
                "No match",
                |_| {
                    "drgnx searched its own conversations and those of Claude Code and Codex. It reads no other program."
                        .to_owned()
                },
                |_| {},
            );
        }
    }
}

fn line(ui: &mut Ui, it: Obj<KeptLine>) {
    ui.switch(
        move |r| it.heading(r),
        move |ui, heading| {
            let heading = heading.clone();
            ui.column(move |ui| {
                if !heading.is_empty() {
                    ui.row(move |ui| {
                        ui.section_title(&heading);
                    })
                    .pad(Pad::xy(0.0, size::S1));
                }
                conversation(ui, it);
            })
            .width(Size::Fill(1.0));
        },
    );
}

fn conversation(ui: &mut Ui, it: Obj<KeptLine>) {
    ui.item_row(
        move |r| it.says(r),
        move |ui| {
            ui.dot(|_| Dot::Off);
            ui.switch(
                move |r| (it.sign(r), it.number(r), it.name(r)),
                |ui, (sign, number, name)| {
                    let (sign, number, name) = (sign.clone(), *number, name.clone());
                    // a conversation with no agent has only its words
                    if name.is_empty() {
                        return;
                    }
                    ui.row(move |ui| {
                        let mark = super::mark(&sign, number);
                        ui.disc(&mark, super::identity(&sign, number));
                        ui.label(&name).style(Style::LabelStrong);
                    })
                    .gap(Lp(size::S2))
                    .centre();
                },
            );
            ui.text(move |r| it.title(r))
                .style(Style::Label)
                .colour(T::Muted)
                .width(Size::Fill(1.0))
                .cut();
            ui.text(move |r| it.time(r)).style(Style::Time);
        },
    )
    .width(Size::Fill(1.0))
    .press("agent.open-earlier", Some(it.erase()));
}

/// What a conversation in the panel is when no agent of the list has it: what its head says, and what goes on with it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Past {
    pub kept: Kept,
    pub when: String,
}

/// What the user wants to delete.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Delete {
    One(String),
    /// All of the open project, so many.
    Here(u32),
    All(u32),
}

const NO_HUB: &str = "The hub is not connected.";
const NONE_PICKED: &str = "Show the earlier conversations first and select one.";

impl App {
    /// The panel of window OS has a page of earlier conversations: its models.
    pub(super) fn bind_shelf(&mut self, os: u64) -> Core {
        if let Some(s) = self.team.shelves.all.get(&os) {
            return s.core;
        }
        let core = self.team.shelves.core(&mut self.engine);
        self.team.shelves.all.insert(os, Shelf::new(core));
        core
    }

    /// Window OS closes: its page says nothing any more.
    pub(super) fn unbind_shelf(&mut self, os: u64) {
        let Some(mut s) = self.team.shelves.all.remove(&os) else {
            return;
        };
        self.clear_shelf(&mut s);
        self.team.shelves.cores.push(s.core);
    }

    /// Another project opens in the windows CHANGED: their pages hold nothing of before.
    pub(super) fn close_shelves(&mut self, changed: &[u64]) {
        let mut all = std::mem::take(&mut self.team.shelves.all);
        for (_, s) in all.iter_mut().filter(|(os, _)| changed.contains(os)) {
            self.clear_shelf(s);
        }
        self.team.shelves.all = all;
    }

    fn clear_shelf(&mut self, s: &mut Shelf) {
        s.forget();
        let core = s.core;
        self.engine
            .write(tafl::Origin::Model, |w| core.words.set(w, String::new()));
        self.write_shelf(s, Vec::new());
        self.draw_shelf(s, blank_page());
    }

    fn draw_shelf(&mut self, s: &mut Shelf, page: ShelfPage) -> bool {
        if s.drawn == page {
            return false;
        }
        s.drawn = page.clone();
        let obj = s.core.page;
        self.engine
            .write(tafl::Origin::Model, |w| obj.update(w, |m| *m = page));
        true
    }

    fn write_shelf(&mut self, s: &mut Shelf, lines: Vec<(u64, KeptLine)>) {
        write_list(
            &mut self.engine,
            s.core.lines,
            &mut s.own,
            &mut self.team.shelves.lines,
            lines,
            blank_line,
        );
    }

    /// "Earlier conversations" opens in window OS, with the keys in its search.
    pub(super) fn open_shelf(&mut self, os: u64) -> villa::Result<()> {
        self.show_agents(os)?;
        if self.team.chats.reads(os) {
            self.close_talk(os);
        }
        if let Some(v) = self.team.views.get_mut(&os) {
            v.turn_to(Side::Earlier);
        }
        self.docs.documents().focus_field(os, &group(os));
        Ok(())
    }

    /// The bus says that agents changed, so what drgnx saved can be another too.
    pub(super) fn shelves_changed(&mut self) {
        for s in self.team.shelves.all.values_mut() {
            s.ours_want = true;
        }
    }

    /// All that window OS shows of earlier conversations is read again.
    pub(super) fn read_shelf_again(&mut self, os: u64) {
        if let Some(s) = self.team.shelves.all.get_mut(&os) {
            (s.ours_want, s.theirs_of, s.dirty) = (true, None, true);
        }
    }

    /// The next page of the conversations of the other programs is read.
    pub(super) fn more_of_shelf(&mut self, os: u64) {
        if let Some(s) = self.team.shelves.all.get_mut(&os) {
            s.more = true;
        }
    }

    /// The page of window OS shows what is so now, while it is OPEN; whether it draws again.
    pub(super) fn sync_shelf(&mut self, os: u64, open: bool) -> bool {
        let Some(mut s) = self.team.shelves.all.remove(&os) else {
            return false;
        };
        let other = if open {
            self.ask_shelf(os, &mut s);
            self.fill_shelf(os, &mut s)
        } else if s.holds() {
            self.clear_shelf(&mut s);
            true
        } else {
            false
        };
        self.team.shelves.all.insert(os, s);
        other
    }

    fn query_of(&self, s: &Shelf) -> String {
        let words = self.engine.peek(s.core.words);
        // the hub takes so many letters at most
        words.trim().chars().take(512).collect()
    }

    /// What the page S of window OS has not read yet is asked for, one question of each kind at a time.
    fn ask_shelf(&mut self, os: u64, s: &mut Shelf) {
        let connection = self.link.as_ref().and_then(Link::connection);
        let Some(link) = self.link.clone().filter(|_| connection.is_some()) else {
            return;
        };
        if s.connection != connection {
            s.connection = connection;
            (s.ours_flight, s.theirs_flight) = (None, None);
            (s.ours_want, s.theirs_of) = (true, None);
        }
        let pool = link.pool().clone();
        if s.ours_want && s.ours_flight.is_none() {
            self.team.last += 1;
            let number = self.team.last;
            (s.ours_want, s.ours_flight) = (false, Some(number));
            let params = json!({});
            let call =
                link.hub()
                    .call::<_, Conversations>("agents/conversation/list", &params, DEADLINE);
            let link = link.clone();
            pool.spawn("app:agents-earlier", async move {
                let answer = call.await.map_err(|e| e.to_string());
                let got = Got::Kept { os, number, answer };
                link.tell(Msg::Agents(Box::new(Told(got))));
            })
            .detach("a read of the saved conversations ends with the hub's answer");
        }
        let query = self.query_of(s);
        let other = s.theirs_of.as_ref() != Some(&query);
        let next = s.next.clone().filter(|_| s.more && !other);
        if s.theirs_flight.is_some() || !other && next.is_none() {
            return;
        }
        self.team.last += 1;
        let number = self.team.last;
        (s.theirs_flight, s.more) = (Some(number), false);
        let mut params = json!({ "query": query, "limit": self.fixed.earlier });
        let more = next.is_some();
        if let Some(next) = next {
            params["cursor"] = json!(next);
        }
        let call = link
            .hub()
            .call::<_, PastHits>("agents/history/search", &params, DEADLINE);
        pool.spawn("app:agents-past", async move {
            let answer = call.await.map_err(|e| e.to_string());
            let got = Got::Hits {
                os,
                number,
                of: (query, more),
                answer,
            };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("a search in the earlier conversations ends with the hub's answer");
    }

    /// What drgnx saved, as the ANSWER to the question NUMBER of window OS.
    pub(super) fn shelf_told(
        &mut self,
        os: u64,
        number: u64,
        answer: &Result<Conversations, String>,
    ) {
        let s = self.team.shelves.all.get_mut(&os);
        let Some(s) = s.filter(|s| s.ours_flight == Some(number)) else {
            return;
        };
        (s.ours_flight, s.dirty) = (None, true);
        match answer {
            Ok(all) => {
                s.ours = Some(all.clone());
                s.ours_why.clear();
            }
            Err(why) => s.ours_why.clone_from(why),
        }
        if std::mem::take(&mut s.asks_all) && answer.is_ok() {
            self.ask_before_all(os, true);
        }
    }

    /// The conversations of the other programs, as the ANSWER to the search NUMBER of window OS for OF; the second of OF: it
    /// is the next page.
    pub(super) fn hits_told(
        &mut self,
        os: u64,
        number: u64,
        (query, more): &(String, bool),
        answer: &Result<PastHits, String>,
    ) {
        let s = self.team.shelves.all.get_mut(&os);
        let Some(s) = s.filter(|s| s.theirs_flight == Some(number)) else {
            return;
        };
        (s.theirs_flight, s.dirty) = (None, true);
        s.theirs_of = Some(query.clone());
        match answer {
            Ok(page) => {
                if !more {
                    s.theirs.clear();
                }
                let had: HashSet<String> = s.theirs.iter().map(|h| h.session.id.clone()).collect();
                let new = page.hits.iter().filter(|h| !had.contains(&h.session.id));
                s.theirs.extend(new.cloned());
                s.next.clone_from(&page.next);
                s.theirs_why.clear();
            }
            Err(why) => {
                s.theirs.clear();
                s.next = None;
                s.theirs_why.clone_from(why);
            }
        }
    }

    /// The lines of the page S are made again when something of them changed.
    fn fill_shelf(&mut self, os: u64, s: &mut Shelf) -> bool {
        let now = self.agents_now();
        let query = self.query_of(s);
        let made_for = Some((query.clone(), stund::local(now as u64).day));
        if !s.dirty && s.made_for == made_for {
            return false;
        }
        let of_query = s.made_for.as_ref().is_some_and(|(q, _)| *q == query);
        (s.dirty, s.made_for) = (false, made_for);
        let picked = self.shelf_at(os, s, None).map(|k| k.saved.clone());
        let ours = s.ours.as_ref().map_or(&[][..], |c| &c.conversations);
        // the hits of the search before this one do not say anything of it
        let fits = s.theirs_of.as_ref() == Some(&query);
        let hits = if fits { &s.theirs[..] } else { &[] };
        s.kept = in_order(ours, hits, &query);
        let mut over = "";
        let mut lines = Vec::with_capacity(s.kept.len());
        for k in &s.kept {
            let when = When::of(k.at, now);
            let group = if k.is_loose() {
                "Without a project"
            } else {
                when.group
            };
            let heading = if group == over { "" } else { group };
            over = group;
            let says = [k.name.as_str(), &k.title, &when.time];
            let says = says.into_iter().filter(|w| !w.is_empty());
            let line = KeptLine {
                heading: heading.to_owned(),
                sign: k.sign.clone(),
                number: k.number,
                name: k.name.clone(),
                title: k.title.clone(),
                says: says.collect::<Vec<_>>().join(", "),
                time: when.time,
            };
            lines.push((super::view::number(&k.saved), line));
        }
        self.write_shelf(s, lines);
        // the same one stays selected; another search selects its first one
        let at = picked.filter(|_| of_query);
        let at = at.and_then(|p| s.kept.iter().position(|k| k.saved == p));
        let docs = self.docs.documents();
        match s.own.get(at.unwrap_or(0)) {
            Some((_, o)) => docs.select_in_group(os, &group(os), o.key()),
            None => docs.clear_group(os, &group(os)),
        }
        let ends = s.ours.is_some() || !s.ours_why.is_empty();
        let shows = match (s.kept.is_empty(), ends && fits) {
            (false, _) => Shows::Rows,
            (true, false) => Shows::Reads,
            (true, true) if query.is_empty() => Shows::Nothing,
            (true, true) => Shows::NoMatch,
        };
        let failed = match (s.ours_why.is_empty(), s.theirs_why.is_empty()) {
            (false, _) => format!("The saved conversations were not read. {}", s.ours_why),
            (true, false) => format!(
                "The conversations of Claude Code and Codex were not read. {}",
                s.theirs_why
            ),
            (true, true) => String::new(),
        };
        let page = ShelfPage {
            shows: Keep(shows),
            failed,
            all: s.counts(None).0 > 0,
            more: fits && s.next.is_some(),
        };
        self.draw_shelf(s, page);
        true
    }

    /// The conversation of S that the object IT stands for; with none, the one that is selected in window OS.
    fn shelf_at<'a>(&mut self, os: u64, s: &'a Shelf, it: Option<AnyObj>) -> Option<&'a Kept> {
        let it = it.or_else(|| {
            let docs = self.docs.docs();
            docs.selected_item(&mut self.engine, os, &group(os))
        })?;
        let it = it.downcast::<KeptLine>()?;
        let at = s.own.iter().position(|(_, o)| *o == it)?;
        s.kept.get(at)
    }

    /// The conversation that a command in window OS with the object ARG is about: the one that is read in the panel, else
    /// the one of the page.
    fn saved_of(&mut self, os: u64, arg: Option<AnyObj>) -> villa::Result<Kept> {
        let read = self.team.chats.past_in(os).map(|p| p.kept.clone());
        let line = arg.filter(|a| a.downcast::<KeptLine>().is_some());
        if let Some(kept) = read.filter(|_| line.is_none()) {
            return Ok(kept);
        }
        let side = self.team.views.get(&os).map(|v| v.side);
        let shows = side == Some(Side::Earlier) && self.agents_shown(os);
        let kept = shows.then(|| self.kept_on_page(os, line)).flatten();
        kept.ok_or_else(|| villa::Error::invalid(NONE_PICKED))
    }

    /// The conversation of the line LINE of the page of window OS, or the selected one.
    fn kept_on_page(&mut self, os: u64, line: Option<AnyObj>) -> Option<Kept> {
        let s = self.team.shelves.all.remove(&os)?;
        let kept = self.shelf_at(os, &s, line).cloned();
        self.team.shelves.all.insert(os, s);
        kept
    }

    /// The line of the conversation SESSION in the page of window OS, while that shows.
    fn kept_line(&self, os: u64, session: &str) -> Option<(&Kept, Obj<KeptLine>)> {
        let shows = self.agents_side(os) == Some(Side::Earlier);
        let s = self.team.shelves.all.get(&os).filter(|_| shows)?;
        let mut lines = s.kept.iter().zip(&s.own);
        let (kept, (_, line)) = lines.find(|(k, _)| k.saved.session() == session)?;
        Some((kept, *line))
    }

    /// The conversation that the object IT of the page of window OS is.
    pub(crate) fn kept_at(&self, os: u64, it: AnyObj) -> Option<String> {
        let it = it.downcast::<KeptLine>()?;
        let s = self.team.shelves.all.get(&os)?;
        let at = s.own.iter().position(|(_, o)| *o == it)?;
        Some(s.kept.get(at)?.saved.session())
    }

    /// The conversation SESSION is the selected one of the page of window OS.
    pub(crate) fn choose_kept(&mut self, os: u64, session: &str) {
        if let Some(key) = self.kept_line(os, session).map(|(_, line)| line.key()) {
            let docs = self.docs.documents();
            docs.select_in_group(os, &group(os), key);
        }
    }

    /// The conversation that is selected in the page of window OS, whose list or search has the keys, and the block of its
    /// row: the arrows move the selection from both.
    pub(crate) fn kept_with_keys(&mut self, os: u64) -> Option<(String, Option<BlockId>)> {
        let docs = self.docs.docs();
        let tag = group(os);
        docs.focused(os).filter(|b| docs.tag(*b) == Some(&tag))?;
        let it = docs.selected_item(&mut self.engine, os, &tag)?;
        let mut lists = docs.tagged(os, &tag).into_iter();
        let row = lists.find_map(|list| docs.item_block(list, it.key()));
        Some((self.kept_at(os, it)?, row))
    }

    /// What the user can do with the earlier conversation SESSION of window OS: the one that the panel reads, or one of its
    /// page. Nothing when it is not there.
    pub(crate) fn kept_acts(&self, os: u64, session: &str) -> Vec<(&'static str, &'static str)> {
        let read = self.team.chats.past_in(os).map(|p| &p.kept);
        let read = read.filter(|k| self.agents_shown(os) && k.saved.session() == session);
        let open = read.is_none().then_some(("agent.open-earlier", "Open"));
        let mut out = Vec::from_iter(open);
        let Some(kept) = read.or_else(|| self.kept_line(os, session).map(|(kept, _)| kept)) else {
            return Vec::new();
        };
        out.push(("agent.go-on", "Go on"));
        // drgnx deletes only what drgnx saved
        if matches!(kept.saved, Saved::Own(_)) {
            out.push(("agent.delete-conversation", "Delete\u{2026}"));
        }
        out
    }

    /// The command ID on the earlier conversation SESSION of window OS, whatever is selected there. In the page it is
    /// selected then.
    pub(crate) fn act_on_kept(
        &mut self,
        os: u64,
        id: &str,
        session: &str,
    ) -> villa::Result<Changed> {
        let read = self.team.chats.past_in(os);
        let on = if read.is_some_and(|p| p.kept.saved.session() == session) {
            let chat = self.team.chats.get(Place::Dock(os));
            chat.map(|c| c.core.page.erase())
        } else {
            self.choose_kept(os, session);
            let line = self.kept_line(os, session);
            line.map(|(_, line)| line.erase())
        };
        let gone = || villa::Error::not_found("This conversation is not in the list any more.");
        let on = on.ok_or_else(gone)?;
        self.agents_command(os, id, Some(on))
    }

    /// Whether the page of window OS shows, and has a conversation that can be deleted.
    pub(crate) fn shelf_has_some(&self, os: u64) -> bool {
        let s = self.team.shelves.all.get(&os);
        self.agents_side(os) == Some(Side::Earlier) && s.is_some_and(|s| s.drawn.all)
    }

    /// The conversation of the line ARG, or the selected one, is read in the panel of window OS. One of an agent that is in
    /// the list is read there.
    pub(super) fn open_kept(&mut self, os: u64, arg: Option<AnyObj>) -> villa::Result<()> {
        let kept = self.saved_of(os, arg)?;
        if self.agents_away() {
            return Err(villa::Error::unavailable(NO_HUB));
        }
        let session = kept.saved.session();
        let feed = self.feed_at(os);
        if feed.is_some_and(|f| f.row(&session).is_some()) {
            if let Some(v) = self.team.views.get_mut(&os) {
                v.turn_to(Side::List);
                v.choose(Pick::Agent(session.clone()));
            }
            self.sync_agents();
        } else {
            let when = When::of(kept.at, self.agents_now()).long(", ");
            self.team.chats.read_past(os, Past { kept, when });
        }
        self.open_talk(os, &session);
        Ok(())
    }

    /// The conversation goes on: the hub starts its agent with it. ARG is as in [`App::saved_of`], or the page of a
    /// conversation that shows its end.
    pub(super) fn go_on(&mut self, os: u64, arg: Option<AnyObj>) -> villa::Result<()> {
        let place = self.chat_at(os, arg.as_ref());
        let past = self.team.chats.past_in(os).is_some() && place == Place::Dock(os);
        let of_list = match self.session_at(place) {
            Some(session) if !past => Some(session),
            _ => None,
        };
        let (saved, folder, here) = match of_list {
            Some(session) => (Saved::Own(session), String::new(), true),
            None => {
                let kept = self.saved_of(os, arg)?;
                let feed = self.feed_at(os);
                let folder = kept.folder.clone().unwrap_or_default();
                let here = match &kept.saved {
                    Saved::Own(_) => {
                        kept.project.is_some()
                            && kept.project.as_deref() == feed.and_then(|f| f.project())
                    }
                    Saved::Cli(..) => {
                        feed.is_some_and(|f| std::path::Path::new(&folder).starts_with(f.root()))
                    }
                };
                (kept.saved, folder, here)
            }
        };
        // in a tab the conversation goes on where it is
        let shows = matches!(place, Place::Dock(_));
        let (method, params) = match &saved {
            Saved::Own(id) => ("agents/resume", json!({ "id": id })),
            Saved::Cli(word, id) => (
                "agents/history/resume",
                json!({ "program": word, "id": id }),
            ),
        };
        self.call_go_on(os, method, params, (!here).then_some(folder), shows)
    }

    /// The hub is asked with METHOD and PARAMS that a conversation goes on; FOLDER and SHOWS as in [`App::goes_on`].
    pub(super) fn call_go_on(
        &mut self,
        os: u64,
        method: &'static str,
        params: Value,
        folder: Option<String>,
        shows: bool,
    ) -> villa::Result<()> {
        let link = self.link.as_ref().filter(|l| l.connection().is_some());
        let link = link.ok_or_else(|| villa::Error::unavailable(NO_HUB))?;
        let call = link.hub().call::<_, Value>(method, &params, DEADLINE);
        let link = link.clone();
        let pool = link.pool().clone();
        let here = self.feed_at(os).map(|f| f.root().display().to_string());
        pool.spawn("app:agents-go-on", async move {
            let result = call.await.map(|v| {
                let text = |of: &Value, key: &str| {
                    let text = of.get(key).and_then(Value::as_str);
                    text.unwrap_or_default().to_owned()
                };
                let gone = v.get("folder_gone").and_then(Value::as_str);
                match v.get("needs_yes").filter(|n| !n.is_null()) {
                    Some(n) => Went::Asks(Other {
                        from: text(n, "from"),
                        to: text(n, "to"),
                        profile: text(n, "profile"),
                        into: None,
                        params,
                    }),
                    None if gone.is_some() && here.is_some() => Went::Asks(Other {
                        from: String::new(),
                        to: String::new(),
                        profile: String::new(),
                        into: here,
                        params,
                    }),
                    None if method == "agents/resume" => Went::Session(text(&params, "id")),
                    None => Went::Session(text(&v, "session")),
                }
            });
            let got = Got::GoesOn {
                os,
                folder,
                shows,
                result: Arc::new(result),
            };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("a conversation goes on with the hub's answer");
        Ok(())
    }

    /// The conversation SESSION goes on. FOLDER: it is of another project, which has its agent; SHOWS: the panel of window OS
    /// shows it when its agent is in the list.
    pub(super) fn goes_on(
        &mut self,
        os: u64,
        folder: Option<&str>,
        shows: bool,
        result: &villa::Result<Went>,
    ) {
        let session = match result {
            Ok(Went::Session(session)) => session,
            Ok(Went::Asks(other)) => {
                let open = Open::OtherService {
                    other: other.clone(),
                    folder: folder.map(str::to_owned),
                    shows,
                };
                self.open_late_question(os, open);
                return;
            }
            Err(e) => {
                self.command_failed_in(os, "agent.go-on", e);
                return;
            }
        };
        if let Some(folder) = folder {
            self.notices.post(tidindi::Notice {
                source: "agents".into(),
                level: tidindi::Level::Info,
                title: "The conversation goes on in another project".to_owned(),
                text: format!("Its agent works in {folder}. Open that project to see it."),
                key: Some(tidindi::DedupTag("agents:goes-on".to_owned())),
                ..tidindi::Notice::default()
            });
            return;
        }
        if shows {
            self.team.expect.insert(os, session.clone());
            self.agents_expected();
        }
    }

    /// Yes to the question which service reads a conversation: the same call with that yes.
    pub(super) fn go_on_with_yes(
        &mut self,
        os: u64,
        other: Other,
        folder: Option<String>,
        shows: bool,
    ) -> villa::Result<()> {
        let mut params = other.params;
        // another folder than its own: it goes on here, and the question who reads it can still come
        let folder = match other.into {
            Some(into) => {
                params["folder"] = into.into();
                None
            }
            None => {
                params["yes"] = json!({ "profile": other.profile, "to": other.to });
                folder
            }
        };
        self.call_go_on(os, "agents/history/resume", params, folder, shows)
    }

    /// The user is asked before the conversation ARG, or the selected one, is deleted.
    pub(super) fn ask_delete(&mut self, os: u64, arg: Option<AnyObj>) -> villa::Result<()> {
        let kept = self.saved_of(os, arg)?;
        let Saved::Own(session) = &kept.saved else {
            return Err(villa::Error::invalid(
                "This conversation is not drgnx's: delete it in its own program.",
            ));
        };
        let when = When::of(kept.at, self.agents_now()).long(" ");
        let mut whose = format!("\u{201c}{}\u{201d}", kept.title);
        if !kept.name.is_empty() {
            whose = format!("{whose} with {}", kept.name);
        }
        if !when.is_empty() {
            whose = format!("{whose}, {when}");
        }
        let says = format!(
            "{whose}. It goes from your disk and cannot come back. The files of your project stay."
        );
        let session = session.clone();
        self.open_question(os, Open::Forget { session, says });
        Ok(())
    }

    /// The user is asked before all conversations of drgnx are deleted, with their number: as soon as that is known.
    pub(super) fn ask_before_all(&mut self, os: u64, late: bool) {
        let project = self.feed_at(os).and_then(|f| f.project());
        let project = project.map(str::to_owned);
        let Some(s) = self.team.shelves.all.get_mut(&os) else {
            return;
        };
        if s.ours.is_none() {
            s.asks_all = true;
            return;
        }
        let (all, here) = s.counts(project.as_deref());
        if all == 0 {
            let why = villa::Error::invalid("There is no conversation to delete.");
            self.command_failed_in(os, "agent.delete-all-conversations", &why);
            return;
        }
        let open = Open::ForgetAll { all, here };
        if late {
            self.open_late_question(os, open);
        } else {
            self.open_question(os, open);
        }
    }

    /// Yes to the question in window OS: WHAT is deleted.
    pub(super) fn delete(&mut self, os: u64, what: Delete) -> villa::Result<()> {
        let root = self.feed_at(os);
        let root = root.map(|f| f.root().to_string_lossy().into_owned());
        let params = match &what {
            Delete::One(session) => json!({ "sessions": [session], "count": 1 }),
            Delete::Here(n) => json!({ "project": root, "count": n }),
            Delete::All(n) => json!({ "all": true, "count": n }),
        };
        let link = self.link.as_ref().filter(|l| l.connection().is_some());
        let link = link.ok_or_else(|| villa::Error::unavailable(NO_HUB))?;
        let call = link
            .hub()
            .call::<_, Deleted>("agents/conversation/delete", &params, DEADLINE);
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:agents-delete", async move {
            let result = Arc::new(call.await);
            let got = Got::Deleted { os, what, result };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("a delete of conversations ends with the hub's answer");
        Ok(())
    }

    /// The hub deleted WHAT, or not. When the number was another one, the user is asked again with the new one.
    pub(super) fn talks_deleted(
        &mut self,
        os: u64,
        what: &Delete,
        result: &villa::Result<Deleted>,
    ) {
        self.shelves_changed();
        match result {
            Ok(_) => {
                let read = self.team.chats.past_in(os).map(|p| p.kept.saved.session());
                let gone = match what {
                    Delete::One(session) => read.as_ref() == Some(session),
                    // which of them went is known to the hub
                    Delete::Here(_) | Delete::All(_) => read.is_some(),
                };
                if gone {
                    self.close_talk(os);
                }
            }
            Err(e) => {
                let data = erindi::data(e);
                let data = data.and_then(|d| serde_json::from_value::<RefusalData>(d.clone()).ok());
                if let Some(RefusalData::CountChanged { count }) = data
                    && !matches!(what, Delete::One(_))
                    && count > 0
                {
                    let project = self.feed_at(os).and_then(|f| f.project());
                    let project = project.map(str::to_owned);
                    let s = self.team.shelves.all.get(&os);
                    let (all, here) = s.map_or((0, 0), |s| s.counts(project.as_deref()));
                    let open = match what {
                        Delete::Here(_) => Open::ForgetAll {
                            all: all.max(count),
                            here: count,
                        },
                        _ => Open::ForgetAll { all: count, here },
                    };
                    self.open_late_question(os, open);
                    return;
                }
                let id = match what {
                    Delete::One(_) => "agent.delete-conversation",
                    _ => "agent.delete-all-conversations",
                };
                self.command_failed_in(os, id, e);
            }
        }
    }

    /// The key EV of window OS while its page of earlier conversations has the keys.
    pub(super) fn shelf_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        let held = self.team.press.as_ref().is_some_and(|p| p.held);
        let docs = self.docs.docs();
        let tag = docs.focused(os).and_then(|b| docs.tag(b));
        let mine = tag.is_some_and(|t| *t == group(os));
        let plain = !ev.ctrl && !ev.alt && !ev.sup && !ev.shift;
        match ev.key {
            KeyCode::Named(Named::Escape) if plain => Some(self.agents_do(os, "agent.back")),
            KeyCode::Named(Named::Enter) if plain && mine => {
                if held {
                    return Some(Changed::Nothing);
                }
                Some(self.agents_do(os, "agent.open-earlier"))
            }
            // the search and the list do the rest
            _ if plain || matches!(ev.key, KeyCode::Char(_)) && !ev.ctrl && !ev.alt => None,
            _ => self.run_chord(b, os, ev),
        }
    }

    /// The conversations of a picture, with no hub: those of drgnx, and those of the other programs.
    pub(crate) fn hold_made_shelf(&mut self, os: u64, ours: Conversations, theirs: PastHits) {
        if let Some(mut s) = self.team.shelves.all.remove(&os) {
            s.ours = Some(ours);
            s.theirs = theirs.hits;
            s.theirs_of = Some(self.query_of(&s));
            s.dirty = true;
            self.team.shelves.all.insert(os, s);
        }
        self.sync_agents();
    }
}

/// The question about ALL conversations, HERE of them of the open project: what it says, and the words of its two buttons.
pub(super) fn all_words(all: u32, here: u32) -> (String, Option<String>, String) {
    let says = format!(
        "{} of drgnx on this machine can be deleted. What you delete goes from your disk and cannot come back. A conversation that did not end stays, and so do the files of your projects and what Claude Code and Codex keep themselves.",
        plural(all as usize, "conversation")
    );
    let here = (here > 0).then(|| format!("Delete {here} of this project"));
    (says, here, format!("Delete all {all}"))
}

#[cfg(test)]
mod tests;
