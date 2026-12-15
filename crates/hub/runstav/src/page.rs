//! The one paging form of the wire (docs/develop/hub.md, "Reply size"): a list method takes `limit` and `cursor`
//! and answers `next` (and `remaining` where the store can count).  The cursor is opaque to a client: it holds the
//! last sort key of the page and a hash of the params that made it, so a cursor sent with other params is refused.
//! A page stops at `limit` rows or at its byte budget, whichever comes first, and keeps at least one row.  A page
//! can be shorter than `limit` and still have `next`; only a missing `next` is the end.

use crate::line::REPLY_BUDGET;
use crate::types::Cursor;
use crate::wire::{Error, ErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The paging fields of an answer: flatten them into the result type.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct PageInfo {
    /// The cursor of the next page; missing at the end of the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many rows follow this page, where the store can count them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

/// A page request, resolved against its method's limits.
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    /// How many rows at most: the asked `limit` cut down to the method's maximum, else its default.
    pub limit: usize,
    /// The sort key after which the page starts; none for the first page.
    pub after: Option<Value>,
}

impl Page {
    /// The request's `limit` and `cursor` for a method with `default` and `max` rows; SCOPE names what the cursor is
    /// for (the method and every param but `limit` and `cursor`).
    pub fn resolve(
        limit: Option<u32>,
        cursor: Option<&Cursor>,
        default: u32,
        max: u32,
        scope: &str,
    ) -> Result<Self, Error> {
        let limit = limit.unwrap_or(default).clamp(1, max) as usize;
        let after = cursor.map(|c| open(c, scope)).transpose()?;
        Ok(Self { limit, after })
    }
}

fn hex(bytes: impl Iterator<Item = u8>) -> String {
    bytes.map(|b| format!("{b:02x}")).collect()
}

fn scope_hash(scope: &str) -> String {
    hex(Sha256::digest(scope.as_bytes()).into_iter().take(6))
}

/// The cursor that continues after KEY, for SCOPE.
pub fn cursor_after(key: &Value, scope: &str) -> Cursor {
    let body = serde_json::json!({"k": key, "h": scope_hash(scope)}).to_string();
    Cursor::new(hex(body.bytes())).expect("a key of at most 250 bytes fits a cursor")
}

fn bad_cursor(why: &str) -> Error {
    Error::new(ErrorCode::InvalidParams, why).with_path("cursor")
}

fn open(c: &Cursor, scope: &str) -> Result<Value, Error> {
    let bytes: Option<Vec<u8>> = c
        .as_str()
        .as_bytes()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
        .collect();
    let body: Value = bytes
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| bad_cursor("not a cursor of this hub"))?;
    if body.get("h").and_then(Value::as_str) != Some(scope_hash(scope).as_str()) {
        return Err(bad_cursor(
            "this cursor is from other params: start again without it",
        ));
    }
    body.get("k")
        .cloned()
        .ok_or_else(|| bad_cursor("not a cursor of this hub"))
}

/// The rows of one page and whether more follow.
#[derive(Clone, Debug, PartialEq)]
pub struct Filled<T> {
    pub items: Vec<T>,
    pub more: bool,
}

/// Take rows while they number at most LIMIT and their sizes (SIZE_OF each) add up to at most BUDGET; the first row
/// is always taken, so a page is never empty while rows remain.
pub fn fill<T>(
    rows: impl IntoIterator<Item = T>,
    limit: usize,
    budget: usize,
    size_of: impl Fn(&T) -> usize,
) -> Filled<T> {
    let mut items = Vec::new();
    let mut used = 0usize;
    for row in rows {
        let n = size_of(&row);
        if !items.is_empty() && (items.len() >= limit || used.saturating_add(n) > budget) {
            return Filled { items, more: true };
        }
        used = used.saturating_add(n);
        items.push(row);
    }
    Filled { items, more: false }
}

/// One page of ROWS, which are sorted by KEY ascending: the rows after the page's cursor, at most `page.limit` of them
/// and `REPLY_BUDGET / 2` bytes of JSON, and the [`PageInfo`] (`next` when rows follow, `remaining` their count).
/// SCOPE names what the cursor is for (see [`Page::resolve`]).  A cursor key that does not decode as a `K` is
/// invalid-params at `cursor`.
pub fn page_of<T: Serialize, K: Ord + Serialize + serde::de::DeserializeOwned>(
    rows: Vec<T>,
    page: &Page,
    scope: &str,
    key: impl Fn(&T) -> K,
) -> Result<(Vec<T>, PageInfo), Error> {
    let after: Option<K> = match &page.after {
        Some(v) => Some(
            serde_json::from_value(v.clone())
                .map_err(|_| bad_cursor("not a cursor of this hub"))?,
        ),
        None => None,
    };
    let rows: Vec<T> = rows
        .into_iter()
        .skip_while(|r| after.as_ref().is_some_and(|a| key(r) <= *a))
        .collect();
    let total = rows.len();
    let f = fill_json(rows, page.limit);
    let next = match (f.more, f.items.last()) {
        (true, Some(last)) => Some(cursor_after(
            &serde_json::to_value(key(last))
                .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?,
            scope,
        )),
        _ => None,
    };
    let remaining = f.more.then(|| (total - f.items.len()) as u64);
    Ok((f.items, PageInfo { next, remaining }))
}

