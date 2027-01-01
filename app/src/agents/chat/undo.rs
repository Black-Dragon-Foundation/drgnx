//! What a conversation says of the changes of its agent, and where an undo starts (docs/develop/review.md, "In the
//! editor"): the line at the head of each turn, what the menu of a step does, the line of the changed files, and the line over the
//! message field that says what the agent hears of an undo. The hub has the state of all of it
//! ([`crate::review::Want`]); here it only gets its words. Each way of an undo opens its card first, but for "Take back" of
//! an undo that is done.

use std::collections::BTreeMap;

use mynd::BlockId;
use runstav::methods::agent_rows::AgentRow;
use runstav::methods::agent_talk::BlockBody;
use runstav::methods::review::{Telling, TurnLine, TurnUndo, Turns};
use serde_json::{Value, json};
use tafl::AnyObj;

use super::super::drafts;
use super::super::list::CodeLine;
use super::super::rows;
use super::super::steps::{self, Line};
use super::super::talk::{self, Look, TalkPage, Tell, TurnHead, TurnSign};
use super::super::talks::Talk;
use super::super::view::{blank_code, numbered, write_list};
use super::{Chat, Place};
use crate::explorer::DEADLINE;
use crate::frame::{App, Changed};
use crate::review::{Choice, Want};

/// The name that the hub gives a private file.
const PRIVATE: &str = "a private file";

/// Why no undo of an agent starts while it works.
pub(crate) const WORKS: &str = "The agent works now.";

/// A step of a conversation, for its menu.
pub(crate) struct DidFacts {
    /// The name of the agent.
    pub name: String,
    /// Why the step, its turn and all of the work cannot be undone now.
    pub step: Option<&'static str>,
    pub turn: Option<&'static str>,
    pub all: Option<&'static str>,
}

/// The undo that the line of a turn is about.
fn operation(undo: &TurnUndo) -> Option<u64> {
    match undo {
        TurnUndo::None | TurnUndo::Can => None,
        TurnUndo::Running { operation }
        | TurnUndo::Undone { operation, .. }
        | TurnUndo::InPart { operation }
        | TurnUndo::Refused { operation }
        | TurnUndo::Stopped { operation } => Some(*operation),
    }
}

/// The last of TURNS that changed files, and the undo that it has.
pub(crate) fn last_turn(turns: &Turns) -> villa::Result<(u64, Option<u64>)> {
    let last = turns.turns.iter().rev();
    let last = last
        .into_iter()
        .find(|t| t.works || t.undo != TurnUndo::None);
    match last {
        Some(t) if t.works => Err(villa::Error::invalid(
            "The agent works now. Stop it before you undo its work.",
        )),
        Some(t) => Ok((t.turn, operation(&t.undo))),
        None => Err(villa::Error::invalid("This agent changed no file.")),
    }
}

/// What stands at the head of the turn T.
fn head_of(t: &TurnLine) -> TurnHead {
    const SHOW: Option<(&str, &str)> = Some(("agent.show-undo", "Show"));
    let (sign, says, button) = match &t.undo {
        _ if t.works => (TurnSign::Clock, "works now", None),
        TurnUndo::None => (TurnSign::Clock, "", None),
        TurnUndo::Can => (
            TurnSign::Clock,
            "",
            Some(("agent.undo-turn", "Undo\u{2026}")),
        ),
        TurnUndo::Running { .. } => (TurnSign::Undo, "undoing now", SHOW),
        TurnUndo::Undone { one: true, .. } => (
            TurnSign::Done,
            "undone",
            Some(("agent.take-back", "Take back")),
        ),
        TurnUndo::Undone { .. } => (TurnSign::Done, "undone", SHOW),
        TurnUndo::InPart { .. } => (TurnSign::Done, "undone in part", SHOW),
        TurnUndo::Refused { .. } => (TurnSign::Warns, "some files were not undone", SHOW),
        TurnUndo::Stopped { .. } => (TurnSign::Warns, "the undo stopped", SHOW),
    };
    let clock = rows::clock(t.at);
    let words = [clock.as_str(), says].into_iter().filter(|w| !w.is_empty());
    TurnHead {
        sign,
        words: words.collect::<Vec<_>>().join(" \u{b7} "),
        button,
        turn: t.turn,
        operation: operation(&t.undo),
    }
}

