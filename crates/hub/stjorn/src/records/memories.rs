//! Memories and research as records (work tracking §5.12, §5.15): a memory file `kb/memory/<name>.md` and a research
//! file `docs/research/<repo>/<file>.md` are adopted once into records (`norn::write::memory`, `norn::write::research`),
//! and from then on each file is a mirror of its record, rendered through `saga::memory` and `saga::research`. A hand
//! edit of such a mirror is held read-only (the hub's hook turns an agent's write into `memory_write` or
//! `research_write`). `MEMORY.md` is rendered from the index of the active memories, never adopted.

use std::path::{Path, PathBuf};

use norn::lifecycle::Refused;
use norn::store::{CoordDb, CoordError};
use norn::write::memory::{self as mem, Authority, MemType, Memory, MemoryFields, Scope, Source};
use norn::write::research::{
    self as res, Evidence, FindingFields, Grade, ReadHow, Research, ResearchFields, SourceLine,
};
use saga::memory::{Front, IndexCap, IndexLine, Rank};
use saga::record::ParseProblem;
use serde_json::{Value, json};

use super::mirror::MirrorLane;
use super::structure::villa_of;
use crate::coord::fail;

/// The row kind of a memory's mirror.
pub const MEMORY: &str = "memory";
/// The row kind of a research's mirror.
pub const RESEARCH: &str = "research";
/// The row kind of `MEMORY.md`, rendered from every active memory.
pub const MEMORY_INDEX: &str = "memory-index";
/// The head of the index mirror (there is no record behind it, only the memories).
const INDEX_HEAD: &str = "memory-index";

fn co(r: Refused) -> CoordError {
    CoordError::from(urdr::graph::WriteError::from(r))
}

/// The row kind of the memory or research file at PATH under ROOT (`kb/memory/<name>.md` but `MEMORY.md`;
/// `docs/research/<repo>/<file>.md`); none for any other file.
pub fn mirror_kind_of(root: &Path, path: &Path) -> Option<&'static str> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<&str> = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    match parts.as_slice() {
        ["kb", "memory", name] if name.ends_with(".md") && *name != "MEMORY.md" => Some(MEMORY),
        ["docs", "research", _, name] if name.ends_with(".md") => Some(RESEARCH),
        _ => None,
    }
}

/// The memory and research files under ROOT, by path.
pub(super) fn discover(b: &saman::Blocking, root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut files = |dir: PathBuf| {
        if let Ok(rd) = eitri::fs::read_dir(b, dir) {
            for e in rd.flatten() {
                let p = e.path();
                if eitri::fs::is_file(b, &p) && mirror_kind_of(root, &p).is_some() {
                    out.push(p);
                }
            }
        }
    };
    files(root.join("kb/memory"));
    if let Ok(rd) = eitri::fs::read_dir(b, root.join("docs/research")) {
        for e in rd.flatten() {
            if eitri::fs::is_dir(b, &e.path()) {
                files(e.path());
            }
        }
    }
    out.sort();
    out
}

/// The problems of TEXT as the file at PATH of row kind KIND (none: it may be adopted).
pub(super) fn problems(kind: &str, path: &Path, text: &str) -> Vec<ParseProblem> {
    let shown = path.to_string_lossy();
    if kind == MEMORY {
        saga::memory::parse_memory(text, &shown)
            .err()
            .unwrap_or_default()
    } else {
        saga::research::parse_research(text, &shown)
            .err()
            .unwrap_or_default()
    }
}

/// Seconds since the epoch of an ISO time `2026-11-23T14:02:48.826Z` (UTC); none for any other form.
pub fn parse_iso(s: &str) -> Option<f64> {
    let s = s.trim().strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-');
    let (y, m, day): (i64, i64, i64) = (
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
    );
    let mut t = time.split(':');
    let (h, mi): (f64, f64) = (t.next()?.parse().ok()?, t.next()?.parse().ok()?);
    let sec: f64 = t.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    // days from civil (Howard Hinnant's algorithm)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days as f64 * 86_400.0 + h * 3600.0 + mi * 60.0 + sec)
}

