//! Adoption (`docs/develop/records.md`, "Records and their views"): a plan, its ledger, a spec or a decision record
//! file becomes the graph's records once, and from then on the file is a view of them (a ledger's head and sections
//! are notes, `data.kind = "ledger"`, each `about` the plan beside it).  Its text is read, parsed into fields
//! (`saga::record`), its status words mapped (`review` is `in-review`), and a file with any word that maps to no
//! status is refused whole, every problem named.  An adopted file's pieces carry `data.records.view`: the walker
//! imports it no more, the tracker's ready query takes its tasks, the view is rendered from the records
//! ([`super::render`]) and a hand edit reaches them through the watcher ([`super::watch`]).

use super::structure::{self, villa_of as villa_err};
use super::{RecordKind, adopted_key, kv_put, pieces};
use crate::coord::fail;
use norn::store::CoordDb;
use saga::record::{self, ParseProblem};
use serde_json::json;
use std::path::{Path, PathBuf};
use urdr::graph::entity::{self, Changes};
use urdr::graph::{Class, TxMeta};

/// One file adopted: its head entity and how many pieces it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adopted {
    pub path: PathBuf,
    pub entity: Option<String>,
    pub pieces: u64,
}

/// What an adoption did: the files adopted, and the problems of those it refused (a file with a problem is not
/// adopted).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AdoptReport {
    pub adopted: Vec<Adopted>,
    pub problems: Vec<ParseProblem>,
}

/// A view file: its path, the entity it shows (the head) and the digest of its last render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewEntry {
    pub path: PathBuf,
    pub entity: String,
    pub last_render: Option<String>,
}

/// The user's transaction meta for a view: adoption and an applied hand edit are the user's.
pub(super) fn user_meta(why: &str) -> TxMeta {
    TxMeta::new("user", Class::User, why)
}

/// A problem with the file at PATH as a whole (no task, line 1).
fn whole(path: &Path, message: String) -> ParseProblem {
    ParseProblem {
        file: path.to_string_lossy().into_owned(),
        task: None,
        line: 1,
        message,
    }
}

/// TEXT, the file at PATH of KIND, checked as fields: every problem, none when it may be adopted.
pub(super) fn problems(kind: RecordKind, path: &Path, text: &str) -> Vec<ParseProblem> {
    let shown = path.to_string_lossy();
    match kind {
        RecordKind::Plans => record::parse_plan(text, &shown).err().unwrap_or_default(),
        RecordKind::Specs | RecordKind::Decisions => {
            record::parse_spec(text, &shown).err().unwrap_or_default()
        }
        // a ledger is notes (its head and sections): any text parses
        RecordKind::Ledgers => Vec::new(),
        _ => vec![whole(
            path,
            "only a plan, its ledger, a spec or a decision record is adopted as a view".into(),
        )],
    }
}

