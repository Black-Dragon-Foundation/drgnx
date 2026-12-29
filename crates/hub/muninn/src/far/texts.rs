//! The texts that are not on disk ([`crate::host::texts`]) over a link whose lines have a limit.
//!
//! One answer names each path with its text's hash and length, and has [`PIECES`] bytes of text at most. The side that asks
//! keeps the pieces and asks again with what it has, until it has each text of one answer. So all the texts are of the
//! moment of the last answer, a text that changed on the way is asked for anew, and a text of any length comes over.

use super::any_path::AnyPath;
use super::shapes::{Bytes, Fault};
use super::{Reply, Wire, answer, ask, unavailable};
use crate::host::texts::{EditorHeld, HeldBody, HeldText, TextHash};
use crate::host::{Host, WhyNotKnown};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// The most bytes of text in one answer: with base64 and the paths it is well below the limit of a line.
pub(super) const PIECES: usize = 4 << 20;

/// The most questions for one set of texts: 1 GiB of text. Only texts that change faster than they come over get there.
const ROUNDS: usize = 256;

/// `host/overlay-texts` and `host/unsaved-texts`: the texts of ROOT, of the session's overlay or of the user's editor.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Ask {
    /// None: the user's editor.
    pub session: Option<String>,
    pub root: AnyPath,
    /// The texts that the asker has.
    pub known: Vec<TextHash>,
    /// How many bytes it has of the others.
    pub begun: Vec<Begun>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Begun {
    hash: TextHash,
    has: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Told {
    texts: Vec<ToldText>,
    unplaced: Vec<u64>,
    unknown: Vec<(String, WhyNotKnown)>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ToldText {
    path: String,
    body: ToldBody,
}

#[derive(Debug, Serialize, Deserialize)]
enum ToldBody {
    Gone,
    Known(TextHash),
    /// The bytes from FROM on of the text of HASH, which has LEN; often none, when the answer is full or has them already.
    Piece {
        hash: TextHash,
        len: usize,
        from: usize,
        bytes: Bytes,
    },
}

/// The answer of HOST to a question for texts.
pub(super) fn told(host: Arc<dyn Host>, method: &'static str, params: serde_json::Value) -> Reply {
    answer(method, params, move |q: Ask| async move {
        let held = match &q.session {
            Some(session) => {
                let texts = host.overlay_texts(session, &q.root.0, q.known).await;
                texts.map(|texts| EditorHeld {
                    texts,
                    unplaced: Vec::new(),
                    unknown: Vec::new(),
                })
            }
            None => host.unsaved_texts(&q.root.0, q.known).await,
        };
        Ok(held.map(|held| cut(held, &q.begun)).map_err(Fault::from))
    })
}

/// HELD as one answer, for an asker that has BEGUN.
fn cut(held: EditorHeld, begun: &[Begun]) -> Told {
    let begun: HashMap<TextHash, usize> = begun.iter().map(|b| (b.hash, b.has)).collect();
    let mut room = PIECES;
    let mut told = HashSet::new();
    let mut body = |body| match body {
        HeldBody::Gone => ToldBody::Gone,
        HeldBody::Known(hash) => ToldBody::Known(hash),
        HeldBody::Text(hash, text) => {
            let from = begun.get(&hash).copied().unwrap_or(0).min(text.len());
            // two paths can have one text
            let n = if told.insert(hash) {
                room.min(text.len() - from)
            } else {
                0
            };
            room -= n;
            ToldBody::Piece {
                hash,
                len: text.len(),
                from,
                bytes: Bytes(text[from..from + n].to_vec()),
            }
        }
    };
    let texts = held.texts.into_iter().map(|t| ToldText {
        path: t.path,
        body: body(t.body),
    });
    Told {
        texts: texts.collect(),
        unplaced: held.unplaced,
        unknown: held.unknown,
    }
}

/// The texts that the other side of WIRE has for Q, without those that Q knows.
pub(super) async fn gathered(
    wire: Arc<dyn Wire>,
    method: &'static str,
    mut q: Ask,
) -> villa::Result<EditorHeld> {
    let known: HashSet<TextHash> = q.known.iter().copied().collect();
    let mut have = Have::default();
    for _ in 0..ROUNDS {
        let told: Result<Told, Fault> = ask(&*wire, method, &q).await.map_err(unavailable)?;
        let told = told?;
        if have.takes(&told.texts) {
            let texts = told.texts.into_iter().map(|t| have.held(t, &known));
            return Ok(EditorHeld {
                texts: texts.collect::<villa::Result<_>>()?,
                unplaced: told.unplaced,
                unknown: told.unknown,
            });
        }
        q.known = known.iter().chain(have.whole.keys()).copied().collect();
        let begun = have.begun.iter();
        q.begun = begun
            .map(|(hash, bytes)| Begun {
                hash: *hash,
                has: bytes.len(),
            })
            .collect();
    }
    Err(villa::Error::unavailable(
        "the texts that are not saved change faster than they can be read",
    ))
}

/// What came over.
#[derive(Default)]
struct Have {
    whole: HashMap<TextHash, Arc<[u8]>>,
    begun: HashMap<TextHash, Vec<u8>>,
}

impl Have {
    /// Takes the pieces of one answer. True: no text of it is missing.
    fn takes(&mut self, told: &[ToldText]) -> bool {
        let mut named = HashSet::new();
        for text in told {
            let ToldBody::Piece {
                hash,
                len,
                from,
                bytes,
            } = &text.body
            else {
                continue;
            };
            if self.whole.contains_key(hash) {
                continue;
            }
            named.insert(*hash);
            let has = self.begun.entry(*hash).or_default();
            if has.len() == *from {
                has.extend_from_slice(&bytes.0);
            }
            if has.len() == *len {
                let text = std::mem::take(has);
                self.begun.remove(hash);
                self.whole.insert(*hash, text.into());
            }
        }
        // a text that the last answer does not name has changed: nobody asks for the rest of it
        self.begun.retain(|hash, _| named.contains(hash));
        self.begun.is_empty()
    }

    /// The text TOLD, for a question that knew KNOWN.
    fn held(&self, told: ToldText, known: &HashSet<TextHash>) -> villa::Result<HeldText> {
        let body = match told.body {
            ToldBody::Gone => HeldBody::Gone,
            ToldBody::Known(hash) if known.contains(&hash) => HeldBody::Known(hash),
            ToldBody::Known(hash) | ToldBody::Piece { hash, .. } => {
                let text = self.whole.get(&hash).ok_or_else(|| {
                    villa::Error::internal("a text that is not saved did not come over")
                })?;
                HeldBody::Text(hash, text.clone())
            }
        };
        Ok(HeldText {
            path: told.path,
            body,
        })
    }
}
