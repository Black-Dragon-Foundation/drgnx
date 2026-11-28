//! History questions (27d): commits ranked by reciprocal-rank fusion (k = 60) over three routes — keyword (FTS over
//! messages and hunk rows), vector (the query's vector against every message's and the keyword route's hunks') and path
//! (a query word of four or more letters in a changed file's path) — then narrowed by author, time, path (through
//! renames) and symbol.

use super::store::{self, CommitRow, HunkRow};
use super::{CommitHit, CommitView, CommitsQuery, FileView, History, HunkHit, Target, Treat};
use hrafn::VectorCache;
use std::collections::{HashMap, HashSet};

/// The reciprocal-rank constant.
const RRF_K: f64 = 60.0;
/// How many rows each route ranks.
const ROUTE_ROWS: usize = 200;
/// Words no question is about.
const STOP: &[&str] = &[
    "a", "an", "and", "are", "at", "be", "by", "did", "do", "does", "for", "from", "how", "in",
    "is", "it", "of", "on", "or", "the", "this", "that", "to", "was", "we", "what", "when",
    "where", "which", "who", "why", "with",
];

/// The question's words: lower case, letters and digits, the stop words out.
fn terms(q: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in q.split(|c: char| !c.is_alphanumeric() && c != '_') {
        let w = w.to_lowercase();
        if !w.is_empty() && !STOP.contains(&w.as_str()) && !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

/// An FTS5 query: any of the words, each quoted.
fn fts_query(terms: &[String]) -> String {
    terms
        .iter()
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn hit(h: &HunkRow) -> HunkHit {
    HunkHit {
        path: h.path.clone(),
        line_start: h.line_start,
        line_end: h.line_end,
        text: h.text.clone(),
    }
}

/// The int8 vector of ROW against the query V.
fn score(row: &hrafn::QuantRow, v: &[f32]) -> f64 {
    let bytes = v.len().div_ceil(8);
    let ints = row.vec.get(bytes..).unwrap_or_default();
    let dot: f64 = ints
        .iter()
        .zip(v)
        .map(|(a, b)| f64::from(*a as i8) * f64::from(*b))
        .sum();
    dot * row.scale
}

/// COMMITS (`(sha, time)`) newest first: by time; in one second, a commit before its parents ([`store::depths`]);
/// then by sha.
async fn newest_first(h: &History, commits: Vec<(String, i64)>) -> villa::Result<Vec<String>> {
    let probe = commits.clone();
    let depth = h.read(move |c| store::depths(c, &probe)).await?;
    let d = |s: &str| depth.get(s).copied().unwrap_or(0);
    let mut v = commits;
    v.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| d(&b.0).cmp(&d(&a.0)))
            .then_with(|| a.0.cmp(&b.0))
    });
    Ok(v.into_iter().map(|(s, _)| s).collect())
}

/// Every commit, newest first ([`newest_first`]).
async fn all_newest_first(h: &History) -> villa::Result<Vec<String>> {
    let all = h.read(store::all_commits).await?;
    newest_first(h, all.into_iter().map(|(s, t, _)| (s, t)).collect()).await
}

/// The commits that touched PATH, newest first, through its renames: `(sha, path it had there)`.
async fn by_path(h: &History, path: &str) -> villa::Result<Vec<(String, String)>> {
    let mut out: Vec<(String, String, i64)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut todo: Vec<(String, i64)> = vec![(path.to_string(), i64::MAX)];
    let mut followed: HashSet<String> = HashSet::new();
    while let Some((p, before)) = todo.pop() {
        if !followed.insert(p.clone()) {
            continue;
        }
        let q = p.clone();
        for (sha, time, old) in h.read(move |c| store::touching(c, &q)).await? {
            if time > before || !seen.insert(sha.clone()) {
                continue;
            }
            if let Some(old) = old {
                todo.push((old, time));
            }
            out.push((sha, p.clone(), time));
        }
    }
    let order = newest_first(h, out.iter().map(|(s, _, t)| (s.clone(), *t)).collect()).await?;
    let mut path_of: HashMap<String, String> = out.into_iter().map(|(s, p, _)| (s, p)).collect();
    Ok(order
        .into_iter()
        .filter_map(|s| {
            let p = path_of.remove(&s)?;
            Some((s, p))
        })
        .collect())
}

