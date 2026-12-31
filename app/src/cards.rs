//! The open cards of the hub (docs/guide/cards.md): what waits for the user's answer outside an agent's own question -
//! the right an agent asks for, a task it proposes to close, a change of an outside agent, a runner job. The tab lists
//! them with their answers. The hub is the one writer of a card: an answer goes to `cards/settle`, and the list is read
//! again after each change of the store `records`.

use std::collections::BTreeMap;

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Obj, Pad, Role, Size, Style, Ui};
use runstav::methods::coord::card_answers;
use serde_json::{Value, json};
use smidja::{How, OpenOpts, Ref};
use straumr::Delivery;
use tafl::{AnyObj, List};

use crate::explorer::DEADLINE;
use crate::frame::{App, Changed};
use crate::link::{Link, Msg};
use crate::models::Keep;

/// The kind of the page ([`crate::workbench::declarations`]).
pub(crate) const PAGE: &str = "cards";

/// The cards of one read at most.
const QUERY: &str = "select c.id, c.kind, c.title, c.job, c.task, c.data, c.at, \
     (select e.data from entity e where e.id = c.task) \
     from card c where c.state = 'open' order by c.id desc limit 100";

/// The letters of one value of a card's data at most.
const LETTERS: usize = 2000;

/// The commands of a card's buttons, in the order of its answers: the hub lists eight at most (a browser card with a
/// network of its own).
const BUTTONS: [&str; 8] = [
    "cards.first",
    "cards.second",
    "cards.third",
    "cards.fourth",
    "cards.fifth",
    "cards.sixth",
    "cards.seventh",
    "cards.eighth",
];

/// A time before this one (September 2001) is not the time of a card: it is not known.
const KNOWN: f64 = 1.0e9;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub(crate) struct OpenCard {
    id: u64,
    title: String,
    /// Since when it waits.
    since: String,
    /// What kind of card it is, and its task or job.
    meta: String,
    /// What its data says, in words.
    said: Vec<String>,
    /// The exact calls of its data, as they are.
    code: Vec<String>,
    /// The answers, as the hub takes them, with their words.
    choices: Vec<(String, String)>,
}

tafl::model! {
    pub struct CardLine {
        pub card: Keep<OpenCard>,
    }
}

impl mynd::Present for CardLine {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        draw(ui, it);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.user_only();
    }
}

/// What a call of the page told.
#[derive(Clone, Debug, PartialEq)]
pub struct Told(Got);

#[derive(Clone, Debug, PartialEq)]
enum Got {
    Changed,
    Read(Result<Value, String>),
    Settled(Result<Value, String>),
}

struct Page {
    os: u64,
    list: List<CardLine>,
    own: Vec<(u64, Obj<CardLine>)>,
    cards: Vec<OpenCard>,
}

#[derive(Default)]
pub(crate) struct Cards {
    open: BTreeMap<u64, Page>,
    spare: Vec<List<CardLine>>,
    spare_rows: Vec<Obj<CardLine>>,
    watch: Option<saman::Task<()>>,
    /// A read is on its way, and another one is wanted after it.
    reading: bool,
    again: bool,
    /// What the last answer or read said when it did not go.
    said: String,
    read: Vec<OpenCard>,
}

/// NAME with a capital first letter and spaces for its marks.
fn capital(name: &str) -> String {
    let mut letters = name.chars();
    let first = letters.next().map(|c| c.to_uppercase().to_string());
    let rest: String = letters
        .map(|c| if c == '_' || c == '-' { ' ' } else { c })
        .collect();
    first.unwrap_or_default() + &rest
}

/// The words of the answer ID of a card.
fn answer_words(id: &str) -> String {
    match id {
        "once" | "allow" => "Allow once",
        "session" => "For this session",
        "project" => "For this project",
        "profile" => "For this profile",
        "plan" => "Allow for this plan",
        "refuse" => "Refuse",
        "yes" => "Allow",
        "no" => "Deny",
        other => return capital(other),
    }
    .to_owned()
}

