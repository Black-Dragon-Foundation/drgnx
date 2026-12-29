//! The fixed part of a recorded key (recorded keys, design 5.1): what a stage contributes to every manifest that is not a
//! file the unit read: the stage's own resolved record (its environment is in it), the platform, the keys of its
//! toolchain and artifacts, and the machine facts the stage names. Pure; one SHA-256 over length-prefixed fields.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use super::Fact;
use crate::cachekey::Feed;

/// The prefix of the encoding: a change of the encoding is a new prefix, so an old key is a miss.
const SCHEMA: &str = "fixed-v2";

impl Fact {
    /// The pack's words for the facts, in the order of the enum.
    pub const WORDS: [&'static str; 4] = ["kernel", "cpu", "memory", "gpu"];

    /// The fact a pack word names.
    pub fn from_word(word: &str) -> Option<Fact> {
        match word {
            "kernel" => Some(Fact::Kernel),
            "cpu" => Some(Fact::Cpu),
            "memory" => Some(Fact::Memory),
            "gpu" => Some(Fact::Gpu),
            _ => None,
        }
    }

    /// The word of a fact: the key of its value in [`FixedPart::facts`].
    pub fn word(self) -> &'static str {
        Self::WORDS[self as usize]
    }
}

/// The inputs of the fixed part.
#[derive(Clone, Debug)]
pub struct FixedPart<'a> {
    /// The stage's resolved entry, hashed ([`crate::passkey::entry_hash`]).
    pub entry_hash: &'a str,
    pub platform: &'a str,
    pub arch: &'a str,
    pub toolchain_key: &'a str,
    /// `(artifact, key)` of each artifact the stage uses.
    pub artifact_keys: &'a [(String, String)],
    /// The facts the stage names, by word, with their values.
    pub facts: &'a BTreeMap<String, String>,
    /// The runner's recorder version (its call table and its reducer): a fix of the recorder makes every old manifest a
    /// miss, with no one to remember it.
    pub recorder: &'a str,
    /// A hash of the preset's trace patterns ([`tables_hash`]).
    pub trace_tables: &'a str,
}

/// A hash of the preset's `[trace]` table (hex SHA-256 of its `Debug` form: every field is in it).
pub fn tables_hash(t: &super::TraceTables) -> String {
    let text = format!("{t:?}");
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The fixed part's key (hex SHA-256). Every list is sorted before it is fed, so the order of the inputs is not part of
/// the key.
pub fn fixed_part(f: &FixedPart) -> String {
    let mut h = Feed(Sha256::new());
    h.str(SCHEMA);
    h.str(f.entry_hash);
    h.str(f.platform);
    h.str(f.arch);
    h.str(f.toolchain_key);
    pairs(
        &mut h,
        "artifact",
        f.artifact_keys.iter().map(|(a, b)| (a, b)),
    );
    pairs(&mut h, "fact", f.facts.iter());
    h.str("recorder");
    h.str(f.recorder);
    h.str("trace-tables");
    h.str(f.trace_tables);
    h.0.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A named list of pairs, sorted.
fn pairs<'a>(h: &mut Feed, name: &str, list: impl Iterator<Item = (&'a String, &'a String)>) {
    let mut v: Vec<(&String, &String)> = list.collect();
    v.sort();
    h.str(name);
    h.0.update((v.len() as u64).to_le_bytes());
    for (a, b) in v {
        h.str(a);
        h.str(b);
    }
}

#[cfg(test)]
mod tests {
    mod rk;
}
