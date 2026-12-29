//! The writer of memories and the records beside them (work tracking §5.12): the `memory`, `recap`, `dead_end` and
//! `entity` kinds. This module is their only writer. A memory's validity is [`crate::lifecycle::validity`]'s; its mirror
//! (`kb/memory/<name>.md`) is rendered from it, never written back.
//!
//! - **Identity** is (scope, name). The id is `memory:<12 hex>` of the scope and the name when it is made, and a rename
//!   keeps it.
//! - **Authority:** `rule` (the user's own words, a user correction), `fact` (project and reference memories) and
//!   `observation` (anything captured). A capture writes only observations, and only as candidates.
//! - **Anchors** are the files, symbols and commits a memory describes; the first three are links to `file:`, `symbol:`
//!   and `commit:` entities, and the rest sit in `data.anchors`. They make staleness mechanical (the weekly check).
//! - **A `[[name]]`** in a body is a `relates` link to that memory in the same scope, or in `data.wanted` until the
//!   memory is written.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Value, json};
use urdr::Connection;
use urdr::graph::entity::{self, Changes, Ent, EntityNew, Home, Origin};
use urdr::graph::{Tx, WriteError};

use super::selfcontained::self_contained;
use crate::lifecycle::validity::{self, CandidateWhy, Event, InvalidWhy, State};
use crate::lifecycle::{Reason, Refused};
use crate::recorded::{self, Record};
use crate::scope::Caller;

pub mod anchors;

