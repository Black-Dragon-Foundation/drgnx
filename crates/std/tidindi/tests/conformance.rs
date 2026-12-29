//! The attention standard's conformance test: one list, the same key updates a notice in place, and the list is a
//! versioned window (docs/develop/standards/attention.md).
//!
//! test-pattern: plain cases over a `Notices` list; no clock and no threads.

use tidindi::{Action, DedupTag, Level, Notice, NoticeId, Notices};

fn notice(level: Level, title: &str, key: Option<&str>) -> Notice {
    Notice {
        level,
        title: title.into(),
        text: "details".into(),
        actions: vec![Action {
            id: "open".into(),
            label: "Open".into(),
        }],
        key: key.map(|k| DedupTag(k.into())),
        ..Notice::default()
    }
}

/// The wire form is the same model: what the hub's emitters send reads back as a `Notice`, a notice with no title or
/// command writes none, and a field nobody knows is refused.
#[test]
fn the_wire_form_is_the_model() {
    let wire = serde_json::json!({
        "source": "hub", "level": "warning", "key": "embed", "life": "condition",
        "text": "Embeddings: the chain is down", "command": "search-embed-settings",
        "actions": [{"id": "search-embed-retry"}]
    });
    let n: Notice = serde_json::from_value(wire.clone()).expect("reads");
    assert_eq!(n.level, Level::Warning);
    assert_eq!(n.life, tidindi::Life::Condition);
    assert_eq!(n.key, Some(DedupTag("embed".into())));
    assert_eq!(n.actions[0].id, "search-embed-retry");
    let mut back = serde_json::to_value(&n).expect("writes");
    back["actions"][0].as_object_mut().unwrap().remove("label");
    assert_eq!(back, wire);
    assert!(
        serde_json::from_value::<Notice>(
            serde_json::json!({"level": "info", "text": "x", "severity": "warn"})
        )
        .is_err()
    );
    let clear: Notice = serde_json::from_value(
        serde_json::json!({"level": "info", "key": "k", "text": "", "clear": true}),
    )
    .unwrap();
    assert!(clear.clear);
}

#[test]
fn notice_dedup_updates_in_place() {
    let n = Notices::new();
    let a = n.post(notice(Level::Info, "Indexing", Some("index")));
    let other = n.post(notice(Level::Warning, "Low disk", Some("disk")));
    let again = n.post(notice(Level::Info, "Indexing 80%", Some("index")));
    assert_eq!(again, a, "the same key is the same notice");
    assert_ne!(other, a);
    assert_eq!(n.len(), 2, "no second notice was added");
    assert_eq!(n.get(a).expect("kept").title, "Indexing 80%");
    // without a key, every posting is its own notice
    n.post(notice(Level::Error, "Failed", None));
    n.post(notice(Level::Error, "Failed", None));
    assert_eq!(n.len(), 4);
    // a dismissed notice's key starts a new one
    n.dismiss(a).expect("dismisses");
    assert!(n.get(a).is_none());
    let fresh = n.post(notice(Level::Info, "Indexing", Some("index")));
    assert_ne!(fresh, a);
    assert_eq!(
        n.dismiss(NoticeId(999)).expect_err("gone").kind(),
        villa::Kind::NotFound
    );
}

#[test]
fn the_list_is_a_window_with_a_text_line() {
    let n = Notices::new();
    let a = n.post(notice(Level::Info, "Indexing", Some("index")));
    n.post(notice(Level::Info, "Indexing", Some("index")));
    n.post(notice(Level::Error, "Failed", None));
    let w = n.window(0, 10);
    assert_eq!(w.len, 2);
    assert_eq!(w.entries.len(), 2);
    // newest first, each with its id; the line is what search and a screen reader see
    assert_eq!(w.entries[0].line(), "error: Failed: details");
    assert_eq!(w.entries[1].id, a);
    assert_eq!(w.entries[1].line(), "info: Indexing (\u{d7}2): details");
    // a part of the list: from the second newest, one notice
    let part = n.window(1, 1);
    assert_eq!(part.entries.len(), 1);
    assert_eq!(part.entries[0].id, a);
}

#[test]
fn tidindi_has_no_rows() {
    // the list is not rows: `rodd` is no dependency of the standard
    let manifest = include_str!("../Cargo.toml");
    assert!(
        !manifest.contains("rodd"),
        "tidindi's manifest names rodd:\n{manifest}"
    );
}

