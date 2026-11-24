//! The change rings of an edit history: one per tracked text buffer of the host, keyed by an opaque id.
//!
//! The host calls [`push`] after each change to a tracked text, and drains the ring later with [`peek`] and [`pop`]
//! (oldest first).  A ring that would grow past
//! [`MAX_CHANGES`] or [`MAX_BYTES`] drops what it holds and is marked for a resync: the host then reads the whole text
//! again, and changes pushed until it does are dropped too (the text it reads holds them).  The text of a change is the
//! host's bytes, kept as they are.  Called from the host's main thread; the lock only makes the static sound.

use crate::status::{GLITNIR_E_ARG, GLITNIR_E_STATE, GLITNIR_OK};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

/// The most changes a ring holds before it resyncs.
pub const MAX_CHANGES: usize = 1 << 16;
/// The most text bytes a ring holds before it resyncs.
pub const MAX_BYTES: usize = 64 << 20;

/// [`peek`] and [`pop`]: the ring is empty.
pub const GLITNIR_HISTORY_EMPTY: i32 = 1;
/// [`peek`] and [`push`]: the ring is marked for a resync.
pub const GLITNIR_HISTORY_RESYNC: i32 = 2;

/// One change as the host sees it: the text from character START, OLD_LEN characters long, was replaced by
/// NCHARS characters (NBYTES bytes) at TIME, under ORIGIN (the host's index of who made it).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HistoryHead {
    pub start: i64,
    pub old_len: i64,
    pub nchars: i64,
    pub nbytes: u64,
    pub time: f64,
    pub origin: u32,
}

#[derive(Debug)]
struct Change {
    head: HistoryHead,
    text: Vec<u8>,
}

#[derive(Debug, Default)]
struct Ring {
    changes: VecDeque<Change>,
    bytes: usize,
    resync: bool,
}

#[derive(Debug, Default)]
struct Rings {
    by_key: HashMap<u64, Ring>,
}

static RINGS: Mutex<Option<Rings>> = Mutex::new(None);

fn rings() -> MutexGuard<'static, Option<Rings>> {
    saman::lock(&RINGS)
}

fn with<R>(f: impl FnOnce(&mut Rings) -> R) -> R {
    f(rings().get_or_insert_with(Rings::default))
}

/// Start (ON) or stop tracking KEY.  Starting a tracked key keeps its ring; stopping drops it.
pub fn track(key: u64, on: bool) {
    with(|r| {
        if on {
            r.by_key.entry(key).or_default();
        } else {
            r.by_key.remove(&key);
        }
    });
}

/// Record a change of KEY whose text is the concatenation of PARTS.  `GLITNIR_OK` when kept,
/// `GLITNIR_HISTORY_RESYNC` when the ring is (now) marked for a resync, `GLITNIR_E_STATE` when KEY is not tracked.
pub fn push(key: u64, mut head: HistoryHead, parts: &[&[u8]]) -> i32 {
    with(|r| {
        let Some(ring) = r.by_key.get_mut(&key) else {
            return GLITNIR_E_STATE;
        };
        if ring.resync {
            return GLITNIR_HISTORY_RESYNC;
        }
        let n: usize = parts.iter().map(|p| p.len()).sum();
        if ring.changes.len() >= MAX_CHANGES || ring.bytes + n > MAX_BYTES {
            mark(ring);
            return GLITNIR_HISTORY_RESYNC;
        }
        let mut text = Vec::with_capacity(n);
        for p in parts {
            text.extend_from_slice(p);
        }
        head.nbytes = n as u64;
        ring.bytes += n;
        ring.changes.push_back(Change { head, text });
        GLITNIR_OK
    })
}

fn mark(ring: &mut Ring) {
    ring.changes.clear();
    ring.bytes = 0;
    ring.resync = true;
}

/// Mark KEY's ring for a resync (its text was replaced as a whole).
pub fn resync(key: u64) -> i32 {
    with(|r| match r.by_key.get_mut(&key) {
        Some(ring) => {
            mark(ring);
            GLITNIR_OK
        }
        None => GLITNIR_E_STATE,
    })
}

/// KEY's oldest change, or why there is none.
pub fn peek(key: u64) -> Result<HistoryHead, i32> {
    with(|r| {
        let ring = r.by_key.get(&key).ok_or(GLITNIR_E_STATE)?;
        if ring.resync {
            return Err(GLITNIR_HISTORY_RESYNC);
        }
        ring.changes
            .front()
            .map(|c| c.head)
            .ok_or(GLITNIR_HISTORY_EMPTY)
    })
}

/// Remove KEY's oldest change, its text copied into OUT (exactly its length).  `GLITNIR_E_ARG` when OUT has another
/// length, `GLITNIR_HISTORY_EMPTY` or `GLITNIR_HISTORY_RESYNC` when there is none.
pub fn pop(key: u64, out: &mut [u8]) -> i32 {
    with(|r| {
        let Some(ring) = r.by_key.get_mut(&key) else {
            return GLITNIR_E_STATE;
        };
        if ring.resync {
            return GLITNIR_HISTORY_RESYNC;
        }
        match ring.changes.front() {
            None => GLITNIR_HISTORY_EMPTY,
            Some(c) if c.text.len() != out.len() => GLITNIR_E_ARG,
            Some(_) => {
                let c = ring.changes.pop_front().expect("a front");
                out.copy_from_slice(&c.text);
                ring.bytes -= c.text.len();
                GLITNIR_OK
            }
        }
    })
}