/// PATHS (plans, specs and decision records under ROOT, the org folder) adopted; DRY_RUN reads and reports, writes
/// nothing.  A `*.ledger.md` is refused by its name unless LEDGERS asks for ledgers.
pub async fn adopt(
    db: &CoordDb,
    root: &Path,
    paths: &[PathBuf],
    dry_run: bool,
    ledgers: bool,
) -> villa::Result<AdoptReport> {
    let mut report = AdoptReport::default();
    for path in paths {
        if !path.starts_with(root) {
            report
                .problems
                .push(whole(path, format!("not under {}", root.display())));
            continue;
        }
        let ledger_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".ledger.md"));
        if ledger_name && !ledgers {
            report.problems.push(whole(
                path,
                "a ledger is not adopted until the user turns that on \
                 (`ratatoskr records adopt --ledgers`)"
                    .into(),
            ));
            continue;
        }
        let Some(kind) = structure::kind_by_path(path) else {
            report.problems.push(whole(
                path,
                "not a plan, spec or decision record (by its path)".into(),
            ));
            continue;
        };
        let text = match crate::fsio::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                report.problems.push(whole(path, e.to_string()));
                continue;
            }
        };
        let found = problems(kind, path, &text);
        if !found.is_empty() {
            report.problems.extend(found);
            continue;
        }
        if dry_run {
            report.adopted.push(Adopted {
                path: path.clone(),
                entity: None,
                pieces: 0,
            });
            continue;
        }
        structure::apply_text_as(db, path, kind, &text, user_meta("records/adopt")).await?;
        let live = pieces(db, path).await.map_err(villa_err)?;
        let ledger = kind == RecordKind::Ledgers;
        let ns: Vec<i64> = live
            .iter()
            .filter(|p| {
                p.data["records"]["view"] != json!(true)
                    || (ledger && p.data["kind"] != json!("ledger"))
            })
            .map(|p| p.n)
            .collect();
        // a ledger's notes are about the plan beside it (`<x>.ledger.md` → `<x>.md`), when that plan is in the graph
        let plan_piece = if ledger {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let plan = path.with_file_name(name.replace(".ledger.md", ".md"));
            pieces(db, &plan)
                .await
                .map_err(villa_err)?
                .into_iter()
                .find(|p| p.role == "head")
        } else {
            None
        };
        let plan_head = plan_piece.as_ref().map(|p| p.n);
        let plan_id = plan_piece.map(|p| p.id);
        let all: Vec<i64> = live.iter().map(|p| p.n).collect();
        if !ns.is_empty() || plan_head.is_some() {
            db.write(user_meta("records/adopt"), move |tx| {
                let mut patch = json!({"records": {"view": true}});
                if ledger {
                    patch["kind"] = json!("ledger");
                }
                for n in ns {
                    entity::update(
                        tx,
                        n,
                        None,
                        Changes {
                            data_patch: Some(patch.clone()),
                            ..Default::default()
                        },
                    )?;
                }
                if let Some(head) = plan_head {
                    for n in all {
                        urdr::graph::link::add(
                            tx,
                            n,
                            "about",
                            head,
                            None,
                            urdr::graph::entity::Origin::Recorded,
                            None,
                        )?;
                    }
                }
                Ok(())
            })
            .await
            .map_err(|e| villa_err(fail(e)))?;
        }
        // a ledger's `Moved …` bullets are `move` records, so the overlap forecast compares moved files at their new paths
        if ledger {
            super::moves::record(db, path, plan_id, &text).await?;
        }
        // the hub may write the file from now on (its notice is this adoption)
        kv_put(
            db,
            vec![(adopted_key(path), Some(root.to_string_lossy().into_owned()))],
        )
        .await
        .map_err(villa_err)?;
        let head = live.first().map(|p| p.id.clone());
        if let Some(entity) = head.clone() {
            super::render::render_view(
                db,
                &ViewEntry {
                    path: path.clone(),
                    entity,
                    last_render: None,
                },
            )
            .await?;
        }
        report.adopted.push(Adopted {
            path: path.clone(),
            entity: head,
            pieces: live.len() as u64,
        });
    }
    Ok(report)
}

/// Every view file the graph holds, by path.
pub async fn views(db: &CoordDb) -> villa::Result<Vec<ViewEntry>> {
    let rows: Vec<(String, String)> = db
        .read(|c| {
            let mut st = c.prepare(
                "select json_extract(data, '$.records.file'), id from entity \
                 where retired_tx is null and json_extract(data, '$.records.view') = 1 \
                 and json_extract(data, '$.records.seq') = 0 order by 1",
            )?;
            Ok(st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .map_err(|e| villa_err(fail(e)))?;
    let mut out = Vec::with_capacity(rows.len());
    for (path, entity) in rows {
        let path = PathBuf::from(path);
        let last_render = super::render::renders(db, &path).await?.into_iter().next();
        out.push(ViewEntry {
            path,
            entity,
            last_render,
        });
    }
    Ok(out)
}

/// Whether the file at PATH is an adopted view.
pub async fn is_view(db: &CoordDb, path: &Path) -> villa::Result<bool> {
    Ok(pieces(db, path)
        .await
        .map_err(villa_err)?
        .first()
        .is_some_and(|p| p.data["records"]["view"] == json!(true)))
}

/// Why a hub-run agent may not write the file at PATH (§5.0; its ACP `fs/write_text_file`): an adopted view is written
/// from its records only, so the answer names the tools that change them.  `None` for any other file.
pub async fn view_refusal(db: &CoordDb, path: &Path) -> villa::Result<Option<String>> {
    if !is_view(db, path).await? {
        return Ok(None);
    }
    Ok(Some(format!(
        "{} is a view of its records, written from them only: change a task with task_write (or plan_write), \
         a spec or decision with records_write, and the file follows",
        path.display()
    )))
}

#[cfg(test)]
pub(crate) mod tests;
