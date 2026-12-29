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
use crate::runners::job::rows::{BadRow, Row, Rows, read};
use crate::runners::job::store::{bad_row, db, decode, encode, row_op};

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
                   from artifact order by project, key, variant";

/// The user's own pin, one of an artifact's [`ArtifactRow::pins`].
pub const USER_PIN: &str = "user";

/// The variant in column I of R.
fn variant_at(r: &Row<'_>, i: usize) -> villa::Result<Variant> {
    let word: String = r.col(i)?;
    Variant::parse(&word).ok_or_else(|| bad_row(format!("no variant is called {word:?}")))
}

/// The artifact in row R of a [`ROW`] query, each column read alone: without its name, its variant or its kind it is no
/// artifact; pins that cannot be read keep it (the user can take the pin away), and a trust that cannot be read is the
/// strictest one.
fn row_of(r: &Row<'_>) -> villa::Result<ArtifactRow> {
    let trust = r
        .col::<String>(8)
        .and_then(|w| serde_json::from_value(serde_json::Value::String(w)).map_err(bad_row));
    let pins = r.col::<String>(9).and_then(|p| decode(&p));
    Ok(ArtifactRow {
        project: r.col(0)?,
        key: r.col(1)?,
        variant: variant_at(r, 2)?,
        kind: r.col(3)?,
        use_: r.col(4)?,
        digest: r.or(r.col(5), None)?,
        bytes: r.or(r.col::<i64>(6), 0)?.max(0) as u64,
        cost_s: r.or(r.col(7), 0.0)?,
        trust: r.or(trust, JobTrust::PrivateKeys)?,
        pins: r.or(pins, BTreeSet::from([USER_PIN.to_string()]))?,
        last_used: r.or(r.col::<i64>(10), 0)?.max(0) as u64,
    })
}

/// The bytes of the artifact rows in memory (the memory's owner `artifact rows`).
static ROW_BYTES: draugr::heap::Tally = draugr::heap::Tally::new();

/// The bytes that the artifact rows hold.
#[must_use]
pub fn artifact_row_bytes() -> u64 {
    ROW_BYTES.bytes()
}

/// What row R takes in memory: the struct and its text, twice the names that its key in the map repeats.
fn row_bytes(r: &ArtifactRow) -> usize {
    std::mem::size_of::<ArtifactRow>()
        + 2 * (r.project.len() + r.key.len())
        + r.kind.len()
        + r.use_.len()
        + r.digest.as_ref().map_or(0, String::len)
        + r.pins
            .iter()
            .map(|p| p.len() + std::mem::size_of::<String>())
            .sum::<usize>()
}

/// The artifact tables in memory: every row and every copy (a row per artifact and machine: few). The store's owner
/// changes them in the same call that stages their row operations, so memory and the file have one writer.
#[derive(Default)]
pub struct ArtState {
    rows: std::collections::BTreeMap<(String, String, String), ArtifactRow>,
    copies: std::collections::BTreeMap<CopyId, CopyState>,
    /// The bytes of `rows`, as `ROW_BYTES` counts them.
    row_bytes: usize,
    held: Option<draugr::heap::Held>,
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
        let added = row_bytes(&r);
        let old = self.rows.insert(
            (
                r.project.clone(),
                r.key.clone(),
                r.variant.name().to_string(),
            ),
            r,
        );
        self.row_bytes += added;
        self.row_bytes = self
            .row_bytes
            .saturating_sub(old.as_ref().map_or(0, row_bytes));
        self.held
            .get_or_insert_with(|| ROW_BYTES.hold(0))
            .resize(self.row_bytes);
    }

    /// Every artifact row and copy of the file on C; the rows that cannot be read go to BAD.
    pub(in crate::runners) fn load(
        c: &urdr::Connection,
        bad: &mut Vec<BadRow>,
    ) -> villa::Result<ArtState> {
        let mut out = ArtState::default();
        let q = Rows {
            table: "artifact",
            keys: 3,
            sql: ROW,
            then: "what can be read of it is used, with the strictest trust and the user's pin for the ones that cannot",
        };
        for r in read(c, &q, &[], bad, row_of)? {
            out.put(r);
        }
        let q = Rows {
            table: "artifact_copy",
            keys: 4,
            sql: "select project, key, variant, machine, body from artifact_copy",
            then: "the copy is not known until its runner lists what it has",
        };
        out.copies = read(c, &q, &[], bad, |r| {
            let k = CopyId {
                project: r.col(0)?,
                key: r.col(1)?,
                variant: variant_at(r, 2)?,
                machine: r.col(3)?,
            };
            Ok((k, decode(&r.col::<String>(4)?)?))
        })?
        .into_iter()
        .collect();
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
