//! The review of what an agent changed, and the card of an undo (docs/develop/review.md, "In the editor"). Each is a tab:
//! one review for each agent, and one card for each step, turn or session.
//!
//! The hub owns everything that these tabs say of a change: [`feed`] has one copy of its answers for all windows. A tab
//! has only what the user did in it: what is selected, open and asked. [`tab`] and [`card`] make what shows out of both,
//! and [`page`] draws it. [`act`] has the commands and the keys.
//!
//! No act is about something that the user did not see. A call names the text of each file by its hash and its lines, and
//! the hub refuses it for another text. A key or a click that was made before the frame with the newest state was on the
//! screen does nothing ([`App::review_seen`]).

mod act;
mod card;
mod feed;
mod made;
mod page;
mod pointed;
mod rows;
mod tab;
mod text;

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use erindi::Delivery;
use runstav::methods::agent_rows::AgentRow;
use runstav::methods::review::{CardFile, RunState, StopWhy, UndoRun};
use skra::places::{self, Kept};
use smidja::{TabFields, TabId};
use tafl::{AnyObj, Engine, Obj};
use tidindi::{Action, DedupTag, Level, Life, Notice, NoticeId};

use self::card::CardView;
use self::feed::{Answer, Feed, Got};
use self::page::{Btn, Core, Empty, Page, RowLook, Sign, Strip, Tone};
use self::rows::{Group, Pick, told};
use self::tab::TabView;
use self::text::{Change, Row};
use crate::agents::{numbered, write_list};
use crate::explorer::DEADLINE;
use crate::frame::App;
use crate::models::Keep;
use crate::parts::{ENTER, plural};

pub(crate) use self::act::{Keys, is_act};
pub(crate) use self::feed::{Choice, Want};
pub(crate) use self::page::{FileRow, TextRow};
pub(crate) use self::pointed::Pointed;

/// The kinds of the two pages ([`crate::workbench::declarations`]).
pub(crate) const REVIEW: &str = "review";
pub(crate) const CARD: &str = "undo";

/// The action of a notice that shows the card of an undo; the number of the undo comes after it.
pub(crate) const SHOW: &str = "undo.show:";

/// The agent whose work a tab shows.
#[derive(Clone, Debug, Default, PartialEq)]
struct Agent {
    session: String,
    name: String,
    sign: String,
    number: u32,
    works: bool,
    since: f64,
    branch: Option<String>,
    task: String,
    /// What its step does now.
    doing: String,
    folder: PathBuf,
}

impl Agent {
    fn of(row: &AgentRow) -> Agent {
        Agent {
            session: row.id.clone(),
            name: row.name.clone(),
            sign: row.sign.clone(),
            number: row.number,
            works: row.working,
            since: row.since,
            branch: row.branch.clone(),
            task: row.task.clone().unwrap_or_default(),
            doing: row.doing.clone().unwrap_or_default(),
            folder: PathBuf::from(&row.folder),
        }
    }

    /// The session that is not in the list of agents.
    fn unknown(session: String) -> Agent {
        Agent {
            session,
            name: "Agent".to_owned(),
            ..Agent::default()
        }
    }
}

/// What a page is made from beside the hub's answers.
struct Ctx<'a> {
    agent: &'a Agent,
    /// The groups that the user opened or closed.
    open: &'a BTreeMap<Group, bool>,
    pick: Option<&'a Pick>,
    /// The file that showed last, and the place of the selected one in the list.
    last: Option<&'a str>,
    at: usize,
    /// The files with a text here that is not saved, from the folder of the agent.
    unsaved: &'a BTreeSet<String>,
    away: bool,
    /// An act is on its way.
    busy: bool,
    keys: &'a dyn Fn(&str) -> String,
    /// The room from a tab stop to the next, for the lines that show.
    tab: usize,
}

impl Ctx<'_> {
    /// No act is possible now.
    fn off(&self) -> bool {
        self.away || self.busy
    }

    /// The key of the command CMD.
    fn key(&self, cmd: &str) -> String {
        (self.keys)(cmd)
    }

    fn unsaved(&self, file: &CardFile) -> bool {
        file.unsaved || self.unsaved_at(&file.path)
    }

    fn unsaved_at(&self, path: &str) -> bool {
        self.unsaved.contains(path)
    }

    /// The hub is away, and what shows is of the time AT.
    fn away_strip(&self, at: f64) -> Option<Strip> {
        let clock = crate::agents::clock(at);
        let of = if clock.is_empty() {
            String::new()
        } else {
            format!("You see the changes of {clock}.")
        };
        self.away.then(|| Strip {
            sign: Sign::Icon("unplug", Tone::Warn),
            words: told("Hub not connected.", &of),
            buttons: vec![Btn {
                cmd: "agent.start-hub",
                words: "Start the hub".to_owned(),
                ..Btn::default()
            }],
            ..Strip::default()
        })
    }
}

