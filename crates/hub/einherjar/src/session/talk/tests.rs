use super::*;
use runstav::methods::agents::EntryType;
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
            by: "you".into()
        }
    );
}

#[test]
fn a_block_says_what_is_inside_it() {
    let es = [
        entry(
            json!({"type": "tool", "id": "a", "kind": "read", "title": "Read a", "status": "completed"}),
        ),
        entry(
            json!({"type": "tool", "id": "b", "kind": "search", "title": "grep", "private": true}),
        ),
        entry(json!({"type": "tool", "id": "c", "kind": "execute", "title": "make"})),
        entry(
            json!({"type": "tool", "id": "d", "kind": "edit", "title": "Edit x", "content": [
            {"type": "diff", "path": "/p/x", "oldText": "1\n", "newText": "2\n"}]}),
        ),
    ];
    let f = fold(&es);
    let explored = inside(&f, &es, 0).unwrap();
    assert_eq!(explored.steps.len(), 2);
    assert!(explored.steps[1].private);
    let step = inside(&f, &es, 2).unwrap();
    assert_eq!(step.output.as_deref(), Some("c"));
    let edit = inside(&f, &es, 3).unwrap();
    assert_eq!(edit.diffs[0].new, "2\n");
    assert_eq!(inside(&f, &es, 1), None);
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
