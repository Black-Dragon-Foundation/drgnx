//! The doors of the memory layer (work tracking §5.12, §5.15): `records/mirror-kind`, `memory/write` and `memory/read`,
//! which the agent hook and `ratatoskr memory` call as the user. The agents' own doors are the tools (`verk`).
//!
//! - A hooked file write (`HookWrite`) is an agent's Edit or Write of a memory or research mirror. The hook did not
//!   let it reach the file: the hub parses the text it would have made and writes the record as the agent, under the
//!   same rules as the tools (the self-contained rule, no secrets, no rewrite of a rule). The file is rendered from the
//!   record afterwards, so it is never the agent's bytes.
//! - Recall, the brief and the check with a recall set need Hrafn: they go through [`verk::Hub::memory_op`].

use std::path::{Path, PathBuf};
use urdr::graph::entity::Home;

use norn::store::CoordError;
use norn::write::memory::{self as mem, Authority};
use runstav::methods::memory::{
    MEMORY_DEFAULT_LIMIT, MEMORY_MAX_LIMIT, MemoryRead, MemoryRows, MemoryWrite, MemoryWritten,
    MirrorKind, MirrorKindParams,
};
use runstav::page::{Page, PageInfo, page_offset, page_vec};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use urdr::graph::{Class, TxMeta};

use crate::coord::fail;
use crate::dispatch::Caller;
use crate::host::Host;
use crate::records::{memories, mirror};

fn refused(message: impl ToString) -> Error {
    Error::new(ErrorCode::NotAllowed, message.to_string())
}

/// A store error as the wire's: a refusal says its words.
fn wire(e: CoordError) -> Error {
    match e {
        CoordError::Refused(m) | CoordError::Missing(m) | CoordError::Conflict(m) => refused(m),
        e => fail(e),
    }
}

fn villa_wire(e: villa::Error) -> Error {
    refused(e)
}

/// The org folder a memory works in ([`memories::memory_root`] is the one owner): from the mirror rows, else from FILE's
/// own `kb/` or `docs/`; the typed reason when neither gives one.
async fn org_root(
    f: &dyn Host,
    file: Option<&Path>,
) -> Result<Result<PathBuf, memories::NoMemoryRoot>, Error> {
    let live = mirror::live(&f.writer().db).await.map_err(villa_wire)?;
    Ok(memories::memory_root(&live, file))
}

/// `records/mirror-kind`: what the file is to the records. The memory and research files are known by where they are
/// under the org folder, even before the first one is a mirror.
pub async fn mirror_kind(
    f: &dyn Host,
    _: &Caller,
    p: MirrorKindParams,
) -> Result<MirrorKind, Error> {
    let path = PathBuf::from(&p.path);
    // a file with no root is no memory file (the reason is not an error here: the hook asks about every file it sees)
    let kind = match org_root(f, Some(&path)).await? {
        Ok(root) => memories::mirror_kind_of(&root, &path),
        Err(_) => None,
    };
    Ok(MirrorKind {
        kind: kind.map(str::to_owned),
    })
}

/// The text a hooked write would have made: CONTENT, or the file's text with OLD changed to NEW.
fn made_text(
    b: &saman::Blocking,
    path: &Path,
    content: Option<String>,
    old: Option<String>,
    new: Option<String>,
    all: bool,
) -> Result<String, Error> {
    if let Some(c) = content {
        return Ok(c);
    }
    let (Some(old), Some(new)) = (old, new) else {
        return Err(refused("an edit names the old text and the new"));
    };
    let text = eitri::fs::read_to_string(b, path)
        .map_err(|e| refused(format!("the file is not there to edit: {e}")))?;
    let n = text.matches(&old).count();
    if n == 0 || (n > 1 && !all) {
        return Err(refused(format!(
            "the old text is in the file {n} times: it must be there once (or replace all)"
        )));
    }
    Ok(if all {
        text.replace(&old, &new)
    } else {
        text.replacen(&old, &new, 1)
    })
}

fn digest(of: &impl std::hash::Hash) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut h = DefaultHasher::new();
    of.hash(&mut h);
    h.finish()
}

/// The digest of the file at PATH; of nothing when there is none.
async fn file_digest(path: &Path) -> u64 {
    digest(&eitri::fs::read_to_string_async(path).await.ok())
}