/// What a tab shows now.
struct Shown {
    page: Page,
    rows: Vec<(Pick, FileRow)>,
    picked: Option<Pick>,
    /// The file whose text shows.
    file: Option<String>,
    lines: Vec<Row>,
}

impl Shown {
    /// PAGE has no files.
    fn of(page: Page) -> Shown {
        Shown {
            page,
            rows: Vec::new(),
            picked: None,
            file: None,
            lines: Vec::new(),
        }
    }
}

/// The button that closes the tab, with WORDS.
fn close(words: &str) -> Btn {
    Btn {
        cmd: "review.close",
        words: words.to_owned(),
        ..Btn::default()
    }
}

/// The last row of a list says WORDS.
fn note(words: &str) -> (Pick, FileRow) {
    let row = FileRow {
        look: Keep(RowLook::Note(words.to_owned())),
        says: words.to_owned(),
    };
    (Pick::Note, row)
}

/// Nothing came from the hub yet, or it did not say it, because of WHY.
fn unread(why: Option<&str>) -> Empty {
    match why {
        None => Empty {
            icon: "clock",
            title: "The changes are on their way".to_owned(),
            words: String::new(),
            button: None,
        },
        Some(why) => Empty {
            icon: "triangle-alert",
            title: "The changes were not read".to_owned(),
            words: why.to_owned(),
            button: Some(Btn {
                cmd: "review.read-again",
                words: "Try again".to_owned(),
                ..Btn::default()
            }),
        },
    }
}

enum Of {
    Review(TabView),
    Card(CardView),
}

/// What a page was made from.
#[derive(Clone, Debug, PartialEq)]
struct Stamp {
    agent: Agent,
    revisions: [u64; 4],
    away: bool,
    unsaved: BTreeSet<String>,
}

struct View {
    os: u64,
    core: Core,
    agent: Agent,
    of: Of,
    open: BTreeMap<Group, bool>,
    pick: Option<Pick>,
    file: Option<String>,
    /// The place of the selected file among those that show.
    at: usize,
    text_open: bool,
    /// The row at the top of its text, when it was looked for last ([`App::review_kept`]).
    top: u32,
    busy: bool,
    /// The user did something in it.
    dirty: bool,
    /// The list has to show the selection.
    select: bool,
    /// Its tile shows this tab, and the window works in it.
    shows: bool,
    front: bool,
    back: Option<TabId>,
    /// The undo of a card that was taken back: it does not come again by itself.
    left: Option<u64>,
    stamp: Option<Stamp>,
    /// The number of its last change ([`Reviews::revision`]).
    changed_at: u64,
    drawn: Page,
    rows: Vec<(Pick, FileRow)>,
    lines: Vec<Row>,
    own: Vec<(u64, Obj<FileRow>)>,
    own_lines: Vec<(u64, Obj<TextRow>)>,
    title: String,
}

impl View {
    /// The row of the list of files that the object IT is.
    fn pick_of(&self, it: AnyObj) -> Option<Pick> {
        let it = it.downcast::<FileRow>()?;
        let at = self.own.iter().position(|(_, o)| *o == it)?;
        self.rows.get(at).map(|(p, _)| p.clone())
    }

    /// The change whose heading the object IT is.
    fn change_of(&self, it: AnyObj) -> Option<Change> {
        let it = it.downcast::<TextRow>()?;
        let at = self.own_lines.iter().position(|(_, o)| *o == it)?;
        self.lines.get(at)?.1
    }

    fn has(&self, it: AnyObj) -> bool {
        self.pick_of(it).is_some() || self.own_lines.iter().any(|(_, o)| o.erase() == it)
    }

    /// The object of the selected row.
    fn picked(&self) -> Option<Obj<FileRow>> {
        let pick = self.pick.as_ref()?;
        let at = self.rows.iter().position(|(p, _)| p == pick)?;
        self.own.get(at).map(|(_, o)| *o)
    }

