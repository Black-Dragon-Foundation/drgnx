//! The personal-file opt-in applied (Task 9b; answer 2, call 8, question 5): on `graph/privacy {reload}`, at the
//! hub's start and whenever `personal-notes-allow.json` or `personal-notes-deny.json` changes, by the user's commands
//! or by anything else (any same-uid process can write them, M9b2-11).
//!
//! - **The applied state** (`meta` [`APPLIED_KEY`]: the opt-ins, the user's own deny entries and the ignored entries,
//!   as last applied) is written here only, in a user-class tx (the `privacy:` key guard, [`register`]).
//! - **What the list now denies goes:** every entity one of whose paths ([`deny::paths_of`]: its source, the path in
//!   its id, `data.path`) is absolute and denied by the list just loaded is retired with its links and excised (all
//!   fields, every version, FTS, vectors, the coordination blankers), and the store is scrubbed. That covers a
//!   revoked opt-in (soft tier again), a new deny entry (hard tier) and a change made while the hub was down. Added
//!   opt-ins need nothing: the next scan reads them.
//! - **Every change is announced:** an `event` row in the same tx as the applied state ("personal-file opt-ins
//!   changed: +X / −Y", counts only, never a path), and [`PrivacyReport::notice`] for the hub to send its editors.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use urdr::graph::excise::{self, Target};
use urdr::graph::guard::{self, Guard};
use urdr::graph::schema::SENTINEL;
use urdr::graph::{Class, TxMeta, WriteError, WriterHandle, entity, link, search};

use crate::deny::{self, DenyList, EntryKind, SharedDeny, Source, Verdict};
use crate::store::CoordError;
use crate::write::event::{self, Event, EventKind};

/// The `meta` key of the applied state. Nothing but [`apply`] writes it.
pub const APPLIED_KEY: &str = "privacy:applied";

/// The `meta` keys only the user's class writes (the applied state).
pub const KEY_PREFIX: &str = "privacy:";

/// The excise's reason in `excise_log`.
pub const REASON: &str = "personal-file opt-in revoked";

/// The guard's refusal of a `privacy:` key from any other class.
pub const PRIVACY_IS_THE_USERS: &str = "the personal-file opt-ins are the user's";

/// The refusal that rolls back [`apply`]'s read in the writer when the list denies nothing stored.
const NOTHING_DENIED: &str = "nothing stored is denied";

/// What applying a change of the opt-ins did.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrivacyReport {
    pub added: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    /// Entries the hard tier or the shape rules rejected.
    pub ignored: Vec<String>,
    pub excised: u64,
    /// The backups and set-aside copies ([`deletable_copies_in`]) that still hold an excised value: listed, never
    /// deleted here; the user's revoke command deletes them after asking ([`delete_copies_in`]).
    pub backups_holding: Vec<PathBuf>,
    /// The exports that still hold one: the user's own files, only listed.
    #[serde(default)]
    pub exports_holding: Vec<PathBuf>,
    /// The files of the older folders of the hub's other stores that hold one: only listed ([`OLDER_GOES`]).
    #[serde(default)]
    pub older_holding: Vec<PathBuf>,
    /// The user's own deny entries added and removed (`kind:path`).
    #[serde(default)]
    pub denied_added: Vec<String>,
    #[serde(default)]
    pub denied_removed: Vec<String>,
    /// The notice's text when something changed (it was written as an `event` row); `None` when nothing did.
    #[serde(default)]
    pub notice: Option<String>,
}

/// What [`tick`] has applied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Watch {
    /// The generation of the list that was applied last ([`SharedDeny::changes`]). None before the first tick has applied
    /// one (at the hub's start, against the applied state in `meta`).
    pub applied: Option<u64>,
    /// The last failure said, so a store that stays unready is said once.
    pub failed: Option<String>,
}

/// Put the opt-in's class rule into GUARD: `meta` keys `privacy:*` are the user's.
pub fn register(guard: &mut Guard) {
    guard::register_key_prefix(guard, KEY_PREFIX, Class::User, PRIVACY_IS_THE_USERS);
}

