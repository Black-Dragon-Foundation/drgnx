//! The index's segments as a reader sees them (speed design §2.1, §2.2): `ngram_seg` (one per batch of whole files, or
//! per merge; `live`, `building` or `dropped`), `ngram_blob` (each indexed blob and its id) and `ngram_post` (per gram
//! and segment, the count `n` and the delta-encoded ids of the blobs that hold it; `wild` blobs are the gram
//! [`WILD`]). A segment is never changed; a merge writes a new one and drops the old. The writes are the one writer's
//! (`snapshot/ngram.rs`); everything here reads, on any connection (the pool's), and only `live` segments are read.

use super::plan::{keep_reading, order};
use super::sets::{intersect, union};
use super::{Gram, Need, SCAN_SHARE};
use crate::snapshot::PlanRead;
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};

/// The posting key of the blobs that hold a code point a case-insensitive match may reach through another byte (real
/// grams are 32-bit and never negative).
pub(crate) const WILD: i64 = -1;

/// The meta row of the indexed blobs' count (the writer keeps it in the same transaction as the segments).
pub(crate) const META_TOTAL: &str = "ngram_total";

fn put_varint(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Ascending IDS, each as the varint of its distance from the one before.
pub(crate) fn encode(ids: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ids.len() * 2);
    let mut prev = 0u32;
    for id in ids {
        put_varint(&mut out, *id - prev);
        prev = *id;
    }
    out
}

/// The ids ENCODE wrote.
pub(crate) fn decode(bytes: &[u8]) -> Vec<u32> {
    let (mut out, mut v, mut shift, mut prev) = (Vec::new(), 0u32, 0u32, 0u32);
    for b in bytes {
        v |= u32::from(b & 0x7f) << shift;
        if b & 0x80 != 0 {
            shift += 7;
        } else {
            prev += v;
            out.push(prev);
            (v, shift) = (0, 0);
        }
    }
    out
}

