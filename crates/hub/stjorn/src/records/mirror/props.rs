//! The mirror's lifecycle as a property (`drgnx/AGENTS.md`, "State: one owner, one writer"): seeded random sequences
//! of user, unattributed and agent edits, record changes, crashes at every step of a render and an apply, restarts,
//! resolves, forgets and adoptions.  After every move: no edit's bytes are lost (a held edit's bytes are the file's and
//! stored), every held state has its reason and its exits, a restart twice is a restart once, forget works from every
//! state, with the user's answers given everything is clean or detached, and the open confirm cards are exactly the
//! confirm holds' cards.
//! test-pattern: D (a temp org folder and work.db per seed; a seeded generator, no wall clock).

use super::*;
use crate::records::adopt::tests::{SMALL, adopted, put, set_status};
use crate::records::fixture::{Fix, fixed};

const REL: &str = "docs/plans/drgnx/props.md";
const AGENT: &str = "ext:claude:9-props";
const SEEDS: u64 = 16;
const MOVES: usize = 24;

/// xorshift64*: enough randomness for a sequence, the same every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % n
    }
}

/// The file at P with its first task's status word or step text changed (K picks which).
async fn variant(p: &Path, k: usize) -> String {
    let text = eitri::fs::read_to_string_async(p)
        .await
        .unwrap_or_else(|_| SMALL.to_owned());
    let words = ["review", "waiting", "open", "wibble", "done"];
    let out = match text.find("**Status:** ") {
        Some(at) if k.is_multiple_of(2) => {
            let rest = &text[at + 12..];
            let end = rest.find(' ').unwrap_or(rest.len());
            format!(
                "{}{}{}",
                &text[..at + 12],
                words[k % words.len()],
                &rest[end..]
            )
        }
        _ => match text.find("- [ ] x") {
            Some(at) => {
                let end = text[at..].find('\n').map_or(text.len(), |e| at + e);
                format!("{}- [ ] x{k}{}", &text[..at], &text[end..])
            }
            None => format!("{text}\n- note {k}\n"),
        },
    };
    eitri::fs::write_async(p, out.clone()).await.unwrap();
    out
}

/// What the store and the file hold now: compared across restarts.
async fn snapshot(f: &Fix, p: &Path) -> (Vec<(PathBuf, State)>, String, Vec<Edit>) {
    (
        all(&f.db).await.unwrap(),
        eitri::fs::read_to_string_async(p).await.unwrap_or_default(),
        edits(&f.db, p).await.unwrap(),
    )
}

/// The invariants after a move that saw BYTES (when it was an edit's).
async fn check(f: &Fix, p: &Path, bytes: Option<&str>, seed: u64, at: usize) {
    let s = state(&f.db, p).await.unwrap();
    let ctx = format!("seed {seed} move {at}: {s:?}");
    assert!(s.is_some(), "a mirror has its row: {ctx}");
    let s = s.unwrap_or(State::Detached {
        why: DetachWhy::Forgot,
        renders: Vec::new(),
    });
    if let State::Held { edit, .. } = &s {
        assert!(s.reason().is_some(), "a held mirror has its reason: {ctx}");
        for ev in ["resolve", "forget", "file-seen"] {
            assert!(
                EXITS.iter().any(|e| e.from == "held" && e.event == ev),
                "held has `{ev}`: {ctx}"
            );
        }
        let stored = edits(&f.db, p).await.unwrap();
        let mine = stored.iter().find(|e| e.id == *edit);
        assert!(mine.is_some(), "a held edit's bytes are stored: {ctx}");
        if let (Some(b), Some(m)) = (bytes, mine) {
            assert_eq!(m.text, b, "the bytes held are the ones seen: {ctx}");
            let file = eitri::fs::read_to_string_async(p).await.unwrap_or_default();
            assert_eq!(file, b, "a held mirror's file is never written: {ctx}");
        }
    }
    assert!(
        !matches!(s, State::Applying { .. } | State::Rendering { .. }),
        "a move ends at rest: {ctx}"
    );
    // the confirm card is the hold's view: no card without its hold, no hold without its card
    let cards = super::tests::confirm_cards(&f.db, p).await;
    let want: Vec<i64> = super::tests::held_card(&s).into_iter().collect();
    assert_eq!(cards, want, "the open confirm cards are the hold's: {ctx}");
    if matches!(
        &s,
        State::Held {
            why: HoldReason::NeedsConfirm { .. },
            ..
        }
    ) {
        assert!(!want.is_empty(), "a confirm hold has its card: {ctx}");
    }
}