    /// The user selected PICK.
    fn choose(&mut self, pick: Pick) {
        if let Pick::File(path) = &pick {
            let mut files = self.rows.iter().filter(|(p, _)| matches!(p, Pick::File(_)));
            self.at = files.position(|(p, _)| *p == pick).unwrap_or(self.at);
            self.file = Some(path.clone());
        }
        if let Of::Review(t) = &mut self.of {
            t.said = None;
        }
        (self.pick, self.dirty) = (Some(pick), true);
    }

    fn session(&self) -> &str {
        &self.agent.session
    }

    /// The undo that a card shows.
    fn run(&self) -> Option<u64> {
        match &self.of {
            Of::Card(c) => c.run,
            Of::Review(_) => None,
        }
    }

    fn title_now(&self) -> String {
        match self.of {
            Of::Review(_) => format!("Review {}\u{2019}s changes", self.agent.name),
            Of::Card(_) => "Undo agent\u{2019}s work".to_owned(),
        }
    }

    /// What it keeps for the next start.
    fn kept(&self) -> Kept {
        let View {
            pick,
            open,
            of,
            text_open,
            top,
            rows,
            // the tab has its session
            agent: _,
            // the file is the selected one
            file: _,
            at: _,
            // they are the hub's, or of one moment
            os: _,
            core: _,
            busy: _,
            dirty: _,
            select: _,
            shows: _,
            front: _,
            back: _,
            left: _,
            stamp: _,
            changed_at: _,
            drawn: _,
            lines: _,
            own: _,
            own_lines: _,
            title: _,
        } = self;
        let Of::Review(TabView {
            all,
            // they are of one moment
            on: _,
            said: _,
            asks: _,
        }) = of
        else {
            return Kept::Nothing;
        };
        let named = |p: &&Pick| {
            // the name of a private file is not kept; what came back and has no row yet stays
            let row = rows.iter().find(|(r, _)| r == *p);
            row.is_none_or(|(_, r)| !matches!(&r.look.0, RowLook::File(f) if f.off))
        };
        let chosen = pick.as_ref().filter(named).and_then(|p| match p {
            Pick::File(path) => Some(PathBuf::from(path)),
            Pick::Group(_) | Pick::Note => None,
        });
        Kept::Review(places::Review {
            // the row is one of the file
            top: if chosen.is_some() { *top } else { 0 },
            chosen,
            groups: open.iter().map(|(g, open)| (g.number(), *open)).collect(),
            all: *all,
            text: *text_open,
        })
    }

    /// It had KEPT when it was left.
    fn come_back(&mut self, kept: places::Review) {
        let path = kept.chosen.and_then(|p| p.to_str().map(str::to_owned));
        self.pick = path.clone().map(Pick::File);
        self.file = path;
        let groups = kept.groups.into_iter();
        self.open = groups
            .filter_map(|(n, open)| Some((Group::of(n)?, open)))
            .collect();
        (self.text_open, self.top) = (kept.text, kept.top);
        if let Of::Review(t) = &mut self.of {
            t.all = kept.all;
        }
    }
}

/// The reviews and the cards of all windows, by their tab, and what the hub said for them. The UI thread is the one
/// writer.
#[derive(Default)]
pub(crate) struct Reviews {
    open: BTreeMap<u64, View>,
    spare: Vec<Core>,
    spare_rows: Vec<Obj<FileRow>>,
    spare_lines: Vec<Obj<TextRow>>,
    pub(crate) feed: Feed,
    /// Another number after each change of what a tab shows.
    revision: u64,
    follow: Option<saman::Task<()>>,
    /// The undos that a notice is about.
    noticed: BTreeMap<u64, NoticeId>,
    /// The undos of which the hub knows, or is told, that the user saw the end.
    seen: BTreeSet<u64>,
}

impl Reviews {
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// The tabs that have a review or a card.
    pub(crate) fn tabs(&self) -> Vec<u64> {
        self.open.keys().copied().collect()
    }

    pub(crate) fn has(&self, tab: u64) -> bool {
        self.open.contains_key(&tab)
    }

    /// No tab is known to show until [`App::bind_review`] says it.
    pub(crate) fn hide(&mut self) {
        for v in self.open.values_mut() {
            v.shows = false;
        }
    }

    fn core(&mut self, e: &mut Engine) -> Core {
        if let Some(core) = self.spare.pop() {
            return core;
        }
        Core {
            rows: e.list::<FileRow>(),
            lines: e.list::<TextRow>(),
            page: e.write(tafl::Origin::Model, |w| w.insert(page::blank_page())),
        }
    }
}

/// A stable number for a row: it keeps its object while it is in the list.
fn number(pick: &Pick) -> u64 {
    let mut h = DefaultHasher::new();
    pick.hash(&mut h);
    h.finish()
}

