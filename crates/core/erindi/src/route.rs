//! The table of calls: the ones queued for a connection that is not proven yet, and the ones sent and not answered.
//! Pure (the time is a parameter), and generic in what a call carries to its caller (`T`).
//!
//! Each call leaves the table exactly once: answered, answered with an error, timed out, or lost with the connection.
//! An answer for an id that is no longer here (a late one) is dropped; it never reaches another call.

use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use stund::Instant;

/// How a call ended.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outcome {
    /// The hub's result.
    Answer(Value),
    /// The hub's error (its wire code and sentence, and its `data` when it has one).
    Error {
        code: String,
        message: String,
        data: Option<Value>,
    },
    /// The deadline passed first.
    Timeout,
    /// The connection ended (or the link was closed) before an answer.
    Lost,
    /// The call was never sent: the connection is of a hub that does not take it.
    Refused,
}

/// A call that left the table.
#[derive(Debug)]
pub(crate) struct Done<T> {
    pub token: T,
    /// The bytes the caller reserved for it.
    pub bytes: usize,
    pub outcome: Outcome,
}

struct Call<T> {
    token: T,
    method: String,
    params: Value,
    due: Instant,
    bytes: usize,
}

pub(crate) struct Route<T> {
    next: u64,
    waiting: VecDeque<Call<T>>,
    sent: HashMap<u64, (T, Instant, usize)>,
}

impl<T> Route<T> {
    pub(crate) fn new() -> Route<T> {
        Route {
            next: 1,
            waiting: VecDeque::new(),
            sent: HashMap::new(),
        }
    }

    /// A call to send when the connection is proven, after the ones queued before it.
    pub(crate) fn submit(
        &mut self,
        token: T,
        method: &str,
        params: Value,
        due: Instant,
        bytes: usize,
    ) {
        self.waiting
            .push_back(Call::new(token, method, params, due, bytes));
    }

    /// A call that goes before every queued one (the subscription: it is sent first on each connection).
    pub(crate) fn submit_first(
        &mut self,
        token: T,
        method: &str,
        params: Value,
        due: Instant,
        bytes: usize,
    ) {
        self.waiting
            .push_front(Call::new(token, method, params, due, bytes));
    }

    /// Every queued call whose method fails TAKEN, as refused: it is not sent.
    pub(crate) fn refuse_waiting(&mut self, taken: impl Fn(&str) -> bool) -> Vec<Done<T>> {
        let mut out = Vec::new();
        let mut kept = VecDeque::with_capacity(self.waiting.len());
        for c in self.waiting.drain(..) {
            if taken(&c.method) {
                kept.push_back(c);
            } else {
                out.push(Done {
                    token: c.token,
                    bytes: c.bytes,
                    outcome: Outcome::Refused,
                });
            }
        }
        self.waiting = kept;
        out
    }

    /// Every queued call, in order, now sent: its id, method and params.
    pub(crate) fn send_all(&mut self) -> Vec<(u64, String, Value)> {
        let mut out = Vec::with_capacity(self.waiting.len());
        while let Some(c) = self.waiting.pop_front() {
            let id = self.next;
            self.next += 1;
            self.sent.insert(id, (c.token, c.due, c.bytes));
            out.push((id, c.method, c.params));
        }
        out
    }

    /// The hub answered ID: the call, once. None for an id that is not here (answered, timed out or lost already).
    pub(crate) fn answer(&mut self, id: u64, outcome: Outcome) -> Option<Done<T>> {
        let (token, _, bytes) = self.sent.remove(&id)?;
        Some(Done {
            token,
            bytes,
            outcome,
        })
    }

    /// Every call, queued or sent, whose deadline is NOW or earlier, as a timeout.
    pub(crate) fn expire(&mut self, now: Instant) -> Vec<Done<T>> {
        let mut out = Vec::new();
        let mut ids: Vec<u64> = self
            .sent
            .iter()
            .filter(|(_, (_, due, _))| *due <= now)
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        for id in ids {
            if let Some(d) = self.answer(id, Outcome::Timeout) {
                out.push(d);
            }
        }
        let mut kept = VecDeque::with_capacity(self.waiting.len());
        for c in self.waiting.drain(..) {
            if c.due <= now {
                out.push(Done {
                    token: c.token,
                    bytes: c.bytes,
                    outcome: Outcome::Timeout,
                });
            } else {
                kept.push_back(c);
            }
        }
        self.waiting = kept;
        out
    }

    /// The connection ended: every sent call is lost (it may or may not have run). The queued ones stay for the next.
    pub(crate) fn lost(&mut self) -> Vec<Done<T>> {
        let mut ids: Vec<u64> = self.sent.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter()
            .filter_map(|id| self.answer(id, Outcome::Lost))
            .collect()
    }

