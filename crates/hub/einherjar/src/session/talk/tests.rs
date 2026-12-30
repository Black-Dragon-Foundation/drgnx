use super::*;
use serde_json::Map;

fn entry(v: Value) -> Entry {
    serde_json::from_value(v).unwrap()
}

/// A conversation of N turns: what you said, a read, an answer.
fn turns(n: usize) -> Vec<Entry> {
    (0..n)
        .flat_map(|i| {
            [
                entry(json!({"type": "user", "text": format!("ask {i}")})),
                entry(json!({"type": "tool", "id": format!("r{i}"), "kind": "read", "title": "Read a"})),
                entry(json!({"type": "agent", "text": format!("answer {i}")})),
            ]
        })
        .collect()
}

fn fold(entries: &[Entry]) -> Folder {
    Folder::of(entries, &Meta::default())
}

fn ids(page: &Page) -> Vec<u64> {
    page.blocks.iter().map(|b| b.id).collect()
}

#[test]
fn the_end_of_a_conversation_comes_first() {
    let es = turns(100);
    let f = fold(&es);
    let page = page_of(&f, &es, Want::Last(2));
    assert_eq!(ids(&page), [298, 299]);
    assert!(page.earlier && !page.later);
    let before = page_of(&f, &es, Want::Before(298, 3));
    assert_eq!(ids(&before), [295, 296, 297]);
    assert!(before.earlier && before.later);
    let after = page_of(&f, &es, Want::After(296, 10));
    assert_eq!(ids(&after), [297, 298, 299]);
    assert!(!after.later);
}

#[test]
fn a_page_and_an_event_never_pass_their_limit() {
    let es = turns(200);
    let f = fold(&es);
    let page = page_of(&f, &es, Want::Last(10_000));
    assert_eq!(page.blocks.len(), PAGE_BLOCKS);
    let long = "x".repeat(200_000);
    let es: Vec<Entry> = (0..40)
        .map(|_| entry(json!({"type": "agent", "text": long})))
        .collect();
    let f = fold(&es);
    let page = page_of(&f, &es, Want::Last(100));
    let bytes: usize = page
        .blocks
        .iter()
        .map(|b| serde_json::to_string(b).unwrap().len())
        .sum();
    assert!(bytes <= PAGE_BYTES, "{bytes}");
    assert!(page.earlier);
    assert!(
        matches!(&page.blocks[0].body, BlockBody::Text { text, more: true } if text.len() == TEXT_MOST)
    );
    let whole = inside(&f, &es, page.blocks[0].id).unwrap();
    assert_eq!(whole.text.map(|t| t.len()), Some(long.len()));
}

#[test]
fn a_cut_text_ends_at_a_whole_letter() {
    assert_eq!(cut_text("aé", 2), ("a".to_owned(), true));
    assert_eq!(cut_text("aé", 3), ("aé".to_owned(), false));
}

#[test]
fn an_answered_question_leaves_a_line() {
    let es = [entry(
        json!({"type": "answered", "title": "Run make", "answer": "denied", "by": "you"}),
    )];
    let page = page_of(&fold(&es), &es, Want::Last(10));
    assert_eq!(
        page.blocks[0].body,
        BlockBody::Answered {
            title: "Run make".into(),
            answer: "denied".into(),
            by: "you".into(),
            named: Vec::new()
        }
    );
}

#[test]
fn a_block_says_what_is_inside_it() {
    let es = [
        entry(
            json!({"type": "tool", "id": "a", "kind": "read", "title": "Read a", "status": "completed"}),
        ),
        entry(json!({"type": "tool", "id": "b", "kind": "search", "title": "grep"})),
        entry(json!({"type": "tool", "id": "c", "kind": "execute", "title": "make"})),
        entry(
            json!({"type": "tool", "id": "d", "kind": "edit", "title": "Edit x", "content": [
            {"type": "diff", "path": "/p/x", "oldText": "1\n", "newText": "2\n"}]}),
        ),
    ];
    let f = fold(&es);
    let explored = inside(&f, &es, 0).unwrap();
    assert_eq!(explored.steps.len(), 2);
    let step = inside(&f, &es, 2).unwrap();
    assert_eq!(step.output.as_deref(), Some("c"));
    let edit = inside(&f, &es, 3).unwrap();
    assert_eq!(edit.diffs[0].new, "2\n");
    assert_eq!(inside(&f, &es, 1), None);
}

