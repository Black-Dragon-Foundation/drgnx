//! The artifact tables of `runtime.db` (artifact placement spec §5.2) and their one writer: `artifact`, one row per
//! `(project, key, variant)`, and `artifact_copy`, one row per copy on a machine with its [`CopyState`] as one body.
//! [`apply`] runs [`super::transition`] and keeps its result in one transaction; [`ensure`], [`pin`] and [`used`] keep
//! the artifact row's own fields. Nothing else writes these tables (the scanner's `one-writer` row).

use std::collections::BTreeSet;

use forseti::JobTrust;
use serde::{Deserialize, Serialize};

use super::Variant;
use super::state::{CopyState, Effect, Event, absent, transition};
use crate::runners::job::Store;
use crate::runners::job::store::{db, decode, encode, row_op};

/// One artifact: what it is, the anchor digest of its first passed build, its size and cost, its strictest trust, the
/// user's pins and when a job last used it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtifactRow {
    pub project: String,
    pub key: String,
    pub variant: Variant,
    /// `image`, `command` or `fetch`.
    pub kind: String,
    /// The first use that asked for it: `ro`, `cow`, `image` or `toolchain`.
    #[serde(rename = "use")]
    pub use_: String,
    /// The content digest of its first passed build (none until one passed).
    pub digest: Option<String>,
    pub bytes: u64,
    /// The build's cost, `max(cpu_s, wall_s)`.
    pub cost_s: f64,
    /// The strictest trust of the builds that passed: it never goes down while the row lives (spec §9.2).
    pub trust: JobTrust,
    /// Why it may not go: each pin's reason (the user's pin, a worktree's).
    pub pins: BTreeSet<String>,
    pub last_used: u64,
}

/// One copy's key: the artifact and the machine.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CopyId {
    pub project: String,
    pub key: String,
    pub variant: Variant,
    pub machine: String,
}

/// EV happens to copy K at NOW: its transition, kept with the row in one transaction, and what the queue does after.
/// A refused event writes nothing. A copy with no row starts from [`super::state::absent`]; an artifact with no row is
/// not found (its consumer's entry made it, [`ensure`]).
pub fn apply(s: &mut Store, k: &CopyId, ev: Event, now: u64) -> villa::Result<Vec<Effect>> {
    let a = row(s, &k.project, &k.key, k.variant).ok_or_else(|| {
        villa::Error::not_found(format!(
            "no artifact {}:{}:{}",
            k.variant.name(),
            k.project,
            k.key
        ))
    })?;
    let before = copy(s, k).unwrap_or_else(absent);
    let (after, fx) = transition(&before, &ev, &a, &k.machine, now)?;
    let changed = after != before;
    let body = encode(&after)?;
    let anchors: Vec<_> = fx
        .iter()
        .filter_map(|e| match e {
            Effect::Anchor(b) => Some(b.clone()),
            _ => None,
        })
        .collect();
    let id = k.clone();
    s.stage_op(row_op(move |tx| {
        if changed {
            tx.execute(
                "insert into artifact_copy(project, key, variant, machine, body) values (?1, ?2, ?3, ?4, ?5) \
                 on conflict(project, key, variant, machine) do update set body = excluded.body",
                (&id.project, &id.key, id.variant.name(), &id.machine, &body),
            )
            .map_err(db)?;
        }
        for b in &anchors {
            tx.execute(
                "update artifact set digest = ?4, bytes = ?5, cost_s = ?6 \
                 where project = ?1 and key = ?2 and variant = ?3 and digest is null",
                (
                    &id.project,
                    &id.key,
                    id.variant.name(),
                    &b.digest,
                    b.bytes as i64,
                    b.cost_s,
                ),
            )
            .map_err(db)?;
        }
        Ok(())
    }));
    // memory follows in the same call: the one writer keeps both
    if changed {
        s.art.copies.insert(k.clone(), after);
    }
    for b in fx.iter().filter_map(|e| match e {
        Effect::Anchor(b) => Some(b),
        _ => None,
    }) {
        if let Some(r) = s.art.row_mut(&k.project, &k.key, k.variant)
            && r.digest.is_none()
        {
            r.digest = Some(b.digest.clone());
            r.bytes = b.bytes;
            r.cost_s = b.cost_s;
        }
    }
    Ok(fx)
}

/// How strict a trust is: the higher, the stricter.
fn strictness(t: JobTrust) -> u8 {
    match t {
        JobTrust::Public => 0,
        JobTrust::Private => 1,
        JobTrust::PrivateKeys => 2,
    }
}

fn trust_word(t: JobTrust) -> villa::Result<String> {
    match serde_json::to_value(t).map_err(db)? {
        serde_json::Value::String(w) => Ok(w),
        other => Err(db(format!("a trust is a word, not {other}"))),
    }
}