/// The applied state, as `meta` keeps it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Applied {
    #[serde(default)]
    opt_ins: Vec<String>,
    #[serde(default)]
    denied: Vec<String>,
    #[serde(default)]
    ignored: Vec<String>,
}

impl Applied {
    /// DENY's state after OLD: the opt-ins that open something (an opt-in in the hard tier is ignored) and those of OLD
    /// whose file is not there now, its user entries and its warnings.
    fn of(b: &saman::Blocking, deny: &DenyList, old: &[String]) -> Applied {
        let shown = |p: &PathBuf| p.to_string_lossy().into_owned();
        let open = deny
            .opt_ins()
            .iter()
            .filter(|p| deny.check(b, p) == Verdict::OptedIn)
            .map(shown);
        let kept = deny.absent().iter().filter(|p| deny.keeps(b, p));
        let opt_ins = open
            .chain(kept.map(shown).filter(|p| old.contains(p)))
            .collect();
        let denied = deny
            .user_entries()
            .iter()
            .map(|e| {
                let kind = match e.kind {
                    EntryKind::File => "file",
                    EntryKind::Folder => "folder",
                    EntryKind::Glob => "glob",
                };
                format!("{kind}:{}", e.path.to_string_lossy())
            })
            .collect();
        Applied {
            opt_ins,
            denied,
            ignored: deny.warnings().to_vec(),
        }
    }
}

/// What is in NEW and not in OLD.
fn minus(new: &[String], old: &[String]) -> Vec<String> {
    let old: BTreeSet<&String> = old.iter().collect();
    new.iter().filter(|s| !old.contains(s)).cloned().collect()
}

/// An entity the list now denies.
struct Found {
    n: i64,
    id: String,
    /// The path of its source, when it has one (its `parsed_file` row goes).
    source: Option<String>,
}

/// Whether one of the absolute paths the record carries is denied by DENY. A relative path (a `file:` id of a code
/// file, `~/…`) is not looked at: the doors refuse those, and what a door let in is not removed for its form. Nor is an
/// opted-in file that is not there now ([`DenyList::keeps`]): the user did not take its entry out.
pub(crate) fn carries_denied(
    b: &saman::Blocking,
    deny: &DenyList,
    source: Option<&str>,
    id: &str,
    data: &Value,
) -> bool {
    let source = source.and_then(Source::parse).unwrap_or(Source::Recorded);
    deny::paths_of(&source, id, data)
        .iter()
        .filter(|p| p.is_absolute())
        .any(|p| path_denied(b, deny, p))
}

/// Whether DENY keeps the absolute PATH of a record out.
pub(crate) fn path_denied(b: &saman::Blocking, deny: &DenyList, path: &Path) -> bool {
    matches!(deny.check(b, path), Verdict::Denied { .. }) && !deny.keeps(b, path)
}

/// The applied state in C (none when never applied).
fn applied_in(c: &urdr::Connection) -> Result<Applied, urdr::SqliteError> {
    let text: Option<String> = match c.query_row(
        "select value from meta where key = ?1",
        [APPLIED_KEY],
        |r| r.get(0),
    ) {
        Ok(v) => v,
        Err(urdr::SqliteError::QueryReturnedNoRows) => None,
        Err(e) => return Err(e),
    };
    Ok(text
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default())
}

/// The entities of C that carry a path DENY denies, except those already retired and excised since.
fn denied_in(
    b: &saman::Blocking,
    c: &urdr::Connection,
    deny: &DenyList,
) -> Result<Vec<Found>, urdr::SqliteError> {
    let mut stmt = c.prepare(
        "select e.n, e.id, e.source, e.data from entity e \
         where (e.source is not null or e.id glob '*:/*' or json_extract(e.data, '$.path') is not null) \
           and not (e.retired_tx is not null \
                    and exists (select 1 from excise_log x where x.target = e.id and x.tx >= e.retired_tx))",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (n, id, source, data) = row?;
        let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
        if carries_denied(b, deny, source.as_deref(), &id, &data) {
            let source = source
                .as_deref()
                .and_then(Source::parse)
                .and_then(|s| match s {
                    Source::File(p) | Source::Spec(p) => Some(p.to_string_lossy().into_owned()),
                    _ => None,
                });
            out.push(Found { n, id, source });
        }
    }
    Ok(out)
}