/// `memory/write`.
pub async fn write(f: &dyn Host, _: &Caller, p: MemoryWrite) -> Result<MemoryWritten, Error> {
    let db = &f.writer().db;
    match p {
        MemoryWrite::Forget { id, reason } => {
            let state = db
                .write(
                    TxMeta::new("user", Class::User, "memory/write"),
                    move |tx| {
                        let caller = norn::lifecycle::caller_of(tx);
                        let m = mem::read(tx.sql(), &id)?
                            .ok_or_else(|| CoordError::Refused(format!("no such memory: {id}")))?;
                        let s = if matches!(
                            m.state,
                            norn::lifecycle::validity::State::Candidate { .. }
                        ) {
                            mem::drop_candidate(tx, &m.id, &reason, &caller)?
                        } else {
                            mem::forget(tx, &m.id, &reason, &caller)?
                        };
                        Ok((m.id, s.word()))
                    },
                )
                .await
                .map_err(wire)?;
            f.tools().hub().notify();
            Ok(MemoryWritten {
                id: Some(state.0),
                state: Some(state.1.into()),
                saved: None,
            })
        }
        MemoryWrite::Confirm { id } => {
            let state = db
                .write(
                    TxMeta::new("user", Class::User, "memory/write"),
                    move |tx| {
                        let caller = norn::lifecycle::caller_of(tx);
                        Ok((id.clone(), mem::confirm(tx, &id, &caller)?.word()))
                    },
                )
                .await
                .map_err(wire)?;
            f.tools().hub().notify();
            Ok(MemoryWritten {
                id: Some(state.0),
                state: Some(state.1.into()),
                saved: None,
            })
        }
        MemoryWrite::HookWrite {
            path,
            content,
            old,
            new,
            replace_all,
            agent,
        } => {
            let path = PathBuf::from(path);
            let root = org_root(f, Some(&path)).await?.map_err(refused)?;
            let kind = memories::mirror_kind_of(&root, &path)
                .ok_or_else(|| refused("the file is no memory or research"))?;
            // the same write sent again, its first answer late: told its outcome, as long as the file is as it was left
            let request = digest(&(&content, &old, &new, replace_all));
            let prior = f.records().hooked(&path);
            if let Some((sent, after, saved)) = prior
                && sent == request
                && file_digest(&path).await == after
            {
                return Ok(MemoryWritten {
                    id: None,
                    state: None,
                    saved: Some(format!("{saved}; it is written")),
                });
            }
            let at = path.clone();
            let text =
                crate::clock::blocking(move |b| made_text(b, &at, content, old, new, replace_all))
                    .await
                    .map_err(villa_wire)??;
            let shown = path.to_string_lossy().into_owned();
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            let who = agent.unwrap_or_else(|| "an agent".into());
            let meta = TxMeta::new(&who, Class::Agent, "memory/write");
            let saved = if kind == memories::MEMORY {
                let parsed = saga::memory::parse_memory(&text, &shown)
                    .map_err(|p| refused(p.first().map(ToString::to_string).unwrap_or_default()))?;
                let mut fields = memories::memory_fields(&parsed).map_err(refused)?;
                // an agent's file write is never a rule: a rule needs the user's own words
                fields.authority = Authority::Fact;
                fields.source.words = None;
                fields.source.actor = who.clone();
                let name = fields.name.clone();
                let (at, not_kept) = memories::header(&parsed.front);
                db.write(meta, move |tx| {
                    let caller = norn::lifecycle::caller_of(tx);
                    let written = mem::write(tx, fields, None, &caller)?;
                    if let Some(at) = at {
                        mem::dated(tx, &written.id, &caller, at)?;
                    }
                    Ok(())
                })
                .await
                .map_err(wire)?;
                if not_kept.is_empty() {
                    format!("saved as memory {name}")
                } else {
                    format!("saved as memory {name}; not kept: {}", not_kept.join(", "))
                }
            } else {
                let parsed = saga::research::parse_research(&text, &shown)
                    .map_err(|p| refused(p.first().map(ToString::to_string).unwrap_or_default()))?;
                let title = parsed.title.clone();
                db.write(meta, move |tx| {
                    let caller = norn::lifecycle::caller_of(tx);
                    memories::research_records(tx, &parsed, rel, &caller)?;
                    Ok(())
                })
                .await
                .map_err(wire)?;
                format!("saved as research {title}")
            };
            memories::render_all(f.records().lane(), db)
                .await
                .map_err(villa_wire)?;
            f.tools().hub().notify();
            let after = file_digest(&path).await;
            f.records()
                .set_hooked(path, (request, after, saved.clone()));
            Ok(MemoryWritten {
                id: None,
                state: None,
                saved: Some(saved),
            })
        }
        MemoryWrite::Boundary {
            session,
            task,
            entry,
        } => {
            db.write(
                TxMeta::new("user", Class::User, "memory/write"),
                move |tx| {
                    let n = norn::recorded::ensure(
                        tx,
                        norn::recorded::Record {
                            id: format!("note:boundary:{session}"),
                            kind: "note".into(),
                            home: Home::HUB,
                            title: Some("a recap boundary".into()),
                            status: None,
                            body: None,
                            data: json!({"kind": "boundary"}),
                            origin: urdr::graph::entity::Origin::Recorded,
                            source: None,
                        },
                    )?;
                    norn::recorded::mark(tx, n, json!({"task": task, "entry": entry}))?;
                    Ok(())
                },
            )
            .await
            .map_err(wire)?;
            Ok(MemoryWritten {
                id: None,
                state: None,
                saved: None,
            })
        }
    }
}

