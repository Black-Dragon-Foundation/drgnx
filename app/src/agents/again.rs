//! "Allow again…" on the card of a question (docs/guide/agents-panel.md, "Allow again"): what the window knows of the
//! card that it shows, the choice between this chat and the project, and the yes to a rule of the project.

use std::sync::Arc;

use runstav::methods::agent_rows::{AgentRow, RowRequest};
use runstav::methods::agents::{RuleCard, RuleOffer};
use serde_json::json;

use super::{AskKey, Got, Told, Undo, ask};
use crate::explorer::DEADLINE;
use crate::frame::App;
use crate::link::Msg;

/// A key answers a card only this long after the card appeared, and after its choice opened.
const GUARD: std::time::Duration = std::time::Duration::from_millis(300);

/// The row of the choice that is on, and what is chosen in the project row.
#[derive(Clone, Copy, Default)]
struct Choice {
    project: bool,
    exact: bool,
    place: usize,
    /// The commands that the rule would have answered are shown.
    history: bool,
}

/// The card that a window shows.
pub(super) struct Asked {
    pub key: AskKey,
    since: stund::Instant,
    /// What the hub says a yes for more than once gives; none while it is read.
    facts: Option<Result<Box<RuleCard>, String>>,
    open: Option<Choice>,
}

impl Asked {
    fn new(key: AskKey) -> Asked {
        Asked {
            key,
            since: stund::Instant::now(),
            facts: None,
            open: None,
        }
    }

    /// Whether the card is too new for a key to answer it: it was made or opened just now, or the screen (SHOWN) has
    /// it only now.
    pub(super) fn young(&self, shown: Option<stund::Instant>) -> bool {
        self.since.elapsed() < GUARD || shown.is_some_and(|at| at.elapsed() < GUARD)
    }

    /// Whether "Allow again…" is open.
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// What the card says of an earlier yes that does not answer this time.
    pub(super) fn before(&self) -> Option<&str> {
        let card = self.facts.as_ref()?.as_ref().ok()?;
        card.before.as_deref()
    }

    /// Why the closed card of the command ASK asks: that it runs code of the project, when drgnx knows it, and what the
    /// sandbox holds. None while the hub has not said, and for another kind of question.
    pub(super) fn reason(&self, ask: &RowRequest) -> Option<String> {
        let card = self.facts.as_ref()?.as_ref().ok()?;
        if ask.kind.as_deref() != Some("execute") || card.sandbox.is_empty() {
            return None;
        }
        let first = match card.runs {
            true => "It runs code of the project, which agents can change.",
            false => "Outside its grant.",
        };
        Some(format!("{first} {}", card.sandbox))
    }

    /// The open choice as the card draws it; ASK is the question.
    pub(super) fn choosing(&self, ask: &RowRequest) -> Option<ask::Choosing> {
        let open = self.open?;
        let command = ask.kind.as_deref() == Some("execute");
        let mut choosing = ask::Choosing {
            project: open.project,
            chat: match command {
                true => "Only this same command.",
                false => "All file changes in the project folder.",
            }
            .to_owned(),
            off: String::new(),
            whom: String::new(),
            rules: Vec::new(),
            covers: Vec::new(),
            also: String::new(),
            still: String::new(),
            history: String::new(),
            shown: Vec::new(),
            exact: None,
            places: Vec::new(),
            place: 0,
            notes: Vec::new(),
        };
        let card = match &self.facts {
            None => {
                choosing.off = "drgnx reads what a rule would cover.".to_owned();
                return Some(choosing);
            }
            Some(Err(why)) => {
                choosing.off = format!("drgnx cannot say what it would allow: {why}");
                return Some(choosing);
            }
            Some(Ok(card)) => card,
        };
        if let Some(off) = &card.off {
            choosing.off.clone_from(off);
            return Some(choosing);
        }
        choosing.whom = format!("All chats and agents of {}, also new ones.", card.project);
        choosing.notes = std::iter::once(card.sandbox.clone())
            .filter(|sandbox| !sandbox.is_empty())
            .chain(card.notes.iter().cloned())
            .collect();
        if card.places.is_empty() {
            choosing.rules = card.rules.iter().map(|r| r.title.clone()).collect();
            choosing.exact = (!card.only_this.is_empty()).then_some(open.exact);
            choosing.covers = match choosing.exact {
                Some(true) => card.only_this.clone(),
                _ => card.rules.iter().flat_map(|r| r.covers.clone()).collect(),
            };
            // the examples are of the wide rules, not of these words alone
            if choosing.exact != Some(true) {
                let first = |of: fn(&RuleOffer) -> &Vec<String>| {
                    let found = card.rules.iter().find_map(|r| of(r).first());
                    found.cloned().unwrap_or_default()
                };
                choosing.also = first(|r| &r.also_runs);
                choosing.still = first(|r| &r.still_asks);
                if card.asked > 0 {
                    choosing.history = format!(
                        "It answers {} of your {} questions.",
                        card.covered, card.asked
                    );
                    if open.history {
                        choosing.shown.clone_from(&card.commands);
                    }
                }
            }
        } else {
            choosing.places = card.places.iter().map(|p| p.label.clone()).collect();
            choosing.place = open.place;
            if let Some(place) = card.places.get(open.place) {
                choosing.covers.clone_from(&place.covers);
            }
        }
        Some(choosing)
    }
}

