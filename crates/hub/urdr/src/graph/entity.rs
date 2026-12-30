//! Entities: create, update (versions in `entity_hist`, `field_tx`, the FTS row, all in the caller's tx), retire, and
//! the current-state readers (Task 2; storage §5.2).

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::guard::{self, Target};
use super::passed;
use super::search::fts_put;
use super::tx::{Class, Tx};
use super::writer::WriteError;

/// `entity.origin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Recorded,
    Parsed,
    Inferred,
    Imported,
}

impl Origin {
    /// The column's text.
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Recorded => "recorded",
            Origin::Parsed => "parsed",
            Origin::Inferred => "inferred",
            Origin::Imported => "imported",
        }
    }

    /// The column's text back to the value; `None` for an unknown word.
    pub fn parse(text: &str) -> Option<Origin> {
        match text {
            "recorded" => Some(Origin::Recorded),
            "parsed" => Some(Origin::Parsed),
            "inferred" => Some(Origin::Inferred),
            "imported" => Some(Origin::Imported),
            _ => None,
        }
    }
}

/// The lease columns (`lease_holder`, `lease_epoch`, `lease_until`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Lease {
    pub holder: Option<String>,
    pub epoch: i64,
    pub until: Option<f64>,
}

/// A new entity. `kind` is a string here; the closed list is the caller's.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityNew {
    pub id: String,
    pub kind: String,
    pub home: Home,
    pub title: Option<String>,
    pub status: Option<String>,
    pub body: Option<String>,
    pub priority: Option<i64>,
    pub assignee: Option<String>,
    /// A JSON object.
    pub data: Value,
    pub origin: Origin,
    pub source: Option<String>,
}

/// The project a new entity belongs to, which its writer says: one project, or the hub itself.  It has no default
/// and nothing converts into it, so no writer can leave it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Home(Of);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Of {
    Project(i64),
    Hub,
    /// The entity is a project: it is its own.
    Itself,
    /// No fact names a project: what is made from such a record has no place either.  No caller can say it.
    Unplaced,
}

impl Home {
    /// A record of the hub itself, or one for every project.
    pub const HUB: Home = Home(Of::Hub);

    /// The home of a project's own entity: itself, which [`create`] writes once it has the entity's `n`.
    pub const ITSELF: Home = Home(Of::Itself);

    /// A record of the project whose entity is N.
    pub fn project(n: i64) -> Home {
        Home(Of::Project(n))
    }

    /// The home of a record whose project was searched for, in SOUGHT (a folder, or the writer): the one that was
    /// found, else none, and a log line says where the search was.  Only the few places that search call it, held by
    /// the scanner (`[[one_caller]]`); every other writer says [`Home::project`], [`Home::HUB`] or [`Home::like`].
    pub fn found(project: Option<i64>, sought: impl std::fmt::Display) -> Home {
        if project.is_none() {
            tracing::info!("a record is made with no project: none was found for {sought}");
        }
        Home(project.map_or(Of::Unplaced, Of::Project))
    }

    /// The home that a scope's project name SLUG (an alias, or the project's id) gives; none for a name that no
    /// project has.
    pub fn named(conn: &Connection, slug: &str) -> rusqlite::Result<Home> {
        let n = conn
            .query_row(
                "select n from entity where n = (select project from project_alias where slug = ?1) \
                 or id = 'project:' || ?1",
                [slug],
                |r| r.get(0),
            )
            .optional()?;
        Ok(Home::found(n, format_args!("the scope project:{slug}")))
    }

    /// The home of a record that is made from E, or about it: E's.
    pub fn like(e: &Ent) -> Home {
        Home(match (e.project, e.hub) {
            (Some(n), _) => Of::Project(n),
            (None, true) => Of::Hub,
            (None, false) => Of::Unplaced,
        })
    }

    /// The project's `n`, for a record of one.
    pub fn project_n(self) -> Option<i64> {
        match self.0 {
            Of::Project(n) => Some(n),
            Of::Hub | Of::Itself | Of::Unplaced => None,
        }
    }

    /// Whether it is the hub's.
    pub fn is_hub(self) -> bool {
        self.0 == Of::Hub
    }
}

/// An entity's current row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ent {
    pub n: i64,
    pub id: String,
    pub kind: String,
    pub project: Option<i64>,
    pub title: Option<String>,
    pub status: Option<String>,
    pub body: Option<String>,
    pub priority: Option<i64>,
    pub assignee: Option<String>,
    pub lease: Lease,
    pub data: Value,
    /// Field → the tx that last set it; each top-level `data` key has its own too, as `data.<key>` (a policy that
    /// trusts one key by its author, such as a plan's `matrix`, reads that one).
    pub field_tx: BTreeMap<String, i64>,
    pub origin: Origin,
    pub source: Option<String>,
    pub ver: i64,
    pub created_tx: i64,
    pub updated_tx: i64,
    pub retired_tx: Option<i64>,
    /// The hub's record, of no one project (`project` is then none).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hub: bool,
}

