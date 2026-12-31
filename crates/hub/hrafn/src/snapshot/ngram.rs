//! The index's writes (speed design §2.1, §2.7): the one writer's, so they live under `snapshot` (the store map names
//! this folder with `snapshot.rs`). Every function here runs inside the one writer's transaction.
//!
//! - **A batch's blobs are one segment** ([`write_segment`]): `ngram_blob` rows (their ids ascend), and per gram one
//!   `ngram_post` row with its count `n` and its delta-encoded ids; the `wild` blobs are the gram [`WILD`]. The total of
//!   indexed blobs (`meta` `ngram_total`) moves in the same transaction, so a plan reads it, never counts.
//! - **A small write's blobs are fresh** (fewer than [`FRESH`], a save most often): each is one `ngram_fresh` row with
//!   all its grams and `ngram_blob.seg` 0, so it writes a few rows. A plan takes every fresh blob as a candidate. When
//!   [`FRESH`] are there, the merger writes them as one segment, in steps, through a `building` segment with no inputs
//!   (its `blobs` column holds the last id it takes), and the swap moves them there. The ids stay, so no epoch moves.
//! - **A merge is steps** ([`merge_step`]), each one transaction: `begin` picks segments of one size tier and makes a
//!   `building` segment (no query reads it); each `chunk` copies the next grams of the inputs into it, dropping the ids
//!   of blobs no file names, and deleting those blobs' rows in the same transaction (so a blob that comes back is indexed
//!   afresh under a new id, and an id that is dead is dead everywhere); the `swap` makes it `live` and the inputs
//!   `dropped`; later chunks delete the dropped segments' rows. No epoch moves: a merge changes no answer.

use crate::ngram::Grams;
use crate::ngram::merge::{FRESH, MergeStep};
use crate::ngram::seg::{META_TOTAL, WILD, decode, encode, total_of};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, HashMap, HashSet};

/// This many segments of one size tier are merged into one.
pub(crate) const FANOUT: usize = 8;
/// The most fresh blobs that one segment takes, so that a step reads few rows.
const FLUSH_MOST: usize = 96;
/// A merge's cursor before its first gram (real grams are not negative; the wild gram is -1).
const START: i64 = -2;
/// A merge's cursor once every gram of its inputs is copied.
const DONE: i64 = i64::MAX;

/// The size tier of a segment of BLOBS blobs: the log to the base 8 (tantivy's `LogMergePolicy` groups segments of a
/// similar size).
pub(crate) fn tier(blobs: i64) -> u32 {
    let (mut t, mut b) = (0, blobs.max(1));
    while b >= FANOUT as i64 {
        b /= FANOUT as i64;
        t += 1;
    }
    t
}

/// The indexed blobs' count moved by DELTA.
fn bump_total(c: &Connection, delta: i64) -> urdr::Result<()> {
    let now = i64::try_from(total_of(c)?).unwrap_or(i64::MAX);
    c.execute(
        "insert or replace into meta(key, value) values (?1, ?2)",
        params![META_TOTAL, now.saturating_add(delta).max(0).to_string()],
    )?;
    Ok(())
}

/// ITEMS (blob, its grams) as one new live segment. A blob already indexed, or given twice, is skipped.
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
    if fresh.len() < FRESH {
        let mut add = c.prepare("insert into ngram_blob(blob, seg) values (?1, 0)")?;
        let mut keep = c.prepare("insert into ngram_fresh(id, wild, grams) values (?1, ?2, ?3)")?;
        for (blob, grams) in &fresh {
            add.execute([blob])?;
            keep.execute(params![
                c.last_insert_rowid(),
                grams.wild,
                encode(&grams.keys)
            ])?;
        }
        return bump_total(c, fresh.len() as i64);
    }
    c.execute(
        "insert into ngram_seg(state, blobs) values ('live', ?1)",
        [fresh.len() as i64],
    )?;
    let seg = c.last_insert_rowid();
    let mut post: BTreeMap<i64, Vec<u32>> = BTreeMap::new();
    {
        let mut add = c.prepare("insert into ngram_blob(blob, seg) values (?1, ?2)")?;
        for (blob, grams) in &fresh {
            add.execute(params![blob, seg])?;
            let id = u32::try_from(c.last_insert_rowid()).map_err(|_| urdr::Error::Aborted)?;
            for k in &grams.keys {
                post.entry(i64::from(*k)).or_default().push(id);
            }
            if grams.wild {
                post.entry(WILD).or_default().push(id);
            }
        }
    }
    let mut put = c.prepare("insert into ngram_post(gram, seg, n, ids) values (?1, ?2, ?3, ?4)")?;
    for (gram, ids) in post {
        put.execute(params![gram, seg, ids.len() as i64, encode(&ids)])?;
    }
    bump_total(c, fresh.len() as i64)
}

