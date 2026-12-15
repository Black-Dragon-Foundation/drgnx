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

/// The key that PAGE starts after, as a `K`; none for the first page.  A key that is not a `K` is invalid-params at
/// `cursor`.
pub fn after_key<K: serde::de::DeserializeOwned>(page: &Page) -> Result<Option<K>, Error> {
    page.after
        .as_ref()
        .map(|v| {
            serde_json::from_value(v.clone()).map_err(|_| bad_cursor("not a cursor of this hub"))
        })
        .transpose()
}

/// The refusal for a cursor whose row is not in the list any more: invalid-params at `cursor`.
pub fn cursor_gone() -> Error {
    bad_cursor("the row after which this cursor starts is gone: start again without it")
}

/// One page of ROWS, a list in a stable order (not necessarily sorted) whose rows each have a unique KEY: the page
/// starts after the row whose key the cursor holds.  `remaining` counts the rows after the page.  A cursor whose row
/// is gone is invalid-params at `cursor`.
pub fn page_vec<T: Serialize, K: PartialEq + Serialize + serde::de::DeserializeOwned>(
    rows: Vec<T>,
    page: &Page,
    scope: &str,
    key: impl Fn(&T) -> K,
) -> Result<(Vec<T>, PageInfo), Error> {
    let start = match after_key::<K>(page)? {
        Some(a) => rows
            .iter()
            .position(|r| key(r) == a)
            .map(|i| i + 1)
            .ok_or_else(cursor_gone)?,
        None => 0,
    };
    let total = rows.len();
    let f = fill_json(rows.into_iter().skip(start), page.limit);
    let end = start + f.items.len();
    let next = match (f.more, f.items.last()) {
        (true, Some(last)) => Some(cursor_after(
            &serde_json::to_value(key(last))
                .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?,
            scope,
        )),
        _ => None,
    };
    let remaining = f.more.then(|| (total - end) as u64);
    Ok((f.items, PageInfo { next, remaining }))
}

/// One page of ROWS that a handler read lazily, each with its KEY, starting after the cursor already: at most
/// `page.limit` of them and `REPLY_BUDGET / 2` bytes of JSON.  The handler reads one row more than `page.limit`
/// (never more) so that the page can tell that rows follow.  `next` is the cursor of the last row taken; no
/// `remaining`, since the handler did not count the rest.
pub fn page_lazy<T: Serialize, K: Serialize>(
    rows: Vec<(K, T)>,
    page: &Page,
    scope: &str,
) -> Result<(Vec<T>, PageInfo), Error> {
    let f = fill(rows, page.limit, REPLY_BUDGET / 2, |(_, r)| {
        serde_json::to_string(r).map_or(0, |s| s.len())
    });
    let next = match (f.more, f.items.last()) {
        (true, Some((k, _))) => Some(cursor_after(
            &serde_json::to_value(k).map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?,
            scope,
        )),
        _ => None,
    };
    Ok((
        f.items.into_iter().map(|(_, r)| r).collect(),
        PageInfo {
            next,
            remaining: None,
        },
    ))
}

/// One page of the rows that KEYS name, in KEYS' order, which is stable but not sorted (a tree walked depth first):
/// the page starts after the row whose key the cursor holds, and MAKE builds a row from its index, only for the rows
/// the page takes (the first error of MAKE ends the page as that error).  A cursor whose row is gone is
/// invalid-params at `cursor`: start again without it.
pub fn page_seq<T: Serialize, K: PartialEq + Serialize + serde::de::DeserializeOwned>(
    keys: &[K],
    page: &Page,
    scope: &str,
    make: impl Fn(usize) -> Result<T, Error>,
) -> Result<(Vec<T>, PageInfo), Error> {
    let start = match &page.after {
        Some(v) => {
            let after: K = serde_json::from_value(v.clone())
                .map_err(|_| bad_cursor("not a cursor of this hub"))?;
            keys.iter()
                .position(|k| *k == after)
                .map(|i| i + 1)
                .ok_or_else(|| {
                    bad_cursor(
                        "the row after which this cursor starts is gone: start again without it",
                    )
                })?
        }
        None => 0,
    };
    let mut failed = None;
    let rows = (start..keys.len()).map_while(|i| match make(i) {
        Ok(t) => Some(t),
        Err(e) => {
            failed.get_or_insert(e);
            None
        }
    });
    let f = fill_json(rows, page.limit);
    if let Some(e) = failed {
        return Err(e);
    }
    let end = start + f.items.len();
    let next = match (f.more, end.checked_sub(1).and_then(|i| keys.get(i))) {
        (true, Some(last)) => Some(cursor_after(
            &serde_json::to_value(last)
                .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?,
            scope,
        )),
        _ => None,
    };
    let remaining = f.more.then(|| (keys.len() - end) as u64);
    Ok((f.items, PageInfo { next, remaining }))
}

