//! The writer of research (work tracking §5.15): the `source`, `research` and `finding` kinds. This module is their only
//! writer; their validity is [`crate::lifecycle::validity`]'s, and the research's mirror
//! (`docs/research/<repo>/<file>.md`) is rendered from them.
//!
//! - A **source** is one URL, paper, repository or file, keyed by its locator: two pieces of research that cite one
//!   locator share the record.
//! - A **research** is one piece of work: its text up to the sources list (`head`), the numbered sources (`S1`…`Sn`, each
//!   line kept as written) and what follows them (`tail`). Its findings and sources are linked.
//! - A **finding** is one claim, self-contained, with its evidence and a grade, `found_in` its research and `cites`
//!   its sources.

use serde_json::{Value, json};
use urdr::Connection;
use urdr::graph::Tx;
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Home, Origin};

use super::memory::{Scope, no_secret};
use super::selfcontained::self_contained;
use crate::lifecycle::validity::{self, State};
use crate::lifecycle::{Corrupt, Refused};
use crate::recorded::{self, Record};
use crate::scope::Caller;

fn bad(text: impl Into<String>) -> Refused {
    Refused::Store(urdr::graph::WriteError::Refused(text.into()))
}

fn hex12(text: &str) -> String {
    use sha1::{Digest, Sha1};
    Sha1::digest(text)
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// How a source was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadHow {
    FirstHand,
    Extracted,
    Snippet,
}

impl ReadHow {
    pub fn as_str(self) -> &'static str {
        match self {
            ReadHow::FirstHand => "first-hand",
            ReadHow::Extracted => "extracted",
            ReadHow::Snippet => "snippet",
        }
    }

    pub fn parse(s: &str) -> Option<ReadHow> {
        Some(match s {
            "first-hand" => ReadHow::FirstHand,
            "extracted" => ReadHow::Extracted,
            "snippet" => ReadHow::Snippet,
            _ => return None,
        })
    }
}

/// How far a finding can be trusted, by where it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grade {
    FirstHand,
    Secondhand,
    Vendor,
    SelfReported,
    OurInference,
}