/// The answers of a card of KIND with DATA. A card that lists its answers gets those; else the ones that the hub takes
/// for its kind, the smallest right first.
fn choices(kind: &str, data: &Value) -> Vec<(String, String)> {
    let listed: Vec<(String, String)> = data["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let id = c.as_str().or_else(|| c["id"].as_str())?;
            let words = c["label"].as_str().map(str::to_owned);
            Some((id.to_owned(), words.unwrap_or_else(|| answer_words(id))))
        })
        .collect();
    if !listed.is_empty() {
        return listed;
    }
    let ids = card_answers(kind, data.get("setting").is_some());
    let answer = |id: &&str| ((*id).to_owned(), answer_words(id));
    ids.iter().map(answer).collect()
}

/// ANSWER with what the hub keeps out of its store: a card whose data says `hidden` has its command from HIDDEN
/// (`cards/hidden`), or is `lost`: the hub holds it in memory only, and a restart takes it.
fn with_hidden(mut answer: Value, hidden: &Value) -> Value {
    for row in answer["rows"].as_array_mut().into_iter().flatten() {
        let mut data: Value = row[5]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| row[5].clone());
        if data.get("hidden").is_none() {
            continue;
        }
        let held = hidden["cards"].as_array().into_iter().flatten();
        let command = held
            .filter(|c| c["card"] == row[0])
            .find_map(|c| c["command"].as_str());
        match command {
            Some(command) => data["command"] = json!(command),
            None => data["lost"] = json!(true),
        }
        row[5] = data;
    }
    answer
}

/// Whether a card of ANSWER has a command that its row does not keep.
fn hides(answer: &Value) -> bool {
    let mut rows = answer["rows"].as_array().into_iter().flatten();
    rows.any(|r| {
        let data = r[5]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        data.as_ref().unwrap_or(&r[5]).get("hidden").is_some()
    })
}

/// The words of a card's DATA: what a person reads, and the exact calls as they are. Every value shows, but the ones
/// that the buttons are made of: the user answers what stands there.
fn words_of(data: &Value) -> (Vec<String>, Vec<String>) {
    let (mut said, mut code) = (Vec::new(), Vec::new());
    for (name, value) in data.as_object().into_iter().flatten() {
        let value = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        let mut short: String = value.chars().take(LETTERS).collect();
        if short.len() < value.len() {
            short.push_str(" (cut)");
        }
        match name.as_str() {
            "choices" | "known" | "state" | "hidden" => {}
            "lost" => said.push("The command is no longer known. Start the job again.".to_owned()),
            "command" | "call" | "change" | "facts" => code.push(short),
            "reason" => said.push(format!("Why: {short}")),
            "once_window" => said.push(format!("An allow lasts {short} seconds.")),
            "target" => said.push(format!("Wants to read: {short}")),
            "session" => said.push(format!("From: {short}")),
            _ => said.push(format!("{}: {short}", capital(name))),
        }
    }
    (said, code)
}