/// One page of ROWS that no key names (a list a handler computes in a fixed order: blame spans, the hunks of a diff, the
/// rows of a query): the page starts after the row whose index the cursor holds.  `remaining` counts the rows after the
/// page.  A cursor past the end of the list is invalid-params at `cursor`.
pub fn page_offset<T: Serialize>(
    rows: Vec<T>,
    page: &Page,
    scope: &str,
) -> Result<(Vec<T>, PageInfo), Error> {
    let start = match after_key::<usize>(page)? {
        Some(i) if i < rows.len() => i + 1,
        Some(_) => return Err(cursor_gone()),
        None => 0,
    };
    let total = rows.len();
    let f = fill_json(rows.into_iter().skip(start), page.limit);
    let end = start + f.items.len();
    let next = f.more.then(|| cursor_after(&Value::from(end - 1), scope));
    let remaining = f.more.then(|| (total - end) as u64);
    Ok((f.items, PageInfo { next, remaining }))
}

/// ROWS grouped into runs of equal keys: `[(a, 1), (a, 2), (b, 3), (a, 4)]` is `[(a, [1, 2]), (b, [3]), (a, [4])]`.  A
/// page of rows that belong to files (the hunks of a diff) is made into one entry per file again with it; a file that
/// goes over two pages is in both.
pub fn group_runs<K: PartialEq, T>(rows: impl IntoIterator<Item = (K, T)>) -> Vec<(K, Vec<T>)> {
    let mut out: Vec<(K, Vec<T>)> = Vec::new();
    for (k, t) in rows {
        match out.last_mut() {
            Some((last, run)) if *last == k => run.push(t),
            _ => out.push((k, vec![t])),
        }
    }
    out
}

/// The pager of an answer with several lists (a graph entity's links, notes and history): one `limit` for each list and
/// one cursor for the answer.  The cursor holds, for each list that has more rows, the key of the last row taken; a list
/// that is not in the cursor ended on an earlier page and gives nothing.  Each list gets an equal share of the page's
/// byte budget.
pub struct Multi {
    limit: usize,
    budget: usize,
    after: Option<serde_json::Map<String, Value>>,
    next: serde_json::Map<String, Value>,
    remaining: u64,
}

impl Multi {
    /// The pager for PAGE over LISTS lists; a cursor that is not an object of list keys is invalid-params at `cursor`.
    pub fn new(page: &Page, lists: usize) -> Result<Self, Error> {
        let after = match &page.after {
            None => None,
            Some(Value::Object(o)) => Some(o.clone()),
            Some(_) => return Err(bad_cursor("not a cursor of this hub")),
        };
        Ok(Self {
            limit: page.limit,
            budget: REPLY_BUDGET / 2 / lists.max(1),
            after,
            next: serde_json::Map::new(),
            remaining: 0,
        })
    }