    /// The link ended for good (or gave up): every queued call is lost too.
    pub(crate) fn drain(&mut self) -> Vec<Done<T>> {
        let mut out = self.lost();
        out.extend(self.waiting.drain(..).map(|c| Done {
            token: c.token,
            bytes: c.bytes,
            outcome: Outcome::Lost,
        }));
        out
    }

    /// The earliest deadline of a call in the table: the one thing the link waits on while it is connected and quiet.
    pub(crate) fn next_due(&self) -> Option<Instant> {
        let sent = self.sent.values().map(|(_, due, _)| *due);
        let waiting = self.waiting.iter().map(|c| c.due);
        sent.chain(waiting).min()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.sent.len() + self.waiting.len()
    }
}

impl<T> Call<T> {
    fn new(token: T, method: &str, params: Value, due: Instant, bytes: usize) -> Call<T> {
        Call {
            token,
            method: method.to_owned(),
            params,
            due,
            bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (a model run over random events; the time is a parameter, never read).
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;
    use std::time::Duration;

    #[derive(Clone, Debug)]
    enum Ev {
        /// A new call due in N seconds.
        Submit(u64),
        /// Send what is queued.
        Send,
        /// The hub answers the Nth id it was sent (a late or repeated one too).
        Answer(u64, bool),
        /// The clock moves N seconds and the deadlines fire.
        Tick(u64),
        /// The connection ends.
        Close,
    }

    fn event() -> impl Strategy<Value = Ev> {
        prop_oneof![
            (1u64..20).prop_map(Ev::Submit),
            Just(Ev::Send),
            (1u64..40, any::<bool>()).prop_map(|(id, ok)| Ev::Answer(id, ok)),
            (1u64..10).prop_map(Ev::Tick),
            Just(Ev::Close),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(10_000))]

        /// Review focus 2. Over every interleaving of submit, send, answer (also an id twice, or after its deadline),
        /// deadline and close, and then the link's end: each call leaves the table exactly once, and an answer never
        /// reaches a call it was not for.
        #[test]
        fn every_call_is_answered_exactly_once(evs in proptest::collection::vec(event(), 0..60)) {
            let mut route: Route<u32> = Route::new();
            let mut now = Instant::ORIGIN;
            let mut made = 0u32;
            let mut ended: HashMap<u32, Vec<Outcome>> = HashMap::new();
            // the id each token was sent as
            let mut ids: HashMap<u64, u32> = HashMap::new();
            let mut queued: VecDeque<u32> = VecDeque::new();
            let note =|done: Vec<Done<u32>>, ended: &mut HashMap<u32, Vec<Outcome>>| {
                for d in done {
                    ended.entry(d.token).or_default().push(d.outcome);
                }
            };
            for ev in evs {
                match ev {
                    Ev::Submit(secs) => {
                        route.submit(made, "m", json!({}), now + Duration::from_secs(secs), 1);
                        queued.push_back(made);
                        made += 1;
                    }
                    Ev::Send => {
                        for (id, _, _) in route.send_all() {
                            let token = queued.pop_front().expect("a queued token per sent call");
                            ids.insert(id, token);
                        }
                    }
                    Ev::Answer(id, ok) => {
                        let outcome = if ok {
                            Outcome::Answer(json!(id))
                        } else {
                            Outcome::Error { code: "e".into(), message: String::new(), data: None }
                        };
                        if let Some(d) = route.answer(id, outcome) {
                            prop_assert_eq!(Some(&d.token), ids.get(&id), "an answer reached another call");
                            note(vec![d], &mut ended);
                        }
                    }
                    Ev::Tick(secs) => {
                        now += Duration::from_secs(secs);
                        let done = route.expire(now);
                        // the queued ones that timed out leave the queue too
                        let still: HashSet<u32> = done.iter().map(|d| d.token).collect();
                        queued.retain(|t| !still.contains(t));
                        note(done, &mut ended);
                    }
                    Ev::Close => note(route.lost(), &mut ended),
                }
            }
            note(route.drain(), &mut ended);
            prop_assert_eq!(route.len(), 0);
            prop_assert!(route.next_due().is_none());
            for token in 0..made {
                let outcomes = ended.get(&token).map_or(0, Vec::len);
                prop_assert_eq!(outcomes, 1, "call {} ended {} times: {:?}", token, outcomes, ended.get(&token));
            }
        }
    }

    use std::collections::HashSet;

    #[test]
    fn a_late_answer_reaches_no_one() {
        let mut route: Route<&str> = Route::new();
        let now = Instant::ORIGIN;
        route.submit("a", "m", json!({}), now + Duration::from_secs(1), 3);
        let sent = route.send_all();
        let id = sent[0].0;
        let timed = route.expire(now + Duration::from_secs(2));
        assert_eq!(timed.len(), 1);
        assert_eq!(timed[0].outcome, Outcome::Timeout);
        assert!(route.answer(id, Outcome::Answer(json!(1))).is_none());
    }
}