/// The lines of TURNS come into LINES of the conversation TALK: each after what the user said, or before the first block
/// of its turn.
pub(super) fn add_turns(lines: &mut Vec<Line>, talk: &Talk, turns: &[TurnLine]) {
    let first = talk.blocks.front().map(|b| b.id);
    let mut heads = BTreeMap::new();
    for t in turns {
        // the turn began before what is here
        if talk.earlier && first.is_some_and(|f| t.entry < f) {
            continue;
        }
        let Some(b) = talk.blocks.iter().find(|b| b.id >= t.entry) else {
            continue;
        };
        let you = matches!(b.body.as_ref(), BlockBody::You { .. });
        let after = if you { Some(b.id) } else { b.id.checked_sub(1) };
        if let Some(after) = after {
            heads.insert(steps::last_of(after), head_of(t));
        }
    }
    for (number, head) in heads {
        let at = lines
            .iter()
            .position(|l| l.0 != steps::EARLY && l.0 > number);
        let at = at.unwrap_or(lines.len());
        lines.insert(at, (number, Look::Turn(head), steps::BLOCK));
    }
}

/// The line over the message field that says what the agent NAME hears of the undos; none when it hears of none. OPEN: the
/// names show.
fn tell_of(telling: &Telling, name: &str, open: bool) -> Option<Tell> {
    if telling.entries.is_empty() {
        return None;
    }
    let did = if telling.put_back {
        "put back"
    } else {
        "undid"
    };
    let private = telling.names.iter().filter(|n| *n == PRIVATE).count();
    let named = telling.names.len() - private;
    let changes = if telling.put_back {
        "You put its changes back in"
    } else {
        "You undid its changes in"
    };
    let (hides, whose) = match private {
        0 => (String::new(), ""),
        1 => ("a private file".to_owned(), "its name"),
        n => (format!("{n} private files"), "their names"),
    };
    let silent = format!("{hides}. {name} does not get {whose}.");
    let (lead, tail) = match (named, private) {
        (0, 0) => (
            format!("{changes} files that have no name now."),
            String::new(),
        ),
        (0, _) => (format!("{changes} {silent}"), String::new()),
        (1, _) => (format!("{changes} this file:"), silent),
        (_, _) => (format!("{changes} these files:"), silent),
    };
    Some(Tell {
        words: format!("Tell {name} what you {did}"),
        title: format!("{name} gets this with your message"),
        lead,
        tail: if private > 0 && named > 0 {
            format!("and in {tail}")
        } else {
            String::new()
        },
        entries: telling.entries.clone(),
        open,
    })
}

impl App {
    /// The agent of SESSION, when it is one of the open project.
    pub(crate) fn agent_row(&self, session: &str) -> Option<&AgentRow> {
        self.team.row(session)
    }

    /// Whether the key that runs now is held, and what the reviews showed when it was pressed; none: no key runs.
    pub(crate) fn agents_press_now(&self) -> Option<(bool, u64)> {
        self.team.press.as_ref().map(|p| (p.held, p.review))
    }

    /// The session of the agent that a command in window OS is about.
    pub(crate) fn agent_in(&self, os: u64) -> villa::Result<String> {
        self.agent_of(os, None).map(|row| row.id)
    }

    /// What the conversations show of the undos is wanted from the hub; whether the project has an agent.
    pub(crate) fn want_of_chats(&mut self) -> bool {
        let feeds = &self.team.feeds;
        for c in self.team.chats.all.values() {
            let row = c.now().and_then(|s| feeds.values().find_map(|f| f.row(s)));
            let Some(row) = row else {
                continue;
            };
            if row.is_outside() {
                continue;
            }
            if c.drawn.open {
                self.reviews.feed.want(&Want::Turns(row.id.clone()));
            }
            if drafts::takes_text(row) {
                self.reviews.feed.want(&Want::Told(row.id.clone()));
            }
        }
        feeds.values().any(|f| f.rows().next().is_some())
    }