/// What [`apply`] read in the writer: the applied state, and the entities the list now denies.
type Read = (Applied, Vec<Found>);

/// The user's tx: the files are the user's, whoever wrote them.
fn meta() -> TxMeta {
    TxMeta::new("user", Class::User, "privacy")
}

fn now() -> f64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// The notice's text: counts only, never a path (an agent may read the event log).
fn notice_text(r: &PrivacyReport) -> String {
    let mut text = format!(
        "personal-file opt-ins changed: +{} / −{}",
        r.added.len(),
        r.removed.len()
    );
    if !(r.denied_added.is_empty() && r.denied_removed.is_empty()) {
        text.push_str(&format!(
            "; your deny list: +{} / −{}",
            r.denied_added.len(),
            r.denied_removed.len()
        ));
    }
    if !r.ignored.is_empty() {
        text.push_str(&format!("; {} ignored", r.ignored.len()));
    }
    if r.excised > 0 {
        text.push_str(&format!("; {} excised", r.excised));
    }
    text
}

fn coord(e: CoordError) -> WriteError {
    match e {
        CoordError::Refused(t) => WriteError::Refused(t),
        CoordError::Missing(t) => WriteError::Missing(t),
        CoordError::Conflict(t) => WriteError::Refused(t),
        other => WriteError::Sql(other.to_string()),
    }
}

