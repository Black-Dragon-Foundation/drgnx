//! Adoption (`docs/develop/records.md`, "Records and their mirrors"): a plan, its ledger, a spec or a decision record
//! file becomes the graph's records once, and from then on the file is a mirror of them (a ledger's head and sections
//! are notes, `data.kind = "ledger"`, each `about` the plan beside it).  Its text is read, parsed into fields
//! (`saga::record`), its status words mapped (`review` is `in-review`), and a file with any word that maps to no
//! status is refused whole, every problem named.  An adopted file is a `mirror` row ([`super::mirror`]): the walker
//! imports it no more, its pieces carry the row's index mark `data.records.mirror` (the tracker's ready query takes
//! its tasks), it is rendered from the records and a hand edit reaches them through the mirror's moves.

use super::structure::{self, villa_of as villa_err};
use super::{RecordKind, pieces};
use crate::coord::fail;
use norn::recorded;
use norn::store::CoordDb;
use saga::record::{self, ParseProblem};
use serde_json::json;
use std::path::{Path, PathBuf};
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

/// The user's transaction meta for a mirror: adoption and an applied hand edit are the user's.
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
    lane: &super::mirror::MirrorLane,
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
        // a memory file or a research file: one record per file (and the research's sources and findings), then a mirror
        if let Some(row_kind) = super::memories::mirror_kind_of(root, path) {
            let text = match eitri::fs::read_to_string_async(path).await {
                Ok(t) => t,
                Err(e) => {
                    report.problems.push(whole(path, e.to_string()));
                    continue;
                }
            };
            let found = super::memories::problems(row_kind, path, &text);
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
            let made = super::memories::adopt_file(lane, db, root, path, row_kind, &text).await?;
            report.adopted.push(Adopted {
                path: path.clone(),
                entity: Some(made.entity),
                pieces: made.pieces,
            });
            continue;
        }
        let Some(kind) = structure::kind_by_path(path) else {
            report.problems.push(whole(
                path,
                "not a plan, spec or decision record (by its path)".into(),
            ));
            continue;
        };
        let text = match eitri::fs::read_to_string_async(path).await {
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
        // the mirror mark is the mirror's transition's (`mirror::attach`); a ledger's pieces are notes
        let ns: Vec<i64> = live
            .iter()
            .filter(|p| ledger && p.data["kind"] != json!("ledger"))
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
                let patch = json!({"kind": "ledger"});
                for n in ns {
                    recorded::mark(tx, n, patch.clone())?;
                }
                if let Some(head) = plan_head {
                    for n in all {
                        recorded::link(
                            tx,
                            n,
                            "about",
                            head,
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
        // the file is a mirror from now on: its row, then its render (its notice is this adoption)
        let head = live.first().map(|p| p.id.clone());
        if let Some(entity) = head.clone() {
            super::mirror::attach(lane, db, path, &entity, &super::kind_name(kind), Some(root))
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

/// After work.db was made again (its schema changed; `norn::schema::open_rule`), the graph's records come back from the
/// files: every plan, spec and decision record under ROOT (the org folder) is adopted, then every ledger (a ledger's
/// notes are about the plan beside it, so the plans go first).  The user's own switch for ledgers does not apply: they
/// were adopted before the reset, or they are not here.  A file the deny-list keeps out is never read, and a root it
/// denies adopts nothing.  Never called on its own: whoever runs it names the store (a sandbox's in a test).
pub async fn readopt(
    lane: &super::mirror::MirrorLane,
    db: &CoordDb,
    root: &Path,
    deny: &std::sync::Arc<norn::deny::DenyList>,
) -> villa::Result<AdoptReport> {
    use norn::deny::{RootVerdict, Verdict};
    let (at, deny) = (root.to_path_buf(), deny.clone());
    let paths = crate::clock::blocking(move |b| -> villa::Result<Vec<PathBuf>> {
        if let RootVerdict::Denied { .. } = deny.check_root(b, &at) {
            return Err(villa::Error::new(
                villa::Kind::Refused,
                super::PERSONAL_NOTES_REFUSAL,
            ));
        }
        let ign = super::Ignore::load(b, &at)?;
        let git = super::GitIgnore::load(b, &at)?;
        let (found, _skipped) = super::discover(b, &at, None, &ign, &git);
        let mut paths: Vec<(bool, PathBuf)> = found
            .into_iter()
            .filter(|f| {
                matches!(
                    f.kind,
                    RecordKind::Plans
                        | RecordKind::Specs
                        | RecordKind::Decisions
                        | RecordKind::Ledgers
                )
            })
            .filter(|f| matches!(deny.check(b, &f.path), Verdict::Allowed | Verdict::OptedIn))
            .map(|f| (f.kind == RecordKind::Ledgers, f.path))
            .collect();
        paths.sort();
        let mut paths: Vec<PathBuf> = paths.into_iter().map(|(_, p)| p).collect();
        // the memories and the research come back from their files too
        paths.extend(
            super::memories::discover(b, &at)
                .into_iter()
                .filter(|p| matches!(deny.check(b, p), Verdict::Allowed | Verdict::OptedIn)),
        );
        Ok(paths)
    })
    .await??;
    adopt(lane, db, root, &paths, false, true).await
}

/// Whether the file at PATH is a mirror (a row that is not detached).
pub async fn is_mirror(db: &CoordDb, path: &Path) -> villa::Result<bool> {
    Ok(super::mirror::head(db, path).await?.is_some())
}

/// Why a hub-run agent may not write the file at PATH (§5.0; its ACP `fs/write_text_file`): a mirror is written from
/// its records only, so the answer names the tools that change them.  `None` for any other file.
pub async fn mirror_refusal(db: &CoordDb, path: &Path) -> villa::Result<Option<String>> {
    if !is_mirror(db, path).await? {
        return Ok(None);
    }
    if let Some(root) = super::mirror::root_of(db, path).await?
        && let Some(kind) = super::memories::mirror_kind_of(&root, path)
    {
        let tool = if kind == super::memories::MEMORY {
            "memory_write (or memory_forget)"
        } else {
            "research_write (or finding_add)"
        };
        return Ok(Some(format!(
            "{} is a mirror of its record, written from it only: change it with {tool}, and the file follows",
            path.display()
        )));
    }
    Ok(Some(format!(
        "{} is a mirror of its records, written from them only: change a task with task_write (or plan_write), \
         a spec or decision with records_write, and the file follows",
        path.display()
    )))
}

#[cfg(test)]
pub(crate) mod tests;