/// The cards of an answer of `graph/sql`, as they are read at NOW (seconds since the epoch).
fn cards_of(answer: &Value, now: u64) -> Vec<OpenCard> {
    let rows = answer["rows"].as_array().into_iter().flatten();
    rows.filter_map(|r| {
        let text = |i: usize| r[i].as_str().unwrap_or_default().to_owned();
        let json = |i: usize| -> Value {
            r[i].as_str()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_else(|| r[i].clone())
        };
        let data = json(5);
        let kind = text(1);
        let mut meta = vec![match kind.as_str() {
            "access" => "Access".to_owned(),
            "close" => "Close a task".to_owned(),
            "matrix" => "Permission".to_owned(),
            "job" => "Runner job".to_owned(),
            other => capital(other),
        }];
        let task = text(4);
        if !task.is_empty() {
            let of = json(7);
            meta.push(format!("Task: {}", of["title"].as_str().unwrap_or(&task)));
        }
        let job = text(3);
        if !job.is_empty() {
            meta.push(capital(&job.replace(':', " ")));
        }
        let at = r[6].as_f64().filter(|at| *at >= KNOWN);
        let since = at.map_or_else(String::new, |at| {
            let words = crate::kept::when_words(stund::local(at as u64), stund::local(now));
            format!("Waits since {words}")
        });
        let (said, code) = words_of(&data);
        let mut choices = choices(&kind, &data);
        // nobody allows what nobody can read
        if data.get("lost").is_some() {
            choices.retain(|c| c.0 != "allow");
        }
        Some(OpenCard {
            id: r[0].as_u64()?,
            title: text(2),
            since,
            meta: meta.join(" \u{b7} "),
            said,
            code,
            choices,
        })
    })
    .collect()
}

/// Now, in seconds since the epoch.
fn now() -> u64 {
    let since = stund::wall().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs())
}

fn install(docs: &mut mynd::Documents, name: &str, list: List<CardLine>, said: String) {
    docs.register(name, move |ui, _| {
        ui.column(|ui| {
            ui.label("Cards that wait for you").style(Style::Display);
            if !said.is_empty() {
                ui.label(&said).role(Role::Status).wrap();
            }
            ui.list(list, draw)
                .label("Open cards")
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
        })
        .pad(Pad::all(size::S3))
        .gap(Lp(size::S2))
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0))
        .user_only();
        Ok(())
    });
}

fn draw(ui: &mut Ui, it: Obj<CardLine>) {
    ui.switch(
        move |r| it.card(r),
        move |ui, Keep(card)| {
            ui.column(|ui| {
                ui.row(|ui| {
                    ui.label(&card.title)
                        .style(Style::LabelStrong)
                        .wrap()
                        .width(Size::Fill(1.0));
                    ui.label(&card.since).style(Style::Small).colour(T::Muted);
                })
                .gap(Lp(size::S2))
                .width(Size::Fill(1.0));
                ui.label(&card.meta).style(Style::Small).colour(T::Muted);
                for line in &card.said {
                    ui.label(line).wrap();
                }
                for line in &card.code {
                    ui.row(|ui| {
                        ui.label(line).style(Style::ListCode).wrap();
                    })
                    .pad(Pad::xy(size::S2, size::S1))
                    .round(T::RBtn)
                    .fill(T::Panel);
                }
                ui.row(|ui| {
                    for (id, (_, words)) in BUTTONS.iter().zip(&card.choices) {
                        ui.button_any(id, Some(it.erase()))
                            .words(words)
                            .label(&format!("{words}, card {}", card.id));
                    }
                })
                .flow()
                .gap(Lp(size::S2))
                .width(Size::Fill(1.0));
            })
            .pad(Pad::xy(0.0, size::S3))
            .gap(Lp(size::S2))
            .rule_below(T::BorderSubtle)
            .width(Size::Fill(1.0));
        },
    );
}