/// Retire the entities FOUND and their current links, and forget their source files' `parsed_file` rows (so a
/// later opt-in reads the file again), in TX.
fn retire_all(
    tx: &mut urdr::graph::Tx<'_>,
    found: &[(i64, Option<String>)],
) -> Result<(), WriteError> {
    for (n, _) in found {
        // two plain lookups, not `src = ?1 or dst = ?1`: SQLite 3.53.2 plans that OR as a covering-index loop
        // and fails with "internal query planner error"
        let links: Vec<(i64, String, i64)> = {
            let mut stmt = tx.sql().prepare(
                "select src, kind, dst from link where src = ?1 and tx_to = ?2 \
                 union select src, kind, dst from link where dst = ?1 and tx_to = ?2",
            )?;
            stmt.query_map((n, SENTINEL), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?
        };
        for (src, kind, dst) in links {
            link::retire(tx, src, &kind, dst)?;
        }
        entity::retire(tx, *n)?;
    }
    for path in found.iter().filter_map(|(_, s)| s.as_deref()) {
        crate::parsed::drop_file_and_spec(tx, path)?;
    }
    Ok(())
}

/// The held copy of the file at PATH forgotten (it is gone, or was removed).
pub fn forget_held_copy(tx: &urdr::graph::Tx<'_>, path: &str) -> Result<(), urdr::SqliteError> {
    tx.sql()
        .execute("delete from held_copy where path = ?1", [path])?;
    Ok(())
}

/// [`apply_in`] with no hub folder: the older folders of the hub's other stores are not searched.
pub async fn apply(writer: &WriterHandle, deny: Arc<DenyList>) -> villa::Result<PrivacyReport> {
    apply_in(writer, deny, None).await
}

/// Apply DENY, the list just loaded (and already in force, so no door lets back in what goes here), against the
/// applied state in `meta`: what it now denies is retired and excised, then the applied state and the notice are
/// written in one tx, then the store is scrubbed. Nothing is written when nothing changed. The caller loads DENY;
/// this reads no file but the store and, after an excise, the copies it searches: with HUB (`<state>/hub`), the older
/// folders of the hub's other stores too.
///
/// A list with a fault ([`DenyList::waits`]) is no decision of the user, and what goes does not come back: it deletes
/// nothing and leaves the applied state, so the file that is right again is compared with the last list that was.
pub async fn apply_in(
    writer: &WriterHandle,
    deny: Arc<DenyList>,
    hub: Option<&Path>,
) -> villa::Result<PrivacyReport> {
    if let Some(why) = deny.waits() {
        return Ok(PrivacyReport {
            ignored: deny.warnings().to_vec(),
            notice: Some(why),
            ..PrivacyReport::default()
        });
    }
    #[cfg(test)]
    tests::hooks::reads(writer.path());
    // What the list now denies is read, and retired, inside the writer (call 8): every write queued before this one
    // (a scan's put with the list it read before the change) has committed by then, and every write after it reads
    // DENY. A read from a pool snapshot would miss a put still in the writer, which then stayed.
    let seen: Arc<Mutex<Option<Read>>> = Arc::default();
    let (d, s) = (Arc::clone(&deny), Arc::clone(&seen));
    let retired = writer
        .write(meta(), move |tx| {
            let old = applied_in(tx.sql())?;
            // the writer's thread is no runtime's: it takes its own token
            let found = saman::entry(|b| denied_in(b, tx.sql(), &d))
                .map_err(|e| WriteError::Sql(e.to_string()))??;
            let doomed: Vec<(i64, Option<String>)> =
                found.iter().map(|f| (f.n, f.source.clone())).collect();
            *saman::lock(&s) = Some((old, found));
            if doomed.is_empty() {
                // rolled back: nothing to retire leaves no tx row
                return Err(WriteError::Refused(NOTHING_DENIED.into()));
            }
            retire_all(tx, &doomed)
        })
        .await;
    let Some((old, found)) = saman::lock(&seen).take() else {
        return Err(retired.map_or_else(
            |e| villa::Error::internal(e.to_string()),
            |_| villa::Error::internal("nothing was read"),
        ));
    };
    if let Err(e) = retired
        && !found.is_empty()
    {
        return Err(villa::Error::internal(e.to_string()));
    }
    // reads the list's opt-in paths: on a blocking class, never on a runtime worker
    let (listed, before) = (Arc::clone(&deny), old.opt_ins.clone());
    let new = saman::blocking::FS
        .run("privacy-applied", move |b| Applied::of(b, &listed, &before))
        .await?;
    let mut report = PrivacyReport {
        added: minus(&new.opt_ins, &old.opt_ins)
            .into_iter()
            .map(PathBuf::from)
            .collect(),
        removed: minus(&old.opt_ins, &new.opt_ins)
            .into_iter()
            .map(PathBuf::from)
            .collect(),
        ignored: new.ignored.clone(),
        denied_added: minus(&new.denied, &old.denied),
        denied_removed: minus(&old.denied, &new.denied),
        ..PrivacyReport::default()
    };
    if new == old && found.is_empty() {
        return Ok(report);
    }
    let mut needles = Vec::new();
    if !found.is_empty() {
        for f in &found {
            let rep = excise::excise(
                writer,
                meta(),
                Target::Entity(f.id.clone()),
                Some(excise::FIELDS.iter().map(|s| s.to_string()).collect()),
                REASON.into(),
                crate::write::blankers(),
            )
            .await
            .map_err(|e| villa::Error::internal(e.to_string()))?;
            needles.extend(rep.needles);
            report.excised += 1;
        }
    }
    let text = notice_text(&report);
    let state = serde_json::to_string(&new).map_err(|e| villa::Error::internal(e.to_string()))?;
    let data = json!({
        "privacy": true,
        "added": report.added.len(),
        "removed": report.removed.len(),
        "denied_added": report.denied_added.len(),
        "denied_removed": report.denied_removed.len(),
        "ignored": report.ignored.len(),
        "excised": report.excised,
    });
    let summary = text.clone();
    writer
        .write(meta(), move |tx| {
            guard::check_key(tx.guard(), tx.meta(), APPLIED_KEY)?;
            crate::write::meta::upsert(tx, APPLIED_KEY, &state)?;
            // an entity that the old list kept from the embedder may be allowed now
            search::vec_unskip(tx, search::SKIP_DENIED)?;
            event::event(
                tx,
                Event {
                    at: now(),
                    agent: None,
                    job: None,
                    task: None,
                    kind: EventKind::Status,
                    summary,
                    data: Some(data),
                    turn: false,
                },
            )
            .map_err(coord)?;
            Ok(())
        })
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))?;
    let mut text = text;
    if !found.is_empty() {
        if let Err(e) = excise::scrub(writer).await {
            tracing::warn!("the scrub after a personal file's excise failed: {e}");
        }
        // the byte search reads every backup, export and older store: on a blocking class, never on a runtime worker
        let data = writer.data().to_path_buf();
        let live = writer.path().to_path_buf();
        let hub = hub.map(Path::to_path_buf);
        let (deletable, holding, older, note) = saman::blocking::FS
            .run("privacy-copies", move |b| {
                #[cfg(test)]
                tests::hooks::copies(&live);
                let holding = excise::holding(b, &kept_copies(b, &data, &live), &needles);
                let mut older =
                    hub.map_or_else(Vec::new, |h| older_holding(b, &data, &h, &needles));
                let (holding, only): (Vec<PathBuf>, Vec<PathBuf>) =
                    holding.into_iter().partition(|f| !only_copy(b, &data, f));
                older.extend(only);
                let note = way_back_note(b, &data, &holding);
                (deletable_copies_in(b, &data, &live), holding, older, note)
            })
            .await?;
        for f in holding {
            if deletable.contains(&f) {
                report.backups_holding.push(f);
            } else {
                report.exports_holding.push(f);
            }
        }
        report.older_holding = older;
        // the user may have no other word of it: a change of the files by a plain write has no command that answers
        let n = in_older_folders(
            writer.data(),
            &report.older_holding,
            &report.backups_holding,
        );
        if n > 0 {
            let files = if n == 1 { "file" } else { "files" };
            text.push_str(&format!(
                "; older store folders still hold removed text ({n} {files})"
            ));
        }
        if let Some(note) = note {
            text.push_str(&format!("; {note}"));
        }
        // the copies found are the store's (`held_copy`): once the values are excised nothing could find them again,
        // so every later answer, a restart's included, offers them from these rows until they are deleted or gone
        let held = [&report.backups_holding[..], &report.older_holding[..]].concat();
        hold(writer, &held).await?;
    }
    report.notice = Some(text);
    Ok(report)
}