    /// What the page of C says of the changes of ROW.
    pub(super) fn undo_of_page(&self, c: &Chat, row: &AgentRow, page: &mut TalkPage) {
        page.changed = row.review;
        let told = self.reviews.feed.peek(&Want::Told(row.id.clone()));
        if drafts::takes_text(row)
            && let Some(telling) = told.told()
        {
            page.tell.0 = tell_of(telling, &row.name, c.names_open);
        }
    }

    /// The turn of C that BLOCK is in, as the hub says it.
    fn turn_of(&self, session: &str, block: u64) -> Option<TurnLine> {
        let got = self.reviews.feed.peek(&Want::Turns(session.to_owned()));
        let turns = got.turns()?;
        let mut before = turns.turns.iter().rev();
        before.find(|t| t.entry <= block).cloned()
    }

    /// The names that the message of C tells, while they show.
    pub(super) fn sync_names(&mut self, c: &mut Chat) {
        let names = if c.names_open {
            let told = c.now().map(|s| Want::Told(s.to_owned()));
            let told = told.map(|w| self.reviews.feed.peek(&w)).unwrap_or_default();
            let names = told.told().map(|t| t.names.clone()).unwrap_or_default();
            names.into_iter().filter(|n| n != PRIVATE).collect()
        } else {
            Vec::new()
        };
        let names: Vec<_> = names
            .into_iter()
            .map(|text| CodeLine { text, prose: true })
            .collect();
        if !(names.is_empty() && c.names.is_empty()) {
            write_list(
                &mut self.engine,
                c.core.names,
                &mut c.names,
                &mut self.team.chats.names,
                numbered(names),
                blank_code,
            );
        }
    }

    /// The step that the object IT of window OS shows: its session and its block.
    pub(crate) fn did_at(&self, os: u64, it: AnyObj) -> Option<(String, u64)> {
        let mut all = self.team.chats.all.values();
        all.find_map(|c| {
            let i = c.own.iter().position(|(_, o)| o.erase() == it)?;
            let step = c.os == os && matches!(c.looks.get(i), Some(Look::Step(_)));
            let block = steps::block_of(c.own.get(i)?.0)?;
            step.then_some((c.now()?.to_owned(), block))
        })
    }

    /// The step of a conversation of window OS that has the keys, and the block of its line.
    pub(crate) fn did_with_keys(&self, os: u64) -> Option<((String, u64), BlockId)> {
        let docs = self.docs.docs();
        let blocks = docs.above(docs.focused(os)?).into_iter();
        let mut lines = blocks.filter_map(|b| Some((docs.object(b)?, b)));
        lines.find_map(|(o, b)| Some((self.did_at(os, o)?, b)))
    }

    /// What the step BLOCK of SESSION says in window OS, while it is there.
    fn did_words(&self, os: u64, session: &str, block: u64) -> Option<String> {
        let first = steps::first_of(block);
        let all = self.team.chats.all.values();
        let mut mine = all.filter(|c| c.os == os && c.now() == Some(session));
        mine.find_map(|c| {
            let i = c.own.iter().position(|(n, _)| *n == first)?;
            match c.looks.get(i)? {
                Look::Step(step) => Some(step.words()),
                _ => None,
            }
        })
    }

    /// The step BLOCK of SESSION in window OS, for its menu; none when it is gone.
    pub(crate) fn did_facts(&self, os: u64, session: &str, block: u64) -> Option<DidFacts> {
        self.did_words(os, session, block)?;
        let row = self.agent_row(session);
        let turn = self.turn_of(session, block);
        let away = match row {
            Some(_) => self.agents_away().then_some("The hub is not connected."),
            None => Some("This agent is not in the list any more."),
        };
        let works = row.is_some_and(|r| r.working).then_some(WORKS);
        let now = turn.as_ref().is_some_and(|t| t.works).then_some(WORKS);
        let none = turn.is_none_or(|t| t.undo == TurnUndo::None);
        let none = none.then_some("This turn changed no file.");
        Some(DidFacts {
            name: row.map_or_else(|| "the agent".to_owned(), |r| r.name.clone()),
            step: away.or(now),
            turn: away.or(now).or(none),
            all: away.or(works),
        })
    }

