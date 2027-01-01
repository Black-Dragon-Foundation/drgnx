//! The one copy of the hub's agents over the answers that can come in any order.
//!
//! test-pattern: table

use std::collections::VecDeque;

use serde_json::json;

use super::*;

fn row(id: &str, name: &str) -> AgentRow {
    super::super::rows::made(id, json!({ "name": name })).expect("a row of the hub")
}

fn answer(instance: &str, version: u64, rows: &[(&str, &str)]) -> Result<Rows, String> {
    Ok(Rows {
        instance: instance.to_owned(),
        version,
        project: None,
        rows: rows.iter().map(|(id, name)| row(id, name)).collect(),
        others: Vec::new(),
        unwatched: false,
    })
}

fn ids(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|i| (*i).to_owned()).collect()
}

fn names(f: &Feed) -> Vec<&str> {
    f.rows().map(|r| r.name.as_str()).collect()
}

/// A feed that read the rows a and b at version 5 of the hub "one".
fn read(last: &mut u64) -> Feed {
    let mut f = Feed::new(PathBuf::from("/srv/aurora"), 1);
    let ask = f.next(last).expect("the first question");
    assert_eq!(ask.ids, None, "the first question is for all rows");
    assert!(!f.read(), "nobody knows the agents yet");
    let got = answer("one", 5, &[("a", "Claude"), ("b", "Codex")]);
    assert_eq!(f.answered(ask.number, &got), Taken::Rows);
    f
}

// Proves: an answer that is older than what is here changes nothing, and its rows are asked for again.
#[test]
fn an_older_answer_never_replaces_a_newer_row() {
    let mut last = 0;
    let mut f = read(&mut last);
    f.changed(ids(&["a"]));
    let ask = f.next(&mut last).expect("a question for the changed row");
    assert_eq!(ask.ids, Some(vec!["a".to_owned()]));
    let old = answer("one", 4, &[("a", "Old")]);
    assert_eq!(f.answered(ask.number, &old), Taken::Nothing);
    assert_eq!(names(&f), ["Claude", "Codex"]);
    let again = f.next(&mut last).expect("the row is asked for again");
    assert_eq!(again.ids, Some(vec!["a".to_owned()]));
    let new = answer("one", 6, &[("a", "New")]);
    assert_eq!(f.answered(again.number, &new), Taken::Rows);
    assert_eq!(names(&f), ["New", "Codex"]);
}

// Proves: an answer to a question that is not the one that waits is none, also one of a connection that ended.
#[test]
fn an_answer_of_an_old_connection_is_none() {
    let mut last = 0;
    let mut f = read(&mut last);
    f.changed(ids(&["b"]));
    let old = f.next(&mut last).expect("a question");
    f.connected(2);
    let late = answer("one", 9, &[]);
    assert_eq!(f.answered(old.number, &late), Taken::Nothing);
    assert_eq!(names(&f), ["Claude", "Codex"]);
    let all = f.next(&mut last).expect("all rows are read again");
    assert_eq!(all.ids, None);
    // another life of the hub counts its versions from the start
    let new = answer("two", 1, &[("c", "Kimi")]);
    assert_eq!(f.answered(all.number, &new), Taken::Rows);
    assert_eq!(names(&f), ["Kimi"]);
}

// Proves: a part of the rows of another life of the hub does not mix with the old ones: all are read.
#[test]
fn a_part_of_another_hubs_rows_asks_for_all() {
    let mut last = 0;
    let mut f = read(&mut last);
    f.changed(ids(&["a"]));
    let ask = f.next(&mut last).expect("a question");
    let other = answer("two", 1, &[("a", "Other")]);
    assert_eq!(f.answered(ask.number, &other), Taken::Nothing);
    assert_eq!(names(&f), ["Claude", "Codex"]);
    assert_eq!(f.next(&mut last).expect("a question").ids, None);
}

// Proves: one question at a time is on its way, and what changed meanwhile goes together in the next one.
#[test]
fn changes_during_a_question_go_in_the_next_one() {
    let mut last = 0;
    let mut f = read(&mut last);
    f.changed(ids(&["a"]));
    let ask = f.next(&mut last).expect("a question");
    f.changed(ids(&["b"]));
    f.changed(ids(&["c"]));
    assert_eq!(f.next(&mut last), None);
    f.answered(ask.number, &answer("one", 6, &[("a", "Claude")]));
    let next = f.next(&mut last).expect("the next question");
    assert_eq!(next.ids, Some(vec!["b".to_owned(), "c".to_owned()]));
    // b has no row any more: it left the list; a was not asked for and stays
    f.answered(next.number, &answer("one", 7, &[("c", "Kimi")]));
    assert_eq!(names(&f), ["Claude", "Kimi"]);
    assert_eq!(f.next(&mut last), None);
}