impl App {
    /// The card of window OS follows the question ASK of the agent ROW: another question starts closed, and the hub is
    /// asked what a yes for more than once would give.
    pub(super) fn follow_asked(
        &self,
        asked: &mut Option<Asked>,
        os: u64,
        question: Option<(&AgentRow, &RowRequest)>,
    ) {
        let Some((row, request)) = question else {
            *asked = None;
            return;
        };
        let key = super::key_of(row, request);
        if asked.as_ref().is_some_and(|a| a.key == key) {
            return;
        }
        *asked = Some(Asked::new(key.clone()));
        let Some(link) = self.link.as_ref() else {
            return;
        };
        let params = json!({ "id": row.id, "request": request.id });
        let call = link
            .hub()
            .call::<_, RuleCard>("agents/rules/card", &params, DEADLINE);
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:agents-card", async move {
            let result = Arc::new(call.await);
            let got = Got::Card { os, key, result };
            link.tell(Msg::Agents(Box::new(Told(got))));
        })
        .detach("what a card can give ends with the hub's answer");
    }

    /// The hub said what the card of the question KEY in window OS can give.
    pub(super) fn card_told(&mut self, os: u64, key: &AskKey, result: &villa::Result<RuleCard>) {
        let Some(view) = self.team.views.get_mut(&os) else {
            return;
        };
        let Some(asked) = view.asked.as_mut().filter(|a| a.key == *key) else {
            return;
        };
        asked.facts = Some(match result {
            Ok(card) => {
                if let Some(open) = &mut asked.open {
                    open.place = card.place as usize;
                }
                Ok(Box::new(card.clone()))
            }
            Err(e) => Err(e.to_string()),
        });
        view.dirty = true;
    }

    /// CARD is what the hub would say of the question that window OS shows, for a picture (`drgnx scene`).
    pub(crate) fn hold_made_card(&mut self, os: u64, card: RuleCard) {
        let view = self.team.views.get(&os);
        if let Some(key) = view.and_then(|v| v.asked.as_ref()).map(|a| a.key.clone()) {
            self.card_told(os, &key, &Ok(card));
        }
        self.sync_agents();
    }

    /// Whether "Allow again…" is open in the card that window OS draws.
    pub(crate) fn agents_choosing(&self, os: u64) -> bool {
        let view = self.team.views.get(&os);
        view.and_then(|v| v.asked.as_ref())
            .is_some_and(Asked::is_open)
    }

    /// The command ID of the choice of the card in window OS, about the agent ROW.
    pub(super) fn allow_again(&mut self, os: u64, id: &str, row: &AgentRow) -> villa::Result<()> {
        let Some(request) = self.team.asked(row).next().cloned() else {
            return Ok(());
        };
        let key = super::key_of(row, &request);
        let pressed = self.team.press.clone();
        let shown = self.windows.get(&os).and_then(|w| w.ask_seen_at);
        if let Some(p) = &pressed
            && (p.held || p.seen.as_ref() != Some(&key))
        {
            return Ok(());
        }
        let Some(view) = self.team.views.get_mut(&os) else {
            return Ok(());
        };
        let Some(asked) = view.asked.as_mut().filter(|a| a.key == key) else {
            return Ok(());
        };
        // a key that gives something waits until the card is seen
        let gives = matches!(id, "agent.allow-again" | "agent.again-yes");
        if pressed.is_some() && gives && asked.young(shown) {
            return Ok(());
        }
        let card = asked.facts.as_ref().and_then(|f| f.as_ref().ok());
        let offered = card.is_some_and(|c| c.off.is_none());
        let first_place = card.map_or(0, |c| c.place as usize);
        let places = card.map_or(0, |c| c.places.len());
        match id {
            "agent.allow-again" => {
                asked.open = Some(Choice {
                    place: first_place,
                    ..Choice::default()
                });
                asked.since = stund::Instant::now();
            }
            _ => {
                let Some(open) = asked.open.as_mut() else {
                    return Ok(());
                };
                match id {
                    "agent.again-back" => asked.open = None,
                    "agent.again-chat" => open.project = false,
                    "agent.again-project" => open.project = offered,
                    "agent.rule-wide" => open.exact = false,
                    "agent.rule-exact" => open.exact = true,
                    "agent.rule-history" => open.history = !open.history,
                    "agent.rule-place-0" => open.place = 0,
                    "agent.rule-place-1" => open.place = 1.min(places.saturating_sub(1)),
                    "agent.rule-place-2" => open.place = 2.min(places.saturating_sub(1)),
                    "agent.again-yes" => {
                        let (choice, card) = (*open, card.cloned());
                        return self.give(os, row, key, choice, card);
                    }
                    _ => {}
                }
            }
        }
        view.dirty = true;
        Ok(())
    }

    /// The yes of the open choice: to the chat as the question offers it, or a rule of the project.
    fn give(
        &mut self,
        os: u64,
        row: &AgentRow,
        key: AskKey,
        choice: Choice,
        card: Option<Box<RuleCard>>,
    ) -> villa::Result<()> {
        if !choice.project {
            return self.answer(os, "agent.allow-chat", None, row);
        }
        let Some(card) = card.filter(|c| c.off.is_none()) else {
            return Ok(());
        };
        // the rule also answers an agent that writes its own copy, as the card says
        let mut params = json!({ "folder": card.folder, "writes": true });
        match (&card.command, card.places.get(choice.place)) {
            (Some(command), _) => {
                params["command"] = json!(command);
                params["only_this"] = json!(choice.exact && !card.only_this.is_empty());
                params["seen"] = json!(card.seen);
            }
            (None, Some(place)) => params["files"] = json!(place.path),
            (None, None) => return Ok(()),
        }
        let undo = Undo::Answer(key.clone());
        self.ask_hub(os, "agent.again-yes", "agents/rules/add", params, undo)?;
        let words = "Allowed in this project";
        self.team.sent.insert(key, words);
        let gone = (row.turn, words.to_owned());
        self.team.gone.insert(row.id.clone(), gone);
        self.team.revision += 1;
        self.agents_home(os);
        Ok(())
    }
}