/// The copies FOUND holding removed text, kept in `held_copy`.
pub async fn hold(writer: &WriterHandle, found: &[PathBuf]) -> villa::Result<()> {
    if found.is_empty() {
        return Ok(());
    }
    let held: Vec<String> = found
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    writer
        .write(meta(), move |tx| {
            for p in &held {
                tx.sql().execute(
                    "insert into held_copy (path, at) values (?1, ?2) on conflict (path) do nothing",
                    (p, now()),
                )?;
            }
            Ok(())
        })
        .await
        .map(|_| ())
        .map_err(|e| villa::Error::internal(e.to_string()))
}

/// The files of the older folders of the stores of the hub's folder HUB that hold one of NEEDLES: the one search of them,
/// for an excise and for a revoke. Nothing in them is ever removed: a way back reads them. A folder that cannot be listed
/// is HUB itself: not shown to be free of the text.
pub fn older_holding(
    b: &saman::Blocking,
    data: &Path,
    hub: &Path,
    needles: &[Vec<u8>],
) -> Vec<PathBuf> {
    match runstav::stores::other_hub_files(b, data, hub) {
        Ok(files) => excise::holding(b, &files, needles),
        Err(e) => {
            tracing::warn!("the older store folders were not searched: {e}");
            vec![hub.to_path_buf()]
        }
    }
}

/// The copies HELD, as an answer names them: first those that no request removes (the files of the older folders of the
/// hub at HUB, and a `work.db` that can be the only copy of newer days), then the backups. A file of a hub store that is
/// in use now, as `update --back` can make one, is in neither: nothing there is to be removed.
pub fn split_held(
    b: &saman::Blocking,
    data: &Path,
    hub: Option<&Path>,
    held: Vec<PathBuf>,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    // a list that cannot be read says nothing about a file, so each row is named as an older one
    let others = hub.and_then(|hub| runstav::stores::other_hub_files(b, data, hub).ok());
    let (mut older, mut copies) = (Vec::new(), Vec::new());
    for f in held {
        if hub.is_some_and(|hub| f.starts_with(hub)) {
            // a folder is a search that failed
            let folder = eitri::fs::symlink_metadata(b, &f).is_ok_and(|m| m.is_dir());
            if folder || others.as_ref().is_none_or(|o| o.contains(&f)) {
                older.push(f);
            }
        } else if only_copy(b, data, &f) {
            older.push(f);
        } else {
            copies.push(f);
        }
    }
    (older, copies)
}

