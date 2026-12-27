//! Recall in layers (work tracking §5.12, §5.15): what an agent is told of memory, from the records.
//!
//! - **No second index.** Hrafn is the one search engine: the query goes to it over the memory and research mirror
//!   files ([`Search`]), each hit is mapped back to its record through the mirror row, and the answer is filtered by
//!   scope, by validity (`active` only) and by `do_not_recall` at read time. Keywords over the name, the description
//!   and the body, and the entity records' aliases, are the other two routes; the three are fused by rank (RRF).
//! - **Nothing is cached.** Each call reads the store and asks Hrafn again.
//! - **One hop.** A hit pulls in the memories that mention the same entity or are anchored to the same file.
//! - **A task's dead ends come first.**
//! - **The episodic tier** (session transcripts) answers only when no record matches; its hits carry no authority and
//!   never enter the brief.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hattr::host::Boxed;
use norn::kept::KeptOut;
use norn::lifecycle::validity::State;
use norn::store::{CoordDb, CoordError};
use norn::write::memory::{self as mem, Authority, MemType, Memory, Scope};
use norn::write::research::{self as res, FindingRec, Grade};
use serde_json::{Value, json};

use crate::records::mirror;

/// A store error as the seam's.
fn vil(e: CoordError) -> villa::Error {
    villa::Error::internal(e.to_string())
}

/// RRF's constant, as Hrafn's history fuses its routes.
const RRF_K: f64 = 60.0;

/// What the meaning route answered: the memories nearest the question, and why it did not (fully) answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meant {
    pub ids: Vec<String>,
    /// Set when no embedder answered or some memories have no vector yet: recall says so instead of hiding it.
    pub lag: Option<String>,
}

/// The task a question to the memories is worded with (the `Instruct:` line of the Qwen3 embedding models).
pub const MEMORY_QUERY_TASK: &str =
    "Given a question about a project, retrieve the remembered facts and rules that answer it";

/// The memories whose vectors are nearest QUERY: the query goes to the first of EMBEDDERS that answers, and its model's
/// vectors of the memory records (`entity_vec`) are scanned (Hamming, then the int8 re-rank), best first, at most K
/// entity ids. A reader only: the entity round (`muninn::embed`) is the one writer of the vectors. `lag` says what is
/// missing: no embedder answered (no ids), or some memories have no vector of that model yet.
pub async fn meaning_over(
    db: &CoordDb,
    embedders: &[&dyn urdr::graph::search::Embedder],
    query: &str,
    k: usize,
) -> Meant {
    use urdr::graph::search::{vec, vec_stale_kind};
    let mut why: Vec<String> = Vec::new();
    let mut answer: Option<(String, Vec<f32>)> = None;
    for e in embedders {
        // the question goes in the model's query form (its instruction); the documents were embedded plain
        match e.embed_query(query, Some(MEMORY_QUERY_TASK)).await {
            Ok(q) => {
                answer = Some((e.model(), q));
                break;
            }
            Err(err) => why.push(format!("{}: {}", e.model(), err.0)),
        }
    }
    let Some((model, qv)) = answer else {
        let why = if why.is_empty() {
            "no embedder is set up".to_owned()
        } else {
            why.join("; ")
        };
        return Meant {
            ids: Vec::new(),
            lag: Some(why),
        };
    };
    let (bits, _, _) = vec::quantize(&qv);
    let m = model.clone();
    let read = db
        .read(move |c| {
            let mut st = c.prepare(
                "select v.n, e.id, v.bits, v.vec, v.scale from entity_vec v join entity e on e.n = v.n \
                 where v.model = ?1 and e.kind = 'memory' and e.retired_tx is null",
            )?;
            let rows = st
                .query_map([&m], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                        r.get::<_, Vec<u8>>(3)?,
                        r.get::<_, f64>(4)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let missing = vec_stale_kind(c, &m, "memory", 1)?.len();
            Ok((rows, missing))
        })
        .await;
    let Ok((rows, missing)) = read else {
        return Meant {
            ids: Vec::new(),
            lag: Some("the vectors could not be read".to_owned()),
        };
    };
    let ids: BTreeMap<i64, String> = rows.iter().map(|r| (r.0, r.1.clone())).collect();
    let by_bits: Vec<(i64, Vec<u8>)> = rows.iter().map(|r| (r.0, r.2.clone())).collect();
    let near = vec::hamming_scan(&by_bits, &bits, (k * 4).max(32));
    let keep: Vec<i64> = near.iter().map(|(n, _)| *n).collect();
    let candidates: Vec<(i64, Vec<i8>, f64)> = rows
        .into_iter()
        .filter(|r| keep.contains(&r.0))
        .map(|r| (r.0, r.3.iter().map(|b| *b as i8).collect(), r.4))
        .collect();
    let ranked = vec::rerank(&candidates, &qv, k);
    Meant {
        ids: ranked
            .into_iter()
            .filter_map(|(n, _)| ids.get(&n).cloned())
            .collect(),
        lag: (missing > 0).then(|| "some memories have no vector yet".to_owned()),
    }
}

/// What recall needs of the search engine (the hub implements it over Hrafn).
pub trait Search: Send + Sync {
    /// The files under ROOT's memory and research folders that QUERY finds (meaning and keywords), best first, at most K.
    /// Lagging vectors are the engine's to close at read time.
    fn files<'a>(&'a self, root: &'a Path, query: &'a str, k: usize) -> Boxed<'a, Vec<PathBuf>>;

    /// The memories (entity ids) whose vectors are nearest QUERY, best first, at most K. A reader of the records' own
    /// vectors, so it needs no file. The default has no vectors: no ids, and no lag to report.
    fn meaning<'a>(&'a self, _query: &'a str, _k: usize) -> Boxed<'a, Meant> {
        Box::pin(async { Meant::default() })
    }

    /// The session transcripts' lines that QUERY finds: `(session, line)`, best first. Only asked when no record matches.
    fn episodic<'a>(&'a self, _query: &'a str, _k: usize) -> Boxed<'a, Vec<(String, String)>> {
        Box::pin(async { Vec::new() })
    }
}

