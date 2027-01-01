//! The Agents panel (docs/develop/agents-panel.md, docs/guide/agents-panel.md): the agents of the open project, what each
//! one does and waits for, their questions, and what the user can do with them.
//!
//! One copy of the hub's rows ([`feed`]) is for all windows. Each window has its own view over it ([`view`]): which agent is
//! selected, which groups are open. The words of a row are in [`rows`], its layout in [`list`] and [`ask`], and the
//! commands and the keys in [`act`]. The window's thread waits for nothing: a task of the link's pool asks the hub and
//! tells what came ([`Told`]).
//!
//! A conversation is in [`chat`]: one for each place that shows it, the panel of a window or a tab. The part of it that is
//! here is in [`talks`], its lines are made in [`steps`] with the words of [`words`], and drawn by [`talk`]. What the user
//! writes is in [`drafts`].
//!
//! In place of the list the panel can show the form that starts an agent ([`start`]), and the conversations that ended
//! ([`earlier`]).

mod act;
mod again;
mod ask;
mod chat;
mod drafts;
mod earlier;
mod feed;
pub(crate) mod list;
mod outside;
mod pointed;
mod rows;
mod select;
mod start;
mod steps;
mod talk;
mod talks;
mod view;
mod words;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use erindi::Delivery;
use runstav::methods::agent_rows::{
    AgentRow, Conversations, Deleted, Profiles, RowLife, RowRequest, Rows,
};
use runstav::methods::agents::Started;
use runstav::methods::past::PastHits;
use serde_json::{Value, json};
use tidindi::{Action, DedupTag, Level, Life, Notice};

use crate::explorer::DEADLINE;
use crate::frame::App;
use crate::link::{Link, Msg};
use chat::Place;
use feed::{Ask, Feed, Taken};

pub(crate) use act::Press;
pub(crate) use chat::{Made, MadeInside, WORKS, follow as follow_talks, last_turn};
pub(crate) use rows::{clock, made};
pub(crate) use start::Chooses;
pub(crate) use view::{numbered, write_list};

/// A question of an agent: its session, and the id of the request as the hub wrote it (JSON).
pub(crate) type AskKey = (String, String);

/// The question ASK of ROW.
fn key_of(row: &AgentRow, ask: &RowRequest) -> AskKey {
    (row.id.clone(), json!(ask.id).to_string())
}

/// The colour of the agent NUMBER of the program with the sign SIGN, in every place that shows it. Each known program starts
/// at a colour of its own, so the first Claude and the first Codex are never the same.
pub(crate) fn identity(sign: &str, number: u32) -> mot::Token {
    use mot::Token as T;
    const COLOURS: [mot::Token; 6] = [T::A1, T::A2, T::A3, T::A4, T::A5, T::A6];
    let first = match sign {
        "A" => 0,
        "C" => 1,
        "O" => 2,
        "X" => 3,
        "K" => 5,
        _ => 4,
    };
    COLOURS[(first + number.max(1) as usize - 1) % COLOURS.len()]
}

/// The letters in the disc of the agent NUMBER of the program with the sign SIGN: the first one has the sign alone, each
/// other one its number too. So two agents of one colour are never the same.
pub(crate) fn mark(sign: &str, number: u32) -> String {
    match number {
        0 | 1 => sign.to_owned(),
        n => format!("{sign}{n}"),
    }
}

/// What the tasks of the panel tell the UI thread.
#[derive(Clone, Debug, PartialEq)]
pub struct Told(Got);