fn front_json(front: &[Front]) -> Value {
    Value::Array(
        front
            .iter()
            .map(|l| match l {
                Front::Name => json!({"k": "name"}),
                Front::Description(raw) => json!({"k": "description", "raw": raw}),
                Front::Type => json!({"k": "type"}),
                Front::Raw(t) => json!({"k": "raw", "text": t}),
            })
            .collect(),
    )
}

fn front_of(v: &Value) -> Vec<Front> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| {
            Some(match l["k"].as_str()? {
                "name" => Front::Name,
                "description" => Front::Description(l["raw"].as_str()?.to_owned()),
                "type" => Front::Type,
                "raw" => Front::Raw(l["text"].as_str()?.to_owned()),
                _ => return None,
            })
        })
        .collect()
}

/// The `modified` time a memory file's front matter says.
fn modified_in(front: &[Front]) -> Option<f64> {
    front.iter().find_map(|l| match l {
        Front::Raw(t) => t.trim().strip_prefix("modified: ").and_then(parse_iso),
        _ => None,
    })
}

/// A parsed memory file as the writer's fields: a feedback memory is a rule (the file's description is the words that
/// make it one), any other a fact.
pub(crate) fn memory_fields(f: &saga::memory::MemoryFields) -> Result<MemoryFields, String> {
    let mem_type =
        MemType::parse(&f.mem_type).ok_or_else(|| format!("{:?} is no type", f.mem_type))?;
    let rule = mem_type == MemType::Feedback;
    Ok(MemoryFields {
        name: f.name.clone(),
        mem_type,
        description: f.description.clone(),
        body: f.body.clone(),
        why: None,
        how: None,
        source: Source {
            session: None,
            actor: "adoption".into(),
            words: rule.then(|| f.description.clone()),
        },
        scope: Scope::Org,
        authority: if rule {
            Authority::Rule
        } else {
            Authority::Fact
        },
        anchors: Vec::new(),
        do_not_recall: false,
        derived_from: Vec::new(),
        mirror: Some(front_json(&f.front)),
    })
}

/// A memory record as a file's text.
pub(super) fn memory_text(m: &Memory) -> String {
    let f = &m.fields;
    let front = f.mirror.as_ref().map(front_of).unwrap_or_default();
    let extra = f
        .source
        .session
        .iter()
        .map(|s| format!("originSessionId: {s}"))
        .collect();
    saga::memory::render_memory(&saga::memory::MemoryFields {
        name: f.name.clone(),
        description: f.description.clone(),
        mem_type: f.mem_type.as_str().to_owned(),
        body: f.body.clone(),
        front,
        extra_metadata: extra,
    })
}

/// A research record as a file's text.
pub(super) fn research_text(r: &Research) -> String {
    let f = &r.fields;
    saga::research::render_research(&saga::research::ResearchFields {
        title: f.title.clone(),
        head: f.head.clone(),
        sources: f
            .sources
            .iter()
            .map(|s| saga::research::SourceItem {
                n: s.n,
                rest: s.rest.clone(),
            })
            .collect(),
        tail: f.tail.clone(),
        no_final_newline: f.no_final_newline,
        claims: Vec::new(),
    })
}

/// `MEMORY.md`: every active memory that may be recalled, rules first.
pub(super) fn index_text(conn: &urdr::Connection) -> Result<String, CoordError> {
    let mut lines = Vec::new();
    for m in mem::list(conn, None, Some("active")).map_err(co)? {
        if m.fields.do_not_recall {
            continue;
        }
        let at = m
            .fields
            .mirror
            .as_ref()
            .and_then(|v| modified_in(&front_of(v)))
            .unwrap_or(m.modified);
        let section = match m.fields.mem_type {
            MemType::User => "User",
            MemType::Feedback => "Feedback",
            MemType::Project => "Project",
            MemType::Reference => "Reference",
        };
        lines.push(IndexLine {
            name: m.fields.name.clone(),
            description: m.fields.description.clone(),
            rank: if m.fields.authority == Authority::Rule {
                Rank::Rule
            } else {
                Rank::Fact
            },
            section: section.to_owned(),
            at,
        });
    }
    Ok(saga::memory::render_memory_index(
        &lines,
        IndexCap::default(),
    ))
}