#[test]
fn a_clear_takes_its_notice_away_and_adds_none() {
    let clear = |key: &str| Notice {
        key: Some(DedupTag(key.into())),
        clear: true,
        ..Notice::default()
    };
    let n = Notices::new();
    let v0 = n.version();
    n.post(clear("disk"));
    assert!(n.is_empty(), "a clear with nothing to clear is no notice");
    assert_eq!(n.version(), v0, "nothing changed");
    let a = n.post(notice(Level::Warning, "Low disk", Some("disk")));
    n.post(notice(Level::Info, "Indexing", Some("index")));
    let v = n.version();
    assert_eq!(n.post(clear("disk")), a);
    assert!(n.get(a).is_none());
    assert_eq!(n.len(), 1, "the other notice stays");
    assert!(n.version() > v);
}

#[test]
fn a_repeat_notice_only_counts() {
    let n = Notices::new();
    let a = n.post(notice(Level::Info, "Indexing", Some("index")));
    let again = n.post(notice(Level::Info, "Indexing", Some("index")));
    assert_eq!(again, a);
    assert_eq!(n.len(), 1);
    let w = n.window(0, 5);
    assert_eq!(w.entries[0].count, 2, "the repeat counted");
}

#[test]
fn the_version_goes_up_with_every_change_of_the_list() {
    let n = Notices::new();
    let v0 = n.version();
    let a = n.post(notice(Level::Info, "One", None));
    let v1 = n.version();
    assert!(v1 > v0, "a post raised the version");
    assert_eq!(n.window(0, 5).version, v1, "a window names its version");
    n.post(notice(Level::Info, "Two", Some("k")));
    n.post(notice(Level::Info, "Two", Some("k")));
    let v3 = n.version();
    assert!(v3 > v1, "a repeat is a change too: its count");
    n.dismiss(a).expect("dismisses");
    assert!(n.version() > v3, "a dismiss raised the version");
    let v = n.version();
    assert!(n.dismiss(a).is_err());
    assert_eq!(n.version(), v, "a dismiss that failed changed nothing");
}

#[test]
fn a_waking_list_wakes_once_for_each_change() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    let woke = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&woke);
    let n = Notices::waking(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    let clear = Notice {
        key: Some(DedupTag("k".into())),
        clear: true,
        ..Notice::default()
    };
    n.post(clear.clone());
    assert_eq!(woke.load(Ordering::SeqCst), 0, "nothing changed");
    let a = n.post(notice(Level::Info, "One", None));
    n.post(notice(Level::Info, "Two", Some("k")));
    n.post(notice(Level::Info, "Two", Some("k")));
    n.post(clear);
    n.dismiss(a).expect("dismisses");
    assert_eq!(woke.load(Ordering::SeqCst), 5);
    assert!(n.dismiss(a).is_err());
    assert_eq!(woke.load(Ordering::SeqCst), 5, "nothing changed");
}

#[test]
fn the_ring_and_the_per_source_cap_drop_the_oldest() {
    let n = Notices::new();
    for i in 0..(tidindi::PER_SOURCE + 20) {
        n.post(Notice {
            source: "hub".into(),
            text: format!("hub {i}"),
            ..Notice::default()
        });
    }
    assert_eq!(n.len(), tidindi::PER_SOURCE, "one source keeps its cap");
    let newest = n.window(0, 1).entries.remove(0);
    assert_eq!(
        newest.notice.text,
        format!("hub {}", tidindi::PER_SOURCE + 19)
    );
    // many sources: the ring holds
    for s in 0..10 {
        for i in 0..40 {
            n.post(Notice {
                source: format!("source-{s}"),
                text: format!("{s}/{i}"),
                ..Notice::default()
            });
        }
    }
    assert_eq!(n.len(), tidindi::RING, "the list keeps the ring");
    assert_eq!(
        n.window(0, 1).entries[0].notice.text,
        "9/39",
        "the newest stays"
    );
}

#[test]
fn levels_have_names_both_hosts_use() {
    for l in [Level::Info, Level::Warning, Level::Error] {
        assert_eq!(Level::from_name(l.name()), Some(l));
    }
    assert_eq!(Level::from_name("fatal"), None);
}