/// Every segment, blob and posting gone.
pub(crate) fn clear(c: &Connection) -> urdr::Result<()> {
    c.execute_batch(
        "delete from ngram_post; delete from ngram_blob; delete from ngram_seg; delete from ngram_fresh",
    )?;
    c.execute(
        "insert or replace into meta(key, value) values (?1, '0')",
        [META_TOTAL],
    )?;
    Ok(())
}

/// At open: a merge a kill cut is gone (its `building` segment was never live), and its inputs are free to merge again.
pub(crate) fn drop_building(c: &Connection) -> urdr::Result<()> {
    c.execute_batch(
        "delete from ngram_post where seg in (select id from ngram_seg where state = 'building');
         delete from ngram_seg where state = 'building';
         update ngram_seg set merging = null where merging is not null",
    )?;
    Ok(())
}

/// Whether the blob of id ID is named by a file; a blob no file names loses its row (and the id is dead for good). MEMO
/// remembers the chunk's answers, GONE counts the rows deleted.
fn alive(
    c: &Connection,
    id: u32,
    memo: &mut HashMap<u32, bool>,
    gone: &mut i64,
) -> urdr::Result<bool> {
    if let Some(a) = memo.get(&id) {
        return Ok(*a);
    }
    let blob: Option<String> = c
        .prepare("select blob from ngram_blob where id = ?1")?
        .query_row([id], |r| r.get(0))
        .optional()?;
    let named = match blob {
        None => false,
        Some(b) => {
            let named: bool = c
                .prepare("select exists(select 1 from file where blob = ?1)")?
                .query_row([&b], |r| r.get(0))?;
            if !named {
                c.prepare("delete from ngram_blob where id = ?1")?
                    .execute([id])?;
                c.prepare("delete from ngram_fresh where id = ?1")?
                    .execute([id])?;
                *gone += 1;
            }
            named
        }
    };
    memo.insert(id, named);
    Ok(named)
}

/// One step of the merge, in the caller's transaction: CHUNK is how many grams of each input one chunk reads.
pub(crate) fn merge_step(c: &Connection, chunk: usize, fresh: usize) -> urdr::Result<MergeStep> {
    let building: Option<(i64, Option<i64>)> = c
        .prepare("select id, cursor from ngram_seg where state = 'building' limit 1")?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((id, cursor)) = building {
        return match cursor {
            Some(DONE) => swap(c, id),
            other => copy_chunk(c, id, other.unwrap_or(START), chunk),
        };
    }
    let dropped: Option<i64> = c
        .prepare("select id from ngram_seg where state = 'dropped' limit 1")?
        .query_row([], |r| r.get(0))
        .optional()?;
    if let Some(seg) = dropped {
        sweep_dropped(c, seg, chunk)?;
        return Ok(MergeStep::Chunk);
    }
    match begin_flush(c, fresh)? {
        Some(step) => Ok(step),
        None => begin(c),
    }
}

/// A `building` segment for the fresh blobs, when FRESH of them are there and three quarters of that count have a file
/// still (those that have none are gone).
fn begin_flush(c: &Connection, fresh: usize) -> urdr::Result<Option<MergeStep>> {
    let count: i64 = c
        .prepare("select count(*) from ngram_fresh")?
        .query_row([], |r| r.get(0))?;
    if count < fresh as i64 {
        return Ok(None);
    }
    let ids: Vec<u32> = c
        .prepare("select id from ngram_fresh order by id")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let (mut memo, mut gone) = (HashMap::new(), 0i64);
    let mut named = Vec::with_capacity(ids.len());
    for id in ids {
        if alive(c, id, &mut memo, &mut gone)? {
            named.push(id);
        }
    }
    bump_total(c, -gone)?;
    if named.is_empty() || named.len() < fresh * 3 / 4 {
        return Ok(None);
    }
    let last = named[named.len().min(FLUSH_MOST) - 1];
    c.execute(
        "insert into ngram_seg(state, blobs, cursor) values ('building', ?1, ?2)",
        params![last, START],
    )?;
    Ok(Some(MergeStep::Began))
}