// Proves: more agents than one question may name are read all together.
#[test]
fn too_many_changes_read_all_rows() {
    let mut last = 0;
    let mut f = read(&mut last);
    let many: BTreeSet<String> = (0..=MOST).map(|i| i.to_string()).collect();
    f.changed(many);
    assert_eq!(f.next(&mut last).expect("a question").ids, None);
}

// Proves: a question that got no answer is asked again at the next event, never at once and again and again.
#[test]
fn a_failed_question_waits_for_the_next_event() {
    let mut last = 0;
    let mut f = read(&mut last);
    f.changed(ids(&["a"]));
    let ask = f.next(&mut last).expect("a question");
    let failed = Err("The hub is busy.".to_owned());
    let said = Taken::Failed("The hub is busy.".to_owned());
    assert_eq!(f.answered(ask.number, &failed), said);
    assert_eq!(f.next(&mut last), None);
    f.changed(ids(&["b"]));
    let again = f.next(&mut last).expect("a question");
    assert_eq!(again.ids, Some(vec!["a".to_owned(), "b".to_owned()]));
}

/// The hub of the random test: its rows, and what is on the way to the editor on the connection that is open.
#[derive(Default)]
struct Hub {
    life: u64,
    version: u64,
    connection: u64,
    rows: BTreeMap<String, String>,
    events: VecDeque<BTreeSet<String>>,
    /// The question that the hub did not read yet, and the answers that did not arrive yet.
    asked: Option<Ask>,
    answers: VecDeque<(u64, Result<Rows, String>)>,
}

impl Hub {
    fn change(&mut self, id: String, there: bool) {
        self.version += 1;
        if there {
            let name = format!("{}.{}", self.life, self.version);
            self.rows.insert(id.clone(), name);
        } else {
            self.rows.remove(&id);
        }
        self.events.push_back(BTreeSet::from([id]));
    }

    /// The hub answers the question with the rows of now.
    fn answer(&mut self) {
        let Some(ask) = self.asked.take() else {
            return;
        };
        let wanted = |id: &String| ask.ids.as_ref().is_none_or(|ids| ids.contains(id));
        let rows: Vec<(&str, &str)> = self
            .rows
            .iter()
            .filter(|(id, _)| wanted(id))
            .map(|(id, name)| (id.as_str(), name.as_str()))
            .collect();
        let got = answer(&self.life.to_string(), self.version, &rows);
        self.answers.push_back((ask.number, got));
    }

    /// The link is on another connection: the events on the old one are lost, and an answer on it can come late.
    fn connect(&mut self, f: &mut Feed) {
        self.connection += 1;
        self.events.clear();
        self.asked = None;
        f.connected(self.connection);
    }
}

// Proves: whatever the order of changes, answers, failures, lost connections and restarts of the hub is, the rows never
// go back to an older version, and when all is delivered they are the hub's.
#[test]
fn the_rows_are_the_hubs_after_any_order_of_events() {
    for seed in 1..=400_u64 {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut random = |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut last = 0;
        let mut hub = Hub::default();
        let mut f = Feed::new(PathBuf::from("/srv/aurora"), 0);
        for step in 0..60 {
            let before = (f.instance.clone(), f.version);
            match random(12) {
                0..=3 => hub.change(random(4).to_string(), random(3) > 0),
                4 | 5 => {
                    if let Some(ids) = hub.events.pop_front() {
                        f.changed(ids);
                    }
                }
                6 | 7 => hub.answer(),
                8 | 9 => {
                    if let Some((number, got)) = hub.answers.pop_front() {
                        f.answered(number, &got);
                    }
                }
                10 => {
                    if let Some(ask) = hub.asked.take() {
                        f.answered(ask.number, &Err("busy".to_owned()));
                    }
                }
                _ => {
                    if random(2) == 0 {
                        (hub.life, hub.version) = (hub.life + 1, 0);
                    }
                    hub.connect(&mut f);
                }
            }
            if let Some(ask) = f.next(&mut last) {
                hub.asked = Some(ask);
            }
            assert!(
                f.instance != before.0 || f.version >= before.1,
                "seed {seed}, step {step}: the rows went back"
            );
        }
        // all that is on its way arrives, and one more change comes
        hub.change("0".to_owned(), true);
        for _ in 0..200 {
            if let Some(ids) = hub.events.pop_front() {
                f.changed(ids);
            }
            hub.answer();
            if let Some((number, got)) = hub.answers.pop_front() {
                f.answered(number, &got);
            }
            if let Some(ask) = f.next(&mut last) {
                hub.asked = Some(ask);
            }
        }
        let here: BTreeMap<String, String> =
            f.rows().map(|r| (r.id.clone(), r.name.clone())).collect();
        assert_eq!(here, hub.rows, "seed {seed}");
        assert_eq!(
            (&f.wants, &f.flight),
            (&Wants::Nothing, &None),
            "seed {seed}"
        );
    }
}