/// When a file of an older store folder goes, said with every answer that names one.
pub const OLDER_GOES: &str = "An older store folder still holds removed text. The next checked `drgnx update` removes \
     it when no version needs it, and no command removes it before: it can be the only copy of newer days. It stays when \
     a program wrote to it or has it open, or when the record of the install does not list it: remove it yourself then, \
     when you do not need it.";

/// How many of the files that hold removed text are in an older store folder: all of OLDER, and the `work.db` files of
/// other versions among COPIES, in the data folder DATA.
pub fn in_older_folders(data: &Path, older: &[PathBuf], copies: &[PathBuf]) -> usize {
    older.len() + copies.iter().filter(|p| of_a_version(data, p)).count()
}

/// The copies of the content of the file LIVE that the install with the data folder DATA keeps: [`excise::kept_copies_in`]
/// (the backups and the exports) and `work.db` in the folders of other versions.
pub fn kept_copies(b: &saman::Blocking, data: &Path, live: &Path) -> Vec<PathBuf> {
    let mut files = excise::kept_copies_in(b, data);
    files.extend(runstav::stores::other_work_files(b, data, live));
    files
}

/// The copies that a revoke may delete: [`kept_copies`] without the exports, which are the user's own files. A way back
/// to a version whose `work.db` is deleted is refused from then on.
pub fn deletable_copies_in(b: &saman::Blocking, data: &Path, live: &Path) -> Vec<PathBuf> {
    kept_copies(b, data, live)
        .into_iter()
        .filter(|p| !p.starts_with(data.join("export")) && !only_copy(b, data, p))
        .collect()
}

/// True when FILE is a `work.db` of another version that can be the only copy of newer days: it is named, and never
/// removed on request.
pub fn only_copy(b: &saman::Blocking, data: &Path, file: &Path) -> bool {
    of_a_version(data, file)
        && runstav::stores::work_copy(b, data, file) == runstav::stores::WorkCopy::OnlyCopy
}

/// True when FILE is a `work.db`, or a side file of one, in the folder of a version in the data folder DATA.
fn of_a_version(data: &Path, file: &Path) -> bool {
    file.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with("work.db"))
        && (file.parent() == Some(data) || file.starts_with(data.join(runstav::stores::NUMBERED)))
}

/// Said before the `work.db` of the version before is deleted, when FILES has it.
pub fn way_back_note(b: &saman::Blocking, data: &Path, files: &[PathBuf]) -> Option<&'static str> {
    files
        .iter()
        .any(|f| {
            of_a_version(data, f)
                && runstav::stores::work_copy(b, data, f) == runstav::stores::WorkCopy::Before
        })
        .then_some(WAY_BACK_LOST)
}

/// What the deletion of the `work.db` of the version before costs.
pub const WAY_BACK_LOST: &str = "One of the backups that hold the text is the work.db of the version before. Once it is \
     deleted, `drgnx update --back` is not possible.";

/// [`deletable_copies_in`] the folder of WORK_DB.
#[cfg(test)]
fn deletable_copies(b: &saman::Blocking, work_db: &Path) -> Vec<PathBuf> {
    deletable_copies_in(b, work_db.parent().unwrap(), work_db)
}

/// [`delete_copies_in`] the folder of WORK_DB.
#[cfg(test)]
fn delete_copies(b: &saman::Blocking, work_db: &Path, wanted: &[PathBuf]) -> Vec<PathBuf> {
    let listed: Vec<(PathBuf, String)> = wanted
        .iter()
        .map(|p| (p.clone(), mark(b, p).unwrap_or_default()))
        .collect();
    delete_copies_in(b, work_db.parent().unwrap(), work_db, &listed)
}

