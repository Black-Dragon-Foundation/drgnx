//! The index's segments in the code store: `ngram_seg` (one per batch of whole files, with its merge level),
//! `ngram_blob` (each indexed blob, its segment and whether it is `wild`) and `ngram_post` (per segment and gram, the
//! delta-encoded ids of the blobs that hold it). A segment is never changed; a merge writes a new one and drops the old.
//! Every write here runs inside the one writer's transaction (`snapshot::apply_in`); the reads are the store's.

use super::{Gram, Grams, Need, SCAN_SHARE};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// This many segments of one level are merged into one of the next.
pub(crate) const FANOUT: i64 = 8;

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Ascending IDS, each as the varint of its distance from the one before.
fn encode(ids: &[i64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ids.len() * 2);
    let mut prev = 0i64;
    for id in ids {
        put_varint(&mut out, (*id - prev) as u64);
        prev = *id;
    }
    out
}

fn decode(bytes: &[u8]) -> Vec<i64> {
    let (mut out, mut v, mut shift, mut prev) = (Vec::new(), 0u64, 0u32, 0i64);
    for b in bytes {
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 != 0 {
            shift += 7;
        } else {
            prev += v as i64;
            out.push(prev);
            (v, shift) = (0, 0);
        }
    }
    out
}

/// ITEMS (blob, its grams) as one new segment of level 0. A blob already indexed, or given twice, is skipped.
pub(crate) fn write_segment(c: &Connection, items: &[(&str, &Grams)]) -> urdr::Result<()> {
    let mut fresh: Vec<(&str, &Grams)> = Vec::new();
    {
        let mut has = c.prepare("select 1 from ngram_blob where blob = ?1")?;
        let mut seen: HashSet<&str> = HashSet::new();
        for (blob, grams) in items {
            if seen.insert(*blob) && !has.exists([*blob])? {
                fresh.push((*blob, *grams));
            }
        }
    }
    if fresh.is_empty() {
        return Ok(());
    }
    c.execute("insert into ngram_seg(level) values (0)", [])?;
    let seg = c.last_insert_rowid();
    let mut post: BTreeMap<Gram, Vec<i64>> = BTreeMap::new();
    let mut add = c.prepare("insert into ngram_blob(blob, seg, wild) values (?1, ?2, ?3)")?;
    for (blob, grams) in fresh {
        add.execute(params![blob, seg, grams.wild])?;
        let id = c.last_insert_rowid();
        for k in &grams.keys {
            post.entry(*k).or_default().push(id);
        }
    }
    let mut put = c.prepare("insert into ngram_post(seg, gram, ids) values (?1, ?2, ?3)")?;
    for (gram, ids) in post {
        put.execute(params![seg, i64::from(gram), encode(&ids)])?;
    }
    Ok(())
}