/// The text of the mirror of row kind KIND whose head is HEAD, read from the records.
pub(super) fn text_of(
    conn: &urdr::Connection,
    kind: &str,
    head: &str,
) -> Result<String, CoordError> {
    match kind {
        MEMORY => mem::read(conn, head)
            .map_err(co)?
            .map(|m| memory_text(&m))
            .ok_or_else(|| CoordError::Refused(format!("no memory {head}"))),
        RESEARCH => res::research_read(conn, head)
            .map_err(co)?
            .map(|r| research_text(&r))
            .ok_or_else(|| CoordError::Refused(format!("no research {head}"))),
        _ => index_text(conn),
    }
}

/// What adopting one file made.
pub(super) struct Made {
    pub entity: String,
    pub pieces: u64,
}

/// The memory or research file at PATH (TEXT, already checked) adopted: its records written, its file a mirror, in
/// one transaction. A memory is active at the file's `modified` time.
pub(super) async fn adopt_file(
    lane: &MirrorLane,
    db: &CoordDb,
    root: &Path,
    path: &Path,
    kind: &'static str,
    text: &str,
) -> villa::Result<Made> {
    let meta = super::adopt::user_meta("records/adopt");
    let shown = path.to_string_lossy().into_owned();
    let rel = path
        .strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned();
    if kind == MEMORY {
        let parsed = saga::memory::parse_memory(text, &shown).map_err(|p| {
            villa::Error::invalid(p.first().map(ToString::to_string).unwrap_or_default())
        })?;
        let fields = memory_fields(&parsed).map_err(villa::Error::invalid)?;
        let confirmed = modified_in(&parsed.front);
        let (_, id) = super::mirror::create(lane, db, path, kind, Some(root), meta, move |tx| {
            let caller = norn::lifecycle::caller_of(tx);
            let w = mem::adopt(tx, fields, &caller, confirmed).map_err(co)?;
            Ok((w.id.clone(), w.id))
        })
        .await?;
        return Ok(Made {
            entity: id,
            pieces: 1,
        });
    }
    let parsed = saga::research::parse_research(text, &shown).map_err(|p| {
        villa::Error::invalid(p.first().map(ToString::to_string).unwrap_or_default())
    })?;
    let (_, (id, findings)) =
        super::mirror::create(lane, db, path, kind, Some(root), meta, move |tx| {
            let caller = norn::lifecycle::caller_of(tx);
            let (id, findings) = research_records(tx, &parsed, rel, &caller)?;
            Ok((id.clone(), (id, findings)))
        })
        .await?;
    Ok(Made {
        entity: id,
        pieces: 1 + findings,
    })
}

/// The research PARSED (a file at REL under the org folder) written as records by CALLER: the research, its sources and
/// a finding for each of its claims that cites a source. The research's id and how many findings.
pub(crate) fn research_records(
    tx: &mut urdr::graph::Tx<'_>,
    parsed: &saga::research::ResearchFields,
    rel: String,
    caller: &norn::scope::Caller,
) -> Result<(String, u64), CoordError> {
    let fields = ResearchFields {
        title: parsed.title.clone(),
        question: None,
        method: None,
        head: parsed.head.clone(),
        sources: parsed
            .sources
            .iter()
            .map(|s| SourceLine {
                n: s.n,
                rest: s.rest.clone(),
                locator: res::locator_of(&s.rest),
            })
            .collect(),
        tail: parsed.tail.clone(),
        no_final_newline: parsed.no_final_newline,
        scope: Scope::Org,
        path: Some(rel),
        for_ids: Vec::new(),
        asked_words: None,
        read_how: ReadHow::Extracted,
    };
    let (id, _) = res::research_write(tx, fields, caller).map_err(co)?;
    let made = res::research_read(tx.sql(), &id)
        .map_err(co)?
        .ok_or_else(|| CoordError::Refused(format!("no research {id}")))?;
    let mut findings = 0_u64;
    for c in &parsed.claims {
        let mut evidence = Vec::new();
        let mut snippet = false;
        for n in &c.cites {
            let at = made.fields.sources.iter().position(|s| s.n == *n);
            if let Some(i) = at {
                snippet |= made.fields.sources[i].rest.contains("snippet");
                evidence.push(Evidence {
                    source: made.source_ids[i].clone(),
                    at: None,
                    quote: None,
                });
            }
        }
        if evidence.is_empty() {
            continue;
        }
        res::finding_add(
            tx,
            FindingFields {
                claim: c.text.clone(),
                grade: if snippet {
                    Grade::Secondhand
                } else {
                    Grade::FirstHand
                },
                evidence,
                research: Some(id.clone()),
                number: Some(c.number),
                supports: Vec::new(),
                contradicts: Vec::new(),
                for_records: Vec::new(),
                read_how: ReadHow::Extracted,
            },
            caller,
            false,
        )
        .map_err(co)?;
        findings += 1;
    }
    Ok((id, findings))
}