/// Which layer a question is asked of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Records,
    Episodic,
}

#[derive(Clone, Debug)]
pub struct RecallQuery {
    pub query: Option<String>,
    /// A task: its dead ends come first.
    pub task: Option<String>,
    pub k: usize,
    pub tier: Tier,
    /// The org folder ([`crate::records::memories::memory_root`]); none: the records answer alone, with no file route.
    pub root: Option<PathBuf>,
    /// The caller's project scope: org memories and this project's are recalled, no other project's.
    pub scope: Option<String>,
    /// What the deny list keeps from this answer: nothing for the user's own reads.
    pub kept: Arc<KeptOut>,
}

/// One ranked line of recall.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub id: String,
    /// `memory`, `dead_end` or `episodic`.
    pub kind: String,
    pub line: String,
    /// None for an episodic hit: nothing in it has authority until it is confirmed as a record.
    pub authority: Option<Authority>,
    pub routes: Vec<&'static str>,
    /// The hit that pulled this one in (one hop).
    pub via: Option<String>,
}

impl Hit {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "kind": self.kind, "line": self.line,
            "authority": self.authority.map(Authority::as_str), "routes": self.routes, "via": self.via,
        })
    }
}

fn words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3 && !STOP.contains(w))
        .map(str::to_owned)
        .collect();
    out.sort();
    out.dedup();
    out
}

const STOP: &[&str] = &[
    "the", "and", "for", "that", "this", "with", "what", "why", "how", "does", "are", "was",
    "from", "into", "not", "you", "your", "has", "have", "can", "its", "out", "who", "when",
    "where",
];

fn line_of(m: &Memory) -> String {
    let stale = match &m.state {
        State::Stale { anchor, .. } => format!(" (stale: {anchor} changed)"),
        _ => String::new(),
    };
    format!("{} — {}{stale}", m.fields.name, m.fields.description)
}

/// What a session start may spend on the user's rules, on what is known of the user, and on the facts of the work (bytes).
/// The records are the store: a session gets a pointer and the few memories it needs, and asks `memory op=recall` for the
/// rest, so the start costs the same however many memories there are.
pub const BRIEF_RULES_BYTES: usize = 1_400;
pub const BRIEF_USER_BYTES: usize = 500;
pub const BRIEF_FACTS_BYTES: usize = 800;

/// The short form of a memory line: its name and the first part of its description.
fn short_line(line: &str) -> String {
    const WORDS: usize = 90;
    if line.chars().count() <= WORDS {
        return line.to_owned();
    }
    let cut: String = line.chars().take(WORDS).collect();
    format!("{}…", cut.trim_end())
}