/// Delete the copies of WANTED that are [`deletable_copies_in`] the data folder DATA (anything else is left alone); those
/// deleted. Only for the user's own confirmed request (`graph/privacy {delete_copies}`); [`apply`] and [`tick`]
/// never delete: a change of the opt-in file by anything else must not cost a backup.
/// A name counts only when it is absolute with no `.` or `..`, is itself a regular file (not a link), resolves
/// (`canonicalize`) inside the resolved data folder, is one of the copies as listed, and still has the [`mark`] that
/// came with it: a file that was written or made again since it was listed is kept.
pub fn delete_copies_in(
    b: &saman::Blocking,
    data: &Path,
    live: &Path,
    wanted: &[(PathBuf, String)],
) -> Vec<PathBuf> {
    use std::path::Component;
    let Ok(real_data) = eitri::fs::canonicalize(b, data) else {
        return Vec::new();
    };
    let safe = |p: &PathBuf| {
        p.is_absolute()
            && p.components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
            && eitri::fs::symlink_metadata(b, p).is_ok_and(|m| m.is_file())
            && eitri::fs::canonicalize(b, p).is_ok_and(|real| real.starts_with(&real_data))
    };
    let wanted: Vec<&(PathBuf, String)> = wanted.iter().filter(|(p, _)| safe(p)).collect();
    let mut gone = Vec::new();
    for f in deletable_copies_in(b, data, live) {
        let Some((_, listed)) = wanted.iter().copied().find(|(p, _)| *p == f) else {
            continue;
        };
        if mark(b, &f).as_ref() != Some(listed) {
            tracing::warn!("{} stays: it is not the file that was listed", f.display());
            continue;
        }
        match eitri::fs::remove_file(b, &f) {
            Ok(()) => gone.push(f),
            Err(e) => tracing::warn!("cannot delete {}: {e}", f.display()),
        }
    }
    gone
}

/// FILE's size and change time, as one mark for a list; none when the file cannot be read.
pub fn mark(b: &saman::Blocking, file: &Path) -> Option<String> {
    let (_, len, (ino, secs, nanos)) = stamp(b, file).ok()?;
    Some(format!("{len}.{ino}.{secs}.{nanos}"))
}

/// A file's mtime, its size, and its inode with the change time of that: a repair by its permissions alone moves only the
/// time, and a save that puts another file in the place moves the inode, also in the same tick of the clock.
pub type Stamp = (SystemTime, u64, (u64, i64, i64));

/// FILE's stamp.
pub(crate) fn stamp(b: &saman::Blocking, file: &Path) -> std::io::Result<Stamp> {
    let meta = eitri::fs::metadata(b, file)?;
    Ok((meta.modified()?, meta.len(), changed(&meta)))
}

#[cfg(unix)]
fn changed(meta: &std::fs::Metadata) -> (u64, i64, i64) {
    use std::os::unix::fs::MetadataExt;
    (meta.ino(), meta.ctime(), meta.ctime_nsec())
}

#[cfg(not(unix))]
fn changed(_: &std::fs::Metadata) -> (u64, i64, i64) {
    (0, 0, 0)
}

/// The hub's tick: at the first one, and whenever another list came in force in DENY, gives the list to APPLY: [`apply`],
/// after what the hub ends first. The list is in force before this and never waits for it. The report when it changed
/// something; a failure (a store not ready yet) is tried again at the next tick.
pub async fn tick<F: Future<Output = villa::Result<PrivacyReport>>>(
    watch: &mut Watch,
    deny: &SharedDeny,
    apply: impl FnOnce(Arc<DenyList>) -> F,
) -> Option<PrivacyReport> {
    let looked = deny.look().await;
    if watch.applied == Some(looked.generation()) {
        return None;
    }
    let done = match looked.failed() {
        // the look that still runs brings its list later, and that is an event
        Some(why) => Err(why.to_owned()),
        None => apply(looked.now()).await.map_err(|e| e.to_string()),
    };
    match done {
        Ok(r) => {
            watch.applied = Some(looked.generation());
            watch.failed = None;
            r.notice.is_some().then_some(r)
        }
        Err(e) => {
            if watch.failed.as_deref() != Some(e.as_str()) {
                tracing::warn!("the personal-notes opt-ins are not applied yet: {e}");
                watch.failed = Some(e);
            }
            None
        }
    }
}

#[cfg(test)]
mod tests;