/// Artifact ROW kept when it has no row yet; one it has keeps its digest (ROW's fills one it has not) and its pins,
/// and takes the stricter trust.
pub fn ensure(s: &mut Store, row: &ArtifactRow) -> villa::Result<()> {
    let trust = match self::row(s, &row.project, &row.key, row.variant) {
        Some(had) if strictness(had.trust) >= strictness(row.trust) => had.trust,
        _ => row.trust,
    };
    let (r, word, pins) = (row.clone(), trust_word(trust)?, encode(&row.pins)?);
    s.stage_op(row_op(move |tx| {
        tx.execute(
            "insert into artifact(project, key, variant, kind, use, digest, bytes, cost_s, trust, pins, last_used) \
             values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
             on conflict(project, key, variant) do update set trust = excluded.trust, \
             digest = coalesce(artifact.digest, excluded.digest)",
            (
                &r.project,
                &r.key,
                r.variant.name(),
                &r.kind,
                &r.use_,
                &r.digest,
                r.bytes as i64,
                r.cost_s,
                &word,
                &pins,
                r.last_used as i64,
            ),
        )
        .map_err(db)?;
        Ok(())
    }));
    match s.art.row_mut(&row.project, &row.key, row.variant) {
        Some(had) => {
            had.trust = trust;
            if had.digest.is_none() {
                had.digest = row.digest.clone();
            }
        }
        None => {
            let mut new = row.clone();
            new.trust = trust;
            s.art.put(new);
        }
    }
    Ok(())
}

/// The user's (or a worktree's) pin REASON on artifact (PROJECT, KEY, VARIANT) added (ON) or taken away.
pub fn pin(
    s: &mut Store,
    project: &str,
    key: &str,
    variant: Variant,
    reason: &str,
    on: bool,
) -> villa::Result<()> {
    let Some(mut r) = row(s, project, key, variant) else {
        return Err(villa::Error::not_found(format!(
            "no artifact {}:{project}:{key}",
            variant.name()
        )));
    };
    if on {
        r.pins.insert(reason.to_string());
    } else {
        r.pins.remove(reason);
    }
    set_pins(s, project, key, variant, r.pins)
}

/// The pins of artifact (PROJECT, KEY, VARIANT) are PINS now: its row and memory.
fn set_pins(
    s: &mut Store,
    project: &str,
    key: &str,
    variant: Variant,
    pins: BTreeSet<String>,
) -> villa::Result<()> {
    let (p, k, body) = (project.to_string(), key.to_string(), encode(&pins)?);
    s.stage_op(row_op(move |tx| {
        tx.execute(
            "update artifact set pins = ?4 where project = ?1 and key = ?2 and variant = ?3",
            (&p, &k, variant.name(), &body),
        )
        .map_err(db)?;
        Ok(())
    }));
    if let Some(r) = s.art.row_mut(project, key, variant) {
        r.pins = pins;
    }
    Ok(())
}

/// Lets go of every pin whose reason IS says is gone, on every artifact; how many went.
pub fn unpin_where(s: &mut Store, is: impl Fn(&str) -> bool) -> villa::Result<u32> {
    let mut n = 0;
    for r in rows(s) {
        let kept: BTreeSet<String> = r.pins.iter().filter(|w| !is(w)).cloned().collect();
        if kept.len() == r.pins.len() {
            continue;
        }
        n += (r.pins.len() - kept.len()) as u32;
        set_pins(s, &r.project, &r.key, r.variant, kept)?;
    }
    Ok(n)
}

/// A job used artifact (PROJECT, KEY, VARIANT) at NOW.
pub fn used(
    s: &mut Store,
    project: &str,
    key: &str,
    variant: Variant,
    now: u64,
) -> villa::Result<()> {
    let (p, k) = (project.to_string(), key.to_string());
    s.stage_op(row_op(move |tx| {
        tx.execute(
            "update artifact set last_used = max(last_used, ?4) \
             where project = ?1 and key = ?2 and variant = ?3",
            (&p, &k, variant.name(), now as i64),
        )
        .map_err(db)?;
        Ok(())
    }));
    if let Some(r) = s.art.row_mut(project, key, variant) {
        r.last_used = r.last_used.max(now);
    }
    Ok(())
}

const ROW: &str = "select project, key, variant, kind, use, digest, bytes, cost_s, trust, pins, last_used \
                   from artifact";

/// One `artifact` row's columns as SQLite gives them, in [`ROW`]'s order.
type Raw = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    i64,
    f64,
    String,
    String,
    i64,
);