/// LINES in short form, as many as fit BUDGET bytes (the first ones win); the last line says how many are left.
fn within(lines: Vec<String>, budget: usize) -> Vec<String> {
    let total = lines.len();
    let mut used = 0;
    let mut out = Vec::new();
    for l in lines {
        let l = short_line(&l);
        if used + l.len() + 3 > budget {
            break;
        }
        used += l.len() + 3;
        out.push(l);
    }
    if out.len() < total {
        out.push(format!(
            "{} more: `memory op=recall` finds them",
            total - out.len()
        ));
    }
    out
}

/// Whether the caller's scope may read M.
fn in_scope(m: &Memory, scope: &Option<String>) -> bool {
    match &m.fields.scope {
        Scope::Org => true,
        Scope::Project(p) => scope.as_deref() == Some(p.as_str()),
    }
}

fn recallable(m: &Memory, scope: &Option<String>) -> bool {
    m.state.is_active() && !m.fields.do_not_recall && in_scope(m, scope)
}

/// The keyword score of M for WORDS: the name and the description count double.
fn keyword_score(m: &Memory, words: &[String]) -> usize {
    let head = format!("{} {}", m.fields.name, m.fields.description).to_lowercase();
    let body = m.fields.body.to_lowercase();
    words
        .iter()
        .map(|w| {
            2 * usize::from(head.contains(w.as_str())) + usize::from(body.contains(w.as_str()))
        })
        .sum()
}