pub(super) async fn commits(
    h: &History,
    q: &CommitsQuery,
    qvec: Option<(&VectorCache, &[f32])>,
) -> villa::Result<Vec<CommitHit>> {
    let k = if q.k == 0 { 10 } else { q.k };
    // the narrowing sets
    let mut path_of: HashMap<String, String> = HashMap::new();
    let mut allowed: Option<HashSet<String>> = q.only.clone();
    let narrow = |allowed: &mut Option<HashSet<String>>, set: HashSet<String>| {
        *allowed = Some(match allowed.take() {
            Some(a) => a.intersection(&set).cloned().collect(),
            None => set,
        });
    };
    let mut order: Vec<String> = Vec::new();
    let mut change: HashMap<String, String> = HashMap::new();
    if let Some(p) = &q.path {
        let found = by_path(h, p).await?;
        order = found.iter().map(|(s, _)| s.clone()).collect();
        path_of.extend(found.iter().cloned());
        narrow(&mut allowed, found.into_iter().map(|(s, _)| s).collect());
    }
    if let Some(name) = &q.symbol {
        let n = name.clone();
        let life = h.read(move |c| store::symbol_life(c, &n)).await?;
        let mut seen = HashSet::new();
        let mut timed = Vec::new();
        for (sha, time, path, ch) in life {
            if seen.insert(sha.clone()) {
                change.insert(sha.clone(), ch);
                path_of.entry(sha.clone()).or_insert(path);
                timed.push((sha, time));
            }
        }
        // oldest first: the newest-first order turned round
        let mut life_order = newest_first(h, timed).await?;
        life_order.reverse();
        narrow(&mut allowed, life_order.iter().cloned().collect());
        order = life_order;
    }
    // the ranked routes
    let words = q.query.as_deref().map(terms).unwrap_or_default();
    let mut fused: HashMap<String, f64> = HashMap::new();
    let mut routes: HashMap<String, Vec<&'static str>> = HashMap::new();
    let mut best_hunk: HashMap<String, i64> = HashMap::new();
    let mut add =
        |fused: &mut HashMap<String, f64>, sha: &str, rank: usize, route: &'static str| {
            *fused.entry(sha.to_string()).or_default() += 1.0 / (RRF_K + rank as f64 + 1.0);
            let r = routes.entry(sha.to_string()).or_default();
            if !r.contains(&route) {
                r.push(route);
            }
        };
    let ranked = !words.is_empty();
    let mut keyword_hunks: Vec<i64> = Vec::new();
    if ranked {
        let fq = fts_query(&words);
        let rows = h.read(move |c| store::keyword(c, &fq, ROUTE_ROWS)).await?;
        let mut rank = 0;
        let mut seen = HashSet::new();
        for (sha, hunk) in rows {
            if hunk != 0 {
                keyword_hunks.push(hunk);
                best_hunk.entry(sha.clone()).or_insert(hunk);
            }
            if seen.insert(sha.clone()) {
                add(&mut fused, &sha, rank, "keyword");
                rank += 1;
            }
        }
        let long: Vec<String> = words
            .iter()
            .filter(|w| w.chars().count() >= 4)
            .cloned()
            .collect();
        for w in long {
            let rows = h
                .read(move |c| store::path_route(c, &w, ROUTE_ROWS))
                .await?;
            for (rank, sha) in rows.into_iter().enumerate() {
                add(&mut fused, &sha, rank, "path");
            }
        }
        if let Some((cache, v)) = qvec {
            let io = |e: hrafn::StoreError| villa::Error::io(format!("history: {e}"));
            let msgs = h.read(store::message_keys).await?;
            let keys: Vec<[u8; 32]> = msgs.iter().map(|(_, k)| *k).collect();
            let rows = cache.get(store::KIND, &keys).await.map_err(io)?;
            let by_key: HashMap<[u8; 32], f64> =
                rows.iter().map(|r| (r.key, score(r, v))).collect();
            let mut scored: Vec<(f64, String, Option<i64>)> = msgs
                .iter()
                .filter_map(|(s, k)| Some((*by_key.get(k)?, s.clone(), None)))
                .collect();
            let mut hunk_rows = Vec::new();
            for id in keyword_hunks.iter().take(ROUTE_ROWS) {
                let id = *id;
                if let Some(r) = h.read(move |c| store::hunk(c, id)).await? {
                    hunk_rows.push(r);
                }
            }
            let hkeys: Vec<[u8; 32]> = hunk_rows.iter().filter_map(|r| r.key).collect();
            let hv: HashMap<[u8; 32], f64> = cache
                .get(store::KIND, &hkeys)
                .await
                .map_err(io)?
                .iter()
                .map(|r| (r.key, score(r, v)))
                .collect();
            for r in &hunk_rows {
                if let Some(s) = r.key.and_then(|k| hv.get(&k)) {
                    scored.push((*s, r.sha.clone(), Some(r.id)));
                }
            }
            scored.sort_by(|a, b| b.0.total_cmp(&a.0));
            let mut seen = HashSet::new();
            let mut rank = 0;
            for (_, sha, hunk) in scored.into_iter().take(ROUTE_ROWS) {
                if let Some(id) = hunk {
                    best_hunk.entry(sha.clone()).or_insert(id);
                }
                if seen.insert(sha.clone()) {
                    add(&mut fused, &sha, rank, "vector");
                    rank += 1;
                }
            }
        }
    }
    // the candidates, in their order
    let mut list: Vec<(String, f64)> = if ranked {
        let mut v: Vec<(String, f64)> = fused.into_iter().collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        v
    } else if !order.is_empty() || allowed.is_some() {
        order.iter().map(|s| (s.clone(), 0.0)).collect()
    } else {
        all_newest_first(h)
            .await?
            .into_iter()
            .map(|s| (s, 0.0))
            .collect()
    };
    if let Some(a) = &allowed {
        list.retain(|(s, _)| a.contains(s));
        if !ranked && q.path.is_none() && q.symbol.is_none() {
            // `only` alone: newest first
            list = all_newest_first(h)
                .await?
                .into_iter()
                .filter(|s| a.contains(s))
                .map(|s| (s, 0.0))
                .collect();
        }
    }
    let shas: Vec<String> = list.iter().map(|(s, _)| s.clone()).collect();
    let rows: HashMap<String, CommitRow> = h
        .read(move |c| store::commit_rows(c, &shas))
        .await?
        .into_iter()
        .map(|r| (r.sha.clone(), r))
        .collect();
    let author = q.author.as_deref().map(str::to_lowercase);
    let mut out = Vec::new();
    for (sha, score) in list {
        let Some(row) = rows.get(&sha) else { continue };
        if author
            .as_ref()
            .is_some_and(|a| !row.author.to_lowercase().contains(a.as_str()))
            || q.since.is_some_and(|t| row.time < t)
            || q.until.is_some_and(|t| row.time > t)
        {
            continue;
        }
        let hunk = match best_hunk.get(&sha) {
            Some(id) => {
                let id = *id;
                h.read(move |c| store::hunk(c, id)).await?.as_ref().map(hit)
            }
            None if ranked => {
                let s = sha.clone();
                h.read(move |c| store::hunks_of(c, &s))
                    .await?
                    .first()
                    .map(hit)
            }
            None => None,
        };
        out.push(CommitHit {
            sha: sha.clone(),
            subject: row.subject.clone(),
            time: row.time,
            author: row.author.clone(),
            score,
            routes: routes.get(&sha).cloned().unwrap_or_else(|| {
                if q.symbol.is_some() {
                    vec!["symbol"]
                } else if q.path.is_some() {
                    vec!["path"]
                } else {
                    Vec::new()
                }
            }),
            hunk,
            change: change.get(&sha).cloned(),
            path: path_of.get(&sha).cloned(),
        });
        if out.len() >= k {
            break;
        }
    }
    Ok(out)
}