#[test]
fn a_run_of_reads_names_its_last_files_and_how_long_it_took() {
    let read = |file: &str, secs: f64, status: &str| {
        entry(
            json!({"type": "tool", "id": file, "kind": "read", "title": "Read", "status": status,
                "secs": secs, "locations": [{"path": format!("/p/src/{file}")}]}),
        )
    };
    let es = [
        read("a.rs", 0.4, "completed"),
        read("b.rs", 0.4, "completed"),
        read("c.rs", 0.4, "completed"),
        read("d.rs", 0.4, "completed"),
        read("b.rs", 0.4, "in_progress"),
    ];
    let page = page_of(&fold(&es), &es, Want::Last(10));
    assert_eq!(
        page.blocks[0].body,
        BlockBody::Explored {
            reads: 5,
            searches: 0,
            secs: 2,
            names: vec!["c.rs".into(), "d.rs".into(), "b.rs".into()],
            status: "in_progress".into(),
        }
    );
}

/// It says that its text was not kept, so it does not go under "Explored".
#[test]
fn a_read_of_a_private_file_is_a_step_of_its_own() {
    let es = [
        entry(json!({"type": "tool", "id": "a", "kind": "read", "title": "Read a"})),
        entry(
            json!({"type": "tool", "id": "b", "kind": "read", "title": "local.env", "private": true,
                "secs": 1.2, "status": "completed"}),
        ),
        entry(json!({"type": "tool", "id": "c", "kind": "read", "title": "Read c"})),
    ];
    let page = page_of(&fold(&es), &es, Want::Last(10));
    assert_eq!(ids(&page), [0, 1, 2]);
    assert_eq!(
        page.blocks[1].body,
        BlockBody::Step {
            title: "local.env".into(),
            tool: "read".into(),
            status: "completed".into(),
            private: true,
            secs: 1,
            ruled: Vec::new(),
        }
    );
}

#[test]
fn a_saved_conversation_is_read_again_only_when_its_file_changed() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), Default::default());
        let read = |kept: Option<Arc<Saved>>| match read_saved(b, &store, "s", kept).unwrap() {
            Stored::Read(s) => Some(s),
            _ => None,
        };
        assert!(read(None).is_none(), "there is no file");
        let es: Vec<(u64, Entry)> = (0..).zip(turns(2)).collect();
        store.append(b, "s", &es).unwrap();
        let first = read(None).unwrap();
        let second = read(Some(first.clone())).unwrap();
        assert!(Arc::ptr_eq(&first, &second), "the fold that is kept");
        store
            .append(
                b,
                "s",
                &[(6, entry(json!({"type": "user", "text": "more"})))],
            )
            .unwrap();
        let third = read(Some(second)).unwrap();
        assert_eq!((first.entries.len(), third.entries.len()), (6, 7));
        store.delete(b, "s").unwrap();
        assert!(read(Some(third)).is_none(), "the file is gone");
    })
    .unwrap();
}