    /// The rows of the list NAME that this page takes.  KEY names a row (its index and the row): it must be unique in
    /// the list.  A key that is not in the list any more is invalid-params at `cursor`.
    pub fn take<T: Serialize>(
        &mut self,
        name: &str,
        rows: Vec<T>,
        key: impl Fn(usize, &T) -> Value,
    ) -> Result<Vec<T>, Error> {
        let start = match &self.after {
            None => 0,
            // a list that is not in the cursor ended on an earlier page
            Some(o) => match o.get(name) {
                None => return Ok(Vec::new()),
                Some(k) => rows
                    .iter()
                    .enumerate()
                    .position(|(i, r)| key(i, r) == *k)
                    .map(|i| i + 1)
                    .ok_or_else(cursor_gone)?,
            },
        };
        let total = rows.len();
        let f = fill(rows.into_iter().skip(start), self.limit, self.budget, |r| {
            serde_json::to_string(r).map_or(0, |s| s.len())
        });
        if f.more {
            let end = start + f.items.len();
            if let Some(last) = f.items.last() {
                self.next.insert(name.to_owned(), key(end - 1, last));
            }
            self.remaining += (total - end) as u64;
        }
        Ok(f.items)
    }

    /// [`Multi::take`] for a list whose rows are named by their index.
    pub fn take_indexed<T: Serialize>(
        &mut self,
        name: &str,
        rows: Vec<T>,
    ) -> Result<Vec<T>, Error> {
        self.take(name, rows, |i, _| Value::from(i))
    }

