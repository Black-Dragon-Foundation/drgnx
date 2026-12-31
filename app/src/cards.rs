//! The open cards of the hub (docs/guide/cards.md): what waits for the user's answer outside an agent's own question -
//! the right an agent asks for, a task it proposes to close, a change of an outside agent, a runner job. The tab lists
//! them with their answers. The hub is the one writer of a card: an answer goes to `cards/settle`, and the list is read
//! again after each change of the store `records`.

use std::collections::BTreeMap;

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Obj, Pad, Role, Size, Style, Ui};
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
const QUERY: &str = "select id, kind, title, job, task, data from card where state = 'open' order by id desc limit 100";

/// The letters of one value of a card's data at most.
const LETTERS: usize = 2000;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub(crate) struct OpenCard {
    id: u64,
    kind: String,
    title: String,
    /// Where it comes from and what its data says.
    lines: Vec<String>,
    /// The answers, as the hub takes them, with their words.
    choices: Vec<(&'static str, &'static str)>,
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

/// The answers of a card of KIND; SETTING: it is the right to change a setting.
fn choices(kind: &str, setting: bool) -> Vec<(&'static str, &'static str)> {
    match kind {
        "access" if setting => vec![
            ("once", "Once"),
            ("session", "For this session"),
            ("refuse", "Refuse"),
        ],
        "access" => vec![
            ("session", "For this session"),
            ("project", "For this project"),
            ("profile", "For this profile"),
            ("refuse", "Refuse"),
        ],
        "close" => vec![("accept", "Accept"), ("reject", "Reject")],
        _ => vec![("yes", "Allow"), ("no", "Deny")],
    }
}

/// The cards of an answer of `graph/sql`.
fn cards_of(answer: &Value) -> Vec<OpenCard> {
    let rows = answer["rows"].as_array().into_iter().flatten();
    rows.filter_map(|r| {
        let text = |i: usize| r[i].as_str().unwrap_or_default().to_owned();
        let data: Value = r[5]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| r[5].clone());
        let kind = text(1);
        let mut lines = Vec::new();
        for (name, at) in [("job", 3), ("task", 4)] {
            if !text(at).is_empty() {
                lines.push(format!("{name}: {}", text(at)));
            }
        }
        // every value of the card shows: the user answers what stands there
        for (name, value) in data.as_object().into_iter().flatten() {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            let mut said: String = value.chars().take(LETTERS).collect();
            if said.len() < value.len() {
                said.push_str(" (cut)");
            }
            lines.push(format!("{name}: {said}"));
        }
        Some(OpenCard {
            id: r[0].as_u64()?,
            choices: choices(&kind, data.get("setting").is_some()),
            kind,
            title: text(2),
            lines,
        })
    })
    .collect()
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
                let title = format!("{}. {}", card.id, card.title);
                ui.label(&title).style(Style::LabelStrong).wrap();
                ui.label(&card.kind).style(Style::Small).colour(T::Muted);
                for line in &card.lines {
                    ui.label(line).style(Style::ListCode).wrap();
                }
                ui.row(|ui| {
                    const IDS: [&str; 4] =
                        ["cards.first", "cards.second", "cards.third", "cards.fourth"];
                    for (id, (_, words)) in IDS.iter().zip(&card.choices) {
                        ui.row(|ui| {
                            ui.label(words).style(Style::Label);
                        })
                        .pad(Pad::xy(size::S3, size::S1))
                        .round(T::RBtn)
                        .fill(T::Panel)
                        .press(id, Some(it.erase()))
                        .role(Role::Button)
                        .label(&format!("{words}, card {}", card.id));
                    }
                })
                .gap(Lp(size::S2));
            })
            .pad(Pad::xy(0.0, size::S3))
            .gap(Lp(size::S1))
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
        if self.cards.open.is_empty() {
            self.cards.watch = None;
        }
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
        self.cards.read = cards_of(answer);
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
            let answer = call.await.map_err(|e| e.to_string());
            link.tell(Msg::Cards(Box::new(Told(Got::Read(answer)))));
        })
        .detach("a read of the cards ends with the hub's answer");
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
                        self.cards.read = cards_of(a);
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
        let nth = ["cards.first", "cards.second", "cards.third", "cards.fourth"]
            .iter()
            .position(|c| *c == id);
        let card = arg.and_then(|o| {
            self.cards.open.values().find_map(|p| {
                let at = p.own.iter().position(|(_, mine)| mine.erase() == o)?;
                p.cards.get(at)
            })
        });
        let answer = card.and_then(|c| Some((c.id, c.choices.get(nth?)?.0)));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_shows_every_value_of_its_data_and_the_answers_of_its_kind() {
        let answer = json!({ "rows": [
            [7, "access", "Claude asks", null, "task:a", "{\"command\":\"rm -r build\",\"setting\":\"x\"}"],
            [6, "close", "Close it", null, null, null],
        ]});
        let cards = cards_of(&answer);
        assert!(cards[0].lines.iter().any(|l| l == "command: rm -r build"));
        let words: Vec<_> = cards[0].choices.iter().map(|c| c.0).collect();
        assert_eq!(words, ["once", "session", "refuse"]);
        let words: Vec<_> = cards[1].choices.iter().map(|c| c.0).collect();
        assert_eq!(words, ["accept", "reject"]);
    }
}
