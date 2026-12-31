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
use saga::memory::Front;
use saga::record::ParseProblem;

use super::mirror::MirrorLane;
use super::structure::{Foreseen, changed_after, loses_lines, villa_of};
use crate::coord::fail;

/// The row kind of a memory's mirror.
pub const MEMORY: &str = "memory";
/// The row kind of a research's mirror.
pub const RESEARCH: &str = "research";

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

/// The header keys that are not named as lost: `metadata` heads the block, the agent's harness writes the other two.
const HEADER_UNNAMED: &[&str] = &["metadata", "node_type", "originSessionId"];

/// What a memory file's header says beside the fields of the record: how old the fact is (the later of its `modified:`
/// and `updated:` lines), and the keys of the lines that no record keeps.
pub(crate) fn header(front: &[Front]) -> (Option<f64>, Vec<String>) {
    let mut at: Option<f64> = None;
    let mut not_kept = Vec::new();
    for line in front {
        let Front::Raw(text) = line else { continue };
        // a line of a list or a comment has no key of its own
        let Some((key, value)) = text.trim().split_once(':') else {
            continue;
        };
        if key.starts_with(['-', '#']) {
            continue;
        }
        let date = matches!(key, "modified" | "updated")
            .then(|| date_of(value))
            .flatten();
        if let Some(t) = date {
            at = Some(at.map_or(t, |a| a.max(t)));
        } else if !HEADER_UNNAMED.contains(&key) {
            not_kept.push(key.to_owned());
        }
    }
    (at, not_kept)
}

/// A header's date: a time, or a day (its first second).
fn date_of(value: &str) -> Option<f64> {
    let v = value.trim();
    parse_iso(v).or_else(|| parse_iso(&format!("{v}T00:00:00Z")))
}

/// The keys that the record of the file (TEXT, already checked) of the kind KIND does not keep.
pub(super) fn not_kept(kind: &str, text: &str) -> Vec<String> {
    if kind != MEMORY {
        return Vec::new();
    }
    saga::memory::parse_memory(text, "")
        .map(|m| header(&m.front).1)
        .unwrap_or_default()
}

/// The time of the memory in the file at PATH: the date of its header, else the time of the file's last git commit,
/// else the file's own time on disk. Never the time of the import.
pub(crate) async fn file_time(path: &Path, front: &[Front]) -> f64 {
    if let Some(t) = header(front).0 {
        return t;
    }
    let p = path.to_path_buf();
    crate::clock::blocking(move |b| {
        if let Ok(Some(t)) = norn::project::commit_time(b, &p) {
            return t;
        }
        eitri::fs::metadata(b, &p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0.0, |d| d.as_secs_f64())
    })
    .await
    .unwrap_or(0.0)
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
    })
}

/// A memory record as a file's text.
pub(super) fn memory_text(m: &Memory) -> String {
    let f = &m.fields;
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
        front: Vec::new(),
        extra_metadata: extra,
    })
}

/// The head of the file of a research that was written as a record (its text has no title of its own): the title, the
/// question, the method and the findings, each under its heading, and the heading of the sources.
fn research_head(f: &ResearchFields) -> String {
    if f.head.trim_start().starts_with("# ") {
        return f.head.clone();
    }
    let mut out = format!("# {}\n", f.title);
    for (heading, text) in [
        ("Question", f.question.as_deref()),
        ("Method", f.method.as_deref()),
        ("Findings", Some(f.head.as_str())),
    ] {
        if let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) {
            out.push_str(&format!("\n## {heading}\n\n{text}\n"));
        }
    }
    if !f.sources.is_empty() {
        out.push_str("\n## Sources\n\n");
    }
    out
}