/// An update's fields: `None` leaves a field alone; for a nullable field `Some(None)` clears it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    pub project: Option<Option<i64>>,
    pub title: Option<Option<String>>,
    pub status: Option<Option<String>>,
    pub body: Option<Option<String>>,
    pub priority: Option<Option<i64>>,
    pub assignee: Option<Option<String>>,
    /// Merged into `data` with JSON merge-patch rules (RFC 7396).
    pub data_patch: Option<Value>,
    pub lease: Option<Lease>,
}

/// A field changed since the version a caller had: its new value, who set it and in which tx.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldChange {
    pub field: String,
    pub to: Value,
    pub by: String,
    pub class: Class,
    pub tx: i64,
}

/// What an update did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Update {
    Done {
        ver: i64,
    },
    /// `expect_ver` was stale: nothing written.
    Conflict {
        ver: i64,
        changed_since: Vec<FieldChange>,
    },
}

/// The `entity` columns [`from_row`] reads, in its order.
pub(crate) const COLS: &str = "n, id, kind, project, title, status, body, priority, assignee, lease_holder, \
     lease_epoch, lease_until, data, field_tx, origin, source, ver, created_tx, updated_tx, retired_tx, hub";

fn bad(col: usize, what: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        col,
        rusqlite::types::Type::Text,
        what.to_string().into(),
    )
}

/// An `entity` row selected with [`COLS`].
pub(crate) fn from_row(r: &Row<'_>) -> rusqlite::Result<Ent> {
    let data: String = r.get(12)?;
    let field_tx: String = r.get(13)?;
    let origin: String = r.get(14)?;
    Ok(Ent {
        n: r.get(0)?,
        id: r.get(1)?,
        kind: r.get(2)?,
        project: r.get(3)?,
        title: r.get(4)?,
        status: r.get(5)?,
        body: r.get(6)?,
        priority: r.get(7)?,
        assignee: r.get(8)?,
        lease: Lease {
            holder: r.get(9)?,
            epoch: r.get(10)?,
            until: r.get(11)?,
        },
        data: serde_json::from_str(&data).map_err(|e| bad(12, &e.to_string()))?,
        field_tx: serde_json::from_str(&field_tx).map_err(|e| bad(13, &e.to_string()))?,
        origin: Origin::parse(&origin).ok_or_else(|| bad(14, "unknown origin"))?,
        source: r.get(15)?,
        ver: r.get(16)?,
        created_tx: r.get(17)?,
        updated_tx: r.get(18)?,
        retired_tx: r.get(19)?,
        hub: r.get(20)?,
    })
}

/// RFC 7396.
fn merge_patch(target: &mut Value, patch: &Value) {
    match patch {
        Value::Object(p) => {
            if !target.is_object() {
                *target = json!({});
            }
            let t = target.as_object_mut().expect("just made an object");
            for (k, v) in p {
                if v.is_null() {
                    t.remove(k);
                } else {
                    merge_patch(t.entry(k.clone()).or_insert(Value::Null), v);
                }
            }
        }
        other => *target = other.clone(),
    }
}

fn is_empty_object(v: &Value) -> bool {
    v.as_object().is_some_and(|o| o.is_empty())
}

/// Name tx ID in FIELD_TX as the writer (`data.<key>`) of every top-level key whose value differs from OLD to NEW.
pub(crate) fn data_keys_by(
    field_tx: &mut BTreeMap<String, i64>,
    old: &Value,
    new: &Value,
    id: i64,
) {
    let none = serde_json::Map::new();
    let (o, n) = (
        old.as_object().unwrap_or(&none),
        new.as_object().unwrap_or(&none),
    );
    for k in o.keys().chain(n.keys()) {
        if o.get(k) != n.get(k) {
            field_tx.insert(format!("data.{k}"), id);
        }
    }
}

fn text_json(v: &Option<String>) -> Value {
    v.as_ref().map_or(Value::Null, |s| json!(s))
}

/// A field's current value as the conflict shows it.
fn field_value(e: &Ent, field: &str) -> Value {
    match field {
        "project" => json!(e.project),
        "title" => text_json(&e.title),
        "status" => text_json(&e.status),
        "body" => text_json(&e.body),
        "priority" => json!(e.priority),
        "assignee" => text_json(&e.assignee),
        "data" => e.data.clone(),
        "lease" => json!(e.lease),
        _ => Value::Null,
    }
}

/// What the guard is told of a write that leaves E's id and project as they are.
fn target(e: &Ent) -> Target<'_> {
    Target {
        id: &e.id,
        project: e.project,
        origin: None,
        content: false,
    }
}

