//! Tier 1's own rows, written by the one writer (`snapshot.rs`): the dirty set (`dirty`), the pass's state (the `tier1_state`
//! meta row) and the keys a source refused (`key_state`). Each function takes the batch's connection, so these commit in the
//! same transaction as the rows they follow, and none of them moves the epoch (no view's files change). The types and the
//! reads are `state.rs`'s.

use crate::state::{
    Cause, FailKind, Failure, IndexState, META_STAMP, META_STATE, POISON_MAX, POISON_RETRY, Pass,
    SkipReason, encode, ms, newest_stamp, read_state, retry_after,
};
use crate::store::KeyKind;
use rusqlite::{Connection, OptionalExtension, params};

/// The pass's state as its meta row has it.
fn write_state(c: &Connection, s: &IndexState) -> urdr::Result<()> {
    c.execute(
        "insert or replace into meta(key, value) values (?1, ?2)",
        params![META_STATE, encode(s)],
    )?;
    Ok(())
}

/// The edit stamps that one batch gives. The newest stamp in the store is read once, at the batch's first mark, because
/// that read goes over all of `dirty`; then the batch counts up. It lives no longer than the batch's transaction, whose
/// writer is the only one, so no other stamp can come between. Each one given is kept in the store ([`META_STAMP`]): a
/// count from the rows alone began again when a pass had taken the last of them, and an older ticket covered the new row.
#[derive(Default)]
pub(super) struct Stamps(Option<i64>);

impl Stamps {
    /// The next edit stamp: newer than each one the store ever gave and each one this batch gave.
    fn next(&mut self, c: &Connection) -> urdr::Result<i64> {
        let newest = match self.0 {
            Some(n) => n,
            None => newest_stamp(c)?,
        };
        let next = newest + 1;
        c.execute(
            "insert or replace into meta(key, value) values (?1, ?2)",
            params![META_STAMP, next.to_string()],
        )?;
        self.0 = Some(next);
        Ok(next)
    }
}

/// PATH is dirty for CAUSE since AT, inside the caller's transaction (its stamp, from the batch's STAMPS, is the newest).
pub(super) fn mark(
    c: &Connection,
    stamps: &mut Stamps,
    path: &str,
    cause: Cause,
    at: i64,
) -> urdr::Result<()> {
    let seq = stamps.next(c)?;
    c.prepare(
        "insert into dirty(path, cause, at, seq) values (?1, ?2, ?3, ?4)
         on conflict(path) do update set cause = excluded.cause, at = excluded.at, seq = excluded.seq",
    )?
    .execute(params![path, cause.as_str(), at, seq])?;
    Ok(())
}

/// PASS begins to write: it is `Building` from here on, so a kill resumes it at the next open. A `Due` marked after its
/// listing began stays: that pass over everything is still to come, and it does the work of a resumed one too.
pub(super) fn begin_pass(c: &Connection, pass: &Pass) -> urdr::Result<()> {
    let failures = match read_state(c)? {
        IndexState::Due { seq, .. } if seq > pass.served => return Ok(()),
        s => failures_of(&s),
    };
    write_state(
        c,
        &IndexState::Building {
            since: pass.at,
            failures,
        },
    )
}

/// How many passes in a row had failed when the state was S.
fn failures_of(s: &IndexState) -> u32 {
    match s {
        IndexState::Building { failures, .. } => *failures,
        IndexState::Failed { failure, .. } => failure.count,
        IndexState::Idle | IndexState::Due { .. } => 0,
    }
}

/// PASS failed: it is `Failed`, one more in a row, and tried again after the wait of that many. A `Due` marked after its
/// listing began stays, as in [`begin_pass`]: that pass comes sooner than a retry, and its cause is not lost.
pub(super) fn pass_failed(
    c: &Connection,
    pass: &Pass,
    kind: FailKind,
    detail: &str,
) -> urdr::Result<()> {
    let count = match read_state(c)? {
        IndexState::Due { seq, .. } if seq > pass.served => return Ok(()),
        s => failures_of(&s).saturating_add(1),
    };
    let failure = Failure {
        kind,
        detail: detail.to_owned(),
        count,
        served: pass.served,
    };
    write_state(
        c,
        &IndexState::Failed {
            failure,
            retry_at: pass.at.saturating_add(ms(retry_after(count))),
        },
    )
}

/// The end of PASS, inside its last transaction: the marks it served go (those up to its ticket), and the state is
/// `Idle`, unless a pass over everything became due after its listing began.
pub(super) fn end_pass(c: &Connection, pass: &Pass) -> urdr::Result<()> {
    // a path whose parse is still owed (a save wrote its row after the pass listed it) stays dirty for the next pass
    c.execute(
        "delete from dirty where seq <= ?1
           and path not in (select path from file where tree = 0 and owed = 1)",
        [pass.served],
    )?;
    let next = match read_state(c)? {
        s @ IndexState::Due { seq, .. } if seq > pass.served => s,
        _ => IndexState::Idle,
    };
    write_state(c, &next)
}

