//! What the hub says of the agents' changes, one copy for all windows (docs/develop/review.md, "In the editor"). A view says
//! at each turn what it shows ([`Feed::want`]). What is not here yet, or is out of date, is asked for one time; what nobody
//! shows goes. Nothing here has a time to live: the bus store `edits` says what changed, and another connection of the hub
//! makes all of it old.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use runstav::methods::review::{
    Card, ReviewFiles, ReviewText, Telling, Turns, UndoChoice, UndoRun, UndoRuns,
};
use serde_json::{Value, json};

/// Which changes an undo takes, as a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Choice {
    /// The step of this block of the conversation.
    Step(u64),
    /// The turn with this number.
    Turn(u64),
    Session,
}

impl Choice {
    pub(super) fn wire(self) -> UndoChoice {
        match self {
            Choice::Step(entry) => UndoChoice::Step { entry },
            Choice::Turn(turn) => UndoChoice::Turn { turn },
            Choice::Session => UndoChoice::Session,
        }
    }

    pub(super) fn of(wire: &UndoChoice) -> Choice {
        match wire {
            UndoChoice::Step { entry } => Choice::Step(*entry),
            UndoChoice::Turn { turn } => Choice::Turn(*turn),
            UndoChoice::Session => Choice::Session,
        }
    }

    /// The key of the tab that shows the card of this choice of SESSION.
    pub(super) fn key(self, session: &str) -> String {
        match self {
            Choice::Step(entry) => format!("step:{entry}:{session}"),
            Choice::Turn(turn) => format!("turn:{turn}:{session}"),
            Choice::Session => format!("session:0:{session}"),
        }
    }

    /// The session and the choice of the tab with the key KEY.
    pub(super) fn of_key(key: &str) -> Option<(String, Choice)> {
        let mut parts = key.splitn(3, ':');
        let (kind, number, session) = (parts.next()?, parts.next()?, parts.next()?);
        let number = number.parse().ok()?;
        let choice = match kind {
            "step" => Choice::Step(number),
            "turn" => Choice::Turn(number),
            "session" => Choice::Session,
            _ => return None,
        };
        (!session.is_empty()).then(|| (session.to_owned(), choice))
    }
}

/// Something that the hub knows and a view shows.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Want {
    /// The files that a session changed, the reviewed ones too.
    Files(String),
    /// One file of the review of a session.
    Text(String, String),
    Card(String, Choice),
    Turns(String),
    /// What the next message to a session tells its agent.
    Told(String),
    /// The undos that run and those that the user has not seen.
    Runs,
    Run(u64),
}

/// The hub's answer to a [`Want`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Answer {
    Files(ReviewFiles),
    Text(ReviewText),
    Card(Card),
    Turns(Turns),
    Told(Telling),
    Runs(UndoRuns),
    Run(UndoRun),
}

impl Want {
    fn session(&self) -> Option<&str> {
        match self {
            Want::Files(s) | Want::Text(s, _) | Want::Card(s, _) | Want::Turns(s) => Some(s),
            Want::Told(s) => Some(s),
            Want::Runs | Want::Run(_) => None,
        }
    }

    /// The method that answers it, and its parameters.
    pub(super) fn call(&self) -> (&'static str, Value) {
        match self {
            Want::Files(session) => ("review/files", json!({ "session": session, "all": true })),
            Want::Text(session, path) => {
                ("review/file", json!({ "session": session, "path": path }))
            }
            Want::Card(session, choice) => (
                "undo/card",
                json!({ "session": session, "choice": choice.wire() }),
            ),
            Want::Turns(session) => ("undo/turns", json!({ "session": session })),
            Want::Told(session) => ("undo/told", json!({ "session": session })),
            Want::Runs => ("undo/runs", json!({})),
            Want::Run(operation) => ("undo/state", json!({ "operation": operation })),
        }
    }

    /// The answer VALUE to this question, in its own shape.
    pub(super) fn answer(&self, value: Value) -> Result<Answer, String> {
        let got = match self {
            Want::Files(_) => serde_json::from_value(value).map(Answer::Files),
            Want::Text(..) => serde_json::from_value(value).map(Answer::Text),
            Want::Card(..) => serde_json::from_value(value).map(Answer::Card),
            Want::Turns(_) => serde_json::from_value(value).map(Answer::Turns),
            Want::Told(_) => serde_json::from_value(value).map(Answer::Told),
            Want::Runs => serde_json::from_value(value).map(Answer::Runs),
            Want::Run(_) => serde_json::from_value(value).map(Answer::Run),
        };
        // the error of the shape can have a part of a text in it
        got.map_err(|_| "The hub answered in a way that this editor does not know.".to_owned())
    }
}

