//! test-pattern: example rows over the pure parts: when a conversation was, the order of the list, and the words of the
//! question before all of them are deleted.

use super::*;

/// Noon of a day, so that some hours before and after it are the same day everywhere.
fn noon() -> f64 {
    let at = 1_800_000_000_u64;
    (at - u64::from(stund::local(at).minute) * 60 + 12 * 3_600) as f64
}

const DAY: f64 = 86_400.0;

fn ours(session: &str, name: Option<&str>, at: f64, lives: bool) -> Conversation {
    let made = json!({
        "session": session, "title": format!("title of {session}"), "name": name, "at": at, "lives": lives,
    });
    serde_json::from_value(made).expect("a conversation")
}

fn hit(id: &str, updated: &str, live: Option<&str>) -> PastHit {
    let made = json!({ "snippet": "", "session": {
        "program": { "word": "codex", "name": "Codex", "sign": "X" }, "id": id, "title": "the port", "updated": updated, "turns": 2, "live": live,
    } });
    serde_json::from_value(made).expect("a hit")
}

// Proves: a row says the time of a conversation in the words of its age, and an unknown time says nothing.
#[test]
fn a_time_has_the_words_of_its_age() {
    let now = noon();
    let of = |days: f64| When::of(now - days * DAY, now);
    let today = of(0.0);
    assert_eq!((today.group, today.time.as_str()), ("Today", "12:00"));
    assert_eq!(today.long(", "), "today, 12:00");
    let yesterday = of(1.0);
    assert_eq!(
        (yesterday.group, yesterday.time.as_str()),
        ("Yesterday", "12:00")
    );
    let week = of(3.0);
    assert_eq!(week.group, "Last week");
    assert_eq!(week.time.len(), 3, "{}", week.time);
    assert_eq!(of(7.0).group, "Last week");
    assert_eq!(of(8.0).group, "Older");
    let old = of(10.0);
    assert_eq!(old.group, "Older");
    let year = of(500.0);
    assert_eq!(
        year.time.split(' ').count(),
        3,
        "the year is there: {}",
        year.time
    );
    assert_eq!(old.time.split(' ').count(), 2, "{}", old.time);
    let unknown = When::of(0.0, now);
    assert_eq!(
        (unknown.group, unknown.long(", ")),
        ("Older", String::new())
    );
}

// Proves: both kinds are one list, the newest first; one that did not end is not in it, and one with no agent is last.
#[test]
fn the_newest_is_first_and_those_with_no_agent_are_last() {
    let mine = [
        ours("loose", None, 9_000_000_000.0, false),
        ours("old", Some("Claude"), 100.0, false),
        ours("runs", Some("Claude"), 5_000_000_000.0, true),
        ours("new", Some("Codex"), 4_000_000_000.0, false),
    ];
    let theirs = [
        hit("cli", "2026-01-01T00:00:00Z", None),
        hit("on", "2026-01-02T00:00:00Z", Some("s1")),
    ];
    let ids = |query: &str, hits: &[PastHit]| -> Vec<String> {
        let all = in_order(&mine, hits, query);
        all.iter().map(|k| k.saved.session()).collect()
    };
    assert_eq!(ids("", &theirs), ["new", "codex:cli", "old", "loose"]);
    // the words of a search are looked for in the name and the title of drgnx's own
    assert_eq!(ids("CODEX title", &[]), ["new"]);
}

// Proves: the question says the number of all of them, and has a button for the project only when it has some.
#[test]
fn the_question_about_all_says_the_numbers() {
    let (says, here, all) = all_words(41, 12);
    assert!(
        says.starts_with("41 conversations of drgnx on this machine"),
        "{says}"
    );
    assert_eq!(here.as_deref(), Some("Delete 12 of this project"));
    assert_eq!(all, "Delete all 41");
    assert_eq!(all_words(1, 0).1, None);
}