#[derive(Clone, Debug, PartialEq)]
enum Got {
    /// The bus says that these agents changed.
    Changed(BTreeSet<String>),
    /// The bus cannot say what changed.
    Resync,
    /// The answer to the question of this number.
    Rows {
        number: u64,
        answer: Result<Rows, String>,
    },
    /// The hub did what the command ID of window OS asked, or did not.
    Did {
        os: u64,
        id: &'static str,
        undo: Undo,
        result: Arc<villa::Result<Value>>,
    },
    /// What runs with the chat of SESSION, which window OS wants to end.
    Runs {
        os: u64,
        session: String,
        result: Arc<villa::Result<Vec<runstav::methods::agents::BackgroundItem>>>,
    },
    /// The time that a row shows is another one now: the wait of this number.
    Minute(u64),
    /// The answer to the question NUMBER of the conversation in PLACE, whose view was HOLDER then.
    Talk {
        place: Place,
        holder: String,
        number: u64,
        answer: Result<talks::Page, String>,
    },
    /// A conversation went on.
    News(Box<talks::News>),
    /// What is inside a block that the user opened.
    Inside {
        place: Place,
        holder: String,
        block: u64,
        within: steps::Within,
    },
    /// The model and the context of the agent in PLACE.
    Info {
        place: Place,
        holder: String,
        info: chat::Info,
    },
    /// What the card of the question KEY in window OS can give for more than once.
    Card {
        os: u64,
        key: AskKey,
        result: Arc<villa::Result<runstav::methods::agents::RuleCard>>,
    },
    /// What became of the message REQUEST.
    Sent {
        os: u64,
        session: String,
        request: String,
        result: Arc<villa::Result<Value>>,
    },
    /// A message that waited was taken back; with TEXT, into the field.
    Unqueued {
        os: u64,
        session: String,
        text: Option<String>,
        result: Arc<villa::Result<Value>>,
    },
    /// What the hub says of the file PATH that a message names.
    Mention {
        os: u64,
        place: Place,
        path: PathBuf,
        word: Option<runstav::methods::files::Privacy>,
    },
    /// The agents that can start, as the answer to the question of this number.
    Profiles {
        number: u64,
        answer: Result<Profiles, String>,
    },
    /// What became of the start REQUEST in the project at ROOT.
    Started {
        root: PathBuf,
        request: String,
        result: Arc<villa::Result<Started>>,
    },
    /// The conversations that drgnx saved, for the page of window OS.
    Kept {
        os: u64,
        number: u64,
        answer: Result<Conversations, String>,
    },
    /// Those of the other programs, for the search that OF says; and whether it is the next page of it.
    Hits {
        os: u64,
        number: u64,
        of: (String, bool),
        answer: Result<PastHits, String>,
    },
    /// An earlier conversation goes on, in this session. FOLDER: it is of another project; SHOWS: the panel opens it.
    GoesOn {
        os: u64,
        folder: Option<String>,
        shows: bool,
        result: Arc<villa::Result<earlier::Went>>,
    },
    /// Conversations were deleted, or not.
    Deleted {
        os: u64,
        what: earlier::Delete,
        result: Arc<villa::Result<Deleted>>,
    },
}

/// What was shown as done before the hub said so, and is not so when the hub refuses it.
#[derive(Clone, Debug, PartialEq)]
enum Undo {
    Nothing,
    Answer(AskKey),
    /// The card of the budget, and the bits of its limit.
    Raise(u64, u64),
}

/// The state of the panel in all windows. The UI thread is its one writer.
#[derive(Default)]
pub(crate) struct Team {
    /// The rows of the agents of each open project, by its folder. A window reads the one of its project
    /// ([`App::feed_at`]); an agent is found by its session in all of them.
    feeds: BTreeMap<PathBuf, Feed>,
    /// Follows the bus store `agents` while there is a feed.
    watch: Option<saman::Task<()>>,
    views: BTreeMap<u64, view::View>,
    spare: view::Spare,
    chats: chat::Chats,
    drafts: drafts::Drafts,
    starts: start::Starts,
    shelves: earlier::Shelves,
    /// The session that a window started or went on with: its conversation opens there when its agent is in the list.
    expect: BTreeMap<u64, String>,
    /// The last number of a question to the hub, or of a wait.
    last: u64,
    /// The answers that were given here and the hub's rows do not say yet, and the line that says each.
    sent: BTreeMap<AskKey, &'static str>,
    /// How the last question of a session went, with the number of its turn.
    gone: BTreeMap<String, (u64, String)>,
    /// The limits that were raised here and the hub's rows do not say yet: the card and the bits of the limit.
    raised: BTreeSet<(u64, u64)>,
    /// Another number after each change of what stands above.
    revision: u64,
    /// Another number after each minute that a row shows.
    tick: u64,
    /// The wait for the next such minute: when it is (seconds since the epoch), its number, and its task.
    minute: Option<(f64, u64, saman::Task<()>)>,
    /// When the hub went away.
    lost: Option<f64>,
    /// A picture's own: the hub is away, and the time that it is.
    away: bool,
    clock: Option<f64>,
    /// The key that runs now ([`App::agents_pressed`]).
    press: Option<act::Press>,
    /// What needs the user, by session and question; what they were told of; and the rows that it is from, with whether the
    /// hub was away.
    need: BTreeMap<AskKey, String>,
    told: BTreeSet<AskKey>,
    counted: Option<(u64, bool)>,
    noticed: bool,
    /// How many agents have not ended, as the title rows say it.
    running: u64,
    /// A window went to another project for an agent that needs the user: it is selected when the rows are here.
    hurry: Option<Hurry>,
}

