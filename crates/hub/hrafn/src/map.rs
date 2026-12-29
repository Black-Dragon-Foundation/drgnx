//! The repo map and the usages of a name, in a view, from the reference graph (`graph.rs`) and the symbol table.
//!
//! - **Map.** Definitions `(file, name)` by rank (the graph's rank split over its edges; a name the request gives
//!   ranks 10 times higher), the focus files left out; files grouped in rank order, each definition rendered from its
//!   signature and lines, nested members indented, `⋮` between rows that are not neighbours in the file. The number of
//!   definitions is the largest whose text fits the budget, by binary search on the estimate `ceil(chars / 4)`.
//! - **Usages.** The view's `ref` rows for the name, without the lines inside the name's own definitions in that file,
//!   each under the innermost definition that holds its first line; ranked by the file's (unpersonalised) rank ×
//!   `ln(1 + n)`, tests after code. By name only: same-named things elsewhere show up too.

use crate::graph::{Graph, graph_of, steps};
use crate::live::Live;
use crate::query::Scope;
use crate::store::{CodeStore, StoreError};
use crate::symbols::{Find, Match, OutlineEntry, SymbolHit, SymbolsError, entries, find_in};
use crate::tree::View;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

/// What a map asks.
#[derive(Clone, Debug)]
pub struct MapAsk {
    /// Tokens the map may take (by the estimate).
    pub budget: usize,
    /// Files to centre on (relative paths); they are left out of the listing.
    pub focus: Vec<String>,
    /// Names whose definitions rank higher.
    pub names: Vec<String>,
    /// Tests and docs too (otherwise code only).
    pub all: bool,
}

/// One file of a map and the definitions it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct MapFile {
    pub path: String,
    pub rank: f64,
    pub defs: Vec<OutlineEntry>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RepoMap {
    pub text: String,
    pub files: Vec<MapFile>,
    /// The estimate of `text`: `ceil(chars / 4)`.
    pub tokens: usize,
    /// The files the map ranked (the view's code files, or all with `all`).
    pub files_total: usize,
    /// Whether the graph was built for this map (cold) rather than taken from the cache.
    pub built: bool,
}

/// One place a name is used.
#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    pub path: String,
    /// The first line it is used on.
    pub line: u32,
    /// The first lines it is used on (at most 8).
    pub lines: Vec<u32>,
    pub n: u32,
    /// The innermost definition holding `line`; none at top level.
    pub enclosing: Option<String>,
    pub rank: f64,
    /// `code`, `test` or `docs`.
    pub class: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Usages {
    /// Where the name is defined (exact).
    pub defined: Vec<SymbolHit>,
    pub usages: Vec<Usage>,
}