/// A pass over everything is due for CAUSE since AT. A git change after another moves the time on (the gitdir's quiet is
/// counted from the last); any other cause wins over git's.
pub(super) fn due(c: &Connection, stamps: &mut Stamps, cause: Cause, at: i64) -> urdr::Result<()> {
    let seq = stamps.next(c)?;
    let next = match read_state(c)? {
        IndexState::Due {
            cause: was,
            at: then,
            ..
        } => IndexState::Due {
            cause: if cause == Cause::Git { was } else { cause },
            at: then.max(at),
            seq,
        },
        _ => IndexState::Due { cause, at, seq },
    };
    write_state(c, &next)
}

/// KEY of KIND is skipped for the fingerprint FP (hex) for REASON at NOW (milliseconds): a skip in force, its attempts
/// counted. C is a store with a `key_state` table: the code store, and the commit history of `muninn`.
pub fn skip_key(
    c: &Connection,
    fp: &str,
    kind: KeyKind,
    key: &[u8; 32],
    reason: SkipReason,
    now: i64,
) -> urdr::Result<()> {
    let attempts: i64 = c
        .query_row(
            "select attempts from key_state where fp = ?1 and kind = ?2 and key = ?3",
            params![fp, kind.as_i64(), key.as_slice()],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0)
        + 1;
    let next_try: Option<i64> = match reason {
        SkipReason::Poison => {
            let shift = u32::try_from(attempts - 1).unwrap_or(u32::MAX).min(16);
            let wait = ms(POISON_RETRY)
                .saturating_mul(1 << shift)
                .min(ms(POISON_MAX));
            Some(now.saturating_add(wait).max(1))
        }
        SkipReason::TooLong | SkipReason::Denied => None,
    };
    c.execute(
        "insert into key_state(fp, kind, key, reason, attempts, next_try) values (?1, ?2, ?3, ?4, ?5, ?6)
         on conflict(fp, kind, key) do update set reason = ?4, attempts = ?5, next_try = ?6",
        params![
            fp,
            kind.as_i64(),
            key.as_slice(),
            reason.as_str(),
            attempts,
            next_try
        ],
    )?;
    Ok(())
}

/// The skips of FP (hex) whose `next_try` has come by NOW are lifted: their keys are missing again (their attempts kept,
/// so a next failure waits longer). How many.
pub fn revive_keys(c: &Connection, fp: &str, now: i64) -> urdr::Result<u32> {
    let n = c.execute(
        "update key_state set next_try = 0 where fp = ?1 and next_try > 0 and next_try <= ?2",
        params![fp, now],
    )?;
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (a database in memory, no clock): a batch's work is counted in SQLite's own steps.
    use super::*;
    use crate::snapshot::{Applied, Change, apply_in};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn db() -> Connection {
        let mut c = urdr::open_memory().unwrap();
        urdr::schema::make_on(&mut c, &crate::schema::SCHEMA_CHAIN).unwrap();
        c
    }

    fn name(i: usize) -> String {
        format!("src/f{i:05}.rs")
    }

    fn dirty(path: &str) -> Change {
        Change::Dirty {
            path: path.into(),
            cause: Cause::Edit,
            at: 1,
        }
    }

    fn apply(c: &Connection, changes: &[Change]) {
        let (applied, _) = apply_in(c, changes).unwrap();
        assert!(matches!(applied, Applied::Published { .. }));
    }

    /// SQLite's steps for a batch of CHANGES that marks MARKED paths in a new store, for each path.
    fn steps_for_each(changes: &[Change], marked: usize) -> u64 {
        let mut c = db();
        let steps = Arc::new(AtomicU64::new(0));
        let seen = Arc::clone(&steps);
        c.progress_handler(
            1,
            Some(move || {
                seen.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
        apply(&c, changes);
        c.progress_handler(0, None::<fn() -> bool>).unwrap();
        let rows: i64 = c
            .query_row("select count(*) from dirty", [], |r| r.get(0))
            .unwrap();
        assert_eq!(usize::try_from(rows).unwrap(), marked);
        steps.load(Ordering::Relaxed) / marked as u64
    }

    /// The paths by their stamps, oldest first; no two stamps are equal.
    fn stamps(c: &Connection) -> Vec<(String, i64)> {
        let rows: Vec<(String, i64)> = c
            .prepare("select path, seq from dirty order by seq")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(rows.windows(2).all(|w| w[0].1 < w[1].1), "{rows:?}");
        rows
    }

    /// A batch of the watcher's paths: the work for one path does not grow with the number of paths.
    #[test]
    fn a_batch_of_many_dirty_paths_costs_the_same_for_each_path() {
        let batch = |n: usize| (0..n).map(|i| dirty(&name(i))).collect::<Vec<_>>();
        let few = steps_for_each(&batch(100), 100);
        let many = steps_for_each(&batch(2_000), 2_000);
        assert!(
            many <= 2 * few,
            "steps for each path: {few} of 100 paths, {many} of 2000 paths"
        );
    }

    /// Each mark is newer than every mark before it, in its batch and in the batches before; a path marked again moves to
    /// the end.
    #[test]
    fn each_mark_has_the_newest_stamp() {
        let c = db();
        apply(&c, &[dirty("b"), dirty("a"), dirty("b")]);
        let first = stamps(&c);
        assert_eq!(first.iter().map(|r| &r.0).collect::<Vec<_>>(), ["a", "b"]);
        apply(&c, &[dirty("a"), dirty("c")]);
        let paths: Vec<String> = stamps(&c).into_iter().map(|r| r.0).collect();
        assert_eq!(paths, ["b", "a", "c"]);
    }
}