/// The last fresh id that BUILDING takes, when it is made of fresh blobs: a merge's has inputs.
fn fresh_to(c: &Connection, building: i64) -> urdr::Result<Option<i64>> {
    Ok(c.prepare(
        "select blobs from ngram_seg where id = ?1
         and not exists(select 1 from ngram_seg where merging = ?1)",
    )?
    .query_row([building], |r| r.get(0))
    .optional()?)
}

/// The grams that a step reads, each with the ids that hold it, and the gram up to which every source was read whole
/// (none: every source was read to its end).
type Read = (BTreeMap<i64, Vec<u32>>, Option<i64>);

/// The next LIMIT grams of each fresh blob up to LAST, after CURSOR.
fn read_fresh(c: &Connection, last: i64, cursor: i64, limit: usize) -> urdr::Result<Read> {
    let mut grams: BTreeMap<i64, Vec<u32>> = BTreeMap::new();
    let mut cap: Option<i64> = None;
    let mut rows =
        c.prepare("select id, wild, grams from ngram_fresh where id <= ?1 order by id")?;
    let rows = rows.query_map([last], |r| {
        Ok((
            r.get::<_, u32>(0)?,
            r.get::<_, bool>(1)?,
            r.get::<_, Vec<u8>>(2)?,
        ))
    })?;
    for row in rows {
        let (id, wild, packed) = row?;
        // the wild gram is before every real one
        let keys: Vec<i64> = wild
            .then_some(WILD)
            .into_iter()
            .chain(decode(&packed).into_iter().map(i64::from))
            .collect();
        let rest = &keys[keys.partition_point(|k| *k <= cursor)..];
        let take = &rest[..rest.len().min(limit)];
        for gram in take {
            grams.entry(*gram).or_default().push(id);
        }
        if let Some(end) = take.last().filter(|_| rest.len() > limit) {
            cap = Some(cap.map_or(*end, |m| m.min(*end)));
        }
    }
    Ok((grams, cap))
}