/// What the notice of RUN says, when the user has to know of it: its title and its text. NAME is the agent.
fn notice_of(run: &UndoRun, name: &str) -> Option<(String, String)> {
    let (one, does) = if run.takes_back.is_some() {
        ("Putting files back", "put back")
    } else {
        ("An undo", "undone")
    };
    match run.run {
        RunState::Stopped { done, of, why } => Some((
            format!("{one} stopped at {done} of {of} files"),
            match why {
                StopWhy::You => "You stopped it.",
                StopWhy::Crash => "drgnx ended before it was done.",
                StopWhy::Disk => "The disk is full.",
            }
            .to_owned(),
        )),
        RunState::Done { of, .. } if !run.refused.is_empty() => {
            let n = run.refused.len();
            let were = if n == 1 { "was" } else { "were" };
            let good = (of as usize).saturating_sub(n);
            Some((
                format!("{} {were} not {does}", plural(n, "file")),
                format!("{name}\u{2019}s work: {good} of {of} are {does}."),
            ))
        }
        RunState::Running { .. } | RunState::Done { .. } => None,
    }
}

/// Whether the user can still do something with RUN: it comes back in the card of its choice.
fn goes_on(run: &UndoRun) -> bool {
    match run.run {
        RunState::Running { .. } | RunState::Stopped { .. } => true,
        RunState::Done { .. } => !run.seen && !run.refused.is_empty(),
    }
}

impl App {
    /// Tab TAB of window OS has the page of KEY, in the document NAME: a CARD, or the review of a session.
    pub(crate) fn bind_review(&mut self, (tab, os): (u64, u64), name: &str, card: bool, key: &str) {
        if let Some(v) = self.reviews.open.get_mut(&tab) {
            v.shows = true;
            if v.os != os {
                (v.os, v.select, v.dirty) = (os, true, true);
            }
            return;
        }
        let core = self.reviews.core(&mut self.engine);
        page::install(self.docs.documents(), name, tab, core);
        let (session, of) = if card {
            let of = Choice::of_key(key).unwrap_or((String::new(), Choice::Session));
            (of.0, Of::Card(CardView::new(of.1)))
        } else {
            (key.to_owned(), Of::Review(TabView::default()))
        };
        let mut v = View {
            os,
            core,
            agent: Agent::unknown(session),
            of,
            open: BTreeMap::new(),
            pick: None,
            file: None,
            at: 0,
            text_open: false,
            top: 0,
            busy: false,
            dirty: true,
            select: true,
            shows: true,
            front: false,
            back: None,
            left: None,
            stamp: None,
            changed_at: 0,
            drawn: page::blank_page(),
            rows: Vec::new(),
            lines: Vec::new(),
            own: Vec::new(),
            own_lines: Vec::new(),
            title: String::new(),
        };
        if let Some(Kept::Review(kept)) = self.page_comes(tab) {
            v.come_back(kept);
            let docs = self.docs.documents();
            docs.start_list(os, &page::text(tab), v.top as f32);
        }
        self.reviews.open.insert(tab, v);
    }

    /// Tab TAB is gone, and its page with it. An undo that runs goes on.
    pub(crate) fn unbind_review(&mut self, tab: u64) {
        let Some(mut v) = self.reviews.open.remove(&tab) else {
            return;
        };
        self.write_review(&mut v, Vec::new(), Vec::new());
        let core = v.core;
        self.engine.write(tafl::Origin::Model, |w| {
            core.page.update(w, |m| *m = page::blank_page());
        });
        self.reviews.spare.push(core);
    }

    /// Window OS closes: its pages go.
    pub(crate) fn close_reviews(&mut self, os: u64) {
        let open = self.reviews.open.iter().filter(|(_, v)| v.os == os);
        for tab in open.map(|(tab, _)| *tab).collect::<Vec<_>>() {
            self.unbind_review(tab);
        }
    }

    /// The documents were made again: each page is installed in the new ones.
    pub(crate) fn reviews_again(&mut self, name: impl Fn(u64) -> String) {
        for (tab, v) in &mut self.reviews.open {
            page::install(self.docs.documents(), &name(*tab), *tab, v.core);
            (v.select, v.dirty) = (true, true);
        }
    }

    /// The review in tab TAB says where its text stands now, for what it keeps.
    pub(crate) fn look_at_review(&mut self, tab: u64) {
        let Some(v) = self.reviews.open.get_mut(&tab) else {
            return;
        };
        let docs = self.docs.docs();
        if let Some(row) = docs.list_top(&mut self.engine, v.os, &page::text(tab)) {
            v.top = row as u32;
        }
    }

