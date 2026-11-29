//! The attention standard's conformance test: one list, the same key updates a notice in place, and the list is
//! rows (docs/develop/standards/attention.md).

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
fn the_list_is_rows_with_a_text_projection() {
    let n = Notices::new();
    let a = n.post(notice(Level::Info, "Indexing", Some("index")));
    n.post(notice(Level::Info, "Indexing", Some("index")));
    n.post(notice(Level::Error, "Failed", None));
    let rows = n.rows();
    assert_eq!(rows.len(), 2);
    // newest first, each keyed by its id, the text is what search and a screen reader see
    assert_eq!(rows[0].text, "error: Failed: details");
    assert_eq!(rows[1].key, format!("notice:{}", a.0));
    assert_eq!(rows[1].text, "info: Indexing (\u{d7}2): details");
    // the level is a standard face, so a theme colours it
    assert!(
        rows[0].runs.iter().any(|(_, _, f)| f == "error"),
        "{:?}",
        rows[0].runs
    );
}

#[test]
fn levels_have_names_both_hosts_use() {
    for l in [Level::Info, Level::Warning, Level::Error] {
        assert_eq!(Level::from_name(l.name()), Some(l));
    }
    assert_eq!(Level::from_name("fatal"), None);
}