/// The next LIMIT grams of each input of the merge into BUILDING, after CURSOR.
fn read_inputs(c: &Connection, building: i64, cursor: i64, limit: usize) -> urdr::Result<Read> {
    let inputs: Vec<i64> = c
        .prepare("select id from ngram_seg where merging = ?1 order by id")?
        .query_map([building], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let most = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut grams: BTreeMap<i64, Vec<u32>> = BTreeMap::new();
    let mut cap: Option<i64> = None;
    let mut next = c.prepare(
        "select gram, ids from ngram_post where seg = ?1 and gram > ?2 order by gram limit ?3",
    )?;
    for seg in &inputs {
        let mut got = 0i64;
        let mut last = START;
        let rows = next.query_map(params![seg, cursor, most], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?;
        for row in rows {
            let (gram, ids) = row?;
            grams.entry(gram).or_default().extend(decode(&ids));
            (got, last) = (got + 1, gram);
        }
        if got == most {
            cap = Some(cap.map_or(last, |m| m.min(last)));
        }
    }
    Ok((grams, cap))
}

/// The oldest FANOUT live segments of the smallest tier that has that many, as a `building` segment's inputs.
fn begin(c: &Connection) -> urdr::Result<MergeStep> {
    let segs: Vec<(i64, i64)> = c
        .prepare(
            "select id, blobs from ngram_seg where state = 'live' and merging is null order by id",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut tiers: BTreeMap<u32, Vec<i64>> = BTreeMap::new();
    for (id, blobs) in segs {
        tiers.entry(tier(blobs)).or_default().push(id);
    }
    let Some(inputs) = tiers.into_values().find(|ids| ids.len() >= FANOUT) else {
        return Ok(MergeStep::Idle);
    };
    c.execute(
        "insert into ngram_seg(state, cursor) values ('building', ?1)",
        [START],
    )?;
    let building = c.last_insert_rowid();
    let mut mark = c.prepare("update ngram_seg set merging = ?2 where id = ?1")?;
    for id in inputs.into_iter().take(FANOUT) {
        mark.execute(params![id, building])?;
    }
    Ok(MergeStep::Began)
}

/// How much one step of a merge writes before it ends, in bytes as the store's log counts them: well under the size at which
/// the log warns, so a merge does not make the pressure that holds the other writers back.
const STEP_BYTES: usize = 2 << 20;

/// What one posting row costs in the log besides its ids: a page of its own, because the rows are kept by gram and the rows
/// of one segment lie far apart.
const PAGE_BYTES: usize = 4096;

/// The next grams of BUILDING's inputs, or of its fresh blobs, copied with the dead ids left out. Each gives its next
/// CHUNK grams after CURSOR; the chunk goes up to the smallest of the last grams of the inputs that have more (so every input is read
/// whole up to there), or to the gram that passes [`STEP_BYTES`], and the cursor moves to it; with no input having more
/// and nothing left over, the merge is done.
fn copy_chunk(c: &Connection, building: i64, cursor: i64, chunk: usize) -> urdr::Result<MergeStep> {
    let limit = chunk.max(1);
    let (grams, mut cap) = match fresh_to(c, building)? {
        Some(last) => read_fresh(c, last, cursor, limit)?,
        None => read_inputs(c, building, cursor, limit)?,
    };
    let (mut memo, mut gone) = (HashMap::new(), 0i64);
    let mut put = c.prepare("insert into ngram_post(gram, seg, n, ids) values (?1, ?2, ?3, ?4)")?;
    let (mut reached, mut written) = (cursor, 0usize);
    for (gram, held) in grams {
        if cap.is_some_and(|m| gram > m) {
            break;
        }
        if written >= STEP_BYTES {
            // the rest of what was read is the next step's
            cap = Some(reached);
            break;
        }
        reached = gram;
        let mut ids: Vec<u32> = Vec::new();
        for id in held {
            if alive(c, id, &mut memo, &mut gone)? {
                ids.push(id);
            }
        }
        ids.sort_unstable();
        ids.dedup();
        if !ids.is_empty() {
            let row = encode(&ids);
            written += PAGE_BYTES + row.len();
            put.execute(params![gram, building, ids.len() as i64, row])?;
        }
    }
    bump_total(c, -gone)?;
    let next_cursor = match cap {
        Some(m) => m.max(reached),
        None => DONE,
    };
    c.execute(
        "update ngram_seg set cursor = ?2 where id = ?1",
        params![building, next_cursor],
    )?;
    Ok(MergeStep::Chunk)
}

/// BUILDING becomes live (with the blobs of its inputs that are left), its inputs dropped: one small transaction.
fn swap(c: &Connection, building: i64) -> urdr::Result<MergeStep> {
    if let Some(last) = fresh_to(c, building)? {
        c.execute(
            "update ngram_blob set seg = ?1 where seg = 0 and id <= ?2",
            params![building, last],
        )?;
        c.execute("delete from ngram_fresh where id <= ?1", [last])?;
    }
    let inputs: Vec<i64> = c
        .prepare("select id from ngram_seg where merging = ?1")?
        .query_map([building], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut move_blobs = c.prepare("update ngram_blob set seg = ?2 where seg = ?1")?;
    for seg in &inputs {
        move_blobs.execute(params![seg, building])?;
    }
    let blobs: i64 = c
        .prepare("select count(*) from ngram_blob where seg = ?1")?
        .query_row([building], |r| r.get(0))?;
    c.execute(
        "update ngram_seg set state = 'live', blobs = ?2, cursor = null where id = ?1",
        params![building, blobs],
    )?;
    c.execute(
        "update ngram_seg set state = 'dropped', merging = null where merging = ?1",
        [building],
    )?;
    Ok(MergeStep::Swapped)
}

/// Up to CHUNK of a dropped segment's posting rows deleted, and no more than [`STEP_BYTES`] of pages; the segment's row goes
/// with the last of them.
fn sweep_dropped(c: &Connection, seg: i64, chunk: usize) -> urdr::Result<()> {
    let limit = i64::try_from(chunk.clamp(1, STEP_BYTES / PAGE_BYTES)).unwrap_or(i64::MAX);
    let grams: Vec<i64> = c
        .prepare("select gram from ngram_post where seg = ?1 order by gram limit ?2")?
        .query_map(params![seg, limit], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut del = c.prepare("delete from ngram_post where gram = ?1 and seg = ?2")?;
    for g in &grams {
        del.execute(params![g, seg])?;
    }
    if (grams.len() as i64) < limit {
        c.execute("delete from ngram_seg where id = ?1", [seg])?;
    }
    Ok(())
}