/// The lowest level that holds [`FANOUT`] segments merged into one of the next level, the blobs no file row names any
/// more dropped. Whether a merge was made (call again for the next level).
pub(crate) fn merge(c: &Connection) -> urdr::Result<bool> {
    let level: Option<i64> = {
        let mut st = c.prepare(
            "select level from ngram_seg group by level having count(*) >= ?1 order by level limit 1",
        )?;
        let mut rows = st.query([FANOUT])?;
        rows.next()?.map(|r| r.get(0)).transpose()?
    };
    let Some(level) = level else {
        return Ok(false);
    };
    let segs: Vec<i64> = c
        .prepare("select id from ngram_seg where level = ?1")?
        .query_map([level], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let list = segs
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    c.execute_batch(&format!(
        "delete from ngram_blob where seg in ({list})
           and not exists (select 1 from file f where f.blob = ngram_blob.blob)"
    ))?;
    let alive: HashSet<i64> = c
        .prepare(&format!("select id from ngram_blob where seg in ({list})"))?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    c.execute("insert into ngram_seg(level) values (?1)", [level + 1])?;
    let new = c.last_insert_rowid();
    {
        let mut read = c.prepare(&format!(
            "select gram, ids from ngram_post where seg in ({list}) order by gram"
        ))?;
        let mut put = c.prepare("insert into ngram_post(seg, gram, ids) values (?1, ?2, ?3)")?;
        let mut rows = read.query([])?;
        let mut cur: Option<(i64, Vec<i64>)> = None;
        let mut flush = |cur: Option<(i64, Vec<i64>)>| -> urdr::Result<()> {
            if let Some((gram, mut ids)) = cur
                && !ids.is_empty()
            {
                ids.sort_unstable();
                put.execute(params![new, gram, encode(&ids)])?;
            }
            Ok(())
        };
        while let Some(r) = rows.next()? {
            let gram: i64 = r.get(0)?;
            let ids = decode(&r.get::<_, Vec<u8>>(1)?)
                .into_iter()
                .filter(|i| alive.contains(i));
            if let Some((g, all)) = &mut cur
                && *g == gram
            {
                all.extend(ids);
            } else {
                flush(cur.take())?;
                cur = Some((gram, ids.collect()));
            }
        }
        flush(cur)?;
    }
    c.execute_batch(&format!(
        "update ngram_blob set seg = {new} where seg in ({list});
         delete from ngram_post where seg in ({list});
         delete from ngram_seg where id in ({list})"
    ))?;
    Ok(true)
}

/// Every segment, blob and posting gone.
pub(crate) fn clear(c: &Connection) -> urdr::Result<()> {
    c.execute_batch("delete from ngram_post; delete from ngram_blob; delete from ngram_seg")?;
    Ok(())
}

/// The ids of the blobs that hold GRAM, over SEGS.
fn holders(
    get: &mut rusqlite::Statement<'_>,
    segs: &[i64],
    gram: Gram,
) -> urdr::Result<BTreeSet<i64>> {
    let mut out = BTreeSet::new();
    for seg in segs {
        let mut rows = get.query(params![seg, i64::from(gram)])?;
        while let Some(r) = rows.next()? {
            out.extend(decode(&r.get::<_, Vec<u8>>(0)?));
        }
    }
    Ok(out)
}

/// A AND B, none meaning every blob.
fn both(a: Option<BTreeSet<i64>>, b: Option<BTreeSet<i64>>) -> Option<BTreeSet<i64>> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(a), Some(b)) => Some(a.intersection(&b).copied().collect()),
    }
}

fn eval(
    c: &Connection,
    need: &Need,
    segs: &[i64],
    get: &mut rusqlite::Statement<'_>,
) -> urdr::Result<Option<BTreeSet<i64>>> {
    Ok(match need {
        Need::Any => None,
        Need::All(grams) => {
            let mut out = None;
            for g in grams {
                out = both(out, Some(holders(get, segs, *g)?));
                if out.as_ref().is_some_and(BTreeSet::is_empty) {
                    break;
                }
            }
            out
        }
        Need::And(parts) => {
            let mut out = None;
            for p in parts {
                out = both(out, eval(c, p, segs, get)?);
                if out.as_ref().is_some_and(BTreeSet::is_empty) {
                    break;
                }
            }
            out
        }
        Need::Folded(inner) => {
            let Some(mut ids) = eval(c, inner, segs, get)? else {
                return Ok(None);
            };
            let wild = c
                .prepare("select id from ngram_blob where wild = 1")?
                .query_map([], |r| r.get::<_, i64>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            ids.extend(wild);
            Some(ids)
        }
        Need::Or(parts) => {
            let mut out = BTreeSet::new();
            for p in parts {
                match eval(c, p, segs, get)? {
                    None => return Ok(None),
                    Some(s) => out.extend(s),
                }
            }
            Some(out)
        }
    })
}

/// The indexed blobs that can hold a match of NEED (a [`Need::Folded`] one takes the `wild` ones too). None: no
/// narrowing, either because NEED asks for nothing or because more than [`SCAN_SHARE`] percent of the indexed blobs
/// qualify (the scan is cheaper).
pub(crate) fn candidates(c: &Connection, need: &Need) -> urdr::Result<Option<HashSet<String>>> {
    if matches!(need, Need::Any) {
        return Ok(None);
    }
    let segs: Vec<i64> = c
        .prepare("select id from ngram_seg")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut get = c.prepare("select ids from ngram_post where seg = ?1 and gram = ?2")?;
    let Some(ids) = eval(c, need, &segs, &mut get)? else {
        return Ok(None);
    };
    let total: i64 = c.query_row("select count(*) from ngram_blob", [], |r| r.get(0))?;
    if (ids.len() as i64).saturating_mul(100) > total.saturating_mul(SCAN_SHARE as i64) {
        return Ok(None);
    }
    let mut name = c.prepare("select blob from ngram_blob where id = ?1")?;
    let mut out = HashSet::with_capacity(ids.len());
    for id in ids {
        out.insert(name.query_row([id], |r| r.get::<_, String>(0))?);
    }
    Ok(Some(out))
}