/// The window that went for an agent of another project: the open that it asked, and the project that this opened.
struct Hurry {
    os: u64,
    look: u64,
    root: Option<PathBuf>,
}

/// The start of the id of a notice's button that shows the agent whose session follows.
pub(crate) const SHOW_AGENT: &str = "agent.show:";

/// The key of the one notice that says that agents need the user.
const NEED: &str = "agents:need";
/// The key of the notice that the agents were not read.
const LIST: &str = "agents:list";

/// Follows the bus store `agents`. The first delivery of a store that nobody followed yet is a resync, so nothing that
/// changed before it is lost.
fn follow(link: &Link) -> saman::Task<()> {
    let link = link.clone();
    let pool = link.pool().clone();
    pool.spawn("app:agents-follow", async move {
        let store = runstav::methods::agent_rows::STORE;
        let mut changes = link.hub().follow(&[store]);
        while let Some(d) = changes.recv().await {
            let got = match d {
                Delivery::Change(c) => match c.delta {
                    straumr::Delta::Agents { ids } => Got::Changed(ids),
                    _ => continue,
                },
                Delivery::Resync(_) => Got::Resync,
            };
            link.tell(Msg::Agents(Box::new(Told(got))));
        }
    })
}

impl App {
    /// The agents of the open projects are followed; those of a project that no window holds are not any more. CHANGED
    /// are the windows that show another project now: their conversations, start forms and pages of earlier
    /// conversations let go of what was of the one before. Those of the other windows stay as they are.
    pub(crate) fn open_agents(&mut self, changed: &[u64]) {
        let held: BTreeSet<PathBuf> = self.open_projects.roots().map(Path::to_path_buf).collect();
        // the drafts of a project that goes: of its agents, and the first message of its start form
        let feeds = self.team.feeds.iter();
        let gone: BTreeSet<String> = feeds
            .filter(|(root, _)| !held.contains(*root))
            .flat_map(|(root, feed)| {
                let new = format!("{}{}", start::NEW, root.display());
                feed.rows().map(|r| r.id.clone()).chain([new])
            })
            .collect();
        self.team.feeds.retain(|root, _| held.contains(root));
        let none_stays = self.team.feeds.is_empty();
        self.close_chats(changed);
        self.close_starts(changed, &held);
        self.close_shelves(changed);
        self.close_drafts((!none_stays).then_some(&gone));
        for os in changed {
            self.team.expect.remove(os);
        }
        if none_stays {
            self.team.sent.clear();
            self.team.gone.clear();
            self.team.raised.clear();
            self.team.told.clear();
        }
        self.team.counted = None;
        self.team.revision += 1;
        let Some(link) = self.link.clone() else {
            self.team.watch = None;
            return;
        };
        let connection = link.connection_of_a_call();
        for root in held {
            let feed = self.team.feeds.entry(root.clone());
            feed.or_insert_with(|| Feed::new(root, connection));
        }
        if self.team.feeds.is_empty() {
            self.team.watch = None;
            return;
        }
        if self.team.watch.is_none() {
            self.team.watch = Some(follow(&link));
        }
        self.ask_agents();
    }