/// The org folder the memory and research mirrors are in (the folder above their `kb/` or `docs/`), if any.
pub fn root_of_mirrors(live: &[PathBuf]) -> Option<PathBuf> {
    live.iter().find_map(|p| {
        p.ancestors()
            .find(|a| a.file_name().is_some_and(|n| n == "kb" || n == "docs"))
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    })
}

/// A research's file under ROOT: its stored path, else `docs/research/<root's name>/<slug>.md`.
fn research_path(root: &Path, r: &Research) -> PathBuf {
    match &r.fields.path {
        Some(p) => root.join(p),
        None => root
            .join("docs/research")
            .join(
                root.file_name()
                    .map_or_else(|| "org".into(), |n| n.to_string_lossy().into_owned()),
            )
            .join(format!("{}.md", saga::spec::slug(&r.fields.title))),
    }
}

/// The follower's pass for memories and research: every active memory and every research a mirror at its file (made
/// when it is new, rendered again when its record changed), and `MEMORY.md` as the index. With no adopted mirror there
/// is no org folder, and nothing is rendered. How many mirrors were attached.
pub async fn render_all(lane: &MirrorLane, db: &CoordDb) -> villa::Result<usize> {
    let live = super::mirror::live(db).await?;
    let Some(root) = root_of_mirrors(&live) else {
        return Ok(0);
    };
    let (memories, researches) = db
        .read(|c| {
            let m = mem::list(c, None, None).map_err(co)?;
            let r = res::research_list(c).map_err(co)?;
            Ok((m, r))
        })
        .await
        .map_err(|e| villa_of(fail(e)))?;
    let mut attached = 0;
    for m in &memories {
        let path = root.join("kb/memory").join(format!("{}.md", m.fields.name));
        // a memory not yet confirmed (a candidate) is never a file: Hrafn would index it
        if live.contains(&path) || m.state.is_active() {
            let one = mirror_one(lane, db, &live, &root, path, &m.id, MEMORY).await?;
            attached += usize::from(one);
        }
    }
    let index = root.join("kb/memory/MEMORY.md");
    // with no active memory there is nothing to index: no file is made (one already made stays rendered)
    if live.contains(&index) || memories.iter().any(|m| m.state.is_active()) {
        let one = mirror_one(lane, db, &live, &root, index, INDEX_HEAD, MEMORY_INDEX).await?;
        attached += usize::from(one);
    }
    for r in &researches {
        let path = research_path(&root, r);
        let one = mirror_one(lane, db, &live, &root, path, &r.id, RESEARCH).await?;
        attached += usize::from(one);
    }
    Ok(attached)
}

/// The file PATH a mirror of the record HEAD: rendered again when it is one, made one when it is not (true).
async fn mirror_one(
    lane: &MirrorLane,
    db: &CoordDb,
    live: &[PathBuf],
    root: &Path,
    path: PathBuf,
    head: &str,
    kind: &'static str,
) -> villa::Result<bool> {
    if live.contains(&path) {
        super::mirror::records_changed(lane, db, &path).await?;
        Ok(false)
    } else {
        super::mirror::attach(lane, db, &path, head, kind, Some(root)).await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