    /// What the review in tab TAB keeps ([`App::look_at_review`] comes before it).
    pub(crate) fn review_kept(&self, tab: u64) -> Option<Kept> {
        self.reviews.open.get(&tab).map(View::kept)
    }

    /// The number of what the reviews show on the screen of window OS.
    pub(crate) fn review_seen(&self, os: u64) -> u64 {
        self.windows.get(&os).map_or(0, |w| w.review_seen)
    }

    /// The bus says which sessions and undos changed. It is followed from the first agent on.
    fn follow_reviews(&mut self) {
        if self.reviews.follow.is_some() {
            return;
        }
        let Some(link) = self.link.clone() else {
            return;
        };
        let back = self.back_here();
        let pool = link.pool().clone();
        let task = pool.spawn("app:review-follow", async move {
            let mut changes = link.hub().follow(&["edits"]);
            while let Some(d) = changes.recv().await {
                match d {
                    Delivery::Change(c) => {
                        if let straumr::Delta::Edits {
                            sessions,
                            operations,
                        } = c.delta
                        {
                            let undos = operations.iter().filter_map(|o| o.parse().ok());
                            let undos: BTreeSet<u64> = undos.collect();
                            back.run(move |app| app.reviews.feed.changed(&sessions, &undos));
                        }
                    }
                    Delivery::Resync(_) => back.run(|app| app.reviews.feed.all()),
                }
            }
        });
        self.reviews.follow = Some(task);
    }

    /// The hub is asked for what the views show and nobody knows yet.
    fn ask_reviews(&mut self) {
        let link = self.link.clone();
        let connection = link.as_ref().and_then(|l| l.connection());
        let asks = self.reviews.feed.next(connection);
        let Some(link) = link else {
            return;
        };
        for (number, want) in asks {
            let back = self.back_here();
            let link = link.clone();
            let pool = link.pool().clone();
            pool.spawn("app:review-read", async move {
                let (method, params) = want.call();
                let call = link
                    .hub()
                    .call::<_, serde_json::Value>(method, &params, DEADLINE);
                let answer = match call.await {
                    Ok(value) => want.answer(value),
                    Err(e) => Err(e.to_string()),
                };
                back.run(move |app| {
                    let at = app.agents_now();
                    if app.reviews.feed.answered(&want, number, answer, at) {
                        app.all_dirty();
                    }
                });
            })
            .detach("a read of a review ends with the hub's answer");
        }
    }

    /// The files with a text here that is not saved, from FOLDER.
    fn unsaved_in(&mut self, folder: &Path) -> BTreeSet<String> {
        let texts = self.unsaved_texts();
        let rel = texts.iter().filter_map(|p| p.strip_prefix(folder).ok());
        rel.filter_map(|p| p.to_str().map(str::to_owned)).collect()
    }

    /// Each review and each card shows what is so now, and the hub is asked for the rest; whether one of them changed.
    pub(crate) fn sync_reviews(&mut self) -> bool {
        let agents = self.want_of_chats();
        if !agents && self.reviews.open.is_empty() {
            return false;
        }
        self.follow_reviews();
        self.reviews.feed.want(&Want::Runs);
        let mut changed = false;
        let mut titles = Vec::new();
        for tab in self.reviews.tabs() {
            let Some(mut v) = self.reviews.open.remove(&tab) else {
                continue;
            };
            let os = v.os;
            v.front = self.current_tab(os) == Some(TabId(tab));
            // the tab with the keys is the one that its window works in
            let moves = !v.front && self.has_review_keys(os, tab);
            v.front |= moves;
            changed |= moves | self.sync_review(tab, &mut v);
            let title = v.title_now();
            if title != v.title {
                v.title.clone_from(&title);
                let icon = match v.of {
                    Of::Review(_) => "git-branch",
                    Of::Card(_) => "rotate-ccw",
                };
                titles.push((os, tab, title, icon));
            }
            self.reviews.open.insert(tab, v);
            if moves {
                self.work_in_tab(os, TabId(tab));
            }
        }
        for (os, tab, title, icon) in titles {
            let fields = TabFields {
                title: Some(title),
                icon: Some(icon.to_owned()),
                ..TabFields::default()
            };
            let named = self.intent(os, |d, _| d.update_tab(TabId(tab), fields).map(|_| ()));
            if let Err(why) = named {
                tracing::debug!("the tab of a review has no name: {why}");
            }
        }
        self.say_undos();
        self.ask_reviews();
        changed
    }