/// `memory/read`.
pub async fn read(f: &dyn Host, c: &Caller, p: MemoryRead) -> Result<MemoryRows, Error> {
    let db = &f.writer().db;
    match p {
        MemoryRead::List {
            candidates,
            limit,
            cursor,
        } => {
            let scope = format!("memory/read|list|{candidates}");
            let page = Page::resolve(
                limit,
                cursor.as_ref(),
                MEMORY_DEFAULT_LIMIT,
                MEMORY_MAX_LIMIT,
                &scope,
            )?;
            let rows = db
                .read(move |c| {
                    let state = candidates.then_some("candidate");
                    Ok(mem::list(c, None, state)?
                        .iter()
                        .map(mem::Memory::to_json)
                        .collect::<Vec<Value>>())
                })
                .await
                .map_err(wire)?;
            // a memory is named by its id, which is unique
            let (rows, info) = page_vec(rows, &page, &scope, |r: &Value| {
                r["id"].as_str().unwrap_or_default().to_owned()
            })?;
            Ok(paged(rows, info))
        }
        MemoryRead::Show { id } => {
            let row = db
                .read(move |c| Ok(mem::read(c, &id)?.map(|m| m.to_json())))
                .await
                .map_err(wire)?
                .ok_or_else(|| refused("no such memory"))?;
            Ok(rows_of(vec![row]))
        }
        MemoryRead::Check {
            recall,
            limit,
            cursor,
        } => {
            let scope = format!("memory/read|check|{recall:?}");
            let page = Page::resolve(
                limit,
                cursor.as_ref(),
                MEMORY_DEFAULT_LIMIT,
                MEMORY_MAX_LIMIT,
                &scope,
            )?;
            // with no memory root the check goes on without the anchor files ([`crate::health::memory_check`])
            let root = org_root(f, None).await?.ok();
            let now = f.tools().now();
            let found = crate::health::memory_check(db, root.as_deref(), now)
                .await
                .map_err(villa_wire)?;
            let rows: Vec<Value> = found
                .iter()
                .map(|(id, x)| json!({"id": id, "finding": x.text()}))
                .collect();
            // the findings are in the check's order: a finding is named by its place in it
            let (rows, info) = page_offset(rows, &page, &scope)?;
            let mut out = paged(rows, info);
            if let Some(file) = recall {
                let answer = f
                    .tools()
                    .hub()
                    .memory_op(c.class, "recall-set", json!({"jsonl": file}), root.clone())
                    .await
                    .map_err(refused)?;
                out.recall_at_5 = serde_json::from_str::<Value>(&answer)
                    .ok()
                    .and_then(|v| v["recall_at_5"].as_f64());
            }
            Ok(out)
        }
        MemoryRead::Brief {
            home,
            task,
            first_message,
        } => {
            text_of(
                f,
                c.class,
                "brief",
                json!({"task": task, "first_message": first_message}),
                home,
            )
            .await
        }
        MemoryRead::Recall {
            home,
            query,
            task,
            k,
            tier,
        } => {
            text_of(
                f,
                c.class,
                "recall",
                json!({"query": query, "task": task, "k": k.unwrap_or(5), "tier": tier}),
                home,
            )
            .await
        }
        MemoryRead::ResearchRecall {
            home,
            query,
            k,
            grade,
            since,
        } => {
            text_of(
                f,
                c.class,
                "research-recall",
                json!({"query": query, "k": k.unwrap_or(5), "grade": grade, "since": since}),
                home,
            )
            .await
        }
        MemoryRead::Why { id } => {
            let tree = crate::why::why(db, &id, Default::default())
                .await
                .map_err(villa_wire)?
                .ok_or_else(|| refused("no such record"))?;
            Ok(MemoryRows {
                rows: vec![tree.to_json()],
                text: Some(tree.text()),
                recall_at_5: None,
                next: None,
                remaining: None,
            })
        }
    }
}

fn rows_of(rows: Vec<Value>) -> MemoryRows {
    MemoryRows {
        rows,
        text: None,
        recall_at_5: None,
        next: None,
        remaining: None,
    }
}

/// A page of rows: [`rows_of`] with the page's `next` and `remaining`.
fn paged(rows: Vec<Value>, info: PageInfo) -> MemoryRows {
    MemoryRows {
        next: info.next,
        remaining: info.remaining,
        ..rows_of(rows)
    }
}

/// The hub's answer to a recall-type read as text (and as the one row it parses to, when it is JSON).
async fn text_of(
    f: &dyn Host,
    class: runstav::registry::Class,
    op: &str,
    args: Value,
    home: String,
) -> Result<MemoryRows, Error> {
    let answer = f
        .tools()
        .hub()
        .memory_op(class, op, args, Some(PathBuf::from(home)))
        .await
        .map_err(refused)?;
    Ok(MemoryRows {
        rows: serde_json::from_str::<Value>(&answer).into_iter().collect(),
        text: Some(answer),
        recall_at_5: None,
        next: None,
        remaining: None,
    })
}
