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
use crate::runners::job::store::{db, decode, encode};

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
    let tx = s.c.unchecked_transaction().map_err(db)?;
    if after != before {
        tx.execute(
            "insert into artifact_copy(project, key, variant, machine, body) values (?1, ?2, ?3, ?4, ?5) \
             on conflict(project, key, variant, machine) do update set body = excluded.body",
            (
                &k.project,
                &k.key,
                k.variant.name(),
                &k.machine,
                encode(&after)?,
            ),
        )
        .map_err(db)?;
    }
    for e in &fx {
        if let Effect::Anchor(b) = e {
            tx.execute(
                "update artifact set digest = ?4, bytes = ?5, cost_s = ?6 \
                 where project = ?1 and key = ?2 and variant = ?3 and digest is null",
                (
                    &k.project,
                    &k.key,
                    k.variant.name(),
                    &b.digest,
                    b.bytes as i64,
                    b.cost_s,
                ),
            )
            .map_err(db)?;
        }
    }
    tx.commit().map_err(db)?;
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
    s.c.execute(
        "insert into artifact(project, key, variant, kind, use, digest, bytes, cost_s, trust, pins, last_used) \
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
         on conflict(project, key, variant) do update set trust = excluded.trust, \
         digest = coalesce(artifact.digest, excluded.digest)",
        (
            &row.project,
            &row.key,
            row.variant.name(),
            &row.kind,
            &row.use_,
            &row.digest,
            row.bytes as i64,
            row.cost_s,
            trust_word(trust)?,
            encode(&row.pins)?,
            row.last_used as i64,
        ),
    )
    .map_err(db)?;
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
    s.c.execute(
        "update artifact set pins = ?4 where project = ?1 and key = ?2 and variant = ?3",
        (project, key, variant.name(), encode(&r.pins)?),
    )
    .map_err(db)?;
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
        s.c.execute(
            "update artifact set pins = ?4 where project = ?1 and key = ?2 and variant = ?3",
            (&r.project, &r.key, r.variant.name(), encode(&kept)?),
        )
        .map_err(db)?;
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
    s.c.execute(
        "update artifact set last_used = max(last_used, ?4) \
         where project = ?1 and key = ?2 and variant = ?3",
        (project, key, variant.name(), now as i64),
    )
    .map_err(db)?;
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

/// The row of artifact (PROJECT, KEY, VARIANT).
pub fn row(s: &Store, project: &str, key: &str, variant: Variant) -> Option<ArtifactRow> {
    let raw =
        s.c.query_row(
            &format!("{ROW} where project = ?1 and key = ?2 and variant = ?3"),
            (project, key, variant.name()),
            |r| raw!(r),
        )
        .ok()?;
    row_of(raw).ok()
}

/// Every artifact's row, by project, key and variant.
pub fn rows(s: &Store) -> Vec<ArtifactRow> {
    let read = || -> villa::Result<Vec<ArtifactRow>> {
        let mut st =
            s.c.prepare(&format!("{ROW} order by project, key, variant"))
                .map_err(db)?;
        let raw = st.query_map([], |r| raw!(r)).map_err(db)?;
        raw.map(|r| row_of(r.map_err(db)?)).collect()
    };
    read().unwrap_or_default()
}

/// The copy K's state; none when it has no row.
pub fn copy(s: &Store, k: &CopyId) -> Option<CopyState> {
    let body: String = s
        .c
        .query_row(
            "select body from artifact_copy where project = ?1 and key = ?2 and variant = ?3 and machine = ?4",
            (&k.project, &k.key, k.variant.name(), &k.machine),
            |r| r.get(0),
        )
        .ok()?;
    decode(&body).ok()
}

/// Every copy, by artifact and machine (a row per artifact and machine: few).
fn all(s: &Store) -> Vec<(CopyId, CopyState)> {
    let read = || -> villa::Result<Vec<(CopyId, CopyState)>> {
        let mut st =
            s.c.prepare(
                "select project, key, variant, machine, body from artifact_copy \
                 order by project, key, variant, machine",
            )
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
        let mut out = vec![];
        for r in raw {
            let (project, key, variant, machine, body) = r.map_err(db)?;
            let Some(variant) = Variant::parse(&variant) else {
                continue;
            };
            out.push((
                CopyId {
                    project,
                    key,
                    variant,
                    machine,
                },
                decode(&body)?,
            ));
        }
        Ok(out)
    };
    read().unwrap_or_default()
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