/// Clear KEY's ring and its resync mark (the host read the whole text).
pub fn clear(key: u64) -> i32 {
    with(|r| match r.by_key.get_mut(&key) {
        Some(ring) => {
            *ring = Ring::default();
            GLITNIR_OK
        }
        None => GLITNIR_E_STATE,
    })
}

/// How many rings hold a change or a resync mark.
pub fn pending() -> u64 {
    with(|r| {
        r.by_key
            .values()
            .filter(|g| g.resync || !g.changes.is_empty())
            .count() as u64
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every test takes its own keys: the rings are one static, and the tests run in parallel.
    fn head(start: i64, old_len: i64, nchars: i64) -> HistoryHead {
        HistoryHead {
            start,
            old_len,
            nchars,
            nbytes: 0,
            time: 1.5,
            origin: 3,
        }
    }

    fn drain(key: u64) -> Result<Vec<(HistoryHead, Vec<u8>)>, i32> {
        let mut out = Vec::new();
        loop {
            match peek(key) {
                Ok(h) => {
                    let mut buf = vec![0; h.nbytes as usize];
                    assert_eq!(pop(key, &mut buf), GLITNIR_OK);
                    out.push((h, buf));
                }
                Err(GLITNIR_HISTORY_EMPTY) => return Ok(out),
                Err(e) => return Err(e),
            }
        }
    }

    /// Pattern D: changes come back oldest first, with the two parts of a text joined; an untracked key is refused.
    #[test]
    fn changes_come_back_in_order() {
        let k = 0x1001;
        assert_eq!(push(k, head(1, 0, 1), &[b"a"]), GLITNIR_E_STATE);
        track(k, true);
        assert_eq!(push(k, head(1, 0, 2), &[b"ab", b""]), GLITNIR_OK);
        assert_eq!(push(k, head(2, 1, 3), &[b"x", b"yz"]), GLITNIR_OK);
        assert_eq!(push(k, head(4, 2, 0), &[]), GLITNIR_OK);
        let got = drain(k).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(
            (got[0].0.start, got[0].0.nbytes, &got[0].1[..]),
            (1, 2, &b"ab"[..])
        );
        assert_eq!((got[1].0.old_len, &got[1].1[..]), (1, &b"xyz"[..]));
        assert_eq!(
            (got[2].0.old_len, got[2].0.nbytes, got[2].0.origin),
            (2, 0, 3)
        );
        assert_eq!(peek(k), Err(GLITNIR_HISTORY_EMPTY));
        track(k, false);
        assert_eq!(peek(k), Err(GLITNIR_E_STATE));
    }

    /// Pattern D: a pop into a buffer of the wrong length takes nothing.
    #[test]
    fn a_pop_takes_exactly_the_text() {
        let k = 0x1002;
        track(k, true);
        push(k, head(1, 0, 3), &[b"abc"]);
        assert_eq!(pop(k, &mut [0; 2]), GLITNIR_E_ARG);
        let mut buf = [0; 3];
        assert_eq!(pop(k, &mut buf), GLITNIR_OK);
        assert_eq!(&buf, b"abc");
        assert_eq!(pop(k, &mut []), GLITNIR_HISTORY_EMPTY);
        track(k, false);
    }

    /// Pattern D: past the count cap the ring resyncs, drops what it had and every later push, until cleared.
    #[test]
    fn the_count_cap_resyncs() {
        let k = 0x1003;
        track(k, true);
        for i in 0..MAX_CHANGES {
            assert_eq!(push(k, head(i as i64 + 1, 0, 1), &[b"x"]), GLITNIR_OK);
        }
        assert_eq!(push(k, head(1, 0, 1), &[b"x"]), GLITNIR_HISTORY_RESYNC);
        assert_eq!(push(k, head(1, 0, 1), &[b"x"]), GLITNIR_HISTORY_RESYNC);
        assert_eq!(peek(k), Err(GLITNIR_HISTORY_RESYNC));
        assert_eq!(clear(k), GLITNIR_OK);
        assert_eq!(peek(k), Err(GLITNIR_HISTORY_EMPTY));
        assert_eq!(push(k, head(1, 0, 1), &[b"y"]), GLITNIR_OK);
        assert_eq!(drain(k).unwrap().len(), 1);
        track(k, false);
    }

    /// Pattern D: one change as large as the byte cap is kept; a byte more resyncs.
    #[test]
    fn the_byte_cap_resyncs() {
        let k = 0x1004;
        track(k, true);
        let big = vec![b'z'; MAX_BYTES];
        assert_eq!(push(k, head(1, 0, MAX_BYTES as i64), &[&big]), GLITNIR_OK);
        assert_eq!(push(k, head(1, 0, 1), &[b"!"]), GLITNIR_HISTORY_RESYNC);
        assert_eq!(drain(k), Err(GLITNIR_HISTORY_RESYNC));
        clear(k);
        assert_eq!(push(k, head(1, 0, 1), &[b"!"]), GLITNIR_OK);
        track(k, false);
    }

    /// Pattern D: a resync asked for drops the ring; tracking a tracked key again keeps it.
    #[test]
    fn a_resync_drops_the_ring() {
        let k = 0x1005;
        track(k, true);
        push(k, head(1, 0, 1), &[b"a"]);
        track(k, true);
        assert_eq!(peek(k).map(|h| h.nbytes), Ok(1));
        assert_eq!(resync(k), GLITNIR_OK);
        assert_eq!(peek(k), Err(GLITNIR_HISTORY_RESYNC));
        assert_eq!(resync(0x1fff), GLITNIR_E_STATE);
        track(k, false);
    }
}