/// The pages and the insides are those of the whole entries, and the output of the steps is not in memory.
#[test]
fn a_saved_conversation_keeps_no_output_of_its_steps() {
    let output = "o".repeat(100_000);
    let es: Vec<Entry> = (0..20)
        .flat_map(|i| {
            [
                entry(json!({"type": "user", "text": format!("ask {i}")})),
                entry(json!({"type": "thought", "text": output})),
                entry(json!({"type": "tool", "id": format!("x{i}"), "kind": "execute", "title": "make",
                    "status": "completed", "secs": 2, "rawInput": {"command": "make"}, "rawOutput": {"o": output},
                    "content": [{"type": "content", "content": {"type": "text", "text": output}}]})),
                entry(json!({"type": "tool", "id": format!("e{i}"), "kind": "edit", "title": "Edit x", "content": [
                    {"type": "diff", "path": "/p/x", "oldText": "1\n", "newText": "2\n"}]})),
                entry(json!({"type": "tool", "id": format!("n{i}"), "title": "work", "status": "completed",
                    "rawInput": {"op": "add_finding", "args": {"text": "found"}}})),
                entry(json!({"type": "agent", "text": format!("answer {i}")})),
            ]
        })
        .collect();
    let whole = fold(&es);
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), Default::default());
        let numbered: Vec<(u64, Entry)> = (0..).zip(es.iter().cloned()).collect();
        store.append(b, "s", &numbered).unwrap();
        let Stored::Read(kept) = read_saved(b, &store, "s", None).unwrap() else {
            panic!("it was not read");
        };
        let (page, want) = (
            page_of(&kept.folder, &kept.entries, Want::Last(200)),
            page_of(&whole, &es, Want::Last(200)),
        );
        assert_eq!(page.blocks, want.blocks);
        for block in &page.blocks {
            let id = block.id;
            assert_eq!(
                inside(&kept.folder, &kept.entries, id),
                inside(&whole, &es, id)
            );
        }
        let bytes = |es: &[Entry]| serde_json::to_string(es).unwrap().len();
        assert!(bytes(&es) > 5_000_000);
        assert!(bytes(&kept.entries) < 20_000, "{}", bytes(&kept.entries));
    })
    .unwrap();
}

#[test]
fn a_saved_conversation_goes_with_its_last_view() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), Default::default());
        store.append(b, "s", &[(0, turns(1).remove(0))]).unwrap();
        let Stored::Read(read) = read_saved(b, &store, "s", None).unwrap() else {
            panic!("it was not read");
        };
        let editors = kall::editors::Editors::default();
        let saved = SavedTalks::default();
        editors.subscribe(1, Arc::new(kall::Outbox::new(1)));
        editors.hold(1, "v", "s");
        saman::lock(&saved.0).insert("s".into(), read);
        saved.keep_held(&editors);
        assert!(saved.get("s").is_some());
        editors.gone(1);
        saved.keep_held(&editors);
        assert!(saved.get("s").is_none());
    })
    .unwrap();
}

/// A small generator of the same numbers on each run.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 33) as usize % n
    }
}

fn some_entry(r: &mut Numbers) -> Entry {
    let kind = ["read", "search", "execute", "edit"][r.below(4)];
    match r.below(8) {
        0 => entry(json!({"type": "user", "text": "u"})),
        1 => entry(json!({"type": "agent", "text": "a"})),
        2 => entry(json!({"type": "thought", "text": "t"})),
        3 => entry(json!({"type": "stop"})),
        4 => entry(json!({"type": "cut", "at": 1.0})),
        5 => Entry {
            kind: EntryType::Lost,
            rest: Map::new(),
        },
        _ => entry(
            json!({"type": "tool", "id": format!("t{}", r.below(1000)), "kind": kind, "title": "x"}),
        ),
    }
}

/// Appends and changes folded as they come, and read a page at a time, are the fold of the whole.
#[test]
fn a_fold_kept_as_it_grows_is_the_fold_of_the_whole() {
    for seed in 0..200 {
        let mut r = Numbers(seed);
        let mut es: Vec<Entry> = Vec::new();
        let mut live = fold(&es);
        for _ in 0..60 {
            if es.is_empty() || r.below(3) > 0 {
                es.push(some_entry(&mut r));
                let from = live.folded();
                live.update(&es, from, &Meta::default());
            } else {
                let i = r.below(es.len());
                es[i]
                    .rest
                    .insert("title".into(), json!(format!("y{}", r.below(9))));
                es[i].rest.insert("text".into(), json!("changed"));
                live.update(&es, i, &Meta::default());
            }
        }
        let whole = fold(&es);
        assert_eq!(live.blocks, whole.blocks, "seed {seed}");
        assert_eq!(live.starts(), whole.starts(), "seed {seed}");
        // every page, from the end to the start, joined
        let mut all = Vec::new();
        let mut page = page_of(&live, &es, Want::Last(7));
        loop {
            let first = page.blocks.first().map(|b| b.id);
            all.splice(0..0, ids(&page));
            let Some(first) = first.filter(|_| page.earlier) else {
                break;
            };
            page = page_of(&live, &es, Want::Before(first, 7));
        }
        let want: Vec<u64> = whole.starts().iter().map(|&s| s as u64).collect();
        assert_eq!(all, want, "seed {seed}");
    }
}
