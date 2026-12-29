//! The texts that are not on disk, as the hub tells them to the search. A question names the hashes of the texts that the
//! search still has, and the answer has each path with the hash of its text; the text comes with it only when it is none of
//! those. One question and one answer, so no text can change between a list and its texts, and a hash is never told for a
//! text that it is not of.

use hrafn::aside::{Body, Overlaid};
use std::collections::HashSet;
use std::sync::Arc;

/// The hash of a text's bytes (SHA-256).
pub type TextHash = [u8; 32];

/// The hash of TEXT.
pub fn hash_of(text: &[u8]) -> TextHash {
    use sha2::Digest as _;
    sha2::Sha256::digest(text).into()
}

/// One path whose text is not the text on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldText {
    /// Relative to the root that the question names.
    pub path: String,
    pub body: HeldBody,
}

/// What the path holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeldBody {
    /// It is deleted.
    Gone,
    /// The text of this hash, which the question knows.
    Known(TextHash),
    /// This text, and its hash.
    Text(TextHash, Arc<[u8]>),
}

/// What the user's editor holds and has not saved.
#[derive(Clone, Debug, Default)]
pub struct EditorHeld {
    /// Each file of the checkout that has such a text.
    pub texts: Vec<HeldText>,
    /// [`super::EditorTexts::unplaced`].
    pub unplaced: Vec<u64>,
    /// [`super::EditorTexts::unknown`].
    pub unknown: Vec<(String, super::WhyNotKnown)>,
}

/// [`told`] on a blocking thread, for a hub that answers on its runtime: a hash takes a time that grows with the text.
pub async fn tell(texts: Overlaid, known: Vec<TextHash>) -> villa::Result<Vec<HeldText>> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    crate::clock::blocking(move |_b| told(texts, &known))
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))
}

/// The answer that has TEXTS, for a question that knows KNOWN.
pub fn told(texts: Overlaid, known: &[TextHash]) -> Vec<HeldText> {
    let known: HashSet<&TextHash> = known.iter().collect();
    let told = |body| match body {
        Body::Gone => HeldBody::Gone,
        Body::Text(text) => match hash_of(&text) {
            hash if known.contains(&hash) => HeldBody::Known(hash),
            hash => HeldBody::Text(hash, text),
        },
    };
    texts
        .into_iter()
        .map(|(path, body)| HeldText {
            path,
            body: told(body),
        })
        .collect()
}