fn bad(text: impl Into<String>) -> Refused {
    Refused::Store(urdr::graph::WriteError::Refused(text.into()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemType {
    User,
    Feedback,
    Project,
    Reference,
}

impl MemType {
    pub fn as_str(self) -> &'static str {
        match self {
            MemType::User => "user",
            MemType::Feedback => "feedback",
            MemType::Project => "project",
            MemType::Reference => "reference",
        }
    }

    pub fn parse(s: &str) -> Option<MemType> {
        Some(match s {
            "user" => MemType::User,
            "feedback" => MemType::Feedback,
            "project" => MemType::Project,
            "reference" => MemType::Reference,
            _ => return None,
        })
    }
}

/// How much a memory outranks another: a rule outranks a fact, a fact an observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Authority {
    Observation,
    Fact,
    Rule,
}

impl Authority {
    pub fn as_str(self) -> &'static str {
        match self {
            Authority::Rule => "rule",
            Authority::Fact => "fact",
            Authority::Observation => "observation",
        }
    }

    pub fn parse(s: &str) -> Option<Authority> {
        Some(match s {
            "rule" => Authority::Rule,
            "fact" => Authority::Fact,
            "observation" => Authority::Observation,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    Org,
    Project(String),
}

impl Scope {
    pub fn as_text(&self) -> String {
        match self {
            Scope::Org => "org".into(),
            Scope::Project(p) => format!("project:{p}"),
        }
    }

    pub fn parse(s: &str) -> Option<Scope> {
        if s == "org" {
            return Some(Scope::Org);
        }
        s.strip_prefix("project:")
            .filter(|p| !p.is_empty())
            .map(|p| Scope::Project(p.to_owned()))
    }
}

/// Where a memory came from: the session, the actor, and the user's own words.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Source {
    pub session: Option<String>,
    pub actor: String,
    pub words: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// A file, with the hash of its content when the memory was written or confirmed, when that is known.
    File {
        path: String,
        hash: Option<String>,
    },
    Symbol {
        path: String,
        name: String,
        hash: Option<String>,
    },
    Commit(String),
    Flag(String),
    Crate(String),
}

/// TEXT and the hash at its end (`@` and [`ANCHOR_HASH_HEX`] hex digits), when it has one.
fn hashed(text: &str) -> (String, Option<String>) {
    match text.rsplit_once('@') {
        Some((head, hash))
            if !head.is_empty()
                && hash.len() == ANCHOR_HASH_HEX
                && hash.chars().all(|c| c.is_ascii_hexdigit()) =>
        {
            (head.to_owned(), Some(hash.to_owned()))
        }
        _ => (text.to_owned(), None),
    }
}

/// The hex digits of an anchor's hash ([`hex12`]).
pub const ANCHOR_HASH_HEX: usize = 12;

impl Anchor {
    /// The file PATH, with no hash.
    pub fn file(path: impl Into<String>) -> Anchor {
        Anchor::File {
            path: path.into(),
            hash: None,
        }
    }

    pub fn as_text(&self) -> String {
        let at =
            |hash: &Option<String>| hash.as_ref().map_or_else(String::new, |h| format!("@{h}"));
        match self {
            Anchor::File { path, hash } => format!("file:{path}{}", at(hash)),
            Anchor::Symbol { path, name, hash } => format!("symbol:{path}#{name}{}", at(hash)),
            Anchor::Commit(c) => format!("commit:{c}"),
            Anchor::Flag(f) => format!("flag:{f}"),
            Anchor::Crate(c) => format!("crate:{c}"),
        }
    }

    pub fn parse(s: &str) -> Option<Anchor> {
        let (k, v) = s.split_once(':')?;
        if v.is_empty() {
            return None;
        }
        Some(match k {
            "file" => {
                let (path, hash) = hashed(v);
                Anchor::File { path, hash }
            }
            "symbol" => {
                let (path, rest) = v.split_once('#')?;
                let (name, hash) = hashed(rest);
                Anchor::Symbol {
                    path: path.to_owned(),
                    name,
                    hash,
                }
            }
            "commit" => Anchor::Commit(v.to_owned()),
            "flag" => Anchor::Flag(v.to_owned()),
            "crate" => Anchor::Crate(v.to_owned()),
            _ => return None,
        })
    }

    /// The entity this anchor links to (`file:`, `symbol:`, `commit:`); flags and crates have none. The hash is no part
    /// of it: one entity for a file, whatever its content.
    fn entity(&self) -> Option<(&'static str, String)> {
        match self {
            Anchor::File { path, .. } => Some(("file", format!("file:{path}"))),
            Anchor::Symbol { path, name, .. } => Some(("symbol", format!("symbol:{path}#{name}"))),
            Anchor::Commit(_) => Some(("commit", self.as_text())),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemoryFields {
    pub name: String,
    pub mem_type: MemType,
    /// One line, for recall.
    pub description: String,
    pub body: String,
    pub why: Option<String>,
    pub how: Option<String>,
    pub source: Source,
    pub scope: Scope,
    pub authority: Authority,
    pub anchors: Vec<Anchor>,
    pub do_not_recall: bool,
    /// The memories this one is derived from (the weekly check's candidates).
    pub derived_from: Vec<String>,
}

/// A memory as the store holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct Memory {
    pub id: String,
    pub fields: MemoryFields,
    pub state: State,
    /// Names that `[[…]]` pointed at before such a memory was written.
    pub wanted: Vec<String>,
    /// When the record last changed (the store's clock).
    pub modified: f64,
}

impl Memory {
    /// The memory as the tools answer it.
    pub fn to_json(&self) -> Value {
        let f = &self.fields;
        json!({
            "id": self.id, "name": f.name, "type": f.mem_type.as_str(), "description": f.description,
            "body": f.body, "why": f.why, "how": f.how, "scope": f.scope.as_text(),
            "authority": f.authority.as_str(), "state": self.state.word(),
            "anchors": f.anchors.iter().map(Anchor::as_text).collect::<Vec<_>>(),
            "do_not_recall": f.do_not_recall, "wanted": self.wanted,
            "source": {"session": f.source.session, "actor": f.source.actor, "words": f.source.words},
            "derived_from": f.derived_from,
        })
    }
}

/// A memory's id: the hash of its scope and name when it is made.
pub fn memory_id(scope: &Scope, name: &str) -> String {
    format!("memory:{}", hex12(&format!("{}\n{name}", scope.as_text())))
}

/// 12 hex digits of TEXT's hash: the tail of a record's id.
pub fn hex12(text: &str) -> String {
    use sha1::{Digest, Sha1};
    Sha1::digest(text)
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A memory name: lower case letters, digits, `-`, `_` and `.`, 1 to 100 bytes, starting with a letter or a digit.
fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
}

/// Refuse a text that looks like a secret (`what` names the field).
pub(crate) fn no_secret(what: &str, text: &str) -> Result<(), Refused> {
    if let Some(kind) = runstav::secrets::looks_like_secret(text) {
        return Err(bad(format!(
            "the {what} looks like a secret ({kind}); do not store credentials"
        )));
    }
    Ok(())
}

/// The `[[name]]`s of TEXT, once each, in order.
pub fn wikilinks(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("[[") {
        let after = &rest[i + 2..];
        let Some(j) = after.find("]]") else {
            break;
        };
        let name = &after[..j];
        if !name.is_empty() && !name.contains(['\n', '[']) && !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
        rest = &after[j + 2..];
    }
    out
}

/// The files and commits TEXT names in backticks: a token with a `/` and an extension is a file, 7 to 40 hex digits
/// with a letter and a digit is a commit. The anchors a memory gets when its writer names none.
pub fn anchors_from_text(text: &str) -> Vec<Anchor> {
    let mut out: Vec<Anchor> = Vec::new();
    for (i, part) in text.split('`').enumerate() {
        if i % 2 == 0 || part.contains(char::is_whitespace) || part.is_empty() {
            continue;
        }
        let tok = part.trim_end_matches([',', '.', ';']);
        let a = if tok.contains('/')
            && !tok.contains("://")
            && !tok.starts_with('-')
            && tok.rsplit('/').next().is_some_and(|f| f.contains('.'))
        {
            Anchor::file(tok.trim_start_matches("./"))
        } else if (7..=40).contains(&tok.len())
            && tok.chars().all(|c| c.is_ascii_hexdigit())
            && tok.chars().any(|c| c.is_ascii_digit())
            && tok.chars().any(|c| c.is_ascii_alphabetic())
        {
            Anchor::Commit(tok.to_owned())
        } else {
            continue;
        };
        if !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

/// The `data` of a memory's entity, as a write makes it (its body is the entity's body).  `wanted` and `modified`
/// change later by themselves.
#[derive(Serialize)]
pub struct MemoryData {
    pub name: String,
    #[serde(rename = "type")]
    pub mem_type: String,
    pub description: String,
    pub why: Option<String>,
    pub how: Option<String>,
    pub source: Source,
    pub scope: String,
    pub authority: String,
    pub anchors: Vec<String>,
    pub do_not_recall: bool,
    pub derived_from: Vec<String>,
    pub wanted: Vec<String>,
}

fn data_of(f: &MemoryFields, wanted: &[String]) -> Value {
    let data = MemoryData {
        name: f.name.clone(),
        mem_type: f.mem_type.as_str().to_owned(),
        description: f.description.clone(),
        why: f.why.clone(),
        how: f.how.clone(),
        source: f.source.clone(),
        scope: f.scope.as_text(),
        authority: f.authority.as_str().to_owned(),
        anchors: f.anchors.iter().map(Anchor::as_text).collect(),
        do_not_recall: f.do_not_recall,
        derived_from: f.derived_from.clone(),
        wanted: wanted.to_vec(),
    };
    serde_json::to_value(data).expect("strings, booleans and lists")
}

/// E as a memory; [`Refused::Corrupt`] when its state cannot be read.
pub fn of(e: &Ent) -> Result<Memory, Refused> {
    let state = validity::of_row(e)?;
    let d = &e.data;
    let s = |k: &str| d[k].as_str().map(str::to_owned);
    let list = |k: &str| -> Vec<String> {
        d[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let corrupt = |why: &str| {
        Refused::Corrupt(crate::lifecycle::Corrupt {
            kind: "memory",
            id: e.id.clone(),
            word: e.status.clone().unwrap_or_default(),
            why: why.to_owned(),
        })
    };
    let fields = MemoryFields {
        name: s("name").ok_or_else(|| corrupt("no `name`"))?,
        mem_type: s("type")
            .and_then(|t| MemType::parse(&t))
            .ok_or_else(|| corrupt("no `type`"))?,
        description: s("description").unwrap_or_default(),
        body: e.body.clone().unwrap_or_default(),
        why: s("why"),
        how: s("how"),
        source: Source {
            session: d["source"]["session"].as_str().map(str::to_owned),
            actor: d["source"]["actor"].as_str().unwrap_or("").to_owned(),
            words: d["source"]["words"].as_str().map(str::to_owned),
        },
        scope: s("scope")
            .and_then(|t| Scope::parse(&t))
            .ok_or_else(|| corrupt("no `scope`"))?,
        authority: s("authority")
            .and_then(|t| Authority::parse(&t))
            .ok_or_else(|| corrupt("no `authority`"))?,
        anchors: list("anchors")
            .iter()
            .filter_map(|a| Anchor::parse(a))
            .collect(),
        do_not_recall: d["do_not_recall"].as_bool().unwrap_or(false),
        derived_from: list("derived_from"),
    };
    Ok(Memory {
        id: e.id.clone(),
        fields,
        state,
        wanted: list("wanted"),
        modified: modified_of(e),
    })
}

fn modified_of(e: &Ent) -> f64 {
    e.data["modified"].as_f64().unwrap_or(0.0)
}

/// The live memory ID.
pub fn read(conn: &Connection, id: &str) -> Result<Option<Memory>, Refused> {
    match entity::by_id(conn, id)?.filter(|e| e.kind == "memory" && e.retired_tx.is_none()) {
        Some(e) => of(&e).map(Some),
        None => Ok(None),
    }
}

/// The live memory named NAME in SCOPE.
pub fn find(conn: &Connection, scope: &Scope, name: &str) -> Result<Option<Memory>, Refused> {
    let id: Option<String> = conn
        .query_row(
            "select id from entity where kind = 'memory' and retired_tx is null \
             and json_extract(data, '$.name') = ?1 and json_extract(data, '$.scope') = ?2",
            (name, scope.as_text()),
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            urdr::SqliteError::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    match id {
        Some(id) => read(conn, &id),
        None => Ok(None),
    }
}

/// How alike two memories are: the share of the words of their names and descriptions that both have (0 to 1).
fn likeness(a: &MemoryFields, b: &MemoryFields) -> f64 {
    let words = |f: &MemoryFields| -> BTreeSet<String> {
        format!("{} {}", f.name.replace(['-', '_', '.'], " "), f.description)
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 3)
            .map(str::to_owned)
            .collect()
    };
    let (x, y) = (words(a), words(b));
    let both = x.intersection(&y).count() as f64;
    let any = x.union(&y).count() as f64;
    if any == 0.0 { 0.0 } else { both / any }
}

/// The active memory of F's scope that F is most likely a second copy of: another name, and at least [`NEAR`] of the
/// words of the name and the description the same. A memory is one fact: the writer updates that one instead.
pub fn near(conn: &Connection, f: &MemoryFields) -> Result<Option<Memory>, Refused> {
    let mut best: Option<(f64, Memory)> = None;
    for m in list(conn, Some(&f.scope), Some("active"))? {
        if m.fields.name == f.name {
            continue;
        }
        let s = likeness(&m.fields, f);
        if s >= NEAR && best.as_ref().is_none_or(|(b, _)| s > *b) {
            best = Some((s, m));
        }
    }
    Ok(best.map(|(_, m)| m))
}

/// The likeness (see [`near`]) from which a new memory is held for the user's or the agent's second look.
pub const NEAR: f64 = 0.6;

/// Every live memory, by name; of SCOPE when it is given, in STATE (its word) when it is given. A row whose state
/// cannot be read is left out and logged by name.
pub fn list(
    conn: &Connection,
    scope: Option<&Scope>,
    state: Option<&str>,
) -> Result<Vec<Memory>, Refused> {
    let mut st = conn.prepare(
        "select id from entity where kind = 'memory' and retired_tx is null \
         order by json_extract(data, '$.name'), id",
    )?;
    let ids: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        match read(conn, &id) {
            Ok(Some(m)) => {
                if scope.is_none_or(|s| *s == m.fields.scope) && state.is_none_or(|w| m.state.is(w))
                {
                    out.push(m);
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("{e}"),
        }
    }
    Ok(out)
}

/// What a write did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    pub id: String,
    pub created: bool,
}

/// The checks every explicit write passes: names, secrets, the self-contained rule, and the authority guards.
fn check(f: &MemoryFields, candidate: bool) -> Result<(), Refused> {
    if !name_ok(&f.name) {
        return Err(bad(format!(
            "a memory's name is lower case letters, digits, `-`, `_` and `.` (at most 100), not {:?}",
            f.name
        )));
    }
    if f.description.trim().is_empty()
        || f.description.contains('\n')
        || f.description.chars().count() > 1000
    {
        return Err(bad(
            "a memory's description is one line of 1 to 1000 characters",
        ));
    }
    for (what, t) in [
        ("name", Some(f.name.as_str())),
        ("description", Some(f.description.as_str())),
        ("body", Some(f.body.as_str())),
        ("why", f.why.as_deref()),
        ("how", f.how.as_deref()),
        ("words", f.source.words.as_deref()),
    ] {
        if let Some(t) = t {
            no_secret(what, t)?;
        }
    }
    self_contained(&f.body).map_err(|e| bad(e.to_string()))?;
    check_authority(f, candidate)
}

fn check_authority(f: &MemoryFields, candidate: bool) -> Result<(), Refused> {
    if candidate && f.authority != Authority::Observation {
        return Err(bad(
            "a captured memory is an observation: only the user's words or a confirmed write make a rule or a fact",
        ));
    }
    if f.authority == Authority::Rule
        && f.source
            .words
            .as_deref()
            .is_none_or(|w| w.trim().is_empty())
    {
        return Err(bad(
            "a rule needs the user's own words (`source.words`): a rule is what the user said",
        ));
    }
    Ok(())
}

/// A memory written by CALLER: a new one, or the one of this (scope, name) changed (`candidate`: only proposed, with
/// that reason; a candidate is never recalled until it is confirmed). The write is refused when the text leans on
/// outside context, holds a secret, or asks for an authority the writer may not give. A forgotten or replaced memory
/// is not written over: it keeps its history, so write the new one under a new name.
pub fn write(
    tx: &mut Tx<'_>,
    f: MemoryFields,
    candidate: Option<CandidateWhy>,
    caller: &Caller,
) -> Result<Written, Refused> {
    check(&f, candidate.is_some())?;
    put(tx, f, candidate, caller)
}

/// The memory ID is as old as its file says: confirmed and modified AT, not when the hub wrote it.
pub fn dated(tx: &mut Tx<'_>, id: &str, caller: &Caller, at: f64) -> Result<(), Refused> {
    validity::transition(tx, id, Event::Confirm, caller, at)?;
    let e = live_row(tx, id)?;
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            data_patch: Some(json!({ "modified": at })),
            ..Changes::default()
        },
    )?;
    Ok(())
}

/// A memory the adoption of a file made: the same record, without the self-contained rule (a file that was written
/// before the rule stays as it was). The only caller is the records' adoption.
pub fn adopt(
    tx: &mut Tx<'_>,
    f: MemoryFields,
    caller: &Caller,
    confirmed_at: Option<f64>,
) -> Result<Written, Refused> {
    if !name_ok(&f.name) {
        return Err(bad(format!("{:?} is not a memory name", f.name)));
    }
    check_authority(&f, false)?;
    // a second adoption of the same text changes nothing (the import is run again at the switch)
    if let Some(cur) = find(tx.sql(), &f.scope, &f.name)?
        && cur.fields.description == f.description
        && cur.fields.body == f.body
        && cur.fields.mem_type == f.mem_type
        && cur.state.is_active()
    {
        return Ok(Written {
            id: cur.id,
            created: false,
        });
    }
    let w = put(tx, f, None, caller)?;
    if let Some(at) = confirmed_at {
        dated(tx, &w.id, caller, at)?;
    }
    Ok(w)
}

fn put(
    tx: &mut Tx<'_>,
    mut f: MemoryFields,
    candidate: Option<CandidateWhy>,
    caller: &Caller,
) -> Result<Written, Refused> {
    let now = tx.at();
    if f.source.actor.is_empty() {
        f.source.actor = caller.actor.clone();
    }
    if f.source.session.is_none() {
        f.source.session = caller.session.clone();
    }
    if f.anchors.is_empty() {
        f.anchors = anchors_from_text(&f.body);
    }
    // a write says what is true of the files now: the next look pins their content
    for a in &mut f.anchors {
        anchors::clear(a);
    }
    let existing = find(tx.sql(), &f.scope, &f.name)?;
    let (id, created) = match existing {
        Some(cur) => {
            match (&cur.state, &candidate) {
                (State::Invalid { .. } | State::Superseded { .. }, _) => {
                    let why = match &cur.state {
                        State::Invalid { reason, .. } => format!(" ({})", invalid_text(reason)),
                        _ => String::new(),
                    };
                    return Err(bad(format!(
                        "memory {} is {}: it keeps its history; write the new one under another name{why}",
                        f.name,
                        cur.state.word()
                    )));
                }
                (State::Active { .. } | State::Stale { .. }, Some(_)) => {
                    return Err(bad(format!(
                        "memory {} is active: a captured candidate does not change it",
                        f.name
                    )));
                }
                _ => {}
            }
            if cur.fields.authority == Authority::Rule && !crate::lifecycle::user_or_hub(caller) {
                return Err(Refused::UserOnly {
                    event: "rewrite a rule",
                });
            }
            f.source.words = f.source.words.or(cur.fields.source.words.clone());
            let e = live_row(tx, &cur.id)?;
            let data = data_of(&f, &cur.wanted);
            entity::update(
                tx,
                e.n,
                None,
                Changes {
                    title: Some(Some(title_of(&f.name, &f.description))),
                    body: Some(Some(f.body.clone())),
                    data_patch: Some(with_modified(data, now)),
                    ..Changes::default()
                },
            )?;
            // a candidate that was written again as a plain write is confirmed by the writer
            if candidate.is_none()
                && matches!(cur.state, State::Candidate { .. } | State::Stale { .. })
            {
                validity::transition(tx, &cur.id, Event::Confirm, caller, now)?;
            } else if let (Some(why), State::Candidate { .. }) = (candidate, &cur.state) {
                validity::transition(tx, &cur.id, Event::Propose(why), caller, now)?;
            }
            (cur.id, false)
        }
        None => {
            let id = memory_id(&f.scope, &f.name);
            // `find` does not give a deleted memory: say why its name is taken
            if entity::by_id(tx.sql(), &id)?.is_some_and(|e| e.retired_tx.is_some()) {
                return Err(bad(format!(
                    "memory {} was deleted: it keeps its history; write the new one under another name",
                    f.name
                )));
            }
            let state = match candidate {
                Some(why) => State::Candidate {
                    proposed_by: caller.actor.clone(),
                    why,
                },
                None => State::Active {
                    valid_from: now,
                    confirmed_at: None,
                },
            };
            validity::create(
                tx,
                EntityNew {
                    id: id.clone(),
                    kind: "memory".into(),
                    home: scope_home(tx, &f.scope)?,
                    title: Some(title_of(&f.name, &f.description)),
                    status: None,
                    body: Some(f.body.clone()),
                    priority: None,
                    assignee: None,
                    data: with_modified(data_of(&f, &[]), now),
                    origin: Origin::Recorded,
                    source: None,
                },
                state,
            )?;
            (id, true)
        }
    };
    relink(tx, &id, &f)?;
    if created {
        resolve_wanted(tx, &id, &f)?;
    }
    Ok(Written { id, created })
}

/// The title of a memory's entity: its name and its description. It is derived text for the search; a person sees
/// `name`. The entity embedder makes the memory's vector from the
/// title and the body, so the meaning route (`stjorn::recall`) finds a memory by what its description says too.
pub fn title_of(name: &str, description: &str) -> String {
    if description.trim().is_empty() {
        name.to_owned()
    } else {
        format!("{name}. {}", description.trim())
    }
}

/// Give each memory the title its name and description make ([`title_of`]): a row from before the title held the
/// description is not found by its words. The schema step's pass calls it ([`crate::backfill`]).
pub(crate) fn retitle(tx: &mut Tx<'_>) -> Result<(), WriteError> {
    let rows: Vec<(i64, Option<String>, String, String)> = tx
        .sql()
        .prepare(
            "select n, title, coalesce(json_extract(data, '$.name'), ''), \
             coalesce(json_extract(data, '$.description'), '') from entity where kind = 'memory' order by n",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (n, title, name, description) in rows {
        let made = title_of(&name, &description);
        if !name.is_empty() && title.as_deref() != Some(made.as_str()) {
            entity::update(
                tx,
                n,
                None,
                Changes {
                    title: Some(Some(made)),
                    ..Changes::default()
                },
            )?;
        }
    }
    Ok(())
}

fn with_modified(mut data: Value, now: f64) -> Value {
    if let Value::Object(m) = &mut data {
        m.insert("modified".into(), json!(now));
    }
    data
}

fn live_row(tx: &Tx<'_>, id: &str) -> Result<Ent, Refused> {
    entity::by_id(tx.sql(), id)?
        .filter(|e| e.retired_tx.is_none())
        .ok_or_else(|| Refused::Missing {
            kind: "memory",
            id: id.to_owned(),
        })
}

/// The project a memory's scope names; `org` is for every project.
fn scope_home(tx: &Tx<'_>, scope: &Scope) -> Result<Home, Refused> {
    Ok(match scope {
        Scope::Org => Home::HUB,
        Scope::Project(name) => Home::named(tx.sql(), name)?,
    })
}

/// The record at the far end of a memory's link, made when there is none: in HOME, the memory's.
fn ensure_end(tx: &mut Tx<'_>, home: Home, kind: &str, id: &str) -> Result<i64, Refused> {
    Ok(recorded::ensure(
        tx,
        Record {
            id: id.to_owned(),
            kind: kind.to_owned(),
            home,
            title: id.split_once(':').map(|(_, t)| t.to_owned()),
            status: None,
            body: None,
            data: json!({}),
            origin: Origin::Recorded,
            source: None,
        },
    )?)
}

/// The links of memory ID (its anchors, `[[names]]`, `derived_from`, entities it mentions) made again from F: the old
/// ones end, so the links are exactly what the text and fields say now.
fn relink(tx: &mut Tx<'_>, id: &str, f: &MemoryFields) -> Result<(), Refused> {
    let n = live_row(tx, id)?.n;
    for kind in ["anchors", "relates", "derived_from", "mentions"] {
        let dsts: Vec<i64> = {
            let mut st = tx
                .sql()
                .prepare("select dst from link where src = ?1 and kind = ?2 and tx_to = ?3")?;
            st.query_map((n, kind, urdr::graph::schema::SENTINEL), |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        for d in dsts {
            urdr::graph::link::retire(tx, n, kind, d)?;
        }
    }
    for a in &f.anchors {
        if let Some((kind, aid)) = a.entity() {
            let dst = ensure_end(tx, scope_home(tx, &f.scope)?, kind, &aid)?;
            recorded::link(tx, n, "anchors", dst, Origin::Recorded, None)?;
        }
    }
    let mut wanted: Vec<String> = Vec::new();
    for name in wikilinks(&f.body) {
        match find(tx.sql(), &f.scope, &name)?.or(find(tx.sql(), &Scope::Org, &name)?) {
            Some(other) if other.id != id => {
                let dst = live_row(tx, &other.id)?.n;
                recorded::link(tx, n, "relates", dst, Origin::Recorded, None)?;
            }
            Some(_) => {}
            None => wanted.push(name),
        }
    }
    for src in &f.derived_from {
        if let Some(e) = entity::by_id(tx.sql(), src)?.filter(|e| e.retired_tx.is_none())
            && matches!(e.kind.as_str(), "memory" | "finding")
        {
            recorded::link(tx, n, "derived_from", e.n, Origin::Recorded, None)?;
        }
    }
    let text = format!("{} {} {}", f.name, f.description, f.body).to_lowercase();
    for ent in entities(tx.sql())? {
        let hit = ent.names().iter().any(|a| mentions(&text, a));
        if hit {
            let dst = live_row(tx, &ent.id)?.n;
            recorded::link(tx, n, "mentions", dst, Origin::Recorded, None)?;
        }
    }
    entity::update(
        tx,
        n,
        None,
        Changes {
            data_patch: Some(json!({ "wanted": wanted })),
            ..Changes::default()
        },
    )?;
    Ok(())
}

/// Whether the lower-case TEXT names ALIAS as a word (3 characters at least).
fn mentions(text: &str, alias: &str) -> bool {
    let a = alias.to_lowercase();
    if a.chars().count() < 3 {
        return false;
    }
    text.match_indices(&a).any(|(i, m)| {
        let before = text[..i].chars().next_back();
        let after = text[i + m.len()..].chars().next();
        let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        edge(before) && edge(after)
    })
}

/// The memory ID is new: every memory that waited for its name now links to it.
fn resolve_wanted(tx: &mut Tx<'_>, id: &str, f: &MemoryFields) -> Result<(), Refused> {
    let dst = live_row(tx, id)?.n;
    let waiting: Vec<(i64, String)> = {
        let mut st = tx.sql().prepare(
            "select n, id from entity where kind = 'memory' and retired_tx is null and id != ?1 \
             and exists (select 1 from json_each(entity.data, '$.wanted') where value = ?2) \
             and (json_extract(entity.data, '$.scope') = ?3 or ?3 = 'org')",
        )?;
        st.query_map((id, &f.name, f.scope.as_text()), |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<_, _>>()?
    };
    for (n, other) in waiting {
        recorded::link(tx, n, "relates", dst, Origin::Recorded, None)?;
        let e = live_row(tx, &other)?;
        let left: Vec<Value> = e.data["wanted"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w.as_str() != Some(f.name.as_str()))
            .cloned()
            .collect();
        entity::update(
            tx,
            n,
            None,
            Changes {
                data_patch: Some(json!({ "wanted": left })),
                ..Changes::default()
            },
        )?;
    }
    Ok(())
}

/// Memory ID forgotten by CALLER, for REASON. It keeps its body and history; recall skips it. A rule is the user's to
/// forget.
pub fn forget(tx: &mut Tx<'_>, id: &str, reason: &str, caller: &Caller) -> Result<State, Refused> {
    let why = Reason::new(reason)?;
    let now = tx.at();
    validity::transition(tx, id, Event::Forget(why), caller, now)
}

/// Memory ID confirmed: a candidate becomes active, an active memory gets `confirmed_at`.
pub fn confirm(tx: &mut Tx<'_>, id: &str, caller: &Caller) -> Result<State, Refused> {
    let now = tx.at();
    let state = validity::transition(tx, id, Event::Confirm, caller, now)?;
    anchors::unpin(tx, id)?;
    Ok(state)
}

/// A candidate dropped with a reason.
pub fn drop_candidate(
    tx: &mut Tx<'_>,
    id: &str,
    reason: &str,
    caller: &Caller,
) -> Result<State, Refused> {
    let why = Reason::new(reason)?;
    let now = tx.at();
    validity::transition(tx, id, Event::Drop(why), caller, now)
}

/// Memory ID called NEW_NAME from now on: its id stays, and every `[[old]]` in other memories of its scope reads
/// `[[new]]` (their bodies are changed in this tx).
pub fn rename(
    tx: &mut Tx<'_>,
    id: &str,
    new_name: &str,
    caller: &Caller,
) -> Result<Memory, Refused> {
    let cur = read(tx.sql(), id)?.ok_or_else(|| Refused::Missing {
        kind: "memory",
        id: id.to_owned(),
    })?;
    if !name_ok(new_name) {
        return Err(bad(format!("{new_name:?} is not a memory name")));
    }
    if cur.fields.authority == Authority::Rule && !crate::lifecycle::user_or_hub(caller) {
        return Err(Refused::UserOnly {
            event: "rename a rule",
        });
    }
    if find(tx.sql(), &cur.fields.scope, new_name)?.is_some() {
        return Err(bad(format!(
            "a memory named {new_name} is already in {}",
            cur.fields.scope.as_text()
        )));
    }
    let old = cur.fields.name.clone();
    let e = live_row(tx, id)?;
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            title: Some(Some(title_of(new_name, &cur.fields.description))),
            data_patch: Some(json!({ "name": new_name })),
            ..Changes::default()
        },
    )?;
    let others: Vec<Memory> = list(tx.sql(), None, None)?
        .into_iter()
        .filter(|m| m.id != id && m.body_names(&old))
        .collect();
    for m in others {
        let body = m
            .fields
            .body
            .replace(&format!("[[{old}]]"), &format!("[[{new_name}]]"));
        let oe = live_row(tx, &m.id)?;
        entity::update(
            tx,
            oe.n,
            None,
            Changes {
                body: Some(Some(body)),
                ..Changes::default()
            },
        )?;
    }
    read(tx.sql(), id)?.ok_or_else(|| Refused::Missing {
        kind: "memory",
        id: id.to_owned(),
    })
}

impl Memory {
    fn body_names(&self, name: &str) -> bool {
        self.fields.body.contains(&format!("[[{name}]]"))
    }
}

// ---- entity records: a crate, service, tool or machine, with aliases ----

/// An entity record.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityRec {
    pub id: String,
    pub name: String,
    pub aliases: Vec<String>,
    /// Attribute lines (`runs checks on the desktop`).
    pub attributes: Vec<String>,
}

impl EntityRec {
    /// The name and every alias.
    pub fn names(&self) -> Vec<&str> {
        std::iter::once(self.name.as_str())
            .chain(self.aliases.iter().map(String::as_str))
            .collect()
    }

    pub fn to_json(&self) -> Value {
        json!({"id": self.id, "name": self.name, "aliases": self.aliases, "attributes": self.attributes})
    }
}

/// An entity's id: the hash of its name.
pub fn entity_id(name: &str) -> String {
    format!("entity:{}", hex12(name))
}

/// The entity NAME made, or changed (aliases and attributes replace the old ones).
pub fn entity_write(
    tx: &mut Tx<'_>,
    name: &str,
    aliases: Vec<String>,
    attributes: Vec<String>,
    caller: &Caller,
) -> Result<EntityRec, Refused> {
    if name.trim().is_empty() || name.chars().count() > 100 || name.contains('\n') {
        return Err(bad("an entity's name is one line of 1 to 100 characters"));
    }
    for t in std::iter::once(name)
        .chain(aliases.iter().map(String::as_str))
        .chain(attributes.iter().map(String::as_str))
    {
        no_secret("entity text", t)?;
    }
    let id = entity_id(name);
    let now = tx.at();
    let data = json!({"name": name, "aliases": aliases, "attributes": attributes, "modified": now});
    match entity::by_id(tx.sql(), &id)?.filter(|e| e.retired_tx.is_none()) {
        Some(e) => {
            entity::update(
                tx,
                e.n,
                None,
                Changes {
                    data_patch: Some(data),
                    ..Changes::default()
                },
            )?;
        }
        None => {
            let mut d = data;
            if let Value::Object(m) = &mut d {
                m.insert("source".into(), json!({"actor": caller.actor}));
            }
            validity::create(
                tx,
                EntityNew {
                    id: id.clone(),
                    kind: "entity".into(),
                    home: Home::HUB,
                    title: Some(name.to_owned()),
                    status: None,
                    body: None,
                    priority: None,
                    assignee: None,
                    data: d,
                    origin: Origin::Recorded,
                    source: None,
                },
                State::Active {
                    valid_from: now,
                    confirmed_at: Some(now),
                },
            )?;
        }
    }
    entity_read(tx.sql(), &id)?.ok_or(Refused::Missing { kind: "entity", id })
}

fn entity_of(e: &Ent) -> EntityRec {
    let list = |k: &str| -> Vec<String> {
        e.data[k]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    EntityRec {
        id: e.id.clone(),
        name: e.data["name"].as_str().unwrap_or("").to_owned(),
        aliases: list("aliases"),
        attributes: list("attributes"),
    }
}

pub fn entity_read(conn: &Connection, id: &str) -> Result<Option<EntityRec>, Refused> {
    Ok(entity::by_id(conn, id)?
        .filter(|e| e.kind == "entity" && e.retired_tx.is_none())
        .map(|e| entity_of(&e)))
}

/// Every live entity record, by name.
pub fn entities(conn: &Connection) -> Result<Vec<EntityRec>, Refused> {
    let mut st = conn.prepare(
        "select id from entity where kind = 'entity' and retired_tx is null and status = 'active' order by id",
    )?;
    let ids: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for id in ids {
        out.extend(entity_read(conn, &id)?);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

// ---- recaps and dead ends (§5.12, the compaction paper) ----

/// A session's summary of the segment of its transcript since the last recap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recap {
    pub task: String,
    pub objective: String,
    pub verified: Vec<String>,
    pub assumptions: Vec<String>,
    pub changes: Vec<String>,
    pub verification: Vec<String>,
    pub dead_ends: Vec<String>,
    pub remaining: Vec<String>,
    /// The recap it follows (the task's latest).
    pub after: Option<String>,
    /// The transcript entries it covers: first and last.
    pub segment: (u64, u64),
}

/// The latest recap of TASK: its id and the end of its segment.
pub fn latest_recap(conn: &Connection, task: &str) -> Result<Option<(String, u64)>, Refused> {
    let row: Option<(String, i64)> = conn
        .query_row(
            "select e.id, coalesce(json_extract(e.data, '$.segment[1]'), 0) from entity e \
             where e.kind = 'recap' and e.retired_tx is null and json_extract(e.data, '$.task') = ?1 \
             order by e.n desc limit 1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map(Some)
        .or_else(|e| match e {
            urdr::SqliteError::QueryReturnedNoRows => Ok(None),
            e => Err(e),
        })?;
    Ok(row.map(|(id, end)| (id, u64::try_from(end).unwrap_or(0))))
}

fn live_task(tx: &Tx<'_>, id: &str) -> Result<Ent, Refused> {
    entity::by_id(tx.sql(), id)?
        .filter(|e| e.kind == "task" && e.retired_tx.is_none())
        .ok_or_else(|| Refused::BadTarget {
            what: "task",
            id: id.to_owned(),
        })
}

/// A recap written: refused when its `after` is not the task's latest recap, or its segment starts before that
/// recap's end (a new recap is built from the new segment and the last recap, never from a chain of recaps). Each
/// `dead_ends` line becomes a `dead_end` record of the task. The recap's id.
pub fn recap_write(tx: &mut Tx<'_>, r: Recap, caller: &Caller) -> Result<String, Refused> {
    let task = live_task(tx, &r.task)?;
    let latest = latest_recap(tx.sql(), &r.task)?;
    match (&latest, &r.after) {
        (None, None) => {}
        (Some((id, end)), Some(after)) if after == id => {
            if r.segment.0 <= *end {
                return Err(bad(format!(
                    "the segment starts at {} but the latest recap ends at {end}: a recap covers only what is new",
                    r.segment.0
                )));
            }
        }
        (Some((id, _)), _) => {
            return Err(bad(format!(
                "a new recap follows the task's latest recap ({id}); `after` says {:?}",
                r.after
            )));
        }
        (None, Some(a)) => {
            return Err(bad(format!(
                "the task has no recap, so `after` ({a}) is wrong"
            )));
        }
    }
    if r.segment.0 > r.segment.1 {
        return Err(bad("a segment's first entry is not after its last"));
    }
    if r.objective.trim().is_empty() {
        return Err(bad("a recap has an objective"));
    }
    for t in std::iter::once(&r.objective)
        .chain(&r.verified)
        .chain(&r.assumptions)
        .chain(&r.changes)
        .chain(&r.verification)
        .chain(&r.dead_ends)
        .chain(&r.remaining)
    {
        no_secret("recap", t)?;
    }
    let now = tx.at();
    let id = format!(
        "recap:{}",
        hex12(&format!("{}\n{now}\n{}", r.task, r.segment.1))
    );
    let ent = recorded::create(
        tx,
        Record {
            id: id.clone(),
            kind: "recap".into(),
            home: Home::like(&task),
            title: Some(format!("recap of {}", r.task)),
            status: Some("recorded".into()),
            body: Some(r.objective.clone()),
            data: json!({
                "task": r.task, "objective": r.objective, "verified": r.verified,
                "assumptions": r.assumptions, "changes": r.changes, "verification": r.verification,
                "dead_ends": r.dead_ends, "remaining": r.remaining, "after": r.after,
                "segment": [r.segment.0, r.segment.1], "actor": caller.actor, "session": caller.session,
            }),
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    recorded::link(tx, ent.n, "recap_of", task.n, Origin::Recorded, None)?;
    for line in &r.dead_ends {
        dead_end_add(tx, &r.task, line, &[], caller)?;
    }
    Ok(id)
}

/// A dead end of TASK: an approach tried and rejected (WHY the text, EVIDENCE ids of runs or findings). Its id.
pub fn dead_end_add(
    tx: &mut Tx<'_>,
    task: &str,
    text: &str,
    evidence: &[String],
    caller: &Caller,
) -> Result<String, Refused> {
    let task_row = live_task(tx, task)?;
    no_secret("dead end", text)?;
    if text.trim().is_empty() {
        return Err(bad("a dead end says what was tried and why it failed"));
    }
    let now = tx.at();
    let id = format!("dead_end:{}", hex12(&format!("{task}\n{text}")));
    if entity::by_id(tx.sql(), &id)?.is_some() {
        return Ok(id);
    }
    let ent = recorded::create(
        tx,
        Record {
            id: id.clone(),
            kind: "dead_end".into(),
            home: Home::like(&task_row),
            title: Some(
                text.lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(120)
                    .collect(),
            ),
            status: Some("recorded".into()),
            body: Some(text.to_owned()),
            data: json!({"task": task, "evidence": evidence, "actor": caller.actor, "at": now}),
            origin: Origin::Recorded,
            source: None,
        },
    )?;
    recorded::link(tx, ent.n, "dead_end_of", task_row.n, Origin::Recorded, None)?;
    for ev in evidence {
        if let Some(e) = entity::by_id(tx.sql(), ev)?.filter(|e| e.retired_tx.is_none()) {
            recorded::link(tx, ent.n, "relates", e.n, Origin::Recorded, None)?;
        }
    }
    Ok(id)
}

/// The dead ends of TASK, oldest first: (id, text).
pub fn dead_ends(conn: &Connection, task: &str) -> Result<Vec<(String, String)>, Refused> {
    let mut st = conn.prepare(
        "select id, coalesce(body, '') from entity where kind = 'dead_end' and retired_tx is null \
         and json_extract(data, '$.task') = ?1 order by n",
    )?;
    Ok(st
        .query_map([task], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?)
}

/// The names of the memories that wait for a `[[name]]`, across all scopes: what the health check reports.
pub fn wanted_names(conn: &Connection) -> Result<BTreeSet<String>, Refused> {
    Ok(list(conn, None, None)?
        .into_iter()
        .flat_map(|m| m.wanted)
        .collect())
}

/// Why a memory is not valid, as the manager's notice says it.
pub fn invalid_text(why: &InvalidWhy) -> String {
    match why {
        InvalidWhy::Forgotten(r) => format!("forgotten: {}", r.as_str()),
        InvalidWhy::AnchorGone(a) => format!("its anchor {a} is gone"),
        InvalidWhy::SourceSuperseded(s) => format!("its source {s} was superseded"),
        InvalidWhy::Contradicted(s) => format!("{s} contradicts it"),
    }
}

#[cfg(test)]
mod tests;