/// A research record as a file's text.
pub(super) fn research_text(r: &Research) -> String {
    let f = &r.fields;
    saga::research::render_research(&saga::research::ResearchFields {
        title: f.title.clone(),
        head: research_head(f),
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
        other => Err(CoordError::Refused(format!(
            "no file of the kind {other:?} is rendered from the records"
        ))),
    }
}

/// What adopting one file made.
pub(super) struct Made {
    pub entity: String,
    pub pieces: u64,
    /// The ids of the records that are new, and what the user sees of the write ([`super::adopt::seen_in`]).
    pub born: Vec<String>,
    pub effects: Vec<String>,
    /// Whether the file was written; the records stand also when it was not.
    pub written: villa::Result<()>,
}

/// The [`Foreseen`] of TEXT, the memory or research file at PATH; SINCE is the time of the file.
pub(super) async fn foresee(
    db: &CoordDb,
    path: &Path,
    kind: &str,
    text: &str,
    since: f64,
) -> villa::Result<Foreseen> {
    let shown = path.to_string_lossy().into_owned();
    let first = |p: Vec<ParseProblem>| {
        villa::Error::invalid(p.first().map(ToString::to_string).unwrap_or_default())
    };
    // the id, and for a memory what it would hold
    let (id, fields) = if kind == MEMORY {
        let parsed = saga::memory::parse_memory(text, &shown).map_err(first)?;
        let f = memory_fields(&parsed).map_err(villa::Error::invalid)?;
        (mem::memory_id(&f.scope, &f.name), Some(f))
    } else {
        let parsed = saga::research::parse_research(text, &shown).map_err(first)?;
        (res::research_id(&Scope::Org, &parsed.title), None)
    };
    let file = text.to_owned();
    db.read(move |c| {
        let mut out = Foreseen {
            ids: vec![id.clone()],
            ..Default::default()
        };
        // the record of this memory, when it holds what the file holds: nothing to write
        let held = match &fields {
            Some(f) => mem::find(c, &f.scope, &f.name).map_err(co)?.map(|cur| {
                let same = cur.fields.description == f.description
                    && cur.fields.body == f.body
                    && cur.fields.mem_type == f.mem_type
                    && cur.state.is_active();
                let takes = !cur.state.is_active()
                    || cur.fields.mem_type != f.mem_type
                    || loses_lines(&cur.fields.description, &f.description)
                    || loses_lines(&cur.fields.body, &f.body);
                (cur.id, same, takes)
            }),
            None => {
                let takes = res::research_read(c, &id)
                    .map_err(co)?
                    .is_some_and(|r| loses_lines(&research_text(&r), &file));
                Some((id.clone(), false, takes))
            }
        };
        let row = match &held {
            Some((id, ..)) => urdr::graph::entity::by_id(c, id)?.filter(|e| e.retired_tx.is_none()),
            None => None,
        };
        match (held, row) {
            (Some((_, true, _)), _) => {}
            (Some((id, false, takes)), Some(e)) => {
                if changed_after(c, e.n, since)? {
                    out.newer.push(id.clone());
                }
                if takes {
                    out.takes.push(id.clone());
                }
                out.updated.push(id);
            }
            _ => out.created.push(id),
        }
        Ok(out)
    })
    .await
    .map_err(|e| villa_of(fail(e)))
}

/// The memory or research file at PATH (TEXT, already checked) adopted: its records written, a research file a
/// mirror of them, in one transaction. A memory is active at the time of its header. Without KEEP that transaction is
/// rolled back and nothing else is written: a dry run does, and is refused, what the real run is. Without APPLY the
/// file holds an earlier text of its mirror: no record is written, the file is a mirror again.
#[allow(clippy::too_many_arguments)]
pub(super) async fn adopt_file(
    lane: &MirrorLane,
    db: &CoordDb,
    root: &Path,
    path: &Path,
    kind: &'static str,
    text: &str,
    keep: bool,
    apply: bool,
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
        let confirmed = file_time(path, &parsed.front).await;
        let adopt = move |tx: &mut urdr::graph::Tx<'_>| -> Result<_, CoordError> {
            let caller = norn::lifecycle::caller_of(tx);
            let id = if apply {
                mem::adopt(tx, fields, &caller, Some(confirmed))
                    .map_err(co)?
                    .id
            } else {
                mem::memory_id(&fields.scope, &fields.name)
            };
            Ok((id, super::adopt::seen_in(tx)?))
        };
        let (id, (born, effects)) = if keep {
            db.write(meta, adopt).await
        } else {
            db.rehearse(meta, adopt).await
        }
        .map_err(|e| villa_of(fail(e)))?;
        return Ok(Made {
            entity: id,
            pieces: 1,
            born,
            effects,
            written: Ok(()),
        });
    }
    let parsed = saga::research::parse_research(text, &shown).map_err(|p| {
        villa::Error::invalid(p.first().map(ToString::to_string).unwrap_or_default())
    })?;
    let records = move |tx: &mut urdr::graph::Tx<'_>| -> Result<_, CoordError> {
        let (id, findings) = if apply {
            let caller = norn::lifecycle::caller_of(tx);
            research_records(tx, &parsed, rel, &caller)?
        } else {
            (res::research_id(&Scope::Org, &parsed.title), 0)
        };
        Ok((Some(id.clone()), (id, findings, super::adopt::seen_in(tx)?)))
    };
    let (render, (id, findings, (born, mut effects)), written) = super::mirror::adopt_in(
        lane,
        db,
        path,
        kind,
        Some(root),
        meta,
        keep,
        saga::view::digest(text),
        records,
    )
    .await?;
    if render.is_some() {
        effects.push(super::adopt::WRITTEN_AGAIN.to_owned());
    }
    Ok(Made {
        entity: id,
        pieces: 1 + findings,
        born,
        effects,
        written,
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

/// Why a memory has no org folder to work in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoMemoryRoot {
    /// No adopted mirror stands under a `kb/` or `docs/` folder, and no file was named.
    NoMirror,
    /// No adopted mirror gives it, and the file named stands under no `kb/` or `docs/` folder.
    FileUnderNoFolder,
}

impl std::fmt::Display for NoMemoryRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            NoMemoryRoot::NoMirror => "no memory root: no adopted mirror gives the org folder",
            NoMemoryRoot::FileUnderNoFolder => {
                "no memory root: no adopted mirror gives the org folder, and the file is under no kb or docs folder"
            }
        })
    }
}