impl Grade {
    pub fn as_str(self) -> &'static str {
        match self {
            Grade::FirstHand => "first-hand",
            Grade::Secondhand => "secondhand",
            Grade::Vendor => "vendor",
            Grade::SelfReported => "self-reported",
            Grade::OurInference => "our-inference",
        }
    }

    pub fn parse(s: &str) -> Option<Grade> {
        Some(match s {
            "first-hand" => Grade::FirstHand,
            "secondhand" => Grade::Secondhand,
            "vendor" => Grade::Vendor,
            "self-reported" => Grade::SelfReported,
            "our-inference" => Grade::OurInference,
            _ => return None,
        })
    }

    /// Whether a decision may rest on a finding of this grade alone.
    pub fn is_weak(self) -> bool {
        matches!(
            self,
            Grade::Vendor | Grade::SelfReported | Grade::OurInference
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourceFields {
    /// The URL, or `path@commit`.
    pub locator: String,
    pub title: Option<String>,
    pub authors: Option<String>,
    pub published: Option<String>,
    /// When it was read (seconds since the epoch); the store's clock when none.
    pub read_at: Option<f64>,
    pub read_how: ReadHow,
    /// The hash of the fetched content, when it was fetched.
    pub content_hash: Option<String>,
    pub licence: Option<String>,
}

/// A source's id: the hash of its locator.
pub fn source_id(locator: &str) -> String {
    format!("source:{}", hex12(locator))
}

/// What `source_add` did.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceAdded {
    pub id: String,
    pub created: bool,
    /// The same locator came again with another content hash: (the hash before, the hash now).
    pub hash_changed: Option<(String, String)>,
}

/// A source recorded; idempotent on the locator. The same locator with another `content_hash` records the new hash and
/// the change (`data.hash_changed`), which the weekly check flags.
pub fn source_add(
    tx: &mut Tx<'_>,
    f: SourceFields,
    caller: &Caller,
) -> Result<SourceAdded, Refused> {
    if f.locator.trim().is_empty() || f.locator.chars().count() > 2000 || f.locator.contains('\n') {
        return Err(bad(
            "a source's locator is one line of 1 to 2000 characters",
        ));
    }
    for (what, t) in [
        ("locator", Some(f.locator.as_str())),
        ("title", f.title.as_deref()),
    ] {
        if let Some(t) = t {
            no_secret(what, t)?;
        }
    }
    let now = tx.at();
    let id = source_id(&f.locator);
    if let Some(e) = entity::by_id(tx.sql(), &id)?.filter(|e| e.retired_tx.is_none()) {
        let before = e.data["content_hash"].as_str().map(str::to_owned);
        let changed = match (&before, &f.content_hash) {
            (Some(a), Some(b)) if a != b => Some((a.clone(), b.clone())),
            _ => None,
        };
        let mut patch = serde_json::Map::new();
        if let Some((a, b)) = &changed {
            patch.insert("content_hash".into(), json!(b));
            patch.insert(
                "hash_changed".into(),
                json!({"from": a, "to": b, "at": now}),
            );
            patch.insert("read_at".into(), json!(f.read_at.unwrap_or(now)));
        } else if before.is_none()
            && let Some(h) = &f.content_hash
        {
            patch.insert("content_hash".into(), json!(h));
        }
        if !patch.is_empty() {
            entity::update(
                tx,
                e.n,
                None,
                Changes {
                    data_patch: Some(Value::Object(patch)),
                    ..Changes::default()
                },
            )?;
        }
        return Ok(SourceAdded {
            id,
            created: false,
            hash_changed: changed,
        });
    }
    validity::create(
        tx,
        EntityNew {
            id: id.clone(),
            kind: "source".into(),
            home: Home::HUB,
            title: Some(f.title.clone().unwrap_or_else(|| f.locator.clone())),
            status: None,
            body: None,
            priority: None,
            assignee: None,
            data: json!({
                "locator": f.locator, "title": f.title, "authors": f.authors, "published": f.published,
                "read_at": f.read_at.unwrap_or(now), "read_how": f.read_how.as_str(),
                "content_hash": f.content_hash, "licence": f.licence, "actor": caller.actor,
            }),
            origin: Origin::Recorded,
            source: None,
        },
        State::Active {
            valid_from: now,
            confirmed_at: None,
        },
    )?;
    Ok(SourceAdded {
        id,
        created: true,
        hash_changed: None,
    })
}

/// A source as the reads answer it.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceRec {
    pub id: String,
    pub locator: String,
    pub title: Option<String>,
    pub read_at: f64,
    pub read_how: ReadHow,
    pub content_hash: Option<String>,
    pub hash_changed: bool,
    pub state: State,
}

pub fn source_of(e: &Ent) -> Result<SourceRec, Refused> {
    let state = validity::of_row(e)?;
    let d = &e.data;
    Ok(SourceRec {
        id: e.id.clone(),
        locator: d["locator"].as_str().unwrap_or("").to_owned(),
        title: d["title"].as_str().map(str::to_owned),
        read_at: d["read_at"].as_f64().unwrap_or(0.0),
        read_how: d["read_how"]
            .as_str()
            .and_then(ReadHow::parse)
            .unwrap_or(ReadHow::Extracted),
        content_hash: d["content_hash"].as_str().map(str::to_owned),
        hash_changed: d["hash_changed"].is_object(),
        state,
    })
}

pub fn source_read(conn: &Connection, id: &str) -> Result<Option<SourceRec>, Refused> {
    match entity::by_id(conn, id)?.filter(|e| e.kind == "source" && e.retired_tx.is_none()) {
        Some(e) => source_of(&e).map(Some),
        None => Ok(None),
    }
}

// ---- research ----

/// One numbered line of a research's sources list: `- S3 <rest>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLine {
    pub n: u32,
    /// The line after `- S3 `, as written.
    pub rest: String,
    /// What the source record is keyed by.
    pub locator: String,
}

