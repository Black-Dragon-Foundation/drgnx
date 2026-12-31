//! The index's controls (docs/develop/ui.md, "The index controls"). test-pattern: the real `Held` and the real `index`
//! document of the shipped chrome parts, opened on its own (no host embeds it yet); the typed state is fed in as a read of
//! the hub would give it. The commands the buttons run are in `tests/index.rs` (the hub stub).

use super::*;
use crate::chrome::{ChromeDocs, Mode};
use mynd::Args;
use tidindi::Notices;

fn engine() -> Engine {
    static POOL: std::sync::OnceLock<Arc<saman::Executor>> = std::sync::OnceLock::new();
    let pool = POOL
        .get_or_init(|| Arc::new(saman::Executor::new(1).unwrap()))
        .clone();
    Engine::new(pool, Arc::new(crate::displays::Clock))
}

fn read(state: IndexState) -> View {
    View {
        root: "/p".into(),
        state,
        files: 12,
        chunks: 30,
        gaps: String::new(),
        version: None,
    }
}

fn paused(why: PauseWhy) -> IndexState {
    IndexState::Paused {
        why,
        text: "the hub's own words".into(),
    }
}

const WHYS: [PauseWhy; 8] = [
    PauseWhy::User,
    PauseWhy::Battery,
    PauseWhy::Load,
    PauseWhy::DiskFloor,
    PauseWhy::NoEmbedder,
    PauseWhy::Engine,
    PauseWhy::Failed,
    PauseWhy::StoreSlow,
];

// a button shows its command's title, as the registry has it
const PAUSE: &str = "Pause the index";
const RESUME: &str = "Resume the index";
const STOP: &str = "Stop the index";
const DELETE: &str = "Delete the index";

/// The text of the `index` document over what HELD holds now, in a pane of its own.
fn shown(b: &saman::Blocking, e: &mut Engine, held: Held) -> String {
    let mut docs = ChromeDocs::new(b, e, Mode::Shipped, Arc::new(Notices::new())).unwrap();
    let i = docs
        .open_part(
            e,
            "index",
            Args::new().with_obj(held.controls()),
            (400.0, 300.0),
        )
        .expect("the index document opens");
    docs.documents().sync(e);
    let root = docs.documents().root(i).unwrap();
    docs.documents().text(e, root)
}

#[test]
fn the_buttons_are_the_ones_that_fit_the_state() {
    saman::entry(|b| {
        let mut e = engine();
        let held = Held::new(&mut e);
        // no state yet: nothing to press
        let t = shown(b, &mut e, held);
        assert!(t.contains("not been read"), "{t}");
        for button in [PAUSE, RESUME, STOP, DELETE] {
            assert!(!t.contains(button), "{button} with no state: {t}");
        }
        for (state, buttons) in [
            (IndexState::Idle, vec![PAUSE, STOP, DELETE]),
            (IndexState::Running, vec![PAUSE, STOP, DELETE]),
            (paused(PauseWhy::User), vec![RESUME, STOP, DELETE]),
            (IndexState::Stopped, vec![RESUME, DELETE]),
        ] {
            let mut e = engine();
            let held = Held::new(&mut e);
            assert!(held.accept(&mut e, read(state.clone())));
            let t = shown(b, &mut e, held);
            for button in [PAUSE, RESUME, STOP, DELETE] {
                assert_eq!(
                    t.contains(button),
                    buttons.contains(&button),
                    "{button} for {state:?}: {t}"
                );
            }
            assert!(t.contains("12 files, 30 chunks"), "{t}");
        }
    })
    .unwrap();
}

/// Task bl-rymk9: what the index does not hold as it should stands under the state, in the hub's words.
#[test]
fn a_refused_file_is_shown_with_its_reason() {
    saman::entry(|b| {
        let answer: StatusAnswer = serde_json::from_value(serde_json::json!({
            "id": "abc", "files": 1, "chunks": 1, "per_class": [],
            "coverage_errors": ["bad.c reads as text: its tree is not shaped like code", "two"],
            "lag": {"model": null, "chunks_total": 0, "chunks_behind": 0, "files_behind": 0,
                "dirty_files": 0, "built_from": "x"},
            "models": [], "sources": [],
            "worker": {"device": null, "fallback": null, "spawns": 0, "crashes": 0},
            "tier2": "idle", "state": IndexState::Idle, "embedded": 0, "trees": [],
            "watch": {"used": 0, "budget": null, "limit": null, "unwatched": 0}
        }))
        .unwrap();
        let mut e = engine();
        let held = Held::new(&mut e);
        assert!(held.accept(&mut e, view("/p", answer, None)));
        let t = shown(b, &mut e, held);
        assert!(
            t.contains("bad.c reads as text: its tree is not shaped like code (and 1 more)"),
            "{t}"
        );
    })
    .unwrap();
}

#[test]
fn the_reason_is_shown() {
    saman::entry(|b| {
        let mut seen = Vec::new();
        for why in WHYS {
            let mut e = engine();
            let held = Held::new(&mut e);
            held.accept(&mut e, read(paused(why)));
            let t = shown(b, &mut e, held);
            // the words come from the typed variant, whatever text the hub gave beside it
            let words = why_words(why);
            assert!(!words.is_empty(), "{why:?} has no words");
            assert!(t.contains(words), "{why:?}: {words:?} is not in {t}");
            assert!(
                t.contains("the hub's own words"),
                "the hub's detail is shown: {t}"
            );
            seen.push(words);
        }
        let mut distinct = seen.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(
            distinct.len(),
            WHYS.len(),
            "two reasons share words: {seen:?}"
        );
    })
    .unwrap();
}

#[test]
fn a_state_that_is_not_waiting_has_no_reason() {
    let mut e = engine();
    let held = Held::new(&mut e);
    for state in [IndexState::Idle, IndexState::Running, IndexState::Stopped] {
        held.accept(&mut e, read(state));
        let c = held.shown(&mut e);
        assert_eq!(c.reason, "");
        assert_eq!(c.detail, "");
    }
}

#[test]
fn the_controls_follow_the_cell_in_one_step() {
    // the cell and the controls are written together, and a project that ends clears both
    let mut e = engine();
    let held = Held::new(&mut e);
    assert_eq!(held.shown(&mut e).state, "none");
    held.accept(&mut e, read(IndexState::Running));
    assert_eq!(held.shown(&mut e).state, "running");
    held.clear(&mut e);
    assert_eq!(held.shown(&mut e).state, "none");
}