impl App {
    /// `cards.open`: the open cards, in a tab of window OS.
    pub(crate) fn open_cards(&mut self, os: u64) -> villa::Result<()> {
        let page = Ref::Page {
            page_kind: PAGE.to_owned(),
            key: None,
        };
        self.intent(os, |d, w| {
            d.open(w, page, How::Pin, OpenOpts::default(), smidja::Origin::User)
                .map(|_| ())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        self.read_cards();
        Ok(())
    }

    pub(crate) fn bind_cards(&mut self, tab: u64, os: u64, name: &str) {
        if let Some(p) = self.cards.open.get_mut(&tab) {
            p.os = os;
            return;
        }
        let list = match self.cards.spare.pop() {
            Some(list) => list,
            None => self.engine.list::<CardLine>(),
        };
        install(self.docs.documents(), name, list, self.cards.said.clone());
        let page = Page {
            os,
            list,
            own: Vec::new(),
            cards: Vec::new(),
        };
        self.cards.open.insert(tab, page);
        if let (None, Some(link)) = (&self.cards.watch, &self.link) {
            self.cards.watch = Some(follow(link));
        }
        self.read_cards();
        self.show_cards();
    }

    pub(crate) fn unbind_cards(&mut self, tab: u64) {
        let Some(p) = self.cards.open.remove(&tab) else {
            return;
        };
        self.engine.write(tafl::Origin::Model, |w| {
            crate::models::order(w, p.list, &p.own, &[]);
            for (_, o) in &p.own {
                o.update(w, |m| m.card = Keep(OpenCard::default()));
            }
        });
        self.cards.spare_rows.extend(p.own.into_iter().map(|o| o.1));
        self.cards.spare.push(p.list);
    }

    pub(crate) fn cards_tabs(&self) -> Vec<u64> {
        self.cards.open.keys().copied().collect()
    }

    pub(crate) fn close_cards(&mut self, os: u64) {
        for tab in self.cards_tabs() {
            if self.cards.open.get(&tab).is_some_and(|p| p.os == os) {
                self.unbind_cards(tab);
            }
        }
    }

    pub(crate) fn cards_again(&mut self, name: impl Fn(u64) -> String) {
        for (tab, p) in &self.cards.open {
            let said = self.cards.said.clone();
            install(self.docs.documents(), &name(*tab), p.list, said);
        }
    }

    /// The page shows the cards of ANSWER as the hub would say them, for a picture.
    pub(crate) fn scene_cards(&mut self, answer: &Value) {
        self.cards.read = cards_of(answer, now());
        let none = self.cards.read.is_empty();
        self.say_cards(if none {
            "Nothing waits.".to_owned()
        } else {
            String::new()
        });
        self.show_cards();
    }

    fn read_cards(&mut self) {
        let Some(link) = self.link.as_ref().filter(|l| l.connection().is_some()) else {
            self.cards.said = "The hub is away.".to_owned();
            return;
        };
        if self.cards.reading {
            self.cards.again = true;
            return;
        }
        self.cards.reading = true;
        let call = link
            .hub()
            .call::<_, Value>("graph/sql", &json!({ "sql": QUERY }), DEADLINE);
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:cards-read", async move {
            let mut answer = call.await.map_err(|e| e.to_string());
            if let Ok(read) = &mut answer
                && hides(read)
            {
                let held = link
                    .hub()
                    .call::<_, Value>("cards/hidden", &json!({}), DEADLINE)
                    .await;
                // a hub that does not say them: they read as lost, and no allow shows
                *read = with_hidden(read.take(), &held.unwrap_or_default());
            }
            link.tell(Msg::Cards(Box::new(Told(Got::Read(answer)))));
        })
        .detach("a read of the cards ends with the hub's answer");
    }

    /// The cards are read from the time the project's agents are known: the status bar counts the ones that wait, with
    /// or without their page.
    pub(crate) fn sync_cards(&mut self) -> bool {
        let connected = self.link.as_ref().is_some_and(|l| l.connection().is_some());
        if self.cards.watch.is_none()
            && connected
            && self.agents_project().is_some()
            && let Some(link) = &self.link
        {
            self.cards.watch = Some(follow(link));
            self.read_cards();
        }
        false
    }

    /// How many cards wait, as they were read last.
    pub(crate) fn cards_waiting(&self) -> u64 {
        self.cards.read.len() as u64
    }