    /// The agents of the project of window OS.
    pub(super) fn feed_at(&self, os: u64) -> Option<&Feed> {
        self.team.feeds.get(self.root_at(os)?)
    }

    /// The hub's id of the project at ROOT, once the rows of its agents came.
    pub(crate) fn agents_project(&self, root: &std::path::Path) -> Option<String> {
        self.team.feeds.get(root)?.project().map(str::to_owned)
    }

    /// Whether the hub's id of some open project is known.
    pub(crate) fn agents_any_project(&self) -> bool {
        self.team.feeds.values().any(|f| f.project().is_some())
    }

    /// The sessions of the agents of the open projects that wait for the user.
    pub(crate) fn agents_asking(&self) -> BTreeSet<String> {
        let rows = self.team.rows().filter(|r| r.needs_you);
        rows.map(|r| r.id.clone()).collect()
    }

    /// The folder of the project whose agents the panel of window OS shows.
    pub(crate) fn agents_folder(&self, os: u64) -> Option<String> {
        Some(self.feed_at(os)?.root().display().to_string())
    }

    /// ROWS are the agents of the project at ROOT at the time NOW, and the hub is AWAY or not: a picture's own
    /// (`drgnx scene`), with no hub.
    pub(crate) fn hold_made_agents(&mut self, root: PathBuf, rows: Rows, now: f64, away: bool) {
        let before = self.team.questions();
        let mut feed = Feed::new(root.clone(), 0);
        if let Some(ask) = feed.next(&mut self.team.last) {
            feed.answered(ask.number, &Ok(rows));
        }
        let team = &mut self.team;
        team.feeds = BTreeMap::from([(root, feed)]);
        (team.clock, team.away) = (Some(now), away);
        team.lost = away.then_some(now);
        // another feed can have the revision of the one before it
        team.counted = None;
        team.settle(&before);
        team.revision += 1;
        self.sync_agents();
    }

    /// The agent SESSION is selected in window OS, for a picture.
    pub(crate) fn pick_made_agent(&mut self, os: u64, session: &str) {
        if let Some(v) = self.team.views.get_mut(&os) {
            v.choose(view::Pick::Agent(session.to_owned()));
        }
        self.sync_agents();
    }

    /// The hub's link changed: on another connection all rows are read again.
    pub(crate) fn agents_hub(&mut self) -> bool {
        let away = self.agents_away();
        if away && self.team.lost.is_none() {
            self.team.lost = Some(self.agents_now());
        } else if !away {
            self.team.lost = None;
        }
        let now = self.link.as_ref().and_then(Link::connection);
        if let Some(now) = now {
            for feed in self.team.feeds.values_mut() {
                feed.connected(now);
            }
        }
        if now.is_some() {
            self.send_unsure();
            self.start_unsure();
        }
        self.ask_agents();
        self.sync_agents().redraws()
    }

    /// The hub is asked for the rows that the feed wants, when it answers and no question is on its way.
    fn ask_agents(&mut self) {
        let Some(link) = self.link.as_ref().filter(|l| l.connection().is_some()) else {
            return;
        };
        let team = &mut self.team;
        for feed in team.feeds.values_mut() {
            let Some(Ask { number, ids }) = feed.next(&mut team.last) else {
                continue;
            };
            let mut params = json!({ "project": feed.root().to_string_lossy() });
            if let Some(ids) = ids {
                params["ids"] = json!(ids);
            }
            let call = link.hub().call::<_, Rows>("agents/rows", &params, DEADLINE);
            let link = link.clone();
            let pool = link.pool().clone();
            pool.spawn("app:agents-rows", async move {
                let answer = call.await.map_err(|e| e.to_string());
                link.tell(Msg::Agents(Box::new(Told(Got::Rows { number, answer }))));
            })
            .detach("a read of the agents ends with the hub's answer");
        }
    }