/// Copy entity E's current row to `entity_hist`, valid until this tx: its fields, lease, origin and retirement.
fn to_hist(tx: &Tx<'_>, e: &Ent) -> Result<(), WriteError> {
    tx.sql().execute(
        "insert into entity_hist (n, ver, tx_from, tx_to, kind, project, title, status, body, priority, assignee, \
         data, field_tx, lease_holder, lease_epoch, lease_until, origin, retired_tx) \
         values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        params![
            e.n,
            e.ver,
            e.updated_tx,
            tx.id(),
            e.kind,
            e.project,
            e.title,
            e.status,
            e.body,
            e.priority,
            e.assignee,
            e.data.to_string(),
            serde_json::to_string(&e.field_tx).expect("a map of integers"),
            e.lease.holder,
            e.lease.epoch,
            e.lease.until,
            e.origin.as_str(),
            e.retired_tx,
        ],
    )?;
    Ok(())
}

/// Insert a new entity at `ver = 1` with its `field_tx` and FTS row; a duplicate `id` is `Refused("id exists")`.
/// The guard is checked first.
pub fn create(tx: &mut Tx<'_>, new: EntityNew) -> Result<Ent, WriteError> {
    guard::check_entity(
        tx,
        &new.kind,
        Target {
            id: &new.id,
            project: new.home.project_n(),
            origin: Some(new.origin),
            content: true,
        },
    )?;
    if !new.data.is_object() {
        return Err(WriteError::Refused("data must be a JSON object".into()));
    }
    let exists: Option<i64> = tx
        .sql()
        .query_row("select n from entity where id = ?1", [&new.id], |r| {
            r.get(0)
        })
        .optional()?;
    if exists.is_some() {
        return Err(WriteError::Refused("id exists".into()));
    }
    let id = tx.id();
    let mut field_tx = BTreeMap::new();
    if new.home.project_n().is_some() {
        field_tx.insert("project".to_string(), id);
    }
    if new.title.is_some() {
        field_tx.insert("title".to_string(), id);
    }
    if new.status.is_some() {
        field_tx.insert("status".to_string(), id);
    }
    if new.body.is_some() {
        field_tx.insert("body".to_string(), id);
    }
    if new.priority.is_some() {
        field_tx.insert("priority".to_string(), id);
    }
    if new.assignee.is_some() {
        field_tx.insert("assignee".to_string(), id);
    }
    if !is_empty_object(&new.data) {
        field_tx.insert("data".to_string(), id);
        data_keys_by(&mut field_tx, &json!({}), &new.data, id);
    }
    tx.sql().execute(
        "insert into entity (id, kind, project, title, status, body, priority, assignee, data, field_tx, origin, \
         source, ver, created_tx, updated_tx, hub) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, ?13, ?13, \
         ?14)",
        params![
            new.id,
            new.kind,
            new.home.project_n(),
            new.title,
            new.status,
            new.body,
            new.priority,
            new.assignee,
            new.data.to_string(),
            serde_json::to_string(&field_tx).expect("a map of integers"),
            new.origin.as_str(),
            new.source,
            id,
            new.home.is_hub(),
        ],
    )?;
    let n = tx.sql().last_insert_rowid();
    let project = match new.home.0 {
        Of::Itself => {
            tx.sql()
                .execute("update entity set project = ?1 where n = ?1", [n])?;
            Some(n)
        }
        _ => new.home.project_n(),
    };
    fts_put(tx, n, new.title.as_deref(), new.body.as_deref())?;
    Ok(Ent {
        n,
        id: new.id,
        kind: new.kind,
        project,
        hub: new.home.is_hub(),
        title: new.title,
        status: new.status,
        body: new.body,
        priority: new.priority,
        assignee: new.assignee,
        lease: Lease::default(),
        data: new.data,
        field_tx,
        origin: new.origin,
        source: new.source,
        ver: 1,
        created_tx: id,
        updated_tx: id,
        retired_tx: None,
    })
}