/// Pattern D. Every seed's sequence keeps the lifecycle's promises.
#[test]
fn random_sequences_keep_the_mirror_promises() {
    for seed in 1..=SEEDS {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, REL, SMALL).await;
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            for at in 0..MOVES {
                let crash = rng.below(5) == 0;
                if crash {
                    let steps = [
                        Step::RenderingCommitted,
                        Step::BeforeSwap,
                        Step::Swapped,
                        Step::Taken,
                        Step::EditStored,
                    ];
                    on_step(
                        f.mirrors.lane(),
                        &p,
                        steps[rng.below(steps.len())],
                        || async { Hook::Crash },
                    );
                }
                let mut bytes = None;
                let r = match rng.below(9) {
                    0 | 1 => {
                        bytes = Some(variant(&p, rng.below(10)).await);
                        file_seen(f.mirrors.lane(), &f.db, &p, Author::User).await
                    }
                    2 => {
                        bytes = Some(variant(&p, rng.below(10)).await);
                        file_seen(f.mirrors.lane(), &f.db, &p, Author::Unattributed).await
                    }
                    3 => {
                        claim_open(f.mirrors.lane(), &f.db, AGENT, std::slice::from_ref(&p))
                            .await
                            .unwrap();
                        bytes = Some(variant(&p, rng.below(10)).await);
                        let who = author_of(&f.db, &p).await.unwrap();
                        let r = file_seen(f.mirrors.lane(), &f.db, &p, who).await;
                        claim_release(f.mirrors.lane(), &f.db, AGENT, std::slice::from_ref(&p))
                            .await
                            .unwrap();
                        r
                    }
                    4 => {
                        let words = ["parked", "in-review", "open"];
                        set_status(&f, &p, "2", words[rng.below(3)]).await;
                        records_changed(f.mirrors.lane(), &f.db, &p).await
                    }
                    5 => {
                        let rs = [Resolution::Mine, Resolution::Record, Resolution::Discard];
                        resolve(f.mirrors.lane(), &f.db, &p, rs[rng.below(3)]).await
                    }
                    6 => {
                        let s = forget(f.mirrors.lane(), &f.db, &p, DetachWhy::Forgot).await;
                        assert!(
                            matches!(s, Ok(State::Detached { .. })),
                            "forget works from every state: seed {seed} move {at}: {s:?}"
                        );
                        put(
                            &f,
                            REL,
                            &eitri::fs::read_to_string_async(&p)
                                .await
                                .unwrap_or_default(),
                        )
                        .await;
                        crate::records::worker::Worker::start(
                            f.mirrors.clone(),
                            f.db.clone(),
                            f.hub.clone(),
                            std::sync::Arc::new(|_: &str, _: serde_json::Value| {}),
                        )
                        .send(&p, Event::Adopt)
                        .await
                    }
                    _ => restart(f.mirrors.lane(), &f.db)
                        .await
                        .map(|_| State::Detached {
                            why: DetachWhy::Forgot,
                            renders: Vec::new(),
                        }),
                };
                // a crash planned at a step this move never reached did not happen: it must not fire in the restart
                clear_steps(f.mirrors.lane(), &p);
                if crash || r.is_err() {
                    // what a crash left is finished by the start, from the rows alone
                    restart(f.mirrors.lane(), &f.db).await.unwrap();
                }
                let once = snapshot(&f, &p).await;
                restart(f.mirrors.lane(), &f.db).await.unwrap();
                let twice = snapshot(&f, &p).await;
                assert_eq!(
                    once, twice,
                    "a restart twice is a restart once: seed {seed} move {at}"
                );
                check(&f, &p, bytes.as_deref(), seed, at).await;
            }
            // the user answers every hold: everything ends clean or detached
            for _ in 0..4 {
                if matches!(state(&f.db, &p).await.unwrap(), Some(State::Held { .. })) {
                    resolve(f.mirrors.lane(), &f.db, &p, Resolution::Record)
                        .await
                        .unwrap();
                }
            }
            let end = state(&f.db, &p).await.unwrap();
            assert!(
                matches!(end, Some(State::Clean { .. } | State::Detached { .. })),
                "seed {seed}: {end:?}"
            );
        });
    }
}