    /// What a task of the panel told; whether something that shows changed.
    pub(crate) fn agents_told(&mut self, b: &saman::Blocking, told: &Told) -> bool {
        match &told.0 {
            Got::Changed(ids) => {
                for feed in self.team.feeds.values_mut() {
                    feed.changed(ids.clone());
                }
                self.shelves_changed();
                self.ask_agents();
                false
            }
            Got::Resync => {
                for feed in self.team.feeds.values_mut() {
                    feed.all();
                }
                self.shelves_changed();
                self.ask_agents();
                false
            }
            Got::Rows { number, answer } => {
                let before = self.team.questions();
                // the feed that asked takes it; the others say nothing
                let mut feeds = self.team.feeds.values_mut();
                let taken = feeds.find_map(|f| match f.answered(*number, answer) {
                    Taken::Nothing => None,
                    taken => Some(taken),
                });
                match taken.unwrap_or(Taken::Nothing) {
                    Taken::Nothing => {}
                    Taken::Rows => {
                        self.team.settle(&before);
                        self.say_agents_read(None);
                        self.agents_hurry();
                        self.agents_expected();
                    }
                    Taken::Failed(why) => self.say_agents_read(Some(&why)),
                }
                self.ask_agents();
                self.sync_agents().redraws()
            }
            Got::Did {
                os,
                id,
                undo,
                result,
            } => {
                match result.as_ref() {
                    Err(e) => self.agents_refused(*os, id, undo, e),
                    // a new rule of the project is named, with a button that takes it back
                    Ok(value) if *id == "agent.again-yes" => {
                        if let Ok(list) = serde_json::from_value::<runstav::methods::agents::RuleList>(
                            value.clone(),
                        ) {
                            self.rules_added(&list);
                        }
                    }
                    Ok(_) => {}
                }
                self.sync_agents().redraws()
            }
            Got::Runs {
                os,
                session,
                result,
            } => {
                match result.as_ref() {
                    Ok(items) => self.ask_before_end(*os, session, items),
                    Err(e) => {
                        self.command_failed_in(*os, "agent.end", e);
                    }
                }
                self.sync_agents().redraws()
            }
            Got::Card { os, key, result } => {
                self.card_told(*os, key, result);
                self.sync_agents().redraws()
            }
            Got::Minute(number) => {
                if self.team.minute.take_if(|m| m.1 == *number).is_none() {
                    return false;
                }
                self.team.tick += 1;
                self.sync_agents().redraws()
            }
            told => {
                self.talk_told(b, told);
                self.sync_agents().redraws()
            }
        }
    }

    /// What a task of a conversation told.
    fn talk_told(&mut self, b: &saman::Blocking, told: &Got) {
        match told {
            Got::Talk {
                place,
                holder,
                number,
                answer,
            } => self.chat_told(*place, holder, |c| c.takes(*number, answer)),
            Got::News(news) => self.chats_news(news),
            Got::Inside {
                place,
                holder,
                block,
                within,
            } => self.chat_told(*place, holder, |c| c.takes_inside(*block, within)),
            Got::Info {
                place,
                holder,
                info,
            } => self.chat_told(*place, holder, |c| c.takes_info(info)),
            Got::Sent {
                os,
                session,
                request,
                result,
            } => self.draft_sent(b, (*os, session, request), result),
            Got::Unqueued {
                os,
                session,
                text,
                result,
            } => match (result.as_ref(), text) {
                // another one was first, or its turn came: it is not in the queue any more
                (Ok(Value::Bool(false)), _) | (Ok(_), None) => {}
                (Ok(_), Some(text)) => self.draft_takes(b, session, text),
                (Err(e), _) => {
                    self.command_failed_in(*os, "agent.queue-drop", e);
                }
            },
            Got::Mention {
                os,
                place,
                path,
                word,
            } => self.mention_told(b, (*os, *place), path, *word),
            Got::Profiles { number, answer } => self.profiles_told(*number, answer),
            Got::Started {
                root,
                request,
                result,
            } => self.start_told(b, (root, request), result),
            Got::Kept { os, number, answer } => self.shelf_told(*os, *number, answer),
            Got::Hits {
                os,
                number,
                of,
                answer,
            } => self.hits_told(*os, *number, of, answer),
            Got::GoesOn {
                os,
                folder,
                shows,
                result,
            } => self.goes_on(*os, folder.as_deref(), *shows, result),
            Got::Deleted { os, what, result } => self.talks_deleted(*os, what, result),
            Got::Changed(_)
            | Got::Resync
            | Got::Rows { .. }
            | Got::Did { .. }
            | Got::Runs { .. }
            | Got::Card { .. }
            | Got::Minute(_) => {}
        }
    }