    /// The undo that the card C of SESSION goes on with: one of its choice that runs or stopped, or whose end the user
    /// did not see.
    fn undo_of(&self, c: &CardView, session: &str, left: Option<u64>) -> Option<u64> {
        let runs = self.reviews.feed.peek(&Want::Runs);
        let runs = &runs.runs()?.runs;
        let mut mine = runs.iter().rev().filter(|r| {
            r.session == session
                && Choice::of(&r.choice) == c.choice
                && Some(r.operation) != left
                && !self.reviews.seen.contains(&r.operation)
        });
        mine.find(|r| goes_on(r)).map(|r| r.operation)
    }

    fn sync_review(&mut self, tab: u64, v: &mut View) -> bool {
        let (os, group) = (v.os, page::files(tab));
        if let Some(row) = self.agent_row(v.session()) {
            v.agent = Agent::of(row);
        }
        if !v.select {
            let docs = self.docs.docs();
            let on = docs.selected_item(&mut self.engine, os, &group);
            if let Some(pick) = on.and_then(|o| v.pick_of(o))
                && v.pick.as_ref() != Some(&pick)
            {
                v.choose(pick);
            }
        }
        let away = self.agents_away();
        let unsaved = self.unsaved_in(&v.agent.folder);
        let session = v.session().to_owned();
        if let Of::Card(c) = &mut v.of
            && c.run.is_none()
        {
            c.run = self.undo_of(c, &session, v.left);
            v.dirty |= c.run.is_some();
        }
        let shows = v.shows;
        let feed = &mut self.reviews.feed;
        let mut look = |want: Want| feed.look(&want, shows);
        // the first two answers, and what goes with them
        let (main, more, run) = match &mut v.of {
            Of::Review(_) => (look(Want::Files(session.clone())), Got::default(), None),
            Of::Card(c) => {
                let main = look(Want::Card(session.clone(), c.choice));
                let turns = look(Want::Turns(session.clone()));
                let run = c.run.map(|op| look(Want::Run(op)));
                // a take-back that runs changes the files under the card: they count as seen when it ends
                let puts_back = run.as_ref().is_some_and(|got| {
                    got.run().is_none_or(|r| {
                        r.takes_back.is_some() && !matches!(r.run, RunState::Done { .. })
                    })
                });
                if let Some(card) = main.card().filter(|_| !puts_back) {
                    c.takes(card);
                }
                (main, turns, run)
            }
        };
        let text = self.text_of(v, &main);
        let revisions = |text: &Got| {
            let run = run.as_ref().map_or(0, |r| r.revision);
            [main.revision, more.revision, run, text.revision]
        };
        let stamp = Stamp {
            agent: v.agent.clone(),
            revisions: revisions(&text),
            away,
            unsaved,
        };
        if !v.dirty && v.stamp.as_ref() == Some(&stamp) {
            return false;
        }
        let mut shown = self.shown_of(v, (&main, &text), (run.as_ref(), &more), &stamp);
        if main.answer.is_none() && shown.rows.is_empty() {
            // nobody knows the files yet: what the user selected before waits for them
            (shown.picked, shown.file) = (v.pick.clone(), v.file.clone());
        }
        // another file has another text: its lines are asked for at once
        let (had, mut stamp) = (v.file.clone(), stamp);
        if shown.file != had {
            v.file.clone_from(&shown.file);
            // the list has to show it
            v.select |= v.pick != shown.picked;
            v.pick.clone_from(&shown.picked);
            let text = self.text_of(v, &main);
            stamp.revisions = revisions(&text);
            shown = self.shown_of(v, (&main, &text), (run.as_ref(), &more), &stamp);
        }
        (v.dirty, v.stamp) = (false, Some(stamp));
        self.show_review(tab, v, shown, had)
    }

    /// The text of the file of V, whose list is FILES. The hub is not asked for a private file.
    fn text_of(&mut self, v: &View, files: &Got) -> Got {
        let (Of::Review(t), Some(path)) = (&v.of, &v.file) else {
            return Got::default();
        };
        if !files.files().is_some_and(|f| tab::readable(f, path)) {
            return Got::default();
        }
        let feed = &mut self.reviews.feed;
        let session = v.session().to_owned();
        let text = feed.look(&Want::Text(session.clone(), path.clone()), v.shows);
        let old = files.files().and_then(|f| tab::taken(t, &text, f));
        if let Some(old) = old {
            feed.look(&Want::Text(session, old), v.shows);
        }
        text
    }