    /// Each open page shows the cards that were read last.
    fn show_cards(&mut self) -> bool {
        let read = self.cards.read.clone();
        let mut changed = false;
        for p in self.cards.open.values_mut() {
            if p.cards == read {
                continue;
            }
            p.cards.clone_from(&read);
            let (old, list, spare) = (&p.own, p.list, &mut self.cards.spare_rows);
            let own = self.engine.write(tafl::Origin::Model, |w| {
                let mut own = Vec::with_capacity(read.len());
                for (i, card) in read.iter().enumerate() {
                    let line = CardLine {
                        card: Keep(card.clone()),
                    };
                    let held = old.get(i).map(|(_, o)| *o).or_else(|| spare.pop());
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
                    o.update(w, |m| m.card = Keep(OpenCard::default()));
                    spare.push(*o);
                }
                own
            });
            p.own = own;
            changed = true;
        }
        changed
    }

    /// The words over the list changed: the pages are made again with them.
    fn say_cards(&mut self, words: String) {
        if self.cards.said != words {
            self.cards.said = words;
            let tabs: Vec<(u64, List<CardLine>)> =
                self.cards.open.iter().map(|(t, p)| (*t, p.list)).collect();
            for (tab, list) in tabs {
                let name = crate::pane::source_name(tab);
                install(self.docs.documents(), &name, list, self.cards.said.clone());
            }
        }
    }

    pub(crate) fn cards_told(&mut self, told: &Told) -> bool {
        match &told.0 {
            Got::Changed => {
                self.read_cards();
                false
            }
            Got::Read(answer) => {
                self.cards.reading = false;
                match answer {
                    Ok(a) => {
                        self.cards.read = cards_of(a, now());
                        let none = self.cards.read.is_empty();
                        self.say_cards(if none {
                            "Nothing waits.".to_owned()
                        } else {
                            String::new()
                        });
                    }
                    Err(e) => self.say_cards(format!("The cards cannot be read: {e}")),
                }
                if std::mem::take(&mut self.cards.again) {
                    self.read_cards();
                }
                self.show_cards();
                true
            }
            Got::Settled(answer) => {
                match answer {
                    Ok(a) if a["settled"] == true => {}
                    Ok(_) => self.say_cards("That card was not open any more.".to_owned()),
                    Err(e) => self.say_cards(format!("The answer did not go: {e}")),
                }
                self.read_cards();
                true
            }
        }
    }

    /// The command ID was run in window OS, on the card ARG.
    pub(crate) fn cards_press(&mut self, os: u64, id: &str, arg: Option<AnyObj>) -> Changed {
        if id == "cards.open" {
            return match self.open_cards(os) {
                Ok(()) => self.all_dirty(),
                Err(e) => self.command_failed_in(os, id, &e),
            };
        }
        let nth = BUTTONS.iter().position(|c| *c == id);
        let card = arg.and_then(|o| {
            self.cards.open.values().find_map(|p| {
                let at = p.own.iter().position(|(_, mine)| mine.erase() == o)?;
                p.cards.get(at)
            })
        });
        let answer = card.and_then(|c| Some((c.id, c.choices.get(nth?)?.0.clone())));
        let Some((card, choice)) = answer else {
            return Changed::Nothing;
        };
        let Some(link) = self.link.as_ref().filter(|l| l.connection().is_some()) else {
            self.say_cards("The hub is away, so nothing was answered.".to_owned());
            return self.all_dirty();
        };
        let params = json!({ "card": card, "choice": choice });
        let call = link
            .hub()
            .call::<_, Value>("cards/settle", &params, DEADLINE);
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:cards-settle", async move {
            let answer = call.await.map_err(|e| e.to_string());
            link.tell(Msg::Cards(Box::new(Told(Got::Settled(answer)))));
        })
        .detach("an answer of a card ends with the hub's answer");
        self.all_dirty()
    }
}

fn follow(link: &Link) -> saman::Task<()> {
    let link = link.clone();
    let pool = link.pool().clone();
    pool.spawn("app:cards-follow", async move {
        let mut changes = link.hub().follow(&["records"]);
        while let Some(d) = changes.recv().await {
            if matches!(d, Delivery::Change(_) | Delivery::Resync(_)) {
                link.tell(Msg::Cards(Box::new(Told(Got::Changed))));
            }
        }
    })
}

