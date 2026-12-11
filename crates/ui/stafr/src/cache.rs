//! The line cache: shaped lines by version. An entry is found only for the text, role, effective scale, language and
//! `Fonts` generation it was made for, so an entry of an old generation is a miss and never a stale hit. The bound is
//! a count of lines (the least recently used goes first), never a time.

use crate::{Fonts, Role, shape};
use glitnir::text::TextRun;
use kvardi::Scale;
use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    text: u64,
    role: Role,
    scale: u32,
    lang: u64,
    generation: u64,
}

/// The lines shaped so far.
pub struct LineCache {
    cap: usize,
    lines: HashMap<Key, (Arc<TextRun>, u64)>,
    /// Use stamps, oldest first, each naming the entry it stamps.
    order: BTreeMap<u64, Key>,
    stamp: u64,
    misses: u64,
}

fn hash_of(t: &impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    t.hash(&mut h);
    h.finish()
}

impl LineCache {
    /// A cache of at most CAP lines.
    pub fn new(cap: usize) -> LineCache {
        LineCache {
            cap: cap.max(1),
            lines: HashMap::new(),
            order: BTreeMap::new(),
            stamp: 0,
            misses: 0,
        }
    }

    /// TEXT shaped in role R for scale S: the cached line, or a new one.
    pub fn get(
        &mut self,
        b: &saman::Blocking,
        f: &Fonts,
        r: Role,
        text: &str,
        lang: Option<&str>,
        s: &Scale,
    ) -> Arc<TextRun> {
        let key = Key {
            text: hash_of(&text),
            role: r,
            scale: s.effective().to_bits(),
            lang: hash_of(&lang),
            generation: f.generation(),
        };
        self.stamp += 1;
        if let Some((run, at)) = self.lines.get_mut(&key) {
            self.order.remove(at);
            *at = self.stamp;
            self.order.insert(self.stamp, key);
            return run.clone();
        }
        self.misses += 1;
        let run = Arc::new(shape(b, f, r, text, lang, s));
        while self.lines.len() >= self.cap {
            let Some((_, old)) = self.order.pop_first() else {
                break;
            };
            self.lines.remove(&old);
        }
        self.order.insert(self.stamp, key.clone());
        self.lines.insert(key, (run.clone(), self.stamp));
        run
    }

    /// How many lines were shaped because the cache had none.
    pub fn misses(&self) -> u64 {
        self.misses
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}