    /// What V shows, from the hub's answers.
    fn shown_of(
        &self,
        v: &View,
        (main, text): (&Got, &Got),
        (run, turns): (Option<&Got>, &Got),
        stamp: &Stamp,
    ) -> Shown {
        let keys = |cmd: &str| self.chord_of(cmd).replace("Enter", ENTER);
        self.with_ctx(v, stamp, &keys, |ctx| match &v.of {
            Of::Review(t) => {
                let mut shown = tab::shown(t, main, text, ctx);
                shown.page.ask = Keep(t.asks.as_ref().map(|a| a.question.clone()));
                shown
            }
            Of::Card(c) => card::shown(c, main, run.and_then(Got::run), turns, ctx),
        })
    }

    /// F has what a page of V is made from.
    fn with_ctx<T>(
        &self,
        v: &View,
        stamp: &Stamp,
        keys: &dyn Fn(&str) -> String,
        f: impl FnOnce(&Ctx) -> T,
    ) -> T {
        f(&Ctx {
            agent: &v.agent,
            open: &v.open,
            pick: v.pick.as_ref(),
            last: v.file.as_deref(),
            at: v.at,
            unsaved: &stamp.unsaved,
            away: stamp.away,
            busy: v.busy,
            keys,
            tab: self.fixed.tab_size as usize,
        })
    }

    /// The models of V say SHOWN; whether something is another one. HAD is the file whose text showed before.
    fn show_review(&mut self, tab: u64, v: &mut View, shown: Shown, had: Option<String>) -> bool {
        let (os, group) = (v.os, page::files(tab));
        let Shown {
            mut page,
            rows,
            picked,
            file,
            lines,
        } = shown;
        page.text_open = v.text_open;
        let asks = page.ask.0.is_some();
        let asked = v.drawn.ask.0.is_some();
        let mut changed = false;
        if v.pick != picked {
            v.pick = picked;
            v.select = true;
        }
        v.file = file;
        if rows != v.rows || lines != v.lines {
            self.write_review(v, rows, lines);
            changed = true;
        }
        if had != v.file {
            // the text of another file starts at its first line
            let docs = self.docs.documents();
            docs.forget_selection(&page::text(tab));
            docs.start_list(os, &page::text(tab), 0.0);
        }
        let mut files = v.rows.iter().filter(|(p, _)| matches!(p, Pick::File(_)));
        let at = files.position(|(p, _)| Some(p) == v.pick.as_ref());
        v.at = at.unwrap_or(v.at);
        if std::mem::take(&mut v.select)
            && let Some(o) = v.picked()
        {
            let docs = self.docs.documents();
            docs.select_in_group(os, &group, o.key());
            docs.reveal_selection(&mut self.engine, os, &group);
        }
        if page != v.drawn {
            v.drawn = page.clone();
            let obj = v.core.page;
            self.engine
                .write(tafl::Origin::Model, |w| obj.update(w, |m| *m = page));
            changed = true;
        }
        if changed {
            self.reviews.revision += 1;
            v.changed_at = self.reviews.revision;
        }
        // a question came or went by itself: its safe button has the keys, or the page has them again
        // and only when the keys are free for it: a question that comes with an answer of the hub takes none from a file
        if asks != asked && v.front && self.keys_free(os, self.in_review(os, tab)) {
            self.review_home(os, tab, v);
        }
        changed
    }

    fn write_review(&mut self, v: &mut View, rows: Vec<(Pick, FileRow)>, lines: Vec<Row>) {
        let reviews = &mut self.reviews;
        let models = rows.iter().map(|(p, r)| (number(p), r.clone()));
        write_list(
            &mut self.engine,
            v.core.rows,
            &mut v.own,
            &mut reviews.spare_rows,
            models.collect(),
            page::blank_row,
        );
        let models = lines.iter().map(|(look, _)| TextRow {
            look: Keep(look.clone()),
        });
        write_list(
            &mut self.engine,
            v.core.lines,
            &mut v.own_lines,
            &mut reviews.spare_lines,
            numbered(models),
            page::blank_line,
        );
        (v.rows, v.lines) = (rows, lines);
    }

