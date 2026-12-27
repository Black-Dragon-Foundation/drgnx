//! Adoption (`docs/develop/records.md`, "Records and their mirrors"): a plan, its ledger, a spec or a decision record
//! file becomes the graph's records once, and from then on the file is a mirror of them (a ledger's head and sections
//! are notes, `data.kind = "ledger"`, each `about` the plan beside it).  Its text is read, parsed into fields
//! (`saga::record`), its status words mapped (`review` is `in-review`), and a file with any word that maps to no
//! status is refused whole, every problem named.  An adopted file is a `mirror` row ([`super::mirror`]): the walker
//! imports it no more, its pieces carry the row's index mark `data.records.mirror` (the tracker's ready query takes
//! its tasks), it is rendered from the records and a hand edit reaches them through the mirror's moves.

use super::mirror::State;
use super::structure::{self, villa_of as villa_err};
use super::{RecordKind, pieces};
use crate::coord::fail;
use norn::recorded;
use norn::store::{CoordDb, CoordError, WTx};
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
    /// What else the user sees of it: each change of a state, each new card, and a file that is written again.
    pub effects: Vec<String>,
}

/// The effect of a file that the adoption writes again.
pub(super) const WRITTEN_AGAIN: &str = "the file is written again from its records";

/// The ids of the records that are born in TX, and a line for each state that it changes and each card that it makes:
/// what a run reports, read in the transaction itself, so a dry run names what the real run does.
pub(super) fn seen_in(tx: &mut WTx<'_>) -> Result<(Vec<String>, Vec<String>), CoordError> {
    let id = tx.id();
    let born = {
        let mut st = tx.sql().prepare(
            "select id from entity where created_tx = ?1 and kind not in ('move', 'card') order by n",
        )?;
        st.query_map([id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let moved: Vec<(String, Option<String>, Option<String>)> = {
        // the first state that the tx replaced is the state before it
        let mut st = tx.sql().prepare(
            "select e.id, h.status, e.status, min(h.ver) from entity e \
             join entity_hist h on h.n = e.n and h.tx_to = ?1 \
             where e.updated_tx = ?1 and e.created_tx <> ?1 group by e.n order by e.n",
        )?;
        st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?
    };
    let word = |s: Option<String>| s.unwrap_or_else(|| "none".into());
    let mut effects: Vec<String> = moved
        .into_iter()
        .filter(|(_, was, is)| was != is)
        .map(|(id, was, is)| format!("state: {id} {} -> {}", word(was), word(is)))
        .collect();
    let mut st = tx
        .sql()
        .prepare("select coalesce(title, '') from card where tx = ?1 order by id")?;
    for title in st.query_map([id], |r| r.get::<_, String>(0))? {
        effects.push(format!("card: {}", title?));
    }
    Ok((born, effects))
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
            effects: a.effects,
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
            let row = super::mirror::state(db, path).await?;
            if self.mirrored(path, &text, row.as_ref(), report).await? {
                return Ok(());
            }
            let known = known(row.as_ref(), &text);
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
            let apply = known != Some(true);
            if let Some(why) = refused(&seen, known) {
                // the write's own refusal says more, as for a forgotten memory: it is asked first and keeps nothing
                let own = super::memories::adopt_file(
                    lane, db, root, path, row_kind, &text, false, apply,
                );
                report.problems.push(match own.await {
                    Ok(_) => whole(path, why),
                    Err(e) => left_out(path, e)?,
                });
                return Ok(());
            }
            let not_kept = super::memories::not_kept(row_kind, &text);
            let keep = !dry_run;
            let made =
                super::memories::adopt_file(lane, db, root, path, row_kind, &text, keep, apply)
                    .await;
            let made = match made {
                Ok(made) => made,
                Err(e) => {
                    report.problems.push(left_out(path, e)?);
                    return Ok(());
                }
            };
            not_written(path, made.written, report);
            report.adopted.push(Adopted {
                path: path.clone(),
                entity: keep.then_some(made.entity),
                pieces: if keep { made.pieces } else { 0 },
                not_kept,
                // a research's sources and findings are records of the file too
                created: made.born,
                updated: if apply { seen.updated } else { Vec::new() },
                retired: seen.retired,
                effects: made.effects,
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
        let row = super::mirror::state(db, path).await?;
        if self.mirrored(path, &text, row.as_ref(), report).await? {
            return Ok(());
        }
        let known = known(row.as_ref(), &text);
        let since = time_of(db, path).await?;
        let seen = structure::foresee(db, path, kind, &text, since).await?;
        if let Some(why) = taken(&seen, claimed).or_else(|| refused(&seen, known)) {
            report.problems.push(whole(path, why));
            return Ok(());
        }
        let apply = known != Some(true);
        let keep = !dry_run;
        let (ops, data, home) = structure::prepare(db, path, kind, &text).await?;
        let ledger = kind == RecordKind::Ledgers;
        // a ledger's notes are about the plan beside it (`<x>.ledger.md` → `<x>.md`), when that plan is in the graph
        let plan = ledger.then(|| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            path.with_file_name(name.replace(".ledger.md", ".md"))
        });
        let (file, body) = (path.clone(), text.clone());
        // a plan of this run that a dry run rolled back is not in the graph: a ledger beside it is told of it all the same
        let with_run = plan
            .as_ref()
            .is_some_and(|plan| report.adopted.iter().any(|a| a.path == *plan));
        // one transaction: the records, their marks and links, and the mirror's row
        let import = move |tx: &mut WTx<'_>| {
            let mut ledger_says = Vec::new();
            if apply {
                let home = home.of(tx)?;
                structure::apply_in(tx, &ops, &data, Class::User, home)?;
            }
            let live = super::pieces_in(tx.sql(), &file)?;
            if apply && ledger {
                let plan_head = match &plan {
                    Some(plan) => super::pieces_in(tx.sql(), plan)?
                        .into_iter()
                        .find(|p| p.role == "head"),
                    None => None,
                };
                // the mirror mark is the mirror's transition's; a ledger's pieces are notes
                for p in live.iter().filter(|p| p.data["kind"] != json!("ledger")) {
                    recorded::mark(tx, p.n, json!({"kind": "ledger"}))?;
                }
                if let Some(head) = &plan_head {
                    for p in &live {
                        recorded::link(
                            tx,
                            p.n,
                            "about",
                            head.n,
                            urdr::graph::entity::Origin::Recorded,
                            None,
                        )?;
                    }
                }
                // a ledger's `Moved …` bullets are `move` records, so the overlap forecast compares moved files at
                // their new paths
                let plan_id = plan_head.as_ref().map(|p| p.id.as_str());
                let moved = super::moves::record_in(tx, &file, plan_id, &body)?;
                if moved > 0 {
                    ledger_says.push(format!("{moved} move records of its `Moved` lines"));
                }
                if plan_head.is_some() || with_run {
                    ledger_says.push("its notes are about the plan beside it".to_owned());
                }
            }
            let head = live.first().map(|p| p.id.clone());
            let (born, mut effects) = seen_in(tx)?;
            effects.append(&mut ledger_says);
            Ok((head.clone(), (head, live.len() as u64, (born, effects))))
        };
        let made = super::mirror::adopt_in(
            lane,
            db,
            path,
            &super::kind_name(kind),
            Some(root),
            user_meta("records/adopt"),
            keep,
            saga::view::digest(&text),
            import,
        )
        .await;
        let (render, (head, pieces, (born, mut effects)), written) = match made {
            Ok(made) => made,
            Err(e) => {
                report.problems.push(left_out(path, e)?);
                return Ok(());
            }
        };
        if render.is_some() {
            effects.push(WRITTEN_AGAIN.to_owned());
        }
        not_written(path, written, report);
        report.adopted.push(Adopted {
            path: path.clone(),
            entity: if keep { head } else { None },
            pieces: if keep { pieces } else { 0 },
            not_kept: Vec::new(),
            created: born,
            updated: if apply { seen.updated } else { Vec::new() },
            retired: if apply { seen.retired } else { Vec::new() },
            effects,
        });
        claimed.extend(seen.ids);
        Ok(())
    }

    /// Whether the file at PATH (TEXT) has a mirror that is live (ROW): the mirror is the one way from that file to its
    /// records, with its holds, so the run writes nothing and REPORT names the file.
    async fn mirrored(
        &self,
        path: &Path,
        text: &str,
        row: Option<&State>,
        report: &mut AdoptReport,
    ) -> villa::Result<bool> {
        match row {
            None | Some(State::Detached { .. }) => Ok(false),
            Some(State::Clean { rendered, .. }) if *rendered == saga::view::digest(text) => {
                let entity = super::mirror::head(self.db, path).await?;
                let held = pieces(self.db, path).await.map_err(villa_err)?;
                report.adopted.push(Adopted {
                    path: path.to_path_buf(),
                    entity,
                    pieces: held.len() as u64,
                    not_kept: Vec::new(),
                    created: Vec::new(),
                    updated: Vec::new(),
                    retired: Vec::new(),
                    effects: Vec::new(),
                });
                Ok(true)
            }
            Some(state) => {
                report.problems.push(whole(
                    path,
                    format!(
                        "left out: the file is a mirror already ({}): a change of it reaches the records through the \
                         mirror, not through adopt",
                        state.word()
                    ),
                ));
                Ok(true)
            }
        }
    }
}

/// Whether TEXT is a text that the hub itself wrote into the file of the ended mirror ROW; none when the file was never
/// a mirror, or the row names no text.
fn known(row: Option<&State>, text: &str) -> Option<bool> {
    match row {
        Some(State::Detached { renders, .. }) if !renders.is_empty() => {
            Some(renders.contains(&saga::view::digest(text)))
        }
        _ => None,
    }
}

/// Why the records of SEEN keep its file from being adopted (KNOWN: [`known`]); none when nothing does.
fn refused(seen: &structure::Foreseen, known: Option<bool>) -> Option<String> {
    match known {
        // the file says nothing new: the records stand, and there is nothing to make from an earlier text
        Some(true) if seen.deleted.is_empty() && !seen.created.is_empty() => Some(format!(
            "left out: the file holds an earlier text of its mirror, and the records {} that it names are not there: \
             nothing is made from an old text",
            seen.created.join(", ")
        )),
        Some(true) if seen.deleted.is_empty() => None,
        Some(_) => structure::kept_out(seen),
        None => structure::kept_out(seen).or_else(|| structure::would_take(seen)),
    }
}

/// The file at PATH named in REPORT when its records and its mirror are written and the file is not (WRITTEN).
fn not_written(path: &Path, written: villa::Result<()>, report: &mut AdoptReport) {
    if let Err(e) = written {
        report.problems.push(whole(
            path,
            format!(
                "the records and the mirror are written, and the file is not: {e} (it is written at the hub's next \
                 start)"
            ),
        ));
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
            "memory op=write (or memory op=forget)"
        } else {
            "memory op=research_write (or memory op=research_finding)"
        };
        return Ok(Some(format!(
            "{} is a mirror of its record, written from it only: change it with {tool}, and the file follows",
            path.display()
        )));
    }
    Ok(Some(format!(
        "{} is a mirror of its records, written from them only: change a task with `work op=task_update` (or `work op=plan_write`), \
         a spec or decision with `work op=records_write`, and the file follows",
        path.display()
    )))
}

#[cfg(test)]
pub(crate) mod tests;
