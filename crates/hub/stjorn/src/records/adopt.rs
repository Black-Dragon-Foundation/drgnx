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
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use urdr::graph::{Class, TxMeta};

/// One file adopted: its head entity and how many pieces it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adopted {
    pub path: PathBuf,
    pub entity: Option<String>,
    pub pieces: u64,
    /// The keys of a memory file's header that the record does not keep.
    pub not_kept: Vec<String>,
    /// The ids of the records that the file makes, changes and retires.
    pub created: Vec<String>,
    pub updated: Vec<String>,
    pub retired: Vec<String>,
}

impl From<Adopted> for runstav::methods::records::AdoptedFile {
    fn from(a: Adopted) -> Self {
        Self {
            path: a.path.to_string_lossy().into_owned(),
            entity: a.entity,
            pieces: a.pieces,
            not_kept: a.not_kept,
            created: a.created,
            updated: a.updated,
            retired: a.retired,
        }
    }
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

/// The file at PATH that the store refused (E), as the report names it; a failure that is not a refusal ends the run.
fn left_out(path: &Path, e: villa::Error) -> villa::Result<ParseProblem> {
    match e.kind() {
        villa::Kind::Invalid | villa::Kind::Refused => {
            Ok(whole(path, format!("left out: {}", e.message())))
        }
        _ => Err(e),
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
/// nothing.  A `*.ledger.md` is refused by its name unless LEDGERS asks for ledgers.  A file that the deny list keeps out
/// is refused unread, with the reason: the mirrors' worker adopts too, and it does not ask before.
pub async fn adopt(
    lane: &super::mirror::MirrorLane,
    db: &CoordDb,
    root: &Path,
    paths: &[PathBuf],
    dry_run: bool,
    ledgers: bool,
) -> villa::Result<AdoptReport> {
    let mut report = AdoptReport::default();
    // the records that an earlier file of this run writes: a dry run writes nothing, so both runs ask this
    let mut claimed = BTreeSet::new();
    for path in paths {
        let one = Run {
            lane,
            db,
            root,
            dry_run,
            ledgers,
        };
        if let Err(e) = one.file(path, &mut claimed, &mut report).await {
            // the report of the files before this one is not lost
            report.problems.push(whole(path, format!("failed: {e}")));
        }
    }
    Ok(report)
}

/// Why SEEN's records are another file's in this run; none when they are not.
fn taken(seen: &structure::Foreseen, claimed: &BTreeSet<String>) -> Option<String> {
    let other: Vec<&str> = seen
        .ids
        .iter()
        .filter(|id| claimed.contains(*id))
        .map(String::as_str)
        .collect();
    (!other.is_empty()).then(|| {
        format!(
            "left out: another file of this run writes the records {}",
            other.join(", ")
        )
    })
}

/// The time that the records are compared with: the file's last change, or the last move of its mirror when that is
/// earlier (seconds since the epoch).
async fn time_of(db: &CoordDb, path: &Path) -> villa::Result<f64> {
    let changed = eitri::fs::metadata_async(path)
        .await
        .and_then(|m| m.modified())?;
    let changed = changed
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let shown = path.to_string_lossy().into_owned();
    let mirrored: Option<f64> = db
        .read(move |c| {
            Ok(
                c.query_row("select max(at) from mirror where path = ?1", [shown], |r| {
                    r.get(0)
                })?,
            )
        })
        .await
        .map_err(|e| villa_err(fail(e)))?;
    Ok(mirrored.map_or(changed, |at| changed.min(at)))
}

/// What one run of the adoption works with.
struct Run<'a> {
    lane: &'a super::mirror::MirrorLane,
    db: &'a CoordDb,
    root: &'a Path,
    dry_run: bool,
    ledgers: bool,
}

impl Run<'_> {
    /// The file at PATH adopted, or named in REPORT with why not. CLAIMED gains the records that it writes.
    async fn file(
        &self,
        path: &PathBuf,
        claimed: &mut BTreeSet<String>,
        report: &mut AdoptReport,
    ) -> villa::Result<()> {
        let Run {
            lane,
            db,
            root,
            dry_run,
            ledgers,
        } = *self;
        if !path.starts_with(root) {
            report
                .problems
                .push(whole(path, format!("not under {}", root.display())));
            return Ok(());
        }
        if let Some(why) = lane.refusal(path).await? {
            report.problems.push(whole(path, why));
            return Ok(());
        }
        let ledger_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".ledger.md"));
        if ledger_name && !ledgers {
            report.problems.push(whole(
                path,
                "a ledger is not adopted until the user turns that on \
                 (`drgnx records adopt --ledgers`)"
                    .into(),
            ));
            return Ok(());
        }
        // a memory file or a research file: one record per file (and the research's sources and findings), then a mirror
        if let Some(row_kind) = super::memories::mirror_kind_of(root, path) {
            let text = match eitri::fs::read_to_string_async(path).await {
                Ok(t) => t,
                Err(e) => {
                    report.problems.push(whole(path, e.to_string()));
                    return Ok(());
                }
            };
            let found = super::memories::problems(row_kind, path, &text);
            if !found.is_empty() {
                report.problems.extend(found);
                return Ok(());
            }
            let since = time_of(db, path).await?;
            let seen = match super::memories::foresee(db, path, row_kind, &text, since).await {
                Ok(seen) => seen,
                Err(e) => {
                    report.problems.push(left_out(path, e)?);
                    return Ok(());
                }
            };
            if let Some(why) = taken(&seen, claimed) {
                report.problems.push(whole(path, why));
                return Ok(());
            }
            if let Some(why) = structure::kept_out(&seen) {
                // the write's own refusal says more, as for a forgotten memory: it is asked first and keeps nothing
                let own = super::memories::adopt_file(lane, db, root, path, row_kind, &text, false);
                report.problems.push(match own.await {
                    Ok(_) => whole(path, why),
                    Err(e) => left_out(path, e)?,
                });
                return Ok(());
            }
            let not_kept = super::memories::not_kept(row_kind, &text);
            let keep = !dry_run;
            let made =
                super::memories::adopt_file(lane, db, root, path, row_kind, &text, keep).await;
            let made = match made {
                Ok(made) => made,
                Err(e) => {
                    report.problems.push(left_out(path, e)?);
                    return Ok(());
                }
            };
            report.adopted.push(Adopted {
                path: path.clone(),
                entity: keep.then_some(made.entity),
                pieces: if keep { made.pieces } else { 0 },
                not_kept,
                created: seen.created,
                updated: seen.updated,
                retired: seen.retired,
            });
            claimed.extend(seen.ids);
            return Ok(());
        }
        let Some(kind) = structure::kind_by_path(path) else {
            report.problems.push(whole(
                path,
                "not a plan, spec or decision record (by its path)".into(),
            ));
            return Ok(());
        };
        let text = match eitri::fs::read_to_string_async(path).await {
            Ok(t) => t,
            Err(e) => {
                report.problems.push(whole(path, e.to_string()));
                return Ok(());
            }
        };
        let found = problems(kind, path, &text);
        if !found.is_empty() {
            report.problems.extend(found);
            return Ok(());
        }
        let since = time_of(db, path).await?;
        let seen = structure::foresee(db, path, kind, &text, since).await?;
        if let Some(why) = taken(&seen, claimed).or_else(|| structure::kept_out(&seen)) {
            report.problems.push(whole(path, why));
            return Ok(());
        }
        let applied = structure::apply_or_rehearse(
            db,
            path,
            kind,
            &text,
            user_meta("records/adopt"),
            !dry_run,
        )
        .await;
        if let Err(e) = applied {
            report.problems.push(left_out(path, e)?);
            return Ok(());
        }
        if dry_run {
            report.adopted.push(Adopted {
                path: path.clone(),
                entity: None,
                pieces: 0,
                not_kept: Vec::new(),
                created: seen.created,
                updated: seen.updated,
                retired: seen.retired,
            });
            claimed.extend(seen.ids);
            return Ok(());
        }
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
            not_kept: Vec::new(),
            created: seen.created,
            updated: seen.updated,
            retired: seen.retired,
        });
        claimed.extend(seen.ids);
        Ok(())
    }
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
        "{} is a mirror of its records, written from them only: change a task with `work op=task_update` (or plan_write), \
         a spec or decision with records_write, and the file follows",
        path.display()
    )))
}

#[cfg(test)]
pub(crate) mod tests;