    /// The command ID on the step BLOCK of SESSION in window OS.
    pub(crate) fn act_on_did(
        &mut self,
        os: u64,
        id: &str,
        (session, block): (&str, u64),
    ) -> villa::Result<Changed> {
        let gone = || villa::Error::not_found("This step is not there any more.");
        match id {
            "agent.undo" => self.open_card(os, session, Choice::Step(block), None),
            "agent.undo-turn" => {
                let turn = self.turn_of(session, block).ok_or_else(gone)?;
                let run = operation(&turn.undo);
                self.open_card(os, session, Choice::Turn(turn.turn), run)
            }
            "review.undo-all" => self.open_card(os, session, Choice::Session, None),
            _ => {
                let words = self.did_words(os, session, block).ok_or_else(gone)?;
                Ok(self.copied_words(os, &words))
            }
        }
    }

    /// What the next message tells shows no more in window OS.
    pub(in crate::agents) fn close_names(&mut self, os: u64) {
        let all = self.team.chats.all.values_mut();
        for c in all.filter(|c| c.os == os) {
            c.names_open = false;
        }
        self.sync_agents();
    }

    /// The tags of what is open in window OS of what the next messages tell.
    pub(in crate::agents) fn open_names(&self, os: u64) -> Vec<String> {
        let all = self.team.chats.all.iter();
        all.filter(|(_, c)| c.os == os && c.names_open)
            .map(|(p, _)| talk::tells(&p.name()))
            .collect()
    }

    /// The command ID of a conversation or of an agent in window OS, on the object ARG, about the changes of the agent.
    pub(in crate::agents) fn undo_act(
        &mut self,
        os: u64,
        id: &str,
        arg: Option<AnyObj>,
    ) -> villa::Result<Changed> {
        let place = self.chat_at(os, arg.as_ref());
        match id {
            "agent.review" => {
                let row = self.agent_of(os, arg.as_ref())?;
                self.open_review(os, &row.id)
            }
            "review.undo-all" => {
                let row = self.agent_of(os, arg.as_ref())?;
                if row.working {
                    return Err(villa::Error::invalid(
                        "The agent works now. Stop it before you undo its work.",
                    ));
                }
                self.open_card(os, &row.id, Choice::Session, None)
            }
            "agent.told" => {
                let open = self.team.chats.get(place).is_some_and(|c| c.drawn.open);
                if !open {
                    // the names stand over the conversation
                    self.agents_command(os, "agent.open", arg)?;
                }
                if let Some(c) = self.team.chats.all.get_mut(&place) {
                    c.names_open = !(open && c.names_open);
                }
                Ok(self.all_dirty())
            }
            "agent.untell" => {
                let session = self.session_at(place);
                let c = self.team.chats.all.get_mut(&place);
                let Some((c, session)) = c.zip(session) else {
                    return Ok(self.all_dirty());
                };
                c.names_open = false;
                // the entries that the line showed: a later undo is told
                let entries = c.drawn.tell.0.as_ref().map(|t| t.entries.clone());
                let params = json!({ "session": session, "entries": entries.unwrap_or_default() });
                let call = move |link: crate::link::Link| async move {
                    link.hub()
                        .call::<_, Value>("undo/untell", &params, DEADLINE)
                        .await
                };
                self.ask_review((os, None), (id, &session), call, |_, _| Ok(()))?;
                Ok(self.all_dirty())
            }
            _ => self.turn_act(os, place, id, arg),
        }
    }

    /// The button of the line ARG of a turn in PLACE.
    fn turn_act(
        &mut self,
        os: u64,
        place: Place,
        id: &str,
        arg: Option<AnyObj>,
    ) -> villa::Result<Changed> {
        let c = self.team.chats.all.get(&place);
        // what the line said, also when the hub knows more already
        let head = c.zip(arg).and_then(|(c, arg)| {
            let i = c.own.iter().position(|(_, o)| o.erase() == arg)?;
            match c.looks.get(i) {
                Some(Look::Turn(head)) => Some(head.clone()),
                _ => None,
            }
        });
        let (Some(head), Some(session)) = (head, self.session_at(place)) else {
            return Ok(Changed::Nothing);
        };
        let turn = Choice::Turn(head.turn);
        match (id, head.operation) {
            ("agent.take-back", Some(op)) => {
                if self.agents_press_now().is_none_or(|(held, _)| !held) {
                    self.take_back_undo(os, &session, turn, op)?;
                }
                Ok(self.all_dirty())
            }
            (_, op) => self.open_card(os, &session, turn, op),
        }
    }