    /// The user knows that the agents were not read, and WHY; none: they were.
    fn say_agents_read(&mut self, why: Option<&str>) {
        self.notices.post(Notice {
            source: "agents".into(),
            level: Level::Warning,
            life: Life::Condition,
            title: "The agents were not read".to_owned(),
            text: why.unwrap_or_default().to_owned(),
            clear: why.is_none(),
            key: Some(DedupTag(LIST.to_owned())),
            ..Notice::default()
        });
    }

    /// How many agents need the user goes to the title row and the status bar, and one notice says it when no window shows
    /// the panel. While the hub is away nobody knows the number, so there is none. Whether the number changed.
    fn agents_need(&mut self) -> bool {
        let away = self.agents_away();
        let now = (!self.team.feeds.is_empty()).then(|| (self.team.revisions(), away));
        let mut changed = false;
        if self.team.counted != now {
            self.team.counted = now;
            self.team.need = self.team.who_needs();
            let who: BTreeSet<&String> = self.team.need.keys().map(|k| &k.0).collect();
            let n = if away { 0 } else { who.len() as u64 };
            changed = self.set_agents_attention(n);
            let running = if away { 0 } else { self.team.live() };
            if std::mem::replace(&mut self.team.running, running) != running {
                self.sync_chrome();
                changed = true;
            }
        }
        let shown = self.windows.keys().any(|os| self.agents_shown(*os));
        let team = &mut self.team;
        let new = team.need.keys().any(|k| !team.told.contains(k));
        team.told = team.need.keys().cloned().collect();
        let who: BTreeMap<&String, &String> = team.need.iter().map(|(k, n)| (&k.0, n)).collect();
        let title = match who.values().next() {
            Some(name) if who.len() == 1 => format!("{name} needs you"),
            _ => format!("{} agents need you", who.len()),
        };
        let over = who.is_empty() || shown;
        // it goes when it is over, and comes again only for a new question
        if !(if over { team.noticed } else { new }) {
            return changed;
        }
        team.noticed = !over;
        self.notices.post(Notice {
            source: "agents".into(),
            level: Level::Info,
            life: Life::Condition,
            title,
            text: "It waits for your answer.".to_owned(),
            actions: vec![Action {
                id: "agent.next-needs-you".to_owned(),
                label: "Show".to_owned(),
            }],
            clear: over,
            key: Some(DedupTag(NEED.to_owned())),
            ..Notice::default()
        });
        changed
    }

    /// How many agents of the open project have not ended; 0 while the hub is away, as nobody knows it then.
    pub(crate) fn agents_running(&self) -> u64 {
        self.team.running
    }

    fn set_agents_attention(&mut self, n: u64) -> bool {
        let Some(os) = self.wins.keys().next().copied() else {
            // no window yet: the first one sets it
            self.team.counted = None;
            return false;
        };
        let set = self.intent(os, |d, _| {
            if d.attention().count == n {
                return Ok(false);
            }
            d.set_attention(n, vec![("agent".to_owned(), n)]);
            Ok(true)
        });
        set.unwrap_or(false)
    }