    /// One notice for each undo that stopped or refused files while no window shows its card. When a card shows it, the
    /// hub knows that the user saw it, and it goes in every window.
    fn say_undos(&mut self) {
        let runs = self.reviews.feed.peek(&Want::Runs);
        let Some(runs) = runs.runs() else {
            return;
        };
        let views = self.reviews.open.values().filter(|v| v.shows);
        let shown: BTreeSet<u64> = views.filter_map(View::run).collect();
        let mut wants = BTreeMap::new();
        for run in runs.runs.iter().filter(|r| !r.seen) {
            let Some(name) = self.agent_row(&run.session).map(|r| r.name.clone()) else {
                continue;
            };
            if let Some(says) = notice_of(run, &name) {
                wants.insert(run.operation, says);
            }
        }
        for op in wants.keys().copied().collect::<Vec<_>>() {
            if shown.contains(&op) {
                wants.remove(&op);
                self.saw_undo(op);
            }
        }
        wants.retain(|op, _| !self.reviews.seen.contains(op));
        let key = |op: u64| Some(DedupTag(format!("undo:{op}")));
        let gone = |op: &u64| !wants.contains_key(op);
        let over: Vec<u64> = self.reviews.noticed.keys().copied().filter(gone).collect();
        for op in over {
            self.reviews.noticed.remove(&op);
            self.notices.post(Notice {
                source: "agents".into(),
                clear: true,
                key: key(op),
                ..Notice::default()
            });
        }
        for (op, (title, text)) in wants {
            if self.reviews.noticed.contains_key(&op) {
                continue;
            }
            let id = self.notices.post(Notice {
                source: "agents".into(),
                level: Level::Warning,
                life: Life::Condition,
                title,
                text,
                actions: vec![Action {
                    id: format!("{SHOW}{op}"),
                    label: "Show it".to_owned(),
                }],
                key: key(op),
                ..Notice::default()
            });
            self.reviews.noticed.insert(op, id);
        }
    }

    /// The user took the notice ID away: when it was of an undo, they know of it.
    pub(crate) fn undo_notice_gone(&mut self, id: NoticeId) {
        let mut all = self.reviews.noticed.iter();
        if let Some(op) = all.find(|(_, n)| **n == id).map(|(op, _)| *op) {
            self.saw_undo(op);
        }
    }

    /// The hub is told one time that the user saw the end of the undo OP.
    fn saw_undo(&mut self, op: u64) {
        let link = self.link.clone().filter(|l| l.connection().is_some());
        let Some(link) = link else {
            return;
        };
        if !self.reviews.seen.insert(op) {
            return;
        }
        let back = self.back_here();
        let pool = link.pool().clone();
        pool.spawn("app:undo-seen", async move {
            let params = serde_json::json!({ "operation": op });
            let call = link.hub().call::<_, bool>("undo/seen", &params, DEADLINE);
            if let Err(e) = call.await {
                tracing::debug!("the hub does not know that an undo was seen: {e}");
                back.run(move |app| {
                    app.reviews.seen.remove(&op);
                });
            }
        })
        .detach("a word to the hub ends with its answer");
    }

    /// The answer ANSWER of the hub to an act says what WANT is now.
    fn review_put(&mut self, want: Want, answer: Answer) {
        let at = self.agents_now();
        self.reviews.feed.put(want, answer, at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::methods::review::{FileRefusal, NoUndo, UndoChoice};

    fn run(state: RunState, refused: usize) -> UndoRun {
        UndoRun {
            operation: 7,
            session: "s".to_owned(),
            choice: UndoChoice::Session,
            files: Vec::new(),
            run: state,
            refused: (0..refused)
                .map(|n| FileRefusal {
                    path: format!("{n}.rs"),
                    refused: NoUndo::Changed,
                })
                .collect(),
            seen: false,
            takes_back: None,
        }
    }

    #[test]
    fn a_notice_says_where_an_undo_stopped_and_how_many_files_it_left() {
        let stopped = RunState::Stopped {
            done: 18,
            of: 30,
            why: StopWhy::Crash,
        };
        assert_eq!(
            notice_of(&run(stopped, 0), "Claude"),
            Some((
                "An undo stopped at 18 of 30 files".to_owned(),
                "drgnx ended before it was done.".to_owned()
            ))
        );
        let done = RunState::Done { done: 279, of: 279 };
        assert_eq!(
            notice_of(&run(done, 3), "Claude"),
            Some((
                "3 files were not undone".to_owned(),
                "Claude\u{2019}s work: 276 of 279 are undone.".to_owned()
            ))
        );
        assert_eq!(notice_of(&run(done, 0), "Claude"), None);
        let runs = RunState::Running { done: 1, of: 2 };
        assert_eq!(notice_of(&run(runs, 0), "Claude"), None);
    }
}