#[derive(Default)]
struct Held {
    answer: Option<Arc<Answer>>,
    /// When the answer came, in seconds since the epoch.
    at: f64,
    /// Why the last question had no answer.
    failed: Option<String>,
    /// The number of the question that is on its way.
    asked: Option<u64>,
    /// The answer is not the last word: it is asked for again.
    stale: bool,
    revision: u64,
    used: bool,
    /// A view that the user can see has it.
    shows: bool,
}

/// What a view gets for a [`Want`].
#[derive(Clone, Default)]
pub(crate) struct Got {
    pub answer: Option<Arc<Answer>>,
    pub at: f64,
    pub failed: Option<String>,
    /// Another number for another answer; 0: there is none.
    pub revision: u64,
}

macro_rules! of_answer {
    ($name:ident, $kind:ident, $what:ty) => {
        pub fn $name(&self) -> Option<&$what> {
            match self.answer.as_deref() {
                Some(Answer::$kind(a)) => Some(a),
                _ => None,
            }
        }
    };
}

impl Got {
    of_answer!(files, Files, ReviewFiles);
    of_answer!(text, Text, ReviewText);
    of_answer!(card, Card, Card);
    of_answer!(turns, Turns, Turns);
    of_answer!(told, Told, Telling);
    of_answer!(runs, Runs, UndoRuns);
    of_answer!(run, Run, UndoRun);
}

/// All that is held.
#[derive(Default)]
pub(crate) struct Feed {
    held: BTreeMap<Want, Held>,
    /// The connection of the hub that the answers are from.
    connection: Option<u64>,
    last: u64,
    /// Another number after each answer.
    revision: u64,
    /// A picture's own answers: nobody is asked, and nothing goes.
    pub made: bool,
}

impl Feed {
    /// A view shows WANT: what is known of it now. It is asked for in [`Feed::next`] when it has to be.
    pub fn want(&mut self, want: &Want) -> Got {
        self.look(want, true)
    }

    /// A view has WANT, and SHOWS it now or is behind another tab. What nobody sees is kept, and not asked for again.
    pub fn look(&mut self, want: &Want, shows: bool) -> Got {
        let held = match self.held.get_mut(want) {
            Some(held) => held,
            None => self.held.entry(want.clone()).or_default(),
        };
        held.used = true;
        held.shows |= shows;
        held.got()
    }

    /// What is known of WANT, which another part of the turn shows.
    pub fn peek(&self, want: &Want) -> Got {
        self.held.get(want).map(Held::got).unwrap_or_default()
    }

    /// The questions to ask now, each with its number, when the hub answers on CONNECTION. What no view showed since the
    /// last time goes.
    pub fn next(&mut self, connection: Option<u64>) -> Vec<(u64, Want)> {
        if self.made {
            return Vec::new();
        }
        if connection.is_some() && self.connection != connection {
            self.connection = connection;
            for held in self.held.values_mut() {
                // the question went with the connection
                (held.asked, held.failed, held.stale) = (None, None, true);
            }
        }
        self.held.retain(|_, held| std::mem::take(&mut held.used));
        if connection.is_none() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (want, held) in &mut self.held {
            let new = held.answer.is_none() && held.failed.is_none();
            let shows = std::mem::take(&mut held.shows);
            if shows && held.asked.is_none() && (new || held.stale) {
                self.last += 1;
                (held.asked, held.stale) = (Some(self.last), false);
                out.push((self.last, want.clone()));
            }
        }
        out
    }

    /// The answer to the question NUMBER of WANT came at AT; whether something is another one now.
    pub fn answered(
        &mut self,
        want: &Want,
        number: u64,
        answer: Result<Answer, String>,
        at: f64,
    ) -> bool {
        let Some(held) = self.held.get_mut(want).filter(|h| h.asked == Some(number)) else {
            return false;
        };
        held.asked = None;
        held.takes(answer, at, &mut self.revision)
    }

    /// The hub's answer to an act says what WANT is now.
    pub fn put(&mut self, want: Want, answer: Answer, at: f64) {
        let held = self.held.entry(want).or_default();
        held.used = true;
        held.takes(Ok(answer), at, &mut self.revision);
    }

    /// The changes of SESSIONS and the undos OPERATIONS are other ones now.
    pub fn changed(&mut self, sessions: &BTreeSet<String>, operations: &BTreeSet<u64>) {
        for (want, held) in &mut self.held {
            held.stale |= match want {
                Want::Runs => true,
                Want::Run(operation) => operations.contains(operation),
                other => other.session().is_some_and(|s| sessions.contains(s)),
            };
        }
    }

