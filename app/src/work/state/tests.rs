use std::collections::BTreeSet;

use runstav::methods::tasks::{BelowSum, Holder, OutlineKind, OutlineRow};
use runstav::types::Capped;

use super::*;

fn row(id: &str, parent: Option<&str>, state: &str) -> OutlineRow {
    OutlineRow {
        id: id.to_owned(),
        kind: OutlineKind::Task,
        parent: parent.map(str::to_owned),
        title: format!("title {id}"),
        word: None,
        state: state.to_owned(),
        can_claim: state == "open",
        parts: 0,
        waits_for: Capped::default(),
        priority: None,
        labels: Capped::default(),
        holder: None,
        ver: 1,
        below: BelowSum::default(),
        steps: None,
        from_file: false,
    }
}

fn tree(rows: Vec<OutlineRow>) -> Tree {
    let mut t = Tree::default();
    for r in rows {
        t.put(r);
    }
    t
}

fn ids(lines: &[Shown]) -> Vec<(&str, usize)> {
    lines.iter().map(|l| (l.id.as_str(), l.level)).collect()
}

#[test]
fn a_parent_shows_the_strongest_state_below_open_or_closed() {
    let t = tree(vec![
        row("a", None, "open"),
        row("b", Some("a"), "open"),
        row("c", Some("b"), "needs-input"),
    ]);
    let s = strongest(&t, &BTreeSet::new());
    assert_eq!(s["a"], State::NeedsYou);
    assert_eq!(s["b"], State::NeedsYou);
}

#[test]
fn a_question_of_the_holder_is_needs_you() {
    let mut held = row("a", None, "claimed");
    held.holder = Some(Holder {
        kind: "agent".into(),
        id: "agent:s-1".into(),
        name: "Claude".into(),
    });
    assert_eq!(state_of(&held, &BTreeSet::new()), State::Running);
    let asks = BTreeSet::from(["s-1".to_owned()]);
    assert_eq!(state_of(&held, &asks), State::NeedsYou);
}

#[test]
fn a_parent_with_all_parts_done_comes_to_the_user() {
    let mut p = row("a", None, "open");
    p.below = BelowSum {
        done: 2,
        all: 2,
        aside: 0,
    };
    assert_eq!(state_of(&p, &BTreeSet::new()), State::NeedsYou);
}

#[test]
fn only_open_branches_show_their_parts_and_priority_goes_before_age() {
    let mut late = row("d", Some("a"), "open");
    late.priority = Some(1);
    let t = tree(vec![
        row("a", None, "open"),
        row("b", Some("a"), "open"),
        row("c", Some("b"), "open"),
        late,
    ]);
    assert_eq!(ids(&lines(&t, &BTreeSet::new(), None)), [("a", 0)]);
    let open = BTreeSet::from(["a".to_owned()]);
    assert_eq!(ids(&lines(&t, &open, None)), [("a", 0), ("d", 1), ("b", 1)]);
    assert_eq!(ids(&lines(&t, &open, Some("a"))), [("d", 0), ("b", 0)]);
}

#[test]
fn a_circle_of_parents_gives_each_task_once() {
    let t = tree(vec![
        row("a", Some("b"), "open"),
        row("b", Some("a"), "open"),
    ]);
    assert_eq!(lines(&t, &BTreeSet::new(), None).len(), 2);
}

#[test]
fn the_filter_is_flat_with_the_path_and_knows_type_label_held_and_is() {
    let mut hit = row("c", Some("a"), "open");
    hit.word = Some("Bug".into());
    hit.labels = Capped::new(vec!["ui".to_owned()]).0;
    let t = tree(vec![row("a", None, "open"), hit]);
    let none = BTreeSet::new();
    for words in ["type:bug", "label:ui", "is:ready title"] {
        let found = hits(&t, &none, words);
        assert!(found.iter().any(|l| l.id == "c"), "{words}");
    }
    assert_eq!(hits(&t, &none, "type:bug")[0].path, "title a");
    assert!(hits(&t, &none, "held:claude").is_empty());
}

#[test]
fn a_parent_with_open_parts_is_no_card() {
    let mut p = row("a", None, "open");
    p.below = BelowSum {
        done: 0,
        all: 1,
        aside: 0,
    };
    let mut waits = row("c", None, "open");
    waits.can_claim = false;
    let t = tree(vec![p, row("b", Some("a"), "open"), waits]);
    let (columns, waiting) = board(&t, &BTreeSet::new());
    assert_eq!(columns[3], ["b"]);
    assert_eq!(waiting, ["c"]);
}
