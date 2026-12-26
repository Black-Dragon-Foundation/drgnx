//! What the queue's owner thread spends on each kind of message (the owner's diagnostics; a proof run of 2026-12-12 stalled
//! it for seconds a batch and nothing said which message did it). The owner times each message under its kind: a runner's
//! frame by its `t` word (`row`, `finished`), the rest by what they are (`ask`, `tick`). The table lives under a lock of its
//! own, held for one update or one copy, so the stall dump reads it while the owner is busy; the dump names the kind the
//! owner is in now and how long, and the kinds by the time they took.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

/// What one kind has taken: how many messages, their total, and the longest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spent {
    pub count: u64,
    pub total: Duration,
    pub longest: Duration,
}

#[derive(Default)]
struct State {
    by: BTreeMap<String, Spent>,
    /// The message the owner handles now.
    now: Option<Hand>,
}

/// The message in the owner's hand: its kind, and when it began on the real clock (the dump's) and on the clock that an
/// ask's bound runs on.
struct Hand {
    kind: String,
    real: stund::real::Instant,
    at: stund::Instant,
}

/// The owner's table of [`Spent`] by kind.
#[derive(Default)]
pub struct Kinds {
    state: Mutex<State>,
}

/// The `t` word of a frame's text as `Frame::loggable` writes it (`{"t":"row",...}`).
pub fn tag_of(text: &str) -> Option<String> {
    let at = text.find("\"t\":\"")? + 5;
    let rest = &text[at..];
    Some(rest[..rest.find('"')?].to_string())
}

impl Kinds {
    /// The owner begins a message of KIND.
    pub fn begin(&self, kind: &str) {
        saman::lock(&self.state).now = Some(Hand {
            kind: kind.to_string(),
            real: crate::clock::real_now(),
            at: stund::Instant::now(),
        });
    }

    /// The message of KIND the owner began ended, after TOOK.
    pub fn end(&self, kind: &str, took: Duration) {
        let mut s = saman::lock(&self.state);
        s.now = None;
        let e = s.by.entry(kind.to_string()).or_default();
        e.count += 1;
        e.total += took;
        e.longest = e.longest.max(took);
    }

    /// What the messages of KIND have taken since the owner began (a test reads it; the dump reads [`Kinds::text`]).
    #[cfg(test)]
    pub fn spent(&self, kind: &str) -> Spent {
        saman::lock(&self.state)
            .by
            .get(kind)
            .copied()
            .unwrap_or_default()
    }

    /// How many messages the owner has ended since it began: it grows when the owner makes progress.
    pub fn ended(&self) -> u64 {
        saman::lock(&self.state).by.values().map(|e| e.count).sum()
    }

    /// The kind the owner has in hand now and for how long on the clock of the asks, none when it waits for a message.
    pub fn in_hand(&self) -> Option<(String, Duration)> {
        let s = saman::lock(&self.state);
        s.now.as_ref().map(|h| {
            let took = stund::Instant::now().saturating_duration_since(h.at);
            (h.kind.clone(), took)
        })
    }

    /// The kind in hand now and for how long, and the TOP kinds by total time: the lines of the stall dump.
    pub fn text(&self, top: usize) -> String {
        let s = saman::lock(&self.state);
        let mut lines = vec![match &s.now {
            Some(h) => {
                format!(
                    "in hand: {}, for {} ms",
                    h.kind,
                    h.real.elapsed().as_millis()
                )
            }
            None => "in hand: nothing".to_string(),
        }];
        let mut by: Vec<(&String, &Spent)> = s.by.iter().collect();
        by.sort_by(|a, b| b.1.total.cmp(&a.1.total).then(a.0.cmp(b.0)));
        for (kind, e) in by.into_iter().take(top) {
            lines.push(format!(
                "{kind}: {} messages, {} ms in all, the longest {} ms",
                e.count,
                e.total.as_millis(),
                e.longest.as_millis()
            ));
        }
        lines.join("\n")
    }
}

/// The named steps of one message the owner handles, timed on the real clock: a message that takes [`SLOW_MESSAGE`] or
/// more writes one row that says which step took the time (the stall dump names the kind, this names the step).
pub struct Steps {
    what: &'static str,
    began: stund::real::Instant,
    last: stund::real::Instant,
    rows: Vec<(&'static str, Duration)>,
}

/// A message that takes this long or more has the row of its steps in the log.
pub const SLOW_MESSAGE: Duration = Duration::from_millis(200);

impl Steps {
    /// The steps of a message of kind WHAT, from now.
    pub fn begin(what: &'static str) -> Steps {
        let now = crate::clock::real_now();
        Steps {
            what,
            began: now,
            last: now,
            rows: Vec::new(),
        }
    }

    /// The step NAME ended now: it took the time since the last step ended.
    pub fn step(&mut self, name: &'static str) {
        let now = crate::clock::real_now();
        self.rows
            .push((name, now.saturating_duration_since(self.last)));
        self.last = now;
    }

    /// The message ended: when it was slow, one row names every step and its time, for JOB.
    pub fn end(self, job: &str) {
        let total = self.last.saturating_duration_since(self.began);
        if total >= SLOW_MESSAGE {
            let steps: Vec<String> = self
                .rows
                .iter()
                .map(|(n, d)| format!("{n} {} ms", d.as_millis()))
                .collect();
            tracing::warn!(
                "runners: a slow {} message of {job}: {} ms in all; {}",
                self.what,
                total.as_millis(),
                steps.join(", ")
            );
        }
    }
}

/// The kind of one batch that took the most (its total), for the warning of a slow batch: `kind: N messages, M ms`.
pub fn slowest(spent: &BTreeMap<String, Spent>) -> Option<String> {
    let (kind, e) = spent.iter().max_by_key(|(_, e)| e.total)?;
    Some(format!(
        "{kind}: {} messages, {} ms, the longest {} ms",
        e.count,
        e.total.as_millis(),
        e.longest.as_millis()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure (the owner's diagnostics): the word of a frame, the kinds ranked by their total time, the slowest kind of a
    // batch named
    #[test]
    fn the_dump_names_the_kinds_by_their_time() {
        assert_eq!(
            tag_of(r#"{"t":"row","r":{"job":"x"},"name":"a"}"#).as_deref(),
            Some("row")
        );
        assert_eq!(tag_of("no word"), None);
        let k = Kinds::default();
        k.begin("row");
        assert!(k.text(3).starts_with("in hand: row, for "));
        k.end("row", Duration::from_millis(5));
        k.begin("row");
        k.end("row", Duration::from_millis(7));
        k.begin("finished");
        k.end("finished", Duration::from_millis(2000));
        let text = k.text(1);
        assert_eq!(
            text,
            "in hand: nothing\nfinished: 1 messages, 2000 ms in all, the longest 2000 ms"
        );
        let all = k.text(5);
        assert!(
            all.contains("row: 2 messages, 12 ms in all, the longest 7 ms"),
            "{all}"
        );
        let mut batch = BTreeMap::new();
        batch.insert(
            "row".to_string(),
            Spent {
                count: 255,
                total: Duration::from_millis(30),
                longest: Duration::from_millis(1),
            },
        );
        batch.insert(
            "finished".to_string(),
            Spent {
                count: 1,
                total: Duration::from_millis(1900),
                longest: Duration::from_millis(1900),
            },
        );
        assert_eq!(
            slowest(&batch).as_deref(),
            Some("finished: 1 messages, 1900 ms, the longest 1900 ms")
        );
        assert_eq!(slowest(&BTreeMap::new()), None);
    }
}