/// The fields changed since the version EXPECT: the base is the tx that wrote it (its `entity_hist` row's
/// `tx_from`); a version no longer in history counts everything as newer.
fn changed_since(tx: &Tx<'_>, cur: &Ent, expect: i64) -> Result<Vec<FieldChange>, WriteError> {
    let base: i64 = tx
        .sql()
        .query_row(
            "select tx_from from entity_hist where n = ?1 and ver = ?2",
            params![cur.n, expect],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let mut out = Vec::new();
    for (field, &txid) in &cur.field_tx {
        // a data key's own writer is in `data` already, but for the keys that a user edits as fields of their own
        let key = field.strip_prefix("data.");
        if txid <= base || key.is_some_and(|k| !matches!(k, "type" | "labels")) {
            continue;
        }
        let who: Option<(String, String)> = tx
            .sql()
            .query_row("select actor, class from tx where id = ?1", [txid], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let (by, class) = who.unwrap_or_else(|| ("unknown".into(), "system".into()));
        out.push(FieldChange {
            field: key.unwrap_or(field).to_owned(),
            to: match key {
                Some(k) => cur.data.get(k).cloned().unwrap_or(Value::Null),
                None => field_value(cur, field),
            },
            by,
            class: serde_json::from_value(Value::String(class)).unwrap_or(Class::System),
            tx: txid,
        });
    }
    Ok(out)
}

/// Change entity N: with EXPECT_VER stale, a conflict listing the newer fields; else the old row to `entity_hist`,
/// the changes, `ver + 1`, `field_tx`, `updated_tx`, the FTS row when title or body changed. A change of nothing
/// writes nothing. The guard is checked first.
pub fn update(
    tx: &mut Tx<'_>,
    n: i64,
    expect_ver: Option<i64>,
    changes: Changes,
) -> Result<Update, WriteError> {
    let cur = by_n(tx.sql(), n)?.ok_or_else(|| WriteError::Refused(format!("no entity {n}")))?;
    guard::check_entity(
        tx,
        &cur.kind,
        Target {
            id: &cur.id,
            project: changes.project.unwrap_or(cur.project),
            origin: None,
            content: changes.project.is_some()
                || changes.title.is_some()
                || changes.body.is_some()
                || changes.data_patch.is_some(),
        },
    )?;
    if let Some(v) = expect_ver
        && v != cur.ver
    {
        return Ok(Update::Conflict {
            ver: cur.ver,
            changed_since: changed_since(tx, &cur, v)?,
        });
    }
    let mut new = cur.clone();
    let mut changed: Vec<&str> = Vec::new();
    if let Some(v) = changes.project
        && v != cur.project
    {
        new.project = v;
        changed.push("project");
    }
    if let Some(v) = changes.title
        && v != cur.title
    {
        new.title = v;
        changed.push("title");
    }
    if let Some(v) = changes.status
        && v != cur.status
    {
        new.status = v;
        changed.push("status");
    }
    if let Some(v) = changes.body
        && v != cur.body
    {
        new.body = v;
        changed.push("body");
    }
    if let Some(v) = changes.priority
        && v != cur.priority
    {
        new.priority = v;
        changed.push("priority");
    }
    if let Some(v) = changes.assignee
        && v != cur.assignee
    {
        new.assignee = v;
        changed.push("assignee");
    }
    if let Some(patch) = &changes.data_patch {
        if !patch.is_object() {
            return Err(WriteError::Refused(
                "a data patch must be a JSON object".into(),
            ));
        }
        let mut merged = cur.data.clone();
        merge_patch(&mut merged, patch);
        if merged != cur.data {
            new.data = merged;
            changed.push("data");
        }
    }
    if let Some(l) = changes.lease
        && l != cur.lease
    {
        new.lease = l;
        changed.push("lease");
    }
    if changed.is_empty() {
        return Ok(Update::Done { ver: cur.ver });
    }
    let id = tx.id();
    for f in &changed {
        new.field_tx.insert((*f).to_string(), id);
    }
    data_keys_by(&mut new.field_tx, &cur.data, &new.data, id);
    to_hist(tx, &cur)?;
    new.ver = cur.ver + 1;
    tx.sql().execute(
        "update entity set project = ?2, title = ?3, status = ?4, body = ?5, priority = ?6, assignee = ?7, \
         lease_holder = ?8, lease_epoch = ?9, lease_until = ?10, data = ?11, field_tx = ?12, ver = ?13, \
         updated_tx = ?14 where n = ?1",
        params![
            n,
            new.project,
            new.title,
            new.status,
            new.body,
            new.priority,
            new.assignee,
            new.lease.holder,
            new.lease.epoch,
            new.lease.until,
            new.data.to_string(),
            serde_json::to_string(&new.field_tx).expect("a map of integers"),
            new.ver,
            id,
        ],
    )?;
    if changed.contains(&"title") || changed.contains(&"body") {
        fts_put(tx, n, new.title.as_deref(), new.body.as_deref())?;
    }
    if changed.contains(&"status") {
        passed::task_moved(tx.sql(), n, &cur.kind, new.status.as_deref(), false)?;
    }
    Ok(Update::Done { ver: new.ver })
}

/// Set `retired_tx` (a new version); the row stays and `n` is never reused. Retiring a retired entity is a no-op.
/// The guard is checked, as for [`update`].
pub fn retire(tx: &mut Tx<'_>, n: i64) -> Result<(), WriteError> {
    let cur = by_n(tx.sql(), n)?.ok_or_else(|| WriteError::Refused(format!("no entity {n}")))?;
    guard::check_entity(tx, &cur.kind, target(&cur))?;
    if cur.retired_tx.is_some() {
        return Ok(());
    }
    to_hist(tx, &cur)?;
    let id = tx.id();
    tx.sql().execute(
        "update entity set retired_tx = ?2, updated_tx = ?2, ver = ver + 1 where n = ?1",
        params![n, id],
    )?;
    passed::task_moved(tx.sql(), n, &cur.kind, cur.status.as_deref(), true)?;
    Ok(())
}

/// Bring the retired entity N back as it is (a new version, `retired_tx` cleared): what a re-derived record does when
/// its source holds it again (norn's `parsed`). False, and nothing written, when N is not retired.
pub fn unretire(tx: &mut Tx<'_>, n: i64) -> Result<bool, WriteError> {
    let cur = by_n(tx.sql(), n)?.ok_or_else(|| WriteError::Refused(format!("no entity {n}")))?;
    if cur.retired_tx.is_none() {
        guard::check_entity(tx, &cur.kind, target(&cur))?;
        return Ok(false);
    }
    set_version(tx, &cur, &Snap::of(&cur), Some(None))
}

/// The fields a restoring write sets from a version (no `kind`, lease, origin or retirement: a restore leaves those
/// as they are, though `entity_hist` keeps them for as-of reads).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Snap {
    pub(crate) project: Option<i64>,
    pub(crate) title: Option<String>,
    pub(crate) status: Option<String>,
    pub(crate) body: Option<String>,
    pub(crate) priority: Option<i64>,
    pub(crate) assignee: Option<String>,
    pub(crate) data: Value,
}

impl Snap {
    pub(crate) fn of(e: &Ent) -> Snap {
        Snap {
            project: e.project,
            title: e.title.clone(),
            status: e.status.clone(),
            body: e.body.clone(),
            priority: e.priority,
            assignee: e.assignee.clone(),
            data: e.data.clone(),
        }
    }
}

/// Give entity CUR a new version holding SNAP (history's revert and restore: an older version's fields) and, when
/// RETIRED is `Some`, that `retired_tx` (`Some(None)` un-retires). The lease is left as it is. False, writing
/// nothing, when nothing would change. The guard is checked first.
pub(crate) fn set_version(
    tx: &mut Tx<'_>,
    cur: &Ent,
    snap: &Snap,
    retired: Option<Option<i64>>,
) -> Result<bool, WriteError> {
    guard::check_entity(
        tx,
        &cur.kind,
        Target {
            id: &cur.id,
            project: snap.project,
            origin: None,
            content: true,
        },
    )?;
    let old = Snap::of(cur);
    let mut changed: Vec<&str> = Vec::new();
    if snap.project != old.project {
        changed.push("project");
    }
    if snap.title != old.title {
        changed.push("title");
    }
    if snap.status != old.status {
        changed.push("status");
    }
    if snap.body != old.body {
        changed.push("body");
    }
    if snap.priority != old.priority {
        changed.push("priority");
    }
    if snap.assignee != old.assignee {
        changed.push("assignee");
    }
    if snap.data != old.data {
        changed.push("data");
    }
    let new_retired = retired.unwrap_or(cur.retired_tx);
    if changed.is_empty() && new_retired == cur.retired_tx {
        return Ok(false);
    }
    let id = tx.id();
    let mut field_tx = cur.field_tx.clone();
    for f in &changed {
        field_tx.insert((*f).to_string(), id);
    }
    data_keys_by(&mut field_tx, &old.data, &snap.data, id);
    to_hist(tx, cur)?;
    tx.sql().execute(
        "update entity set project = ?2, title = ?3, status = ?4, body = ?5, priority = ?6, assignee = ?7, \
         data = ?8, field_tx = ?9, ver = ?10, updated_tx = ?11, retired_tx = ?12 where n = ?1",
        params![
            cur.n,
            snap.project,
            snap.title,
            snap.status,
            snap.body,
            snap.priority,
            snap.assignee,
            snap.data.to_string(),
            serde_json::to_string(&field_tx).expect("a map of integers"),
            cur.ver + 1,
            id,
            new_retired,
        ],
    )?;
    if changed.contains(&"title") || changed.contains(&"body") {
        fts_put(tx, cur.n, snap.title.as_deref(), snap.body.as_deref())?;
    }
    if changed.contains(&"status") || new_retired != cur.retired_tx {
        passed::task_moved(
            tx.sql(),
            cur.n,
            &cur.kind,
            snap.status.as_deref(),
            new_retired.is_some(),
        )?;
    }
    Ok(true)
}

/// The current row of the entity ID, retired or not.
pub fn by_id(conn: &Connection, id: &str) -> rusqlite::Result<Option<Ent>> {
    conn.query_row(
        &format!("select {COLS} from entity where id = ?1"),
        [id],
        from_row,
    )
    .optional()
}

/// The current row of entity N, retired or not.
pub fn by_n(conn: &Connection, n: i64) -> rusqlite::Result<Option<Ent>> {
    conn.query_row(
        &format!("select {COLS} from entity where n = ?1"),
        [n],
        from_row,
    )
    .optional()
}

/// Point SLUG at the project entity PROJECT in `project_alias` (a new slug, or one that moves), stamped with this
/// tx. Which slugs a project may take is the caller's policy (norn's `project::register`); an entity that is not of
/// kind `project` is refused.
pub fn set_alias(tx: &mut Tx<'_>, slug: &str, project: i64) -> Result<(), WriteError> {
    let kind: Option<String> = tx
        .sql()
        .query_row("select kind from entity where n = ?1", [project], |r| {
            r.get(0)
        })
        .optional()?;
    if kind.as_deref() != Some("project") {
        return Err(WriteError::Refused(format!(
            "entity {project} is not a project"
        )));
    }
    tx.sql().execute(
        "insert into project_alias (slug, project, tx) values (?1, ?2, ?3) \
         on conflict(slug) do update set project = excluded.project, tx = excluded.tx",
        params![slug, project, tx.id()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::guard::Guard;
    use crate::graph::schema::GRAPH_DDL;
    use crate::graph::tx::TxMeta;
    use std::sync::Arc;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(GRAPH_DDL).unwrap();
        conn
    }

    fn meta(actor: &str, class: Class) -> TxMeta {
        TxMeta::new(actor, class, "test")
    }

    fn tx<'a>(conn: &'a mut Connection, actor: &str, class: Class) -> Tx<'a> {
        Tx::for_test(conn, meta(actor, class), Arc::new(Guard::default()))
    }

    fn new_task(id: &str) -> EntityNew {
        EntityNew {
            id: id.into(),
            kind: "task".into(),
            home: Home::found(None, "a fixture"),
            title: Some("first title".into()),
            status: Some("open".into()),
            body: Some("first body".into()),
            priority: None,
            assignee: None,
            data: json!({}),
            origin: Origin::Recorded,
            source: None,
        }
    }

    fn title(t: &str) -> Changes {
        Changes {
            title: Some(Some(t.into())),
            ..Changes::default()
        }
    }

    #[test]
    fn unretire_brings_a_retired_entity_back_once() {
        let mut conn = db();
        let mut t = tx(&mut conn, "scan:/r", Class::System);
        let e = create(&mut t, new_task("task:a")).unwrap();
        assert!(!unretire(&mut t, e.n).unwrap());
        retire(&mut t, e.n).unwrap();
        assert!(unretire(&mut t, e.n).unwrap());
        let back = by_n(t.sql(), e.n).unwrap().unwrap();
        assert_eq!((back.retired_tx, back.ver), (None, 3));
        assert_eq!(back.title.as_deref(), Some("first title"));
        let hist: i64 = t
            .sql()
            .query_row(
                "select count(*) from entity_hist where n = ?1",
                [e.n],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hist, 2);
        assert!(!unretire(&mut t, e.n).unwrap());
    }

    #[test]
    fn create_sets_field_tx() {
        let mut conn = db();
        let mut t = tx(&mut conn, "user", Class::User);
        let e = create(&mut t, new_task("task:a")).unwrap();
        let id = t.id();
        assert_eq!(e.ver, 1);
        assert_eq!((e.created_tx, e.updated_tx), (id, id));
        let want: BTreeMap<String, i64> = [("title", id), ("status", id), ("body", id)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        assert_eq!(e.field_tx, want);
        assert_eq!(by_id(t.sql(), "task:a").unwrap().unwrap(), e);
        assert_eq!(
            create(&mut t, new_task("task:a")).unwrap_err(),
            WriteError::Refused("id exists".into())
        );
    }

    #[test]
    fn update_keeps_the_old_version_in_hist() {
        let mut conn = db();
        let (n, tx1) = {
            let mut t = tx(&mut conn, "user", Class::User);
            let e = create(&mut t, new_task("task:a")).unwrap();
            let id = t.id();
            t.commit_for_test().unwrap();
            (e.n, id)
        };
        let mut t = tx(&mut conn, "agent:s1", Class::Agent);
        let tx2 = t.id();
        assert_eq!(
            update(&mut t, n, Some(1), title("second")).unwrap(),
            Update::Done { ver: 2 }
        );
        let (ver, from, to, old): (i64, i64, i64, String) = t
            .sql()
            .query_row(
                "select ver, tx_from, tx_to, title from entity_hist where n = ?1",
                [n],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!((ver, from, to, old.as_str()), (1, tx1, tx2, "first title"));
        let e = by_n(t.sql(), n).unwrap().unwrap();
        assert_eq!(
            (e.ver, e.updated_tx, e.title.as_deref()),
            (2, tx2, Some("second"))
        );
        assert_eq!(e.field_tx["title"], tx2);
        assert_eq!(e.field_tx["body"], tx1);
    }

    #[test]
    fn each_data_key_keeps_its_own_writer() {
        let mut conn = db();
        let (n, tx1) = {
            let mut t = tx(&mut conn, "user", Class::User);
            let e = create(
                &mut t,
                EntityNew {
                    data: json!({"matrix": [1], "note": "a"}),
                    ..new_task("plan:a")
                },
            )
            .unwrap();
            let id = t.id();
            t.commit_for_test().unwrap();
            (e.n, id)
        };
        let mut t = tx(&mut conn, "agent:s1", Class::Agent);
        let tx2 = t.id();
        let patch = Changes {
            data_patch: Some(json!({"note": "b"})),
            ..Changes::default()
        };
        update(&mut t, n, None, patch).unwrap();
        let e = by_n(t.sql(), n).unwrap().unwrap();
        // the whole of data was last written by the agent, its matrix key by the user
        assert_eq!(e.field_tx["data"], tx2);
        assert_eq!(e.field_tx["data.note"], tx2);
        assert_eq!(e.field_tx["data.matrix"], tx1);
    }

    #[test]
    fn a_stale_ver_is_a_conflict_listing_newer_fields() {
        let mut conn = db();
        let n = {
            let mut t = tx(&mut conn, "user", Class::User);
            let e = create(&mut t, new_task("task:a")).unwrap();
            t.commit_for_test().unwrap();
            e.n
        };
        {
            let mut t = tx(&mut conn, "user", Class::User);
            update(&mut t, n, Some(1), title("second")).unwrap();
            t.commit_for_test().unwrap();
        }
        let tx3 = {
            let mut t = tx(&mut conn, "agent:s1", Class::Agent);
            let body = Changes {
                body: Some(Some("agent body".into())),
                ..Changes::default()
            };
            update(&mut t, n, Some(2), body).unwrap();
            let id = t.id();
            t.commit_for_test().unwrap();
            id
        };
        // A caller who read version 2 now writes with ver 2: only the body is newer than what it saw.
        let mut t = tx(&mut conn, "user", Class::User);
        let got = update(&mut t, n, Some(2), title("mine")).unwrap();
        assert_eq!(
            got,
            Update::Conflict {
                ver: 3,
                changed_since: vec![FieldChange {
                    field: "body".into(),
                    to: json!("agent body"),
                    by: "agent:s1".into(),
                    class: Class::Agent,
                    tx: tx3,
                }]
            }
        );
        // Nothing was written.
        assert_eq!(
            by_n(t.sql(), n).unwrap().unwrap().title.as_deref(),
            Some("second")
        );
    }

    #[test]
    fn a_no_op_update_writes_nothing() {
        let mut conn = db();
        let mut t = tx(&mut conn, "user", Class::User);
        let n = create(&mut t, new_task("task:a")).unwrap().n;
        let before = by_n(t.sql(), n).unwrap().unwrap();
        let same = Changes {
            title: Some(Some("first title".into())),
            data_patch: Some(json!({})),
            ..Changes::default()
        };
        assert_eq!(
            update(&mut t, n, None, same).unwrap(),
            Update::Done { ver: 1 }
        );
        assert_eq!(by_n(t.sql(), n).unwrap().unwrap(), before);
        let hist: i64 = t
            .sql()
            .query_row("select count(*) from entity_hist", [], |r| r.get(0))
            .unwrap();
        assert_eq!(hist, 0);
    }

    #[test]
    fn retire_keeps_n() {
        let mut conn = db();
        let mut t = tx(&mut conn, "user", Class::User);
        let a = create(&mut t, new_task("task:a")).unwrap().n;
        retire(&mut t, a).unwrap();
        let e = by_n(t.sql(), a).unwrap().unwrap();
        assert_eq!((e.retired_tx, e.ver), (Some(t.id()), 2));
        let b = create(&mut t, new_task("task:b")).unwrap().n;
        assert_ne!(a, b);
        assert!(by_id(t.sql(), "task:a").unwrap().is_some());
        let hist: i64 = t
            .sql()
            .query_row("select count(*) from entity_hist where n = ?1", [a], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(hist, 1);
    }

    fn fts_hits(conn: &Connection, word: &str) -> Vec<i64> {
        let mut stmt = conn
            .prepare("select rowid from entity_fts where entity_fts match ?1 order by rowid")
            .unwrap();
        stmt.query_map([word], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    #[test]
    fn fts_follows_title_and_body() {
        let mut conn = db();
        let mut t = tx(&mut conn, "user", Class::User);
        let n = create(&mut t, new_task("task:a")).unwrap().n;
        assert_eq!(fts_hits(t.sql(), "first"), vec![n]);
        let c = Changes {
            title: Some(Some("renamed".into())),
            body: Some(Some("other words".into())),
            ..Changes::default()
        };
        update(&mut t, n, None, c).unwrap();
        assert!(fts_hits(t.sql(), "first").is_empty());
        assert_eq!(fts_hits(t.sql(), "renamed"), vec![n]);
        assert_eq!(fts_hits(t.sql(), "words"), vec![n]);
        // A change that touches neither leaves the row alone.
        let c = Changes {
            status: Some(Some("done".into())),
            ..Changes::default()
        };
        update(&mut t, n, None, c).unwrap();
        assert_eq!(fts_hits(t.sql(), "renamed"), vec![n]);
    }

    /// Review finding 7: a vector is of the text it was made from. A new title or body drops it in the same tx (the
    /// embedder makes the new one); a change that leaves the text alone keeps it.
    #[test]
    fn a_text_change_drops_the_vector() {
        use crate::graph::search::{vec_put, vec_stale};
        let mut conn = db();
        let mut t = tx(&mut conn, "user", Class::User);
        let n = create(&mut t, new_task("task:a")).unwrap().n;
        let vecs = |t: &Tx<'_>| -> i64 {
            t.sql()
                .query_row("select count(*) from entity_vec where n = ?1", [n], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        vec_put(&mut t, n, "m", &[0.6, 0.8]).unwrap();
        let status = Changes {
            status: Some(Some("done".into())),
            ..Changes::default()
        };
        update(&mut t, n, None, status).unwrap();
        assert_eq!(vecs(&t), 1, "the text did not change");
        update(&mut t, n, None, title("renamed")).unwrap();
        assert_eq!(vecs(&t), 0, "the title changed");
        assert_eq!(vec_stale(t.sql(), "m", 10).unwrap(), [n]);
        vec_put(&mut t, n, "m", &[0.6, 0.8]).unwrap();
        let body = Changes {
            body: Some(Some("another body".into())),
            ..Changes::default()
        };
        update(&mut t, n, None, body).unwrap();
        assert_eq!(vecs(&t), 0, "the body changed");
    }

    /// Checkpoint CONN's WAL into PATH (truncating it), then scan PATH's bytes for TOKEN.
    fn in_file(
        b: &saman::Blocking,
        conn: &Connection,
        path: &std::path::Path,
        token: &str,
    ) -> bool {
        conn.query_row("pragma wal_checkpoint(truncate)", [], |_| Ok(()))
            .unwrap();
        let bytes = eitri::fs::read(b, path).unwrap();
        bytes.windows(token.len()).any(|w| w == token.as_bytes())
    }

    #[test]
    fn fts_delete_by_rowid_leaves_no_token() {
        saman::entry(|b| {
            use crate::graph::search::fts_delete;
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("fts.db");
            let mut conn = Connection::open(&path).unwrap();
            // As the writer runs: WAL and `secure_delete=ON`.
            conn.execute_batch("pragma journal_mode = wal; pragma secure_delete = on;")
                .unwrap();
            conn.execute_batch(GRAPH_DDL).unwrap();
            // a suffix no other database or word holds: this process's id
            let nanos = u128::from(std::process::id());
            // One token in a version that an update replaced, one in the version that is deleted. They share no prefix
            // with each other or the other words, so FTS5's prefix compression stores each whole (the scan can see it).
            let old = format!("old{nanos:x}");
            let cur = format!("cur{nanos:x}");
            let put = |conn: &mut Connection, n: i64, body: &str| {
                let mut t = tx(conn, "user", Class::User);
                fts_put(&mut t, n, Some("a title"), Some(body)).unwrap();
                t.commit_for_test().unwrap();
            };
            put(&mut conn, 2, "a keeper row");
            put(&mut conn, 1, &format!("some {old} body"));
            // The controls: each token is in the file once written, so the scan can see it.
            assert!(
                in_file(b, &conn, &path, &old),
                "the old token after the insert"
            );
            put(&mut conn, 1, &format!("some {cur} body"));
            assert!(in_file(b, &conn, &path, &cur), "the token after the update");
            {
                let mut t = tx(&mut conn, "user", Class::User);
                fts_delete(&mut t, 1).unwrap();
                t.commit_for_test().unwrap();
            }
            assert!(
                !in_file(b, &conn, &path, &cur),
                "the deleted row's token is still in the file"
            );
            assert!(
                !in_file(b, &conn, &path, &old),
                "a replaced version's token is still in the file"
            );
            // The other row survives the rewrite.
            assert_eq!(fts_hits(&conn, "keeper"), vec![2]);
        })
        .unwrap();
    }
}