/// The ids of the live segments (the ones a query reads).
pub(crate) fn live_segs(c: &Connection) -> urdr::Result<HashSet<i64>> {
    Ok(c.prepare("select id from ngram_seg where state = 'live'")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

/// The indexed blobs the writer counted.
pub(crate) fn total_of(c: &Connection) -> urdr::Result<u64> {
    Ok(urdr::meta(c, META_TOTAL)?
        .and_then(|v| v.parse().ok())
        .unwrap_or(0))
}

/// What a plan read: the candidate blob ids (none: the index does not narrow this need), and the lists it decoded.
#[derive(Debug, Default)]
pub(crate) struct Planned {
    pub(crate) ids: Option<Vec<u32>>,
    pub(crate) reads: Vec<PlanRead>,
}

struct Planner<'a> {
    c: &'a Connection,
    live: HashSet<i64>,
    total: u64,
    reads: Vec<PlanRead>,
    counts: HashMap<i64, u64>,
}

impl Planner<'_> {
    /// The blobs that hold GRAM (the posting rows' counts of the live segments: what the plan costs, not decoded).
    fn count(&mut self, gram: i64) -> urdr::Result<u64> {
        if let Some(n) = self.counts.get(&gram) {
            return Ok(*n);
        }
        let c = self.c;
        let mut st = c.prepare("select seg, n from ngram_post where gram = ?1")?;
        let rows = st.query_map([gram], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        let mut n = 0u64;
        for row in rows {
            let (seg, k) = row?;
            if self.live.contains(&seg) {
                n += u64::try_from(k).unwrap_or(0);
            }
        }
        self.counts.insert(gram, n);
        Ok(n)
    }

    /// The ids of the blobs that hold GRAM, ascending (one list decoded).
    fn list(&mut self, gram: i64) -> urdr::Result<Vec<u32>> {
        self.reads.push(match u32::try_from(gram) {
            Ok(g) => PlanRead::Gram(g),
            Err(_) => PlanRead::Wild,
        });
        let c = self.c;
        let mut st = c.prepare("select seg, ids from ngram_post where gram = ?1")?;
        let rows = st.query_map([gram], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?;
        let mut out: Vec<u32> = Vec::new();
        for row in rows {
            let (seg, bytes) = row?;
            if self.live.contains(&seg) {
                let ids = decode(&bytes);
                out = if out.is_empty() {
                    ids
                } else {
                    union(&out, &ids)
                };
            }
        }
        Ok(out)
    }

    /// About how many blobs NEED lets through (what orders an `And`'s parts).
    fn estimate(&mut self, need: &Need) -> urdr::Result<u64> {
        Ok(match need {
            Need::Any => self.total,
            Need::All(grams) => {
                let mut least = self.total;
                for g in grams {
                    least = least.min(self.count(i64::from(*g))?);
                }
                least
            }
            Need::And(parts) => {
                let mut least = self.total;
                for p in parts {
                    least = least.min(self.estimate(p)?);
                }
                least
            }
            Need::Or(parts) => {
                let mut sum = 0u64;
                for p in parts {
                    sum = sum.saturating_add(self.estimate(p)?);
                }
                sum.min(self.total)
            }
            Need::Folded(inner) => self
                .estimate(inner)?
                .saturating_add(self.count(WILD)?)
                .min(self.total),
        })
    }

    /// The blobs that hold every one of GRAMS: the rarest first, none of the common ones, reading stopped early (see
    /// [`super::plan`]). None: nothing here narrows.
    fn all(&mut self, grams: &[Gram]) -> urdr::Result<Option<Vec<u32>>> {
        let mut counts: Vec<(Gram, u64)> = Vec::with_capacity(grams.len());
        for g in grams {
            counts.push((*g, self.count(i64::from(*g))?));
        }
        // a gram no blob holds: no blob holds them all
        if counts.iter().any(|(_, n)| *n == 0) {
            return Ok(Some(Vec::new()));
        }
        let mut running: Option<Vec<u32>> = None;
        for g in order(&counts, self.total) {
            let next = counts.iter().find(|(x, _)| *x == g).map_or(0, |(_, n)| *n);
            if let Some(r) = &running
                && !keep_reading(r.len(), next)
            {
                break;
            }
            let list = self.list(i64::from(g))?;
            let now = match running.take() {
                None => list,
                Some(r) => intersect(&r, &list),
            };
            let empty = now.is_empty();
            running = Some(now);
            if empty {
                break;
            }
        }
        Ok(running)
    }

    fn eval(&mut self, need: &Need) -> urdr::Result<Option<Vec<u32>>> {
        Ok(match need {
            Need::Any => None,
            Need::All(grams) => self.all(grams)?,
            Need::And(parts) => {
                let mut ranked: Vec<(u64, &Need)> = Vec::with_capacity(parts.len());
                for p in parts {
                    ranked.push((self.estimate(p)?, p));
                }
                ranked.sort_by_key(|(n, _)| *n);
                let mut running: Option<Vec<u32>> = None;
                for (est, p) in ranked {
                    if let Some(r) = &running
                        && !keep_reading(r.len(), est)
                    {
                        break;
                    }
                    if let Some(s) = self.eval(p)? {
                        let now = match running.take() {
                            None => s,
                            Some(r) => intersect(&r, &s),
                        };
                        let empty = now.is_empty();
                        running = Some(now);
                        if empty {
                            break;
                        }
                    }
                }
                running
            }
            Need::Folded(inner) => {
                let Some(ids) = self.eval(inner)? else {
                    return Ok(None);
                };
                let wild = self.list(WILD)?;
                Some(union(&ids, &wild))
            }
            Need::Or(parts) => {
                let mut out: Vec<u32> = Vec::new();
                for p in parts {
                    match self.eval(p)? {
                        None => return Ok(None),
                        Some(s) => out = union(&out, &s),
                    }
                }
                Some(out)
            }
        })
    }
}

/// The indexed blobs that can hold a match of NEED, at the epoch C's transaction sees (a [`Need::Folded`] one takes the
/// `wild` ones too). No ids: no narrowing, either because NEED asks for nothing, or every gram is too common, or more
/// than [`SCAN_SHARE`] percent of the indexed blobs qualify (the scan is cheaper).
pub(crate) fn plan(c: &Connection, need: &Need) -> urdr::Result<Planned> {
    if matches!(need, Need::Any) {
        return Ok(Planned::default());
    }
    let mut p = Planner {
        c,
        live: live_segs(c)?,
        total: total_of(c)?,
        reads: Vec::new(),
        counts: HashMap::new(),
    };
    // the fresh blobs are in no segment: each of them is a candidate of every need
    let ids = match p.eval(need)? {
        Some(ids) => Some(union(&ids, &fresh_ids(c)?)),
        None => None,
    };
    let ids = ids.filter(|ids| {
        (ids.len() as u64).saturating_mul(100) <= p.total.saturating_mul(SCAN_SHARE as u64)
    });
    Ok(Planned {
        ids,
        reads: p.reads,
    })
}

/// The ids of the blobs that are in no segment yet, ascending.
fn fresh_ids(c: &Connection) -> urdr::Result<Vec<u32>> {
    Ok(c.prepare("select id from ngram_fresh order by id")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

/// The index id of the blob BLOB (none: it is not indexed).
pub(crate) fn id_of(c: &Connection, blob: &str) -> urdr::Result<Option<u32>> {
    let mut st = c.prepare("select id from ngram_blob where blob = ?1")?;
    let mut rows = st.query([blob])?;
    Ok(match rows.next()? {
        Some(r) => u32::try_from(r.get::<_, i64>(0)?).ok(),
        None => None,
    })
}