/// `1,234`.
fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn estimate(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

/// A file's definitions, and which of them a map may show.
struct Loaded {
    entries: Vec<OutlineEntry>,
}

/// The map of the first K candidates.
fn render(
    g: &Graph,
    rank: &[f64],
    cands: &[(u32, u32)],
    loaded: &HashMap<u32, Loaded>,
    k: usize,
    files_total: usize,
    budget: usize,
) -> (String, Vec<MapFile>, usize) {
    let mut order: Vec<u32> = Vec::new();
    let mut picked: HashMap<u32, HashSet<&str>> = HashMap::new();
    for &(f, name) in &cands[..k] {
        let set = picked.entry(f).or_insert_with(|| {
            order.push(f);
            HashSet::new()
        });
        set.insert(g.names[name as usize].as_str());
    }
    let mut text = String::new();
    let mut files = Vec::new();
    for f in order {
        let Some(l) = loaded.get(&f) else { continue };
        let names = &picked[&f];
        let path = &g.paths[f as usize];
        writeln!(text, "{path}:").expect("writing to a String cannot fail");
        let mut defs = Vec::new();
        let mut last: Option<usize> = None;
        for (i, e) in l.entries.iter().enumerate() {
            if !names.contains(e.name.as_str()) {
                continue;
            }
            if last.is_some_and(|j| i > j + 1) {
                text.push_str("⋮\n");
            }
            last = Some(i);
            let indent = "  ".repeat(e.depth as usize);
            let sig = if e.sig.trim().is_empty() {
                e.name.as_str()
            } else {
                e.sig.as_str()
            };
            for (j, line) in sig.lines().enumerate() {
                writeln!(
                    text,
                    "{:>4}│ {indent}{}",
                    e.line_start as usize + j,
                    line.trim()
                )
                .expect("writing to a String cannot fail");
            }
            defs.push(e.clone());
        }
        files.push(MapFile {
            path: path.clone(),
            rank: rank[f as usize],
            defs,
        });
    }
    // the last line names its own estimate: settle the number (its width rarely moves it)
    let mut tokens = estimate(&text);
    let mut tail = String::new();
    for _ in 0..4 {
        tail = format!(
            "map: {} files of {}, ~{} tokens (estimate), budget {}",
            thousands(files.len()),
            thousands(files_total),
            thousands(tokens),
            thousands(budget)
        );
        let next = (text.chars().count() + tail.chars().count()).div_ceil(4);
        if next == tokens {
            break;
        }
        tokens = next;
    }
    text.push_str(&tail);
    (text, files, tokens)
}

/// The map ASK asks of VIEW.
pub async fn repo_map(store: &CodeStore, view: View, ask: &MapAsk) -> Result<RepoMap, StoreError> {
    let (memo, now) = (store.memo(), store.version());
    let ask = ask.clone();
    Ok(store
        .handle()
        .read(move |c| {
            let (g, built) = graph_of(c, &memo, now, view)?;
            let code_only = !ask.all;
            let focus: Vec<u32> = ask.focus.iter().filter_map(|p| g.node(p)).collect();
            let named = g.named(&ask.names);
            let rank = if focus.is_empty() && named.is_empty() {
                g.rank(code_only).to_vec()
            } else {
                g.pagerank(code_only, &focus, &named)
            };
            let mut defs: Vec<((u32, u32), f64)> = g
                .definitions(&rank, code_only, &named)
                .into_iter()
                .filter(|((f, _), _)| !focus.contains(f))
                .map(|((f, n), r)| {
                    let boost = if named.get(n as usize).copied().unwrap_or(false) {
                        10.0
                    } else {
                        1.0
                    };
                    ((f, n), r * boost)
                })
                .collect();
            defs.sort_by(|a, b| {
                steps(b.1).cmp(&steps(a.1)).then_with(|| {
                    (&g.paths[a.0.0 as usize], &g.names[a.0.1 as usize])
                        .cmp(&(&g.paths[b.0.0 as usize], &g.names[b.0.1 as usize]))
                })
            });
            // a row is at least a few tokens: more candidates than this never fit
            defs.truncate(ask.budget / 2 + 1);
            let cands: Vec<(u32, u32)> = defs.iter().map(|d| d.0).collect();
            let mut loaded: HashMap<u32, Loaded> = HashMap::new();
            for &(f, _) in &cands {
                if let std::collections::hash_map::Entry::Vacant(v) = loaded.entry(f) {
                    let entries = entries(c, &g.parses[f as usize])?;
                    v.insert(Loaded { entries });
                }
            }
            let files_total = if code_only {
                g.code.iter().filter(|c| **c).count()
            } else {
                g.len()
            };
            let fits = |k: usize| {
                let r = render(&g, &rank, &cands, &loaded, k, files_total, ask.budget);
                (r.2 <= ask.budget, r)
            };
            let (mut lo, mut hi) = (0, cands.len());
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if fits(mid).0 {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            let (_, (text, files, tokens)) = fits(lo);
            Ok(RepoMap {
                text,
                files,
                tokens,
                files_total,
                built,
            })
        })
        .await?)
}

/// How many definitions of a path's last segment `find_usages Type::name` reads before it keeps Type's (a find reads
/// at most this many).
const QUALIFIED_DEFS: usize = 2000;

/// `Q::name` of a path NAME (`TreeSpec::main`, `a::b::c` as `b::c`): its last segment and the one before it.
fn qualified(name: &str) -> Option<(&str, &str)> {
    let (path, last) = name.rsplit_once("::")?;
    let q = path.rsplit("::").next().unwrap_or(path);
    (!q.is_empty() && !last.is_empty()).then_some((q, last))
}

/// Where NAME is used in VIEW: the definitions first (exact), then at most K places in SCOPE. A path `Type::name` is
/// the definitions of `name` inside `Type` (an impl, a trait, a module) and the uses written through that path.
pub async fn usages(
    store: &CodeStore,
    view: View,
    name: &str,
    scope: Scope,
    k: usize,
) -> Result<Usages, SymbolsError> {
    usages_in(store, view, name, scope, k, &Live::default()).await
}

/// [`usages`] closed at read time: the files LIVE holds (owed, read or not) are out of the index's part of the answer,
/// the definitions and the references LIVE parsed from the owed files are in it, first (they are the newest)
/// ([`crate::live`]).
pub async fn usages_in(
    store: &CodeStore,
    view: View,
    name: &str,
    scope: Scope,
    k: usize,
    live: &Live,
) -> Result<Usages, SymbolsError> {
    let path = qualified(name);
    let found = find_in(
        store,
        view,
        &Find {
            name: path.map_or(name, |(_, n)| n).to_string(),
            mode: Match::Exact,
            kinds: Vec::new(),
            glob: None,
            scope: Scope::All,
            // a common last segment (`main`, `new`) has many definitions: all a find reads, the path keeps its own
            k: if path.is_some() { QUALIFIED_DEFS } else { 20 },
        },
        live,
    )
    .await?
    .hits;
    let defined = match path {
        None => found,
        Some((q, _)) => found
            .into_iter()
            .filter(|h| {
                // inside `impl Q`, `trait Q` or `mod Q`, or at the top of Q's own file (`q.rs`, `q/mod.rs`)
                let file = std::path::Path::new(&h.path);
                let stem = match file.file_stem().and_then(|s| s.to_str()) {
                    Some("mod") => file
                        .parent()
                        .and_then(|p| p.file_name())
                        .and_then(|s| s.to_str()),
                    s => s,
                };
                // the impl's type as written: `Foo<T>` and `crate::x::Foo` are `Foo`
                h.container.as_deref().map_or(stem == Some(q), |c| {
                    let base = c.split('<').next().unwrap_or(c).trim();
                    base.rsplit("::").next() == Some(q)
                })
            })
            .take(20)
            .collect(),
    };
    let (memo, now) = (store.memo(), store.version());
    let name = match path {
        Some((q, n)) => format!("{q}::{n}"),
        None => name.to_string(),
    };
    let wanted = name.clone();
    let usages = store
        .handle()
        .read(move |c| {
            let (g, _) = graph_of(c, &memo, now, view)?;
            let rank = g.rank(false);
            // the files defining the name: only there can a use sit inside its own definition
            let defining: HashSet<String> = c
                .prepare(crate::query::PINNED_SQL)?
                .query_map(rusqlite::params![name, view.tree()], |r| r.get(3))?
                .collect::<Result<_, _>>()?;
            // the name's counts on `ref_name` alone; the graph's files are the view's pairs, so the view needs no join
            // of `file`. The lines are read for the definers' rows (their own definitions come off the count) and
            // for the K kept only. (rank, node, n, lines when read)
            let mut out: Vec<(f64, u32, u32, Option<Vec<u32>>)> = Vec::new();
            let mut q = c.prepare(crate::refs::COUNTS_SQL)?;
            let mut it = q.query(rusqlite::params![name])?;
            while let Some(r) = it.next()? {
                let parse = r.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
                let count: u32 = r.get(1)?;
                // a key's rows count for every file of the view that holds the content
                for &i in g.nodes_of(parse) {
                    let (path, parse) = (&g.paths[i as usize], &g.parses[i as usize]);
                    if !scope.admits(g.class[i as usize].as_str()) {
                        continue;
                    }
                    let mut n = count;
                    let mut lines = None;
                    if defining.contains(path) {
                        let all = crate::refs::lines(c, parse, &name)?;
                        let defs = entries(c, parse)?;
                        let own: Vec<u32> = all
                            .iter()
                            .copied()
                            .filter(|&l| {
                                !defs
                                    .iter()
                                    .any(|d| d.name == name && d.line_start <= l && l <= d.line_end)
                            })
                            .collect();
                        n = n.saturating_sub((all.len() - own.len()) as u32);
                        lines = Some(own);
                    }
                    if n == 0 {
                        continue;
                    }
                    out.push((rank[i as usize] * (1.0 + f64::from(n)).ln(), i, n, lines));
                }
            }
            // a pair's path is unique in the view, so it settles every tie
            out.sort_by(|a, b| {
                let test = |i: u32| g.class[i as usize] == crate::files::Class::Test;
                test(a.1)
                    .cmp(&test(b.1))
                    .then_with(|| steps(b.0).cmp(&steps(a.0)))
                    .then_with(|| g.paths[a.1 as usize].cmp(&g.paths[b.1 as usize]))
            });
            out.truncate(k.max(1));
            let mut kept = Vec::with_capacity(out.len());
            for (rank, i, n, lines) in out {
                let (path, parse) = (&g.paths[i as usize], &g.parses[i as usize]);
                let lines = match lines {
                    Some(l) => l,
                    None => crate::refs::lines(c, parse, &name)?,
                };
                let line = lines.first().copied().unwrap_or(0);
                kept.push(Usage {
                    rank,
                    path: path.clone(),
                    line,
                    lines,
                    n,
                    enclosing: entries(c, parse)?
                        .into_iter()
                        .filter(|d| d.line_start <= line && line <= d.line_end)
                        .min_by_key(|d| (d.line_end - d.line_start, u32::MAX - d.depth))
                        .map(|d| d.name),
                    class: g.class[i as usize].as_str().to_string(),
                });
            }
            Ok(kept)
        })
        .await
        .map_err(StoreError::from)?;
    let usages = if live.files.is_empty() && live.unread.is_empty() {
        usages
    } else {
        let mut fresh = live_usages(live, &wanted, scope);
        fresh.extend(usages.into_iter().filter(|u| !live.holds(&u.path)));
        fresh.truncate(k.max(1));
        fresh
    };
    Ok(Usages { defined, usages })
}

/// Where the owed files LIVE parsed use NAME: one place for each file, its own definitions of NAME taken off the count, the
/// definition around the first line as `enclosing`. Rank 0: the index's rank is of the graph the owed files are not in.
fn live_usages(live: &Live, name: &str, scope: Scope) -> Vec<Usage> {
    let mut out = Vec::new();
    for f in live.files.iter().filter(|f| scope.admits(&f.class)) {
        let Some(r) = f.refs.iter().find(|r| r.name == name) else {
            continue;
        };
        let defs: Vec<&crate::chunk::Symbol> =
            f.symbols.iter().filter(|s| s.name == name).collect();
        let own: Vec<u32> = r
            .lines
            .iter()
            .copied()
            .filter(|l| !defs.iter().any(|d| d.line_start <= *l && *l <= d.line_end))
            .collect();
        let n = r.n.saturating_sub((r.lines.len() - own.len()) as u32);
        if n == 0 {
            continue;
        }
        let line = own.first().copied().unwrap_or(0);
        let enclosing = f
            .symbols
            .iter()
            .filter(|s| s.line_start <= line && line <= s.line_end)
            .min_by_key(|s| s.line_end - s.line_start)
            .map(|s| s.name.clone());
        out.push(Usage {
            rank: 0.0,
            path: f.path.clone(),
            line,
            lines: own,
            n,
            enclosing,
            class: f.class.clone(),
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}