    /// The last step of SESSION that changed a file, in a conversation of window OS.
    pub(crate) fn last_step(&self, os: u64, session: &str) -> Option<u64> {
        let mut all = self.team.chats.all.values();
        let c = all.find(|c| c.os == os && c.now() == Some(session))?;
        let mut blocks = c.talk.as_ref()?.blocks.iter().rev();
        let step = blocks.find(|b| matches!(b.body.as_ref(), BlockBody::Edit { .. }));
        step.map(|b| b.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(undo: TurnUndo, works: bool) -> TurnLine {
        TurnLine {
            turn: 3,
            entry: 9,
            at: 0.0,
            works,
            undo,
        }
    }

    /// The words of the line after its time, and its button.
    fn says(undo: TurnUndo, works: bool) -> (String, Option<&'static str>) {
        let head = head_of(&turn(undo, works));
        let words = head.words.rsplit(" \u{b7} ").next().unwrap_or_default();
        (words.to_owned(), head.button.map(|(_, words)| words))
    }

    #[test]
    fn the_line_of_a_turn_says_how_its_undo_is_and_leads_to_it() {
        let of = |s: &str| s.to_owned();
        let operation = 5;
        assert_eq!(says(TurnUndo::Can, true), (of("works now"), None));
        assert_eq!(says(TurnUndo::Can, false).1, Some("Undo\u{2026}"));
        assert_eq!(says(TurnUndo::None, false).1, None);
        for (undo, words, button) in [
            (TurnUndo::Running { operation }, "undoing now", "Show"),
            (
                TurnUndo::Undone {
                    operation,
                    one: true,
                },
                "undone",
                "Take back",
            ),
            (
                TurnUndo::Undone {
                    operation,
                    one: false,
                },
                "undone",
                "Show",
            ),
            (TurnUndo::InPart { operation }, "undone in part", "Show"),
            (
                TurnUndo::Refused { operation },
                "some files were not undone",
                "Show",
            ),
            (TurnUndo::Stopped { operation }, "the undo stopped", "Show"),
        ] {
            assert_eq!(says(undo, false), (of(words), Some(button)));
        }
    }

    #[test]
    fn a_turn_undone_in_part_leads_to_its_other_files() {
        let turns = Turns {
            turns: vec![
                turn(TurnUndo::Can, false),
                turn(TurnUndo::InPart { operation: 8 }, false),
                turn(TurnUndo::None, false),
            ],
        };
        assert_eq!(last_turn(&turns).unwrap(), (3, Some(8)));
        let works = Turns {
            turns: vec![turn(TurnUndo::Can, false), turn(TurnUndo::None, true)],
        };
        assert!(last_turn(&works).is_err(), "it has to stop first");
    }

    #[test]
    fn the_agent_hears_of_a_private_file_with_no_name() {
        let telling = |names: &[&str], put_back| Telling {
            entries: vec![1, 2],
            names: names.iter().map(|n| (*n).to_owned()).collect(),
            put_back,
        };
        let t = tell_of(
            &telling(&["src/a.rs", "src/b.rs", PRIVATE], false),
            "Claude",
            true,
        );
        let t = t.unwrap();
        assert_eq!(t.words, "Tell Claude what you undid");
        assert_eq!(t.lead, "You undid its changes in these files:");
        assert_eq!(
            t.tail,
            "and in a private file. Claude does not get its name."
        );
        assert_eq!(t.entries, [1, 2]);
        let t = tell_of(&telling(&[PRIVATE], false), "Claude", true).unwrap();
        assert_eq!(
            t.lead,
            "You undid its changes in a private file. Claude does not get its name."
        );
        assert_eq!(t.tail, "");
        let t = tell_of(&telling(&["src/a.rs"], true), "Claude", false).unwrap();
        assert_eq!(t.words, "Tell Claude what you put back");
        let mut none = telling(&["src/a.rs"], false);
        none.entries.clear();
        assert_eq!(tell_of(&none, "Claude", false), None);
    }
}