/// The one owner of the org folder a memory works in: the folder above the `kb/` or `docs/` of an adopted mirror
/// (LIVE), else the one above FILE's own `kb/` or `docs/` (a memory is a record with no mirror, so the first file of
/// an org may be a memory), else the typed reason that there is none. Every site that needs the folder asks here.
pub fn memory_root(live: &[PathBuf], file: Option<&Path>) -> Result<PathBuf, NoMemoryRoot> {
    if let Some(root) = root_of_mirrors(live) {
        return Ok(root);
    }
    match file {
        None => Err(NoMemoryRoot::NoMirror),
        Some(p) => root_of_mirrors(std::slice::from_ref(&p.to_path_buf()))
            .ok_or(NoMemoryRoot::FileUnderNoFolder),
    }
}

/// The org folder the mirrors are in, if any: [`memory_root`] is the owner of the one a memory works in.
fn root_of_mirrors(live: &[PathBuf]) -> Option<PathBuf> {
    norn::records_folder::of_mirrors(live).into_iter().next()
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

/// The follower's pass for research: every research a mirror at its file (made when it is new, rendered again when its
/// record changed). A memory is a record only: it has no file mirror and there is no `MEMORY.md` render (the user,
/// 2026-12-16: the records replace Claude's auto-memory). A mirror an older hub made of a memory file or of `MEMORY.md`
/// is ended here (`detached`, `record-only`); its file stays as it is, and the hub never deletes it. With no adopted mirror
/// there is no org folder, and nothing is rendered. How many mirrors were attached.
pub async fn render_all(lane: &MirrorLane, db: &CoordDb) -> villa::Result<usize> {
    let live = super::mirror::live(db).await?;
    // no root: nothing is adopted, so nothing is rendered (the typed reason is the skip)
    let Ok(root) = memory_root(&live, None) else {
        return Ok(0);
    };
    for path in &live {
        if mirror_kind_of(&root, path) == Some(MEMORY) || *path == root.join("kb/memory/MEMORY.md")
        {
            super::mirror::forget(lane, db, path, super::mirror::DetachWhy::RecordOnly).await?;
        }
    }
    let researches = db
        .read(|c| res::research_list(c).map_err(co))
        .await
        .map_err(|e| villa_of(fail(e)))?;
    let mut attached = 0;
    for r in &researches {
        let path = research_path(&root, r);
        let one = mirror_one(lane, db, &live, &root, path, &r.id, RESEARCH).await?;
        attached += usize::from(one);
    }
    Ok(attached)
}

/// The file PATH a mirror of the record HEAD: rendered again when it is one, made one when it is not (true).  A file that
/// the user keeps out, or that waits ([`super::mirror::Lane::refusal`]), is not made one.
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
    } else if lane.refusal(&path).await?.is_some() {
        Ok(false)
    } else {
        super::mirror::attach(lane, db, &path, head, kind, Some(root)).await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
