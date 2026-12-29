//! The rows of the files that are there and cannot be read (`unreadable`), written by the one writer (`snapshot.rs`). Each
//! function takes the batch's connection, so these commit in the same transaction as the rows of the files. The types, the
//! reads and the meaning are `crate::unread`'s.

use crate::tree::View;
use crate::unread::{Unread, rows};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;

/// [`super::Change::Unreads`].
pub(super) fn write(
    c: &Connection,
    view: View,
    scope: Option<&[String]>,
    found: &[(String, Unread)],
    at: i64,
    mark: u64,
) -> urdr::Result<()> {
    let tree = view.tree();
    let mark = i64::try_from(mark).unwrap_or(i64::MAX);
    let named: HashSet<&str> = found.iter().map(|f| f.0.as_str()).collect();
    let out: Vec<String> = match scope {
        Some(paths) => paths.to_vec(),
        None => rows(c, view)?.into_iter().map(|r| r.0).collect(),
    };
    for path in out.iter().filter(|p| !named.contains(p.as_str())) {
        read_again(c, tree, path, mark)?;
    }
    // with no guard the row is of no save: each later one is newer
    let seq = if mark == i64::MAX { 0 } else { mark };
    for (path, why) in found {
        // a save after MARK read the file: what was seen before it does not count
        let saved: Option<i64> = c
            .prepare("select seq from file where tree = ?1 and path = ?2")?
            .query_row(params![tree, path], |r| r.get(0))
            .optional()?;
        if saved.is_some_and(|s| s > mark) {
            continue;
        }
        c.prepare(
            "insert into unreadable(tree, path, since, why, status, seq) values (?1, ?2, ?3, ?4, ?5, ?6)
             on conflict(tree, path) do update set why = excluded.why, status = excluded.status,
               seq = max(seq, excluded.seq)",
        )?
        .execute(params![
            tree,
            path,
            at,
            why.as_str(),
            why.status_text(),
            seq
        ])?;
    }
    Ok(())
}

/// TREE's PATH was read, or is gone, as seen at SEQ: it is out, unless a later save could not read it.
pub(super) fn read_again(c: &Connection, tree: i64, path: &str, seq: i64) -> urdr::Result<()> {
    c.prepare("delete from unreadable where tree = ?1 and path = ?2 and seq <= ?3")?
        .execute(params![tree, path, seq])?;
    Ok(())
}