bod::command! {
    id: "cards.open",
    title: "Cards that wait for you",
    doc: "Open the list of the hub's cards that wait for your answer.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::View, 1, 7).short("Cards"),
    handler: |_cx, _args| Ok(json!({ "cards": "open" })),
}

macro_rules! cards_command {
    ($id:literal, $title:literal) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: "Give a card the answer that was clicked.",
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::KeyOnly,
            handler: |_cx, _args| Ok(json!({ "cards": $id })),
        }
    };
}

cards_command!("cards.first", "First answer of a card");
cards_command!("cards.second", "Second answer of a card");
cards_command!("cards.third", "Third answer of a card");
cards_command!("cards.fourth", "Fourth answer of a card");
cards_command!("cards.fifth", "Fifth answer of a card");
cards_command!("cards.sixth", "Sixth answer of a card");
cards_command!("cards.seventh", "Seventh answer of a card");
cards_command!("cards.eighth", "Eighth answer of a card");

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(card: &OpenCard) -> Vec<&str> {
        card.choices.iter().map(|c| c.0.as_str()).collect()
    }

    // Proves: a command that the store does not keep shows from the hub's memory, and one that the hub lost cannot be
    // allowed.
    #[test]
    fn a_hidden_command_shows_while_the_hub_has_it_and_its_card_is_deny_only_after() {
        let data = "{\"hidden\":true,\"choices\":[\"allow\",\"deny\"]}";
        let answer = json!({ "rows": [[1, "job", "A job", null, null, data, null, null]] });
        assert!(hides(&answer));
        let held = json!({ "cards": [{ "card": 1, "command": "cat .env" }] });
        let cards = cards_of(&with_hidden(answer.clone(), &held), 0);
        assert_eq!(cards[0].code, ["cat .env"]);
        assert_eq!(ids(&cards[0]), ["allow", "deny"]);
        let cards = cards_of(&with_hidden(answer, &Value::Null), 0);
        assert_eq!(ids(&cards[0]), ["deny"]);
        assert_eq!(
            cards[0].said,
            ["The command is no longer known. Start the job again."]
        );
    }

    #[test]
    fn a_card_shows_every_value_of_its_data_and_the_answers_of_its_kind() {
        let answer = json!({ "rows": [
            [7, "access", "Claude asks", null, "task:a",
             "{\"command\":\"rm -r build\",\"setting\":\"x\"}", null, "{\"title\":\"Tidy the tree\"}"],
            [6, "close", "Close it", null, null, null, null, null],
        ]});
        let cards = cards_of(&answer, 0);
        assert_eq!(cards[0].code, ["rm -r build"]);
        assert_eq!(cards[0].said, ["Setting: x"]);
        assert_eq!(cards[0].meta, "Access \u{b7} Task: Tidy the tree");
        assert_eq!(ids(&cards[0]), ["once", "session", "refuse"]);
        assert_eq!(ids(&cards[1]), ["accept", "reject"]);
    }

    /// The hub reads `allow` alone as the yes of a permission card: any other word declines it.
    #[test]
    fn a_permission_card_is_allowed_with_the_word_that_the_gate_reads_and_a_listed_answer_keeps_its_own()
     {
        let answer = json!({ "rows": [
            [1, "matrix", "A push", null, null, "{}", null, null],
            [2, "matrix", "A page", null, null,
             "{\"choices\":[{\"id\":\"once\",\"label\":\"Allow example.org only\"},{\"id\":\"refuse\",\"label\":\"Refuse\"}]}",
             null, null],
        ]});
        let cards = cards_of(&answer, 0);
        assert_eq!(ids(&cards[0]), ["allow", "refuse"]);
        assert_eq!(ids(&cards[1]), ["once", "refuse"]);
        assert_eq!(cards[1].choices[0].1, "Allow example.org only");
        assert!(cards[1].said.is_empty(), "{:?}", cards[1].said);
    }
}