/// Memory ids (best first) the entity records' names, aliases and attributes tie to QUERY's words: an entity matches
/// when two of the words (or its whole name) are in its text. The memories that mention it are the hits.
fn entity_routes(
    conn: &urdr::Connection,
    words: &[String],
    query: &str,
) -> Result<Vec<String>, CoordError> {
    let q = query.to_lowercase();
    let mut out: Vec<(usize, String)> = Vec::new();
    for e in mem::entities(conn)? {
        let text = format!(
            "{} {} {}",
            e.name,
            e.aliases.join(" "),
            e.attributes.join(" ")
        )
        .to_lowercase();
        let n = words.iter().filter(|w| text.contains(w.as_str())).count();
        let named = e.names().iter().any(|a| q.contains(&a.to_lowercase()));
        if n >= 2 || named {
            let mut st = conn.prepare(
                "select s.id from link l join entity s on s.n = l.src join entity d on d.n = l.dst \
                 where l.kind = 'mentions' and d.id = ?1 and l.tx_to = ?2 and s.kind = 'memory' and s.retired_tx is null",
            )?;
            let ids: Vec<String> = st
                .query_map((&e.id, urdr::graph::schema::SENTINEL), |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            out.extend(ids.into_iter().map(|id| (n + usize::from(named) * 10, id)));
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.0));
    Ok(out.into_iter().map(|(_, id)| id).collect())
}

/// The ids of the memories that mention the same entity as ID, or are anchored to a file ID is anchored to.
fn neighbours(conn: &urdr::Connection, id: &str) -> Result<Vec<String>, CoordError> {
    let mut st = conn.prepare(
        "select distinct o.id from link a join entity me on me.n = a.src join link b on b.dst = a.dst and b.kind = a.kind \
         join entity o on o.n = b.src \
         where me.id = ?1 and a.kind in ('mentions', 'anchors') and a.tx_to = ?2 and b.tx_to = ?2 \
         and o.kind = 'memory' and o.retired_tx is null and o.id != ?1 order by o.id",
    )?;
    Ok(st
        .query_map((id, urdr::graph::schema::SENTINEL), |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

/// The answer to Q: the task's dead ends, then the memories the routes rank, then what one hop pulls in. With the
/// episodic tier, the transcripts' lines only when no record matches.
pub async fn recall(db: &CoordDb, search: &dyn Search, q: RecallQuery) -> villa::Result<Vec<Hit>> {
    let mut hits: Vec<Hit> = Vec::new();
    let task = q.task.clone();
    if let Some(t) = task {
        let ends = db
            .read(move |c| Ok(mem::dead_ends(c, &t)?))
            .await
            .map_err(vil)?;
        q.kept
            .judge(ends.iter().map(|(id, _)| id.clone()).collect())
            .await
            .map_err(vil)?;
        for (id, text) in ends {
            if q.kept.keeps(&id) {
                continue;
            }
            hits.push(Hit {
                id,
                kind: "dead_end".into(),
                line: text.lines().next().unwrap_or("").to_owned(),
                authority: Some(Authority::Fact),
                routes: vec!["dead_end"],
                via: None,
            });
        }
    }
    let Some(query) = q.query.clone().filter(|t| !t.trim().is_empty()) else {
        hits.truncate(q.k);
        return Ok(hits);
    };
    let paths = match &q.root {
        Some(root) => search.files(root, &query, q.k * 3).await,
        None => Vec::new(),
    };
    let mut heads: Vec<String> = Vec::new();
    for p in paths {
        if let Some(h) = mirror::head(db, &p).await? {
            heads.push(h);
        }
    }
    // the meaning route: the memories whose vectors are nearest the question (the records' own vectors, not files)
    let meant = search.meaning(&query, q.k * 3).await;
    let meant_ids = meant.ids.clone();
    let scope = q.scope.clone();
    let qtext = query.clone();
    let (ranked, neighbour_lines) = q
        .kept
        .read(db, move |c, kept| {
            let ws = words(&qtext);
            let all = mem::list(c, None, Some("active"))?;
            let mut keyword: Vec<(usize, &Memory)> = all
                .iter()
                .filter(|m| recallable(m, &scope))
                .map(|m| (keyword_score(m, &ws), m))
                .filter(|(s, _)| *s > 0)
                .collect();
            keyword.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.fields.name.cmp(&b.1.fields.name)));
            let entity = entity_routes(c, &ws, &qtext)?;
            let mut score: BTreeMap<String, (f64, Vec<&'static str>)> = BTreeMap::new();
            let mut add = |id: &str, rank: usize, route: &'static str| {
                let e = score.entry(id.to_owned()).or_default();
                e.0 += 1.0 / (RRF_K + rank as f64 + 1.0);
                if !e.1.contains(&route) {
                    e.1.push(route);
                }
            };
            for (i, (_, m)) in keyword.iter().enumerate() {
                add(&m.id, i, "keyword");
            }
            for (i, id) in heads.iter().enumerate() {
                add(id, i, "hrafn");
            }
            for (i, id) in meant_ids.iter().enumerate() {
                add(id, i, "meaning");
            }
            for (i, id) in entity.iter().enumerate() {
                add(id, i, "entity");
            }
            let mut ranked: Vec<(String, f64, Vec<&'static str>)> = Vec::new();
            for (id, (s, routes)) in score {
                let Some(m) = all.iter().find(|m| m.id == id) else {
                    continue;
                };
                if recallable(m, &scope) && !kept.keeps(&id) {
                    // a rule outranks a fact: the authority is a bonus below one rank step
                    let bonus = match m.fields.authority {
                        Authority::Rule => 0.5,
                        Authority::Fact => 0.0,
                        Authority::Observation => -0.5,
                    } / (RRF_K * 4.0);
                    ranked.push((id, s + bonus, routes));
                }
            }
            ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            let mut lines: BTreeMap<String, (String, Authority)> = BTreeMap::new();
            for m in &all {
                lines.insert(m.id.clone(), (line_of(m), m.fields.authority));
            }
            let mut out = Vec::new();
            for (id, _, routes) in ranked.iter().take(q.k) {
                out.push((id.clone(), routes.clone()));
            }
            let mut extra = Vec::new();
            for (id, _) in &out {
                for n in neighbours(c, id)? {
                    let ok =
                        all.iter().any(|m| m.id == n && recallable(m, &scope)) && !kept.keeps(&n);
                    if ok
                        && !out.iter().any(|(o, _)| *o == n)
                        && !extra.iter().any(|(e, _): &(String, String)| *e == n)
                    {
                        extra.push((n, id.clone()));
                    }
                }
            }
            let resolve = |id: &str| lines.get(id).cloned();
            let first: Vec<_> = out
                .into_iter()
                .map(|(id, r)| {
                    let l = resolve(&id);
                    (id, r, l)
                })
                .collect();
            let second: Vec<_> = extra
                .into_iter()
                .map(|(id, via)| {
                    let l = resolve(&id);
                    (id, via, l)
                })
                .collect();
            Ok((first, second))
        })
        .await
        .map_err(vil)?;
    let had_records = !ranked.is_empty();
    if let Some(why) = &meant.lag {
        // the answer says what it lacks (the vectors lag or no embedder answers): keywords alone ranked it
        hits.push(Hit {
            id: "note:meaning".into(),
            kind: "note".into(),
            line: format!("meaning lags: keywords only ({why})"),
            authority: None,
            routes: Vec::new(),
            via: None,
        });
    }
    for (id, routes, line) in ranked {
        if let Some((line, authority)) = line {
            hits.push(Hit {
                id,
                kind: "memory".into(),
                line,
                authority: Some(authority),
                routes,
                via: None,
            });
        }
    }
    for (id, via, line) in neighbour_lines {
        if let Some((line, authority)) = line {
            hits.push(Hit {
                id,
                kind: "memory".into(),
                line,
                authority: Some(authority),
                routes: vec!["hop"],
                via: Some(via),
            });
        }
    }
    if q.tier == Tier::Episodic && !had_records {
        for (session, line) in search.episodic(&query, q.k).await {
            hits.push(Hit {
                id: session,
                kind: "episodic".into(),
                line,
                authority: None,
                routes: vec!["episodic"],
                via: None,
            });
        }
    }
    hits.truncate(q.k.max(1) * 2);
    Ok(hits)
}

/// What a session is told at its start and after a compaction.
#[derive(Clone, Debug, Default)]
pub struct BriefQuery {
    /// As [`RecallQuery::root`].
    pub root: Option<PathBuf>,
    pub scope: Option<String>,
    /// The session's task.
    pub task: Option<String>,
    /// The task's title, for the facts of this work.
    pub task_title: Option<String>,
    /// The first user message, when it is there: the facts are ranked against it.
    pub first_message: Option<String>,
    /// What the deny list keeps from this answer: nothing for the user's own reads.
    pub kept: Arc<KeptOut>,
}

/// The short index for a session: every rule, every user memory, then the facts the work asks for (ranked against the
/// first message, else the task's title), and the task's latest recap and dead ends. One line each; it goes under the
/// index cap. An episodic hit is never in it.
pub async fn brief(db: &CoordDb, search: &dyn Search, b: BriefQuery) -> villa::Result<String> {
    let scope = b.scope.clone();
    let (rules, users) = b
        .kept
        .read(db, move |c, kept| {
            let all = mem::list(c, None, Some("active"))?;
            let pick = |want: &dyn Fn(&Memory) -> bool| -> Vec<String> {
                let mut v: Vec<&Memory> = all
                    .iter()
                    .filter(|m| recallable(m, &scope) && want(m) && !kept.keeps(&m.id))
                    .collect();
                v.sort_by(|a, b| {
                    b.modified
                        .total_cmp(&a.modified)
                        .then(a.fields.name.cmp(&b.fields.name))
                });
                v.into_iter().map(line_of).collect()
            };
            Ok((
                pick(&|m| m.fields.authority == Authority::Rule),
                pick(&|m| {
                    m.fields.mem_type == MemType::User && m.fields.authority != Authority::Rule
                }),
            ))
        })
        .await
        .map_err(vil)?;
    let query = b.first_message.clone().or_else(|| b.task_title.clone());
    let facts: Vec<Hit> = recall(
        db,
        search,
        RecallQuery {
            query,
            task: None,
            k: 8,
            tier: Tier::Records,
            root: b.root.clone(),
            scope: b.scope.clone(),
            kept: b.kept.clone(),
        },
    )
    .await?
    .into_iter()
    .filter(|h| h.kind == "memory" && h.authority == Some(Authority::Fact))
    .collect();
    let mut out = String::from(
        "Memory is kept in the hub, not in files. Find more: `memory op=recall` (a question); read one: `memory op=read`; \
         save one fact: `memory op=write` (it updates a memory of the same name).\n",
    );
    let mut section = |title: &str, lines: Vec<String>| {
        if !lines.is_empty() {
            out.push_str(&format!("\n## {title}\n"));
            for l in lines {
                out.push_str(&format!("- {l}\n"));
            }
        }
    };
    section("Rules", within(rules, BRIEF_RULES_BYTES));
    section("About the user", within(users, BRIEF_USER_BYTES));
    section(
        "Facts for this work",
        within(
            facts.into_iter().map(|h| h.line).collect(),
            BRIEF_FACTS_BYTES,
        ),
    );
    if let Some(task) = b.task.clone() {
        let (recap, ends) = b
            .kept
            .read(db, move |c, kept| {
                let recap = mem::latest_recap(c, &task)?
                    .filter(|(id, _)| !kept.keeps(id))
                    .and_then(|(id, _)| {
                        urdr::graph::entity::by_id(c, &id)
                            .ok()
                            .flatten()
                            .map(|e| e.data)
                    });
                let mut ends = mem::dead_ends(c, &task)?;
                ends.retain(|(id, _)| !kept.keeps(id));
                Ok((recap, ends))
            })
            .await
            .map_err(vil)?;
        if let Some(r) = recap {
            let list = |k: &str| -> Vec<String> {
                r[k].as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            };
            section("The task so far (latest recap)", {
                let mut v = vec![format!(
                    "Objective: {}",
                    r["objective"].as_str().unwrap_or("")
                )];
                v.extend(
                    list("verified")
                        .into_iter()
                        .map(|t| format!("Verified: {t}")),
                );
                v.extend(list("changes").into_iter().map(|t| format!("Changed: {t}")));
                v.extend(
                    list("remaining")
                        .into_iter()
                        .map(|t| format!("Remaining: {t}")),
                );
                v
            });
        }
        section(
            "Dead ends of this task (do not try again)",
            ends.into_iter()
                .map(|(_, t)| t.lines().next().unwrap_or("").to_owned())
                .collect(),
        );
    }
    Ok(out)
}

/// A finding as research recall answers it.
#[derive(Clone, Debug, PartialEq)]
pub struct FindingHit {
    pub id: String,
    pub claim: String,
    pub grade: Grade,
    /// The locators of the sources it cites.
    pub sources: Vec<String>,
    pub research: Option<String>,
}

impl FindingHit {
    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "claim": self.claim, "grade": self.grade.as_str(), "sources": self.sources, "research": self.research})
    }
}

