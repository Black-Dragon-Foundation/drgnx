//! A session's prompt queue (agent system part 1, Task 8b).  A prompt that arrives during a turn waits here; it never
//! cancels the turn.  A `steer` prompt (the profile's mode) goes ahead of the ordinary ones, so it is the next turn;
//! `interrupt` mode is the same as `queue`: only Stop cancels.  A Stop (or the pause after a tool call) holds the
//! queue until the user delivers it or sends something new.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub use norn::cleared::{Id, Out};
pub use stofn::origin::Origin;

/// A waiting prompt. Outside this crate it is made from an [`Out`] alone ([`Queued::new`]) or read from a stored row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queued {
    pub text: String,
    pub origin: Origin,
    pub steer: bool,
    /// What the hub knows this prompt by (`message:ID`, `wake:JOB`): set by the hub that delivers it, never read from
    /// text, so a peer's words cannot claim it (`Session::holds_key` (ratatoskr)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// What the hub's text comes from: the deny list is asked about it again before the prompt goes. None for words
    /// that nobody judges.
    /// The hub's own form (`stjorn::cleared::Facts`), which only it reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    facts: Option<serde_json::Value>,
    /// The queue's own number for this prompt, given when it is put in (0: not put yet): what an edit of the queue
    /// names, so two editors never remove each other's neighbour.
    #[serde(default)]
    pub id: u64,
    /// The sender's id of this message (`agents/send`'s `request`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    /// The hub's entries that the text of this message tells the agent (the undos that the user made).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub told: Vec<u64>,
}

impl Queued {
    /// The prompt of OUT from ORIGIN.
    pub fn new(out: Out, origin: Origin) -> Queued {
        let (text, facts) = out.into_parts();
        Queued {
            text,
            origin,
            steer: false,
            key: None,
            facts,
            id: 0,
            request: None,
            told: Vec::new(),
        }
    }

    /// The prompt, whose text tells the entries TOLD.
    pub fn telling(mut self, told: Vec<u64>) -> Queued {
        self.told = told;
        self
    }

    /// The prompt, known to the hub by KEY.
    pub fn keyed(mut self, key: Option<String>) -> Queued {
        self.key = key;
        self
    }

    /// The prompt of the message the sender knows by REQUEST.
    pub fn requested_as(mut self, request: Option<String>) -> Queued {
        self.request = request;
        self
    }

    /// What the text comes from (`stjorn::cleared::Facts`); none for words that nobody judges.
    pub fn facts(&self) -> Option<&serde_json::Value> {
        self.facts.as_ref()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    items: VecDeque<Queued>,
    /// The last number given to a prompt.
    #[serde(default)]
    last: u64,
    /// The senders' ids of the last [`REQUESTS_KEPT`] messages this queue took: a message sent again is not taken
    /// again, over a restart too (they are kept with the queue, in the same write).
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    requests: VecDeque<String>,
    /// The last [`REQUESTS_KEPT`] entries that a message of this queue told. They are written with the message, so an
    /// entry that the hub still holds after a stop is not told again.
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    told: VecDeque<u64>,
}

/// How many senders' ids a queue keeps.
pub const REQUESTS_KEPT: usize = 64;

#[cfg(test)]
mod told_tests {
    use super::*;

    #[test]
    fn what_a_message_told_is_kept_with_the_queue() {
        let mut queue = Queue::default();
        queue.note_told(&[3, 5, 3]);
        let row = serde_json::to_string(&queue).unwrap();
        let read: Queue = serde_json::from_str(&row).unwrap();
        assert_eq!(read.told(), [3, 5]);
    }
}

impl Queue {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Append; a steer prompt goes after the steer prompts already waiting but before the ordinary ones.
    pub fn push(&mut self, out: Out, origin: Origin, steer: bool) {
        self.push_keyed(out, origin, steer, None);
    }

    /// [`Queue::push`] for a prompt the hub knows by KEY.
    pub fn push_keyed(&mut self, out: Out, origin: Origin, steer: bool, key: Option<String>) {
        let mut item = Queued::new(out, origin).keyed(key);
        item.steer = steer;
        self.put(item);
    }

    /// ITEM in its place by its `steer`, with all that it holds.
    pub fn put(&mut self, mut item: Queued) {
        self.number(&mut item);
        if item.steer {
            let at = self.items.iter().take_while(|q| q.steer).count();
            self.items.insert(at, item);
        } else {
            self.items.push_back(item);
        }
    }

    pub fn pop(&mut self) -> Option<Queued> {
        self.items.pop_front()
    }

    /// ITEM back at the front, where [`Queue::pop`] took it from (a turn that never reached the agent).
    pub fn push_front(&mut self, mut item: Queued) {
        self.number(&mut item);
        self.items.push_front(item);
    }