pub(super) async fn commit(
    h: &History,
    sha: &str,
    query: Option<&str>,
) -> villa::Result<Option<CommitView>> {
    let s = sha.to_string();
    let Some(row) = h.read(move |c| store::resolve(c, &s)).await? else {
        return Ok(None);
    };
    let s = row.sha.clone();
    let (files, hunks) = h
        .read(move |c| Ok((store::files_of(c, &s)?, store::hunks_of(c, &s)?)))
        .await?;
    let words = query.map(terms).unwrap_or_default();
    let mut hunks: Vec<HunkHit> = hunks.iter().map(hit).collect();
    if !words.is_empty() {
        let has = |x: &HunkHit| {
            let t = x.text.to_lowercase();
            words.iter().any(|w| t.contains(w.as_str()))
        };
        if hunks.iter().any(has) {
            hunks.retain(has);
        }
    }
    Ok(Some(CommitView {
        merge: row.merge,
        cut: row.cut,
        files: files
            .into_iter()
            .map(|(path, old_path, status, treat)| FileView {
                path,
                old_path,
                status,
                treat: Treat::of_code(treat),
            })
            .collect(),
        hunks,
        sha: row.sha,
        subject: row.subject,
        body: row.body,
        author: row.author,
        time: row.time,
    }))
}

pub(super) async fn changed_since(
    h: &History,
    t: Target<'_>,
    since: &str,
) -> villa::Result<Vec<String>> {
    let s = since.to_string();
    let Some(base) = h.read(move |c| store::resolve(c, &s)).await? else {
        return Err(villa::Error::not_found(format!(
            "sha: the history has no commit {since}"
        )));
    };
    // a commit of the base's own second is after it when deeper in that second (`store::depths`): checked below
    let after = |time: i64, sha: &str| time >= base.time && sha != base.sha;
    let mut out: Vec<(i64, String)> = Vec::new();
    match t {
        Target::Path(p) => {
            let p = p.to_string();
            for (sha, time, _) in h.read(move |c| store::touching(c, &p)).await? {
                if after(time, &sha) {
                    out.push((time, sha));
                }
            }
        }
        Target::Symbol(n) => {
            let n = n.to_string();
            for (sha, time, _, _) in h.read(move |c| store::symbol_life(c, &n)).await? {
                if after(time, &sha) {
                    out.push((time, sha));
                }
            }
        }
    }
    let mut seen = HashSet::new();
    out.retain(|(_, s)| seen.insert(s.clone()));
    if out.iter().any(|(t, _)| *t == base.time) {
        let mut probe: Vec<(String, i64)> = out
            .iter()
            .filter(|(t, _)| *t == base.time)
            .map(|(t, s)| (s.clone(), *t))
            .collect();
        probe.push((base.sha.clone(), base.time));
        let depth = h.read(move |c| store::depths(c, &probe)).await?;
        let d = |s: &str| depth.get(s).copied().unwrap_or(0);
        let floor = d(&base.sha);
        out.retain(|(t, s)| *t > base.time || d(s) > floor);
    }
    newest_first(h, out.into_iter().map(|(t, s)| (s, t)).collect()).await
}