/// Findings ranked for QUERY (keywords over the claim, the research files Hrafn finds), with their grade and sources;
/// only GRADE when it is given, only findings changed at SINCE or later. Findings that are not active are left out.
pub async fn research_recall(
    db: &CoordDb,
    search: &dyn Search,
    root: Option<&Path>,
    query: &str,
    k: usize,
    (grade, since): (Option<Grade>, Option<f64>),
    kept: Arc<KeptOut>,
) -> villa::Result<Vec<FindingHit>> {
    // no org folder (ROOT none): the keyword route answers alone
    let paths = match root {
        Some(root) => search.files(root, query, k * 3).await,
        None => Vec::new(),
    };
    let mut research_heads: Vec<String> = Vec::new();
    for p in paths {
        if let Some(h) = mirror::head(db, &p).await? {
            research_heads.push(h);
        }
    }
    let q = query.to_owned();
    kept.read(db, move |c, kept| {
        let ws = words(&q);
        let all: Vec<FindingRec> = res::finding_list(c)?
            .into_iter()
            .filter(|f| f.state.is_active())
            .filter(|f| grade.is_none_or(|g| g == f.grade))
            .filter(|f| since.is_none_or(|s| f.modified >= s))
            .collect();
        let mut score: Vec<(f64, &FindingRec)> = all
            .iter()
            .map(|f| {
                let text = f.claim.to_lowercase();
                let kw = ws.iter().filter(|w| text.contains(w.as_str())).count() as f64;
                let via_file = f
                    .research
                    .as_ref()
                    .and_then(|r| research_heads.iter().position(|h| h == r))
                    .map_or(0.0, |i| 1.0 / (RRF_K + i as f64 + 1.0));
                (kw + via_file, f)
            })
            .filter(|(s, f)| {
                *s > 0.0
                    && !kept.keeps(&f.id)
                    && !f.research.as_deref().is_some_and(|r| kept.keeps(r))
            })
            .collect();
        score.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.id.cmp(&b.1.id)));
        let mut out = Vec::new();
        for (_, f) in score.into_iter().take(k) {
            let mut sources = Vec::new();
            for ev in &f.evidence {
                if kept.keeps(&ev.source) {
                    continue;
                }
                if let Some(s) = res::source_read(c, &ev.source)? {
                    sources.push(s.locator);
                }
            }
            out.push(FindingHit {
                id: f.id.clone(),
                claim: f.claim.clone(),
                grade: f.grade,
                sources,
                research: f.research.clone(),
            });
        }
        Ok(out)
    })
    .await
    .map_err(vil)
}

#[cfg(test)]
mod tests;