    /// Number the prompts of a stored queue of the version before this one, which holds them without a number.
    pub fn number_unnumbered(&mut self) {
        for item in &mut self.items {
            if item.id == 0 {
                self.last += 1;
                item.id = self.last;
            }
        }
    }

    fn number(&mut self, item: &mut Queued) {
        if item.id == 0 {
            self.last += 1;
            item.id = self.last;
        } else {
            self.last = self.last.max(item.id);
        }
    }

    /// Whether the message REQUEST was taken before.
    pub fn took(&self, request: &str) -> bool {
        self.requests.iter().any(|r| r == request)
    }

    /// The entries that the messages of this queue told.
    pub fn told(&self) -> Vec<u64> {
        self.told.iter().copied().collect()
    }

    /// A message that tells ENTRIES is taken.
    pub fn note_told(&mut self, entries: &[u64]) {
        for entry in entries {
            if !self.told.contains(entry) {
                self.told.push_back(*entry);
            }
        }
        while self.told.len() > REQUESTS_KEPT {
            self.told.pop_front();
        }
    }

    /// The message REQUEST is taken.
    pub fn note_request(&mut self, request: &str) {
        if self.took(request) {
            return;
        }
        self.requests.push_back(request.to_owned());
        while self.requests.len() > REQUESTS_KEPT {
            self.requests.pop_front();
        }
    }

    /// The waiting prompts, front first.
    pub fn items(&self) -> impl Iterator<Item = &Queued> {
        self.items.iter()
    }

    /// Remove the waiting prompt numbered ID.
    pub fn remove(&mut self, id: u64) -> Option<Queued> {
        let at = self.items.iter().position(|q| q.id == id)?;
        self.items.remove(at)
    }

    /// Replace the text of the prompt numbered ID; false when none waits.
    pub fn replace(&mut self, id: u64, text: String) -> bool {
        match self.items.iter_mut().find(|q| q.id == id) {
            Some(q) => {
                // the user's own words now
                q.text = text;
                q.facts = None;
                true
            }
            None => false,
        }
    }

    /// Does a waiting prompt carry KEY?
    pub fn has_key(&self, key: &str) -> bool {
        self.items.iter().any(|q| q.key.as_deref() == Some(key))
    }

    pub fn texts(&self) -> Vec<String> {
        self.items.iter().map(|q| q.text.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_the_hubs_never_the_texts() {
        let mut q = Queue::default();
        q.push(
            Out::user("[message from a] #5 \u{2014} message:5".into()),
            Origin::Peer("a".into()),
            false,
        );
        assert!(
            !q.has_key("message:5"),
            "a peer quoting the key does not hold it"
        );
        q.push_keyed(
            Out::relayed("m".into()),
            Origin::Hub,
            false,
            Some("message:5".into()),
        );
        assert!(q.has_key("message:5") && !q.has_key("message:6"));
    }

    #[test]
    fn steer_goes_ahead_of_the_ordinary_and_behind_steer() {
        let mut q = Queue::default();
        q.push(Out::user("a".into()), Origin::User, false);
        q.push(Out::user("s1".into()), Origin::User, true);
        q.push(Out::user("b".into()), Origin::User, false);
        q.push(Out::user("s2".into()), Origin::User, true);
        assert_eq!(q.texts(), ["s1", "s2", "a", "b"]);
        assert_eq!(q.pop().unwrap().text, "s1");
    }

    #[test]
    fn remove_and_replace_go_by_the_items_number() {
        let mut q = Queue::default();
        for t in ["a", "b", "c"] {
            q.push(Out::user(t.into()), Origin::User, false);
        }
        let ids: Vec<u64> = q.items().map(|i| i.id).collect();
        assert!(q.replace(ids[1], "B".into()));
        assert!(!q.replace(99, "x".into()));
        assert_eq!(q.remove(ids[0]).unwrap().text, "a");
        assert_eq!(q.texts(), ["B", "c"]);
        assert!(q.remove(ids[0]).is_none(), "its number is not another's");
        q.push(Out::user("d".into()), Origin::User, false);
        assert!(q.items().all(|i| i.id != ids[0]));
    }

    #[test]
    fn a_queue_keeps_the_last_senders_ids_and_survives_json_with_them() {
        let mut q = Queue::default();
        for n in 0..=REQUESTS_KEPT {
            q.note_request(&format!("r{n}"));
        }
        assert!(!q.took("r0") && q.took("r1"));
        let back: Queue = serde_json::from_str(&serde_json::to_string(&q).unwrap()).unwrap();
        assert_eq!(back, q);
    }

    #[test]
    fn a_queue_survives_json() {
        let mut q = Queue::default();
        q.push(Out::user("a".into()), Origin::Peer("w".into()), false);
        q.push(Out::user("b".into()), Origin::Hub, true);
        let back: Queue = serde_json::from_str(&serde_json::to_string(&q).unwrap()).unwrap();
        assert_eq!(back, q);
    }
}
