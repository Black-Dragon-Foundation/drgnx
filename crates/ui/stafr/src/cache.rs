//! The line cache: shaped lines by version. An entry is found only for the text, role, effective scale, language and
//! `Fonts` generation it was made for, so an entry of an old generation is a miss and never a stale hit. The bound is
//! a count of lines (the least recently used goes first), never a time.

use crate::{Fonts, Role, shape_wide};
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
    lines: HashMap<Key, Line>,
    /// Use stamps, oldest first, each naming the entry it stamps.
    order: BTreeMap<u64, Key>,
    stamp: u64,
    misses: u64,
}

struct Line {
    run: Arc<TextRun>,
    room: i32,
    /// The stamp of its last use.
    at: u64,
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
        self.line(b, f, (r, text, lang), s).0
    }

    /// The whole device pixels that TEXT needs in role R for scale S. The pen of the last letter stands between two
    /// pixels, and a box that ends at [`TextRun::width`] cuts a part of that letter.
    pub fn room(&mut self, b: &saman::Blocking, f: &Fonts, r: Role, text: &str, s: &Scale) -> i32 {
        self.line(b, f, (r, text, None), s).1
    }

    fn line(
        &mut self,
        b: &saman::Blocking,
        f: &Fonts,
        (r, text, lang): (Role, &str, Option<&str>),
        s: &Scale,
    ) -> (Arc<TextRun>, i32) {
        let key = Key {
            text: hash_of(&text),
            role: r,
            scale: s.effective().to_bits(),
            lang: hash_of(&lang),
            generation: f.generation(),
        };
        self.stamp += 1;
        if let Some(line) = self.lines.get_mut(&key) {
            self.order.remove(&line.at);
            line.at = self.stamp;
            self.order.insert(self.stamp, key);
            return (line.run.clone(), line.room);
        }
        self.misses += 1;
        let (run, wide) = shape_wide(b, f, r, text, lang, s);
        // the sum of the advances has the noise of the floats
        let room = run.width().max((wide - 0.01).ceil() as i32);
        let run = Arc::new(run);
        while self.lines.len() >= self.cap {
            let Some((_, old)) = self.order.pop_first() else {
                break;
            };
            self.lines.remove(&old);
        }
        self.order.insert(self.stamp, key.clone());
        let line = Line {
            run: run.clone(),
            room,
            at: self.stamp,
        };
        self.lines.insert(key, line);
        (run, room)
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