/// [`fill`] with the reply budget and the rows' JSON size.
pub fn fill_json<T: Serialize>(rows: impl IntoIterator<Item = T>, limit: usize) -> Filled<T> {
    fill(rows, limit, REPLY_BUDGET / 2, |r| {
        serde_json::to_string(r).map_or(0, |s| s.len())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Follow `next` through ROWS (sizes) until the end; every page is checked on the way.
    fn walk(sizes: &[usize], limit: usize, budget: usize) -> Vec<usize> {
        let mut seen = Vec::new();
        let mut at = 0;
        loop {
            let f = fill(
                sizes[at..].iter().copied().enumerate(),
                limit,
                budget,
                |(_, n)| *n,
            );
            let bytes: usize = f.items.iter().map(|(_, n)| n).sum();
            assert!(f.items.len() <= limit);
            assert!(
                f.items.len() == 1 || bytes <= budget,
                "a page of {} rows holds {bytes} bytes",
                f.items.len()
            );
            assert!(!f.items.is_empty() || sizes[at..].is_empty());
            seen.extend(f.items.iter().map(|(i, _)| at + i));
            at += f.items.len();
            if !f.more {
                return seen;
            }
        }
    }

    #[test]
    fn following_next_gives_every_row_once_and_a_page_stays_in_its_budget() {
        // A small deterministic generator: sizes from 1 byte to far over the budget.
        let mut x = 0x2545_f491_u64;
        for round in 0..200 {
            let n = (round % 40) + 1;
            let sizes: Vec<usize> = (0..n)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x % 700) as usize + 1
                })
                .collect();
            let limit = (round % 7) + 1;
            let seen = walk(&sizes, limit, 1000);
            assert_eq!(seen, (0..n).collect::<Vec<_>>(), "round {round}");
        }
    }

    #[test]
    fn page_of_follows_next_to_every_row_once_with_an_exact_remaining() {
        let rows: Vec<(u32, String)> = (0..23).map(|i| (i / 3, format!("r{i}"))).collect();
        let key = |r: &(u32, String)| (std::cmp::Reverse(r.0), r.1.clone());
        let mut sorted = rows.clone();
        sorted.sort_by_key(key);
        let mut seen: Vec<(u32, String)> = Vec::new();
        let mut cursor: Option<Cursor> = None;
        loop {
            let page = Page::resolve(Some(5), cursor.as_ref(), 5, 10, "scope").unwrap();
            let (items, info) = page_of(sorted.clone(), &page, "scope", key).unwrap();
            assert!(items.len() <= 5);
            seen.extend(items.iter().cloned());
            assert_eq!(
                info.remaining,
                info.next
                    .as_ref()
                    .map(|_| (sorted.len() - seen.len()) as u64)
            );
            match info.next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        assert_eq!(seen, sorted);
    }

    #[test]
    fn one_row_over_the_budget_is_a_page_of_its_own() {
        let f = fill([5000usize, 1, 1], 10, 1000, |n| *n);
        assert_eq!((f.items, f.more), (vec![5000], true));
    }

    #[test]
    fn a_page_can_be_shorter_than_the_limit_and_still_have_more() {
        let f = fill([600usize, 600, 600], 10, 1000, |n| *n);
        assert_eq!((f.items.len(), f.more), (1, true));
    }

    #[test]
    fn a_cursor_comes_back_as_its_key_and_only_for_its_scope() {
        let c = cursor_after(&json!(["2026-12-16", 41]), "tasks/list|open");
        let p = Page::resolve(Some(5), Some(&c), 20, 100, "tasks/list|open").expect("same scope");
        assert_eq!((p.limit, p.after), (5, Some(json!(["2026-12-16", 41]))));
        let e = Page::resolve(None, Some(&c), 20, 100, "tasks/list|done").expect_err("other scope");
        assert_eq!(
            (e.code, e.path.as_deref()),
            (ErrorCode::InvalidParams, Some("cursor"))
        );
    }

    #[test]
    fn a_cursor_that_is_not_ours_is_invalid_params_at_cursor() {
        for text in ["00", "7b7d", "zz"] {
            let Ok(c) = Cursor::new(text) else { continue };
            let e = Page::resolve(None, Some(&c), 20, 100, "s").expect_err(text);
            assert_eq!(e.path.as_deref(), Some("cursor"), "{text}");
        }
    }

    #[test]
    fn the_limit_is_cut_to_the_maximum_and_defaults() {
        assert_eq!(Page::resolve(None, None, 20, 100, "s").unwrap().limit, 20);
        assert_eq!(
            Page::resolve(Some(5000), None, 20, 100, "s").unwrap().limit,
            100
        );
        assert_eq!(Page::resolve(Some(0), None, 20, 100, "s").unwrap().limit, 1);
    }
}