    /// One wait for the next minute at which a time in a visible row changes; none when no row is visible.
    fn agents_minute(&mut self) {
        let now = self.agents_now();
        let sinces = self.agents_sinces();
        let next = sinces.iter().filter_map(|s| rows::next_words(*s, now));
        let next = next.min_by(f64::total_cmp);
        let (Some(wait), Some(link)) = (next, self.link.as_ref()) else {
            self.team.minute = None;
            return;
        };
        let at = now + wait;
        if self
            .team
            .minute
            .as_ref()
            .is_some_and(|m| (m.0 - at).abs() < 0.5)
        {
            return;
        }
        self.team.last += 1;
        let number = self.team.last;
        let link = link.clone();
        let pool = link.pool().clone();
        let task = pool.spawn("app:agents-minute", async move {
            // the time that goes by is what the row says: nothing else tells that a minute is over. It is one wait, for
            // the next change of a visible row
            stund::sleep(std::time::Duration::from_secs_f64(wait + 0.05)).await;
            link.tell(Msg::Agents(Box::new(Told(Got::Minute(number)))));
        });
        self.team.minute = Some((at, number, task));
    }
}

impl Team {
    /// The rows of the agents of all open projects.
    fn rows(&self) -> impl Iterator<Item = &AgentRow> {
        self.feeds.values().flat_map(|f| f.rows())
    }

    /// The row of the agent SESSION, of whichever open project.
    fn row(&self, session: &str) -> Option<&AgentRow> {
        self.feeds.values().find_map(|f| f.row(session))
    }

    /// Whether the rows of every open project were read; false with none.
    fn read(&self) -> bool {
        !self.feeds.is_empty() && self.feeds.values().all(Feed::read)
    }

    /// Another number after each change of the rows of any project.
    fn revisions(&self) -> u64 {
        self.feeds.values().map(Feed::revision).sum()
    }

    /// The questions that each session has now, with the number of its turn.
    fn questions(&self) -> BTreeMap<String, (u64, Vec<AskKey>)> {
        self.rows()
            .map(|r| {
                let keys = r.requests.iter().map(|q| key_of(r, q)).collect();
                (r.id.clone(), (r.turn, keys))
            })
            .collect()
    }

    /// New rows are here, and BEFORE are the questions of the old ones: what was done here and shows in them is not
    /// remembered any more, and a question that went leaves its line until the next question or the next turn.
    fn settle(&mut self, before: &BTreeMap<String, (u64, Vec<AskKey>)>) {
        let now = self.questions();
        for (session, (_, old)) in before {
            let Some((turn, keys)) = now.get(session) else {
                self.gone.remove(session);
                continue;
            };
            for key in old.iter().filter(|k| !keys.contains(k)) {
                let words = self.sent.get(key).copied();
                let words = words.unwrap_or(rows::ENDED).to_owned();
                self.gone.insert(session.clone(), (*turn, words));
            }
        }
        for (session, (turn, keys)) in &now {
            let old = before.get(session).map(|(_, k)| k.as_slice());
            let new = keys.iter().any(|k| !old.unwrap_or_default().contains(k));
            if new || self.gone.get(session).is_some_and(|(t, _)| t != turn) {
                self.gone.remove(session);
            }
        }
        self.sent.retain(|key, _| {
            let row = now.get(&key.0);
            row.is_some_and(|(_, keys)| keys.contains(key))
        });
        let limits: BTreeSet<(u64, u64)> = self
            .rows()
            .filter_map(view::limit_of)
            .map(|l| (l.card, l.limit.to_bits()))
            .collect();
        self.raised.retain(|l| limits.contains(l));
    }

    /// How many agents have not ended.
    fn live(&self) -> u64 {
        let live = self
            .rows()
            .filter(|r| !matches!(r.life, RowLife::Ended { .. }));
        live.count() as u64
    }

    /// The agents that need the user, by session and question, with their names.
    fn who_needs(&self) -> BTreeMap<AskKey, String> {
        let mut out = BTreeMap::new();
        for line in rows::in_order(self.rows()) {
            if line.group != rows::Group::NeedYou {
                continue;
            }
            let row = &line.row;
            for ask in &row.requests {
                out.insert(key_of(row, ask), row.name.clone());
            }
            if row.requests.is_empty() {
                out.insert((row.id.clone(), String::new()), row.name.clone());
            }
        }
        out
    }
}