    /// The answer's `next` and `remaining`, for SCOPE (see [`Page::resolve`]).
    pub fn finish(self, scope: &str) -> PageInfo {
        if self.next.is_empty() {
            return PageInfo::default();
        }
        PageInfo {
            next: Some(cursor_after(&Value::Object(self.next), scope)),
            remaining: Some(self.remaining),
        }
    }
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
    fn page_seq_follows_next_through_an_unsorted_list_and_refuses_a_gone_row() {
        let keys: Vec<String> = ["m", "c", "z", "a", "q", "b", "y"]
            .map(String::from)
            .to_vec();
        let mut seen = Vec::new();
        let mut cursor: Option<Cursor> = None;
        loop {
            let page = Page::resolve(Some(3), cursor.as_ref(), 3, 10, "s").unwrap();
            let (items, info) = page_seq(&keys, &page, "s", |i| Ok(keys[i].clone())).unwrap();
            seen.extend(items);
            match info.next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        assert_eq!(seen, keys);
        let page = Page::resolve(Some(3), None, 3, 10, "s").unwrap();
        let (_, info) = page_seq(&keys, &page, "s", |i| Ok(keys[i].clone())).unwrap();
        let gone: Vec<String> = keys.iter().filter(|k| *k != "z").cloned().collect();
        let page = Page::resolve(Some(3), info.next.as_ref(), 3, 10, "s").unwrap();
        let e = page_seq(&gone, &page, "s", |i| Ok(gone[i].clone())).unwrap_err();
        assert_eq!(e.path.as_deref(), Some("cursor"));
        // a row that cannot be built ends the page as its error
        let broken = |i: usize| {
            if i == 4 {
                Err(Error::new(ErrorCode::Internal, "no row"))
            } else {
                Ok(keys[i].clone())
            }
        };
        let e = page_seq(
            &keys,
            &Page::resolve(Some(9), None, 3, 10, "s").unwrap(),
            "s",
            broken,
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Internal);
    }

    #[test]
    fn page_vec_follows_next_and_counts_what_remains() {
        let rows: Vec<(String, u32)> = (0..11).map(|i| (format!("r{i}"), i)).collect();
        let mut seen = Vec::new();
        let mut cursor: Option<Cursor> = None;
        loop {
            let page = Page::resolve(Some(4), cursor.as_ref(), 4, 10, "s").unwrap();
            let (items, info) = page_vec(rows.clone(), &page, "s", |r| r.0.clone()).unwrap();
            seen.extend(items);
            assert_eq!(
                info.remaining,
                info.next.as_ref().map(|_| (rows.len() - seen.len()) as u64)
            );
            match info.next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        assert_eq!(seen, rows);
    }

    #[test]
    fn page_offset_follows_next_to_every_row_once_and_counts_what_remains() {
        let rows: Vec<String> = (0..11).map(|i| format!("r{i}")).collect();
        let mut seen = Vec::new();
        let mut cursor: Option<Cursor> = None;
        let mut pages = 0;
        loop {
            let page = Page::resolve(Some(4), cursor.as_ref(), 4, 10, "s").unwrap();
            let (items, info) = page_offset(rows.clone(), &page, "s").unwrap();
            assert!(items.len() <= 4, "a page holds at most its limit");
            seen.extend(items);
            pages += 1;
            assert_eq!(
                info.remaining,
                info.next.as_ref().map(|_| (rows.len() - seen.len()) as u64)
            );
            match info.next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        assert_eq!((seen, pages), (rows.clone(), 3));
        // a cursor past the end of a shorter list is refused, not an empty page
        let page =
            Page::resolve(Some(4), Some(&cursor_after(&json!(40), "s")), 4, 10, "s").unwrap();
        let e = page_offset(rows, &page, "s").unwrap_err();
        assert_eq!(e.path.as_deref(), Some("cursor"));
    }

    /// Follow `next` through three lists of 5, 0 and 9 rows with a limit of 4: every row of every list comes once, a
    /// list that ended is not asked for again, and `remaining` is the exact count of all rows left.
    #[test]
    fn multi_pages_every_list_with_one_cursor_and_an_exact_remaining() {
        let lists: [Vec<String>; 3] = [
            (0..5).map(|i| format!("a{i}")).collect(),
            Vec::new(),
            (0..9).map(|i| format!("c{i}")).collect(),
        ];
        let names = ["a", "b", "c"];
        let mut seen: [Vec<String>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut cursor: Option<Cursor> = None;
        let mut pages = 0;
        loop {
            let page = Page::resolve(Some(4), cursor.as_ref(), 4, 10, "m").unwrap();
            let mut m = Multi::new(&page, 3).unwrap();
            for (i, name) in names.iter().enumerate() {
                let got = m.take(name, lists[i].clone(), |_, r| json!(r)).unwrap();
                assert!(got.len() <= 4);
                seen[i].extend(got);
            }
            let info = m.finish("m");
            pages += 1;
            let left: usize = (0..3).map(|i| lists[i].len() - seen[i].len()).sum();
            assert_eq!(info.remaining, info.next.as_ref().map(|_| left as u64));
            assert_eq!(info.next.is_some(), left > 0);
            match info.next {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        assert_eq!(
            (&seen[0], &seen[1], &seen[2]),
            (&lists[0], &lists[1], &lists[2])
        );
        assert_eq!(
            pages, 3,
            "the longest list (9 rows, 4 a page) sets the pages"
        );
    }

    #[test]
    fn multi_refuses_a_cursor_that_is_not_its_own_and_a_row_that_is_gone() {
        let rows: Vec<String> = (0..6).map(|i| format!("r{i}")).collect();
        let first = Page::resolve(Some(2), None, 2, 10, "m").unwrap();
        let mut m = Multi::new(&first, 1).unwrap();
        let got = m.take("a", rows.clone(), |_, r| json!(r)).unwrap();
        assert_eq!(got, ["r0", "r1"]);
        let info = m.finish("m");
        let next = info.next.expect("more follow");
        // the list lost its row r1: the cursor's row is gone
        let page = Page::resolve(Some(2), Some(&next), 2, 10, "m").unwrap();
        let mut m = Multi::new(&page, 1).unwrap();
        let shorter: Vec<String> = rows.iter().filter(|r| *r != "r1").cloned().collect();
        let e = m.take("a", shorter, |_, r| json!(r)).unwrap_err();
        assert_eq!(e.path.as_deref(), Some("cursor"));
        // a cursor whose key is not an object of list keys (a plain row key) is not a Multi cursor
        let plain = cursor_after(&json!(3), "m");
        let page = Page::resolve(Some(2), Some(&plain), 2, 10, "m").unwrap();
        let e = Multi::new(&page, 1).err().expect("refused");
        assert_eq!(e.path.as_deref(), Some("cursor"));
    }

    #[test]
    fn rows_of_one_key_that_are_next_to_each_other_are_one_group() {
        let g = group_runs([("a", 1), ("a", 2), ("b", 3), ("a", 4)]);
        assert_eq!(
            g,
            vec![("a", vec![1, 2]), ("b", vec![3]), ("a", vec![4])],
            "a key that comes again after another is a new group"
        );
        assert!(group_runs(Vec::<(&str, u8)>::new()).is_empty());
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
