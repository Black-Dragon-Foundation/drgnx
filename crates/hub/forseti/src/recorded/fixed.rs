//! The fixed part of a recorded key (recorded keys, design 5.1): what a stage contributes to every manifest that is not a
//! file the unit read: the stage's own resolved record, the platform, the keys of its toolchain and artifacts, its
//! environment, the lock files its preset names, the variables the compile units depend on, and the machine facts the
//! stage names. Pure; one SHA-256 over length-prefixed fields.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use super::Fact;
use crate::cachekey::Feed;

/// The prefix of the encoding: a change of the encoding is a new prefix, so an old key is a miss.
const SCHEMA: &str = "fixed-v1";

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
    /// The stage's environment.
    pub env: &'a [(String, String)],
    /// `(path, blob)` of each lock file the preset names (`fetch.lock-files`), from the listing.
    pub locks: &'a [(String, String)],
    /// `(NAME, value)` of each variable a compile unit depends on (`# env-dep:`, `rerun-if-env-changed`); `None` is a
    /// variable that is not set, which differs from an empty one.
    pub env_deps: &'a [(String, Option<String>)],
    /// The facts the stage names, by word, with their values.
    pub facts: &'a BTreeMap<String, String>,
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
    pairs(&mut h, "env", f.env.iter().map(|(a, b)| (a, b)));
    pairs(&mut h, "lock", f.locks.iter().map(|(a, b)| (a, b)));
    let mut deps: Vec<&(String, Option<String>)> = f.env_deps.iter().collect();
    deps.sort();
    h.str("env-dep");
    h.0.update((deps.len() as u64).to_le_bytes());
    for (name, value) in deps {
        h.str(name);
        match value {
            Some(v) => {
                h.0.update([1]);
                h.str(v);
            }
            None => h.0.update([0]),
        }
    }
    pairs(&mut h, "fact", f.facts.iter());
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