    /// What is held of SESSION is asked for again: something was done here.
    pub fn again(&mut self, session: &str) {
        for (want, held) in &mut self.held {
            held.stale |= want.session().is_none_or(|s| s == session);
        }
    }

    /// Nobody knows what changed, or the user asks for all of it again.
    pub fn all(&mut self) {
        for held in self.held.values_mut() {
            held.stale = true;
        }
    }
}

impl Held {
    fn got(&self) -> Got {
        Got {
            answer: self.answer.clone(),
            at: self.at,
            failed: self.failed.clone(),
            revision: self.revision,
        }
    }

    fn takes(&mut self, answer: Result<Answer, String>, at: f64, last: &mut u64) -> bool {
        match answer {
            Ok(new) => {
                self.failed = None;
                self.at = at;
                if self.answer.as_deref() == Some(&new) {
                    return false;
                }
                self.answer = Some(Arc::new(new));
            }
            Err(why) if self.failed.as_ref() == Some(&why) => return false,
            Err(why) => self.failed = Some(why),
        }
        *last += 1;
        self.revision = *last;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs() -> Answer {
        Answer::Runs(UndoRuns { runs: Vec::new() })
    }

    fn told(names: &[&str]) -> Answer {
        Answer::Told(Telling {
            entries: vec![1],
            names: names.iter().map(|n| (*n).to_owned()).collect(),
            put_back: false,
        })
    }

    #[test]
    fn a_key_of_a_card_gives_its_session_and_its_choice_back() {
        for choice in [Choice::Step(4), Choice::Turn(7), Choice::Session] {
            let key = choice.key("agent:with:colons");
            assert_eq!(
                Choice::of_key(&key),
                Some(("agent:with:colons".to_owned(), choice))
            );
            assert_eq!(Choice::of(&choice.wire()), choice);
        }
        assert_eq!(Choice::of_key("turn:x:s"), None);
        assert_eq!(Choice::of_key("turn:1:"), None);
        assert_eq!(Choice::of_key("review"), None);
    }

    #[test]
    fn a_thing_that_shows_is_asked_for_one_time_and_goes_when_nobody_shows_it() {
        let mut feed = Feed::default();
        let want = Want::Told("s".to_owned());
        assert!(feed.want(&want).answer.is_none());
        let asked = feed.next(Some(1));
        assert_eq!(asked.len(), 1);
        feed.want(&want);
        assert!(feed.next(Some(1)).is_empty(), "the question is on its way");
        assert!(feed.answered(&want, asked[0].0, Ok(told(&["a"])), 1.0));
        assert!(feed.want(&want).told().is_some());
        assert!(feed.next(Some(1)).is_empty());
        assert!(feed.next(Some(1)).is_empty());
        assert!(feed.peek(&want).answer.is_none(), "nobody showed it");
    }

    #[test]
    fn a_change_during_a_question_is_asked_for_after_it() {
        let mut feed = Feed::default();
        let want = Want::Told("s".to_owned());
        feed.want(&want);
        let first = feed.next(Some(1))[0].0;
        feed.changed(&BTreeSet::from(["s".to_owned()]), &BTreeSet::new());
        feed.want(&want);
        assert!(feed.next(Some(1)).is_empty());
        feed.answered(&want, first, Ok(told(&["old"])), 1.0);
        feed.want(&want);
        let second = feed.next(Some(1));
        assert_eq!(second.len(), 1);
        assert!(!feed.answered(&want, first, Ok(told(&["late"])), 2.0));
        assert_eq!(
            feed.want(&want).told().map(|t| t.names[0].clone()),
            Some("old".to_owned())
        );
    }

    #[test]
    fn another_connection_asks_again_and_keeps_what_shows() {
        let mut feed = Feed::default();
        feed.want(&Want::Runs);
        let number = feed.next(Some(1))[0].0;
        feed.answered(&Want::Runs, number, Ok(runs()), 1.0);
        feed.want(&Want::Runs);
        assert!(feed.next(None).is_empty());
        assert!(feed.want(&Want::Runs).runs().is_some());
        assert_eq!(feed.next(Some(2)).len(), 1);
    }

    #[test]
    fn a_question_that_failed_waits_for_a_reason_to_ask_again() {
        let mut feed = Feed::default();
        feed.want(&Want::Runs);
        let number = feed.next(Some(1))[0].0;
        assert!(feed.answered(&Want::Runs, number, Err("no".to_owned()), 1.0));
        assert_eq!(feed.want(&Want::Runs).failed.as_deref(), Some("no"));
        assert!(feed.next(Some(1)).is_empty());
        feed.want(&Want::Runs);
        feed.all();
        assert_eq!(feed.next(Some(1)).len(), 1);
    }
}