/// The locator of a sources line: its first URL, else its first path-like word, else the whole line.
pub fn locator_of(rest: &str) -> String {
    let words = rest.split_whitespace();
    let words: Vec<&str> = words.collect();
    words
        .iter()
        .find(|w| w.starts_with("http://") || w.starts_with("https://"))
        .or_else(|| words.iter().find(|w| w.contains('/') && w.contains('.')))
        .map_or_else(|| rest.trim().to_owned(), |w| (*w).to_owned())
}
/// Whether LOCATOR may name a file (`path@commit`): a path, or one word whose name, before a line, commit or section
/// suffix, has a dot (`notes.md:12`). Not a URL, not a whole line of words (a book), not a `scheme:number` (`isbn:…`).
pub(crate) fn names_a_file(locator: &str) -> bool {
    !locator.contains("://")
        && (locator.contains('/')
            || (!locator.contains(char::is_whitespace)
                && locator
                    .split([':', '@', '#'])
                    .next()
                    .is_some_and(|name| name.contains('.'))))
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResearchFields {
    pub title: String,
    pub question: Option<String>,
    pub method: Option<String>,
    /// The text up to the sources list, as written.
    pub head: String,
    pub sources: Vec<SourceLine>,
    /// The text after the sources list, as written.
    pub tail: String,
    /// The file ends right after the last source line, with no newline (for a byte-stable render).
    pub no_final_newline: bool,
    pub scope: Scope,
    /// Where the mirror is, relative to the org folder (`docs/research/drgnx/<file>.md`), when it has one.
    pub path: Option<String>,
    /// The spec, decision or task this was done for.
    pub for_ids: Vec<String>,
    /// The user's words that asked for it.
    pub asked_words: Option<String>,
    /// How the sources were read (the writer's default for a line it makes a record of).
    pub read_how: ReadHow,
}

/// A research's id: the hash of its scope and title when it is made.
pub fn research_id(scope: &Scope, title: &str) -> String {
    format!(
        "research:{}",
        hex12(&format!("{}\n{title}", scope.as_text()))
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct Research {
    pub id: String,
    pub fields: ResearchFields,
    /// The source id of each line of the list, in order.
    pub source_ids: Vec<String>,
    pub modified: f64,
}

/// A research written (made, or the one of this (scope, title) changed); its sources made records, linked from it.
pub fn research_write(
    tx: &mut Tx<'_>,
    f: ResearchFields,
    caller: &Caller,
) -> Result<(String, bool), Refused> {
    if f.title.trim().is_empty() || f.title.contains('\n') || f.title.chars().count() > 300 {
        return Err(bad(
            "a research has a one-line title of 1 to 300 characters",
        ));
    }
    for (what, t) in [
        ("title", Some(f.title.as_str())),
        ("question", f.question.as_deref()),
        ("method", f.method.as_deref()),
        ("text", Some(f.head.as_str())),
        ("text", Some(f.tail.as_str())),
        ("words", f.asked_words.as_deref()),
    ] {
        if let Some(t) = t {
            no_secret(what, t)?;
        }
    }
    let now = tx.at();
    let mut source_ids = Vec::new();
    for line in &f.sources {
        let added = source_add(
            tx,
            SourceFields {
                locator: line.locator.clone(),
                title: None,
                authors: None,
                published: None,
                read_at: None,
                read_how: if line.rest.contains("snippet") {
                    ReadHow::Snippet
                } else {
                    f.read_how
                },
                content_hash: None,
                licence: None,
            },
            caller,
        )?;
        source_ids.push(added.id);
    }
    let id = research_id(&f.scope, &f.title);
    let sources_json: Vec<Value> = f
        .sources
        .iter()
        .zip(&source_ids)
        .map(|(l, s)| json!({"n": l.n, "rest": l.rest, "locator": l.locator, "source": s}))
        .collect();
    let data = json!({
        "question": f.question, "method": f.method, "tail": f.tail,
        "no_final_newline": f.no_final_newline,
        "scope": f.scope.as_text(), "path": f.path, "for": f.for_ids, "asked_words": f.asked_words,
        "sources": sources_json, "read_how": f.read_how.as_str(), "actor": caller.actor,
        "session": caller.session, "modified": now,
    });
    let existing = entity::by_id(tx.sql(), &id)?.filter(|e| e.retired_tx.is_none());
    let created = existing.is_none();
    let n = match existing {
        Some(e) => {
            entity::update(
                tx,
                e.n,
                None,
                Changes {
                    title: Some(Some(f.title.clone())),
                    body: Some(Some(f.head.clone())),
                    data_patch: Some(data),
                    ..Changes::default()
                },
            )?;
            e.n
        }
        None => {
            // a research has no validity: it is a piece of work, and its findings and sources can go stale
            recorded::create(
                tx,
                Record {
                    id: id.clone(),
                    kind: "research".into(),
                    home: research_home(tx, &f.scope)?,
                    title: Some(f.title.clone()),
                    status: None,
                    body: Some(f.head.clone()),
                    data,
                    origin: Origin::Recorded,
                    source: None,
                },
            )?
            .n
        }
    };
    for sid in &source_ids {
        if let Some(e) = entity::by_id(tx.sql(), sid)? {
            recorded::link(tx, n, "relates", e.n, Origin::Recorded, None)?;
        }
    }
    for target in &f.for_ids {
        if let Some(e) = entity::by_id(tx.sql(), target)?.filter(|e| e.retired_tx.is_none()) {
            recorded::link(tx, n, "relates", e.n, Origin::Recorded, None)?;
        }
    }
    Ok((id, created))
}

/// The project a research's scope names; `org` is for every project.
fn research_home(tx: &Tx<'_>, scope: &Scope) -> Result<Home, Refused> {
    Ok(match scope {
        Scope::Org => Home::HUB,
        Scope::Project(name) => Home::named(tx.sql(), name)?,
    })
}

/// The project of a finding: that of the research it was found in; one found in none is for every project.
fn finding_home(tx: &Tx<'_>, research: Option<&str>) -> Result<Home, Refused> {
    let found = match research {
        Some(id) => entity::by_id(tx.sql(), id)?,
        None => None,
    };
    Ok(found.as_ref().map_or(Home::HUB, Home::like))
}

fn research_of(e: &Ent) -> Result<Research, Refused> {
    let d = &e.data;
    let s = |k: &str| d[k].as_str().map(str::to_owned);
    let corrupt = |why: &str| {
        Refused::Corrupt(Corrupt {
            kind: "research",
            id: e.id.clone(),
            word: e.status.clone().unwrap_or_default(),
            why: why.to_owned(),
        })
    };
    let mut sources = Vec::new();
    let mut source_ids = Vec::new();
    for l in d["sources"].as_array().into_iter().flatten() {
        sources.push(SourceLine {
            n: u32::try_from(
                l["n"]
                    .as_u64()
                    .ok_or_else(|| corrupt("a source line has no `n`"))?,
            )
            .map_err(|_| corrupt("a source number is too large"))?,
            rest: l["rest"].as_str().unwrap_or("").to_owned(),
            locator: l["locator"].as_str().unwrap_or("").to_owned(),
        });
        source_ids.push(l["source"].as_str().unwrap_or("").to_owned());
    }
    Ok(Research {
        id: e.id.clone(),
        fields: ResearchFields {
            title: e.title.clone().ok_or_else(|| corrupt("no title"))?,
            question: s("question"),
            method: s("method"),
            head: e.body.clone().unwrap_or_default(),
            sources,
            tail: s("tail").unwrap_or_default(),
            no_final_newline: d["no_final_newline"].as_bool().unwrap_or(false),
            scope: s("scope")
                .and_then(|t| Scope::parse(&t))
                .ok_or_else(|| corrupt("no `scope`"))?,
            path: s("path"),
            for_ids: d["for"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            asked_words: s("asked_words"),
            read_how: s("read_how")
                .and_then(|t| ReadHow::parse(&t))
                .unwrap_or(ReadHow::Extracted),
        },
        source_ids,
        modified: d["modified"].as_f64().unwrap_or(0.0),
    })
}

pub fn research_read(conn: &Connection, id: &str) -> Result<Option<Research>, Refused> {
    match entity::by_id(conn, id)?.filter(|e| e.kind == "research" && e.retired_tx.is_none()) {
        Some(e) => research_of(&e).map(Some),
        None => Ok(None),
    }
}

/// Every live research, by title.
pub fn research_list(conn: &Connection) -> Result<Vec<Research>, Refused> {
    let mut st = conn.prepare(
        "select id from entity where kind = 'research' and retired_tx is null \
         order by title, id",
    )?;
    let ids: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        match research_read(conn, &id) {
            Ok(r) => out.extend(r),
            Err(e) => tracing::warn!("{e}"),
        }
    }
    Ok(out)
}

// ---- findings ----

/// The evidence of a finding: a source, the place in it, and a short quote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub source: String,
    /// A section, a figure, or `path:line`.
    pub at: Option<String>,
    pub quote: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FindingFields {
    pub claim: String,
    pub grade: Grade,
    pub evidence: Vec<Evidence>,
    /// The research it was found in.
    pub research: Option<String>,
    /// The claim's number in that research (`1.`, `2.`…).
    pub number: Option<u32>,
    pub supports: Vec<String>,
    pub contradicts: Vec<String>,
    /// The specs, decisions, rulings and memories that rest on this finding (`rests_on` links to it).
    pub for_records: Vec<String>,
    /// `extracted` for a claim the adoption took from a file.
    pub read_how: ReadHow,
}

/// A finding's id: the hash of its research and number, or of its claim when it has neither.
pub fn finding_id(research: Option<&str>, number: Option<u32>, claim: &str) -> String {
    match (research, number) {
        (Some(r), Some(n)) => format!("finding:{}", hex12(&format!("{r}\n{n}"))),
        _ => format!(
            "finding:{}",
            hex12(&format!("{}\n{claim}", research.unwrap_or("")))
        ),
    }
}

/// A finding added: a claim that stands alone, its evidence (every source a record), its grade. Adding the same claim
/// again (same research and number, or same claim) changes it in place. Its id.
pub fn finding_add(
    tx: &mut Tx<'_>,
    f: FindingFields,
    caller: &Caller,
    checked: bool,
) -> Result<String, Refused> {
    if checked {
        self_contained(&f.claim).map_err(|e| bad(e.to_string()))?;
    } else if f.claim.trim().is_empty() {
        return Err(bad("a finding has a claim"));
    }
    no_secret("claim", &f.claim)?;
    for ev in &f.evidence {
        if let Some(q) = &ev.quote {
            no_secret("quote", q)?;
        }
    }
    let now = tx.at();
    let id = finding_id(f.research.as_deref(), f.number, &f.claim);
    let evidence: Vec<Value> = f
        .evidence
        .iter()
        .map(|e| json!({"source": e.source, "at": e.at, "quote": e.quote}))
        .collect();
    let data = json!({
        "claim": f.claim, "grade": f.grade.as_str(), "evidence": evidence, "research": f.research,
        "number": f.number, "read_how": f.read_how.as_str(), "actor": caller.actor, "modified": now,
    });
    let n = match entity::by_id(tx.sql(), &id)?.filter(|e| e.retired_tx.is_none()) {
        Some(e) => {
            entity::update(
                tx,
                e.n,
                None,
                Changes {
                    title: Some(Some(title_of(&f.claim))),
                    body: Some(Some(f.claim.clone())),
                    data_patch: Some(data),
                    ..Changes::default()
                },
            )?;
            e.n
        }
        None => {
            validity::create(
                tx,
                EntityNew {
                    id: id.clone(),
                    kind: "finding".into(),
                    home: finding_home(tx, f.research.as_deref())?,
                    title: Some(title_of(&f.claim)),
                    status: None,
                    body: Some(f.claim.clone()),
                    priority: None,
                    assignee: None,
                    data,
                    origin: Origin::Recorded,
                    source: None,
                },
                State::Active {
                    valid_from: now,
                    confirmed_at: None,
                },
            )?
            .n
        }
    };
    for ev in &f.evidence {
        let src = entity::by_id(tx.sql(), &ev.source)?
            .filter(|e| e.kind == "source" && e.retired_tx.is_none())
            .ok_or_else(|| Refused::BadTarget {
                what: "source",
                id: ev.source.clone(),
            })?;
        recorded::link(tx, n, "cites", src.n, Origin::Recorded, None)?;
    }
    if let Some(r) = &f.research {
        let res = entity::by_id(tx.sql(), r)?
            .filter(|e| e.kind == "research" && e.retired_tx.is_none())
            .ok_or_else(|| Refused::BadTarget {
                what: "research",
                id: r.clone(),
            })?;
        recorded::link(tx, n, "found_in", res.n, Origin::Recorded, None)?;
    }
    for (kind, ids) in [("supports", &f.supports), ("contradicts", &f.contradicts)] {
        for other in ids {
            let e = entity::by_id(tx.sql(), other)?
                .filter(|e| e.kind == "finding" && e.retired_tx.is_none())
                .ok_or_else(|| Refused::BadTarget {
                    what: "finding",
                    id: other.clone(),
                })?;
            recorded::link(tx, n, kind, e.n, Origin::Recorded, None)?;
        }
    }
    for rec in &f.for_records {
        let e = entity::by_id(tx.sql(), rec)?
            .filter(|e| {
                e.retired_tx.is_none() && crate::kinds::link_allowed("rests_on", &e.kind, "finding")
            })
            .ok_or_else(|| Refused::BadTarget {
                what: "spec, decision, ruling or memory",
                id: rec.clone(),
            })?;
        recorded::link(tx, e.n, "rests_on", n, Origin::Recorded, None)?;
    }
    Ok(id)
}

fn title_of(claim: &str) -> String {
    claim
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(120)
        .collect()
}

/// A finding as the reads answer it.
#[derive(Clone, Debug, PartialEq)]
pub struct FindingRec {
    pub id: String,
    pub claim: String,
    pub grade: Grade,
    pub evidence: Vec<Evidence>,
    pub research: Option<String>,
    pub number: Option<u32>,
    pub modified: f64,
    pub state: State,
}

impl FindingRec {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "claim": self.claim, "grade": self.grade.as_str(), "state": self.state.word(),
            "research": self.research, "number": self.number, "modified": self.modified,
            "evidence": self.evidence.iter().map(|e| json!({"source": e.source, "at": e.at, "quote": e.quote})).collect::<Vec<_>>(),
        })
    }
}