/// The columns of row R of a [`ROW`] query.
macro_rules! raw {
    ($r:expr) => {
        Ok::<Raw, urdr::SqliteError>((
            $r.get(0)?,
            $r.get(1)?,
            $r.get(2)?,
            $r.get(3)?,
            $r.get(4)?,
            $r.get(5)?,
            $r.get(6)?,
            $r.get(7)?,
            $r.get(8)?,
            $r.get(9)?,
            $r.get(10)?,
        ))
    };
}

fn row_of(r: Raw) -> villa::Result<ArtifactRow> {
    let (project, key, variant, kind, use_, digest, bytes, cost_s, trust, pins, last_used) = r;
    Ok(ArtifactRow {
        project,
        key,
        variant: Variant::parse(&variant)
            .ok_or_else(|| db(format!("an artifact's variant is {variant:?}")))?,
        kind,
        use_,
        digest,
        bytes: bytes.max(0) as u64,
        cost_s,
        trust: serde_json::from_value(serde_json::Value::String(trust)).map_err(db)?,
        pins: decode(&pins)?,
        last_used: last_used.max(0) as u64,
    })
}

/// The artifact tables in memory: every row and every copy (a row per artifact and machine: few). The store's owner
/// changes them in the same call that stages their row operations, so memory and the file have one writer.
#[derive(Default)]
pub struct ArtState {
    rows: std::collections::BTreeMap<(String, String, String), ArtifactRow>,
    copies: std::collections::BTreeMap<CopyId, CopyState>,
}

impl ArtState {
    fn row_mut(&mut self, project: &str, key: &str, variant: Variant) -> Option<&mut ArtifactRow> {
        self.rows.get_mut(&(
            project.to_string(),
            key.to_string(),
            variant.name().to_string(),
        ))
    }

    fn put(&mut self, r: ArtifactRow) {
        self.rows.insert(
            (
                r.project.clone(),
                r.key.clone(),
                r.variant.name().to_string(),
            ),
            r,
        );
    }

    /// Every artifact row and copy of the file on C.
    pub(in crate::runners) fn load(c: &urdr::Connection) -> villa::Result<ArtState> {
        let mut out = ArtState::default();
        let mut st = c
            .prepare(&format!("{ROW} order by project, key, variant"))
            .map_err(db)?;
        for r in st.query_map([], |r| raw!(r)).map_err(db)? {
            out.put(row_of(r.map_err(db)?)?);
        }
        let mut st = c
            .prepare("select project, key, variant, machine, body from artifact_copy")
            .map_err(db)?;
        let raw = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(db)?;
        for r in raw {
            let (project, key, variant, machine, body) = r.map_err(db)?;
            let Some(variant) = Variant::parse(&variant) else {
                continue;
            };
            out.copies.insert(
                CopyId {
                    project,
                    key,
                    variant,
                    machine,
                },
                decode(&body)?,
            );
        }
        Ok(out)
    }
}

/// The row of artifact (PROJECT, KEY, VARIANT).
pub fn row(s: &Store, project: &str, key: &str, variant: Variant) -> Option<ArtifactRow> {
    s.art
        .rows
        .get(&(
            project.to_string(),
            key.to_string(),
            variant.name().to_string(),
        ))
        .cloned()
}

/// Every artifact's row, by project, key and variant.
pub fn rows(s: &Store) -> Vec<ArtifactRow> {
    s.art.rows.values().cloned().collect()
}

/// The copy K's state; none when it has no row.
pub fn copy(s: &Store, k: &CopyId) -> Option<CopyState> {
    s.art.copies.get(k).cloned()
}

/// Every copy, by artifact and machine (a row per artifact and machine: few).
fn all(s: &Store) -> Vec<(CopyId, CopyState)> {
    s.art
        .copies
        .iter()
        .map(|(k, c)| (k.clone(), c.clone()))
        .collect()
}

/// Every copy of artifact (PROJECT, KEY, VARIANT), by machine.
pub fn copies(s: &Store, project: &str, key: &str, variant: Variant) -> Vec<(String, CopyState)> {
    all(s)
        .into_iter()
        .filter(|(k, _)| k.project == project && k.key == key && k.variant == variant)
        .map(|(k, c)| (k.machine, c))
        .collect()
}

/// Every copy on MACHINE, by artifact.
pub fn on(s: &Store, machine: &str) -> Vec<(CopyId, CopyState)> {
    all(s)
        .into_iter()
        .filter(|(k, _)| k.machine == machine)
        .collect()
}

/// Every copy that is not gone, by artifact and machine.
pub fn live(s: &Store) -> Vec<(CopyId, CopyState)> {
    all(s).into_iter().filter(|(_, c)| !c.terminal()).collect()
}

/// The copies whose state waits on job JOB (its build or its copy).
pub fn by_job(s: &Store, job: &str) -> Vec<(CopyId, CopyState)> {
    all(s)
        .into_iter()
        .filter(|(_, c)| c.job() == Some(job))
        .collect()
}