pub fn finding_of(e: &Ent) -> Result<FindingRec, Refused> {
    let d = &e.data;
    Ok(FindingRec {
        id: e.id.clone(),
        claim: d["claim"].as_str().unwrap_or("").to_owned(),
        grade: d["grade"]
            .as_str()
            .and_then(Grade::parse)
            .unwrap_or(Grade::OurInference),
        evidence: d["evidence"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| Evidence {
                source: v["source"].as_str().unwrap_or("").to_owned(),
                at: v["at"].as_str().map(str::to_owned),
                quote: v["quote"].as_str().map(str::to_owned),
            })
            .collect(),
        research: d["research"].as_str().map(str::to_owned),
        number: d["number"].as_u64().and_then(|n| u32::try_from(n).ok()),
        modified: d["modified"].as_f64().unwrap_or(0.0),
        state: validity::of_row(e)?,
    })
}

pub fn finding_read(conn: &Connection, id: &str) -> Result<Option<FindingRec>, Refused> {
    match entity::by_id(conn, id)?.filter(|e| e.kind == "finding" && e.retired_tx.is_none()) {
        Some(e) => finding_of(&e).map(Some),
        None => Ok(None),
    }
}

/// Every live finding, newest first.
pub fn finding_list(conn: &Connection) -> Result<Vec<FindingRec>, Refused> {
    let mut st = conn.prepare(
        "select id from entity where kind = 'finding' and retired_tx is null order by n desc",
    )?;
    let ids: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        match finding_read(conn, &id) {
            Ok(r) => out.extend(r),
            Err(e) => tracing::warn!("{e}"),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
