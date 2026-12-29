//! The writers' registry: the same `(person, hub, kind, name, machine)` is always the same `WriterId`, kept in `streams.db`.
//!
//! The person and the hub stand in the row's `machine` behind a mark, and [`lookup`] leaves them out. A row of an older
//! version has none: it stays and says who wrote its events, and no new event gets its id.

use sha2::{Digest, Sha256};
use skra::WriterId;
use urdr::Connection;

use crate::db;
use crate::types::{EDITOR_MACHINE, WriterKind, WriterSpec};

/// Stands in a row between the machine and who the writer acts for.
const FOR: char = '\u{1f}';

/// Whom the writers of a hub act for, as two ids in hex.
pub(crate) struct ActsFor {
    person: String,
    hub: String,
}

impl ActsFor {
    /// The hub whose seals the public key KEY checks, and its person. A hub has one key for its whole life and belongs to
    /// one person, so both ids are of the key: they never change, and two hubs never have the same.
    pub(crate) fn of_key(key: &[u8]) -> ActsFor {
        let id = |what: &str| {
            let mut h = Sha256::new();
            h.update(what.as_bytes());
            h.update([0]);
            h.update(key);
            hex(&h.finalize()[..16])
        };
        ActsFor {
            person: id("person"),
            hub: id("hub"),
        }
    }

    /// MACHINE as a row has it.
    fn on(&self, machine: &str) -> String {
        format!("{machine}{FOR}{}/{}", self.person, self.hub)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The machine that a row's MACHINE names, without whom the writer acts for.
fn machine_of(machine: &str) -> &str {
    let is_id = |s: &str| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit());
    match machine.rsplit_once(FOR) {
        Some((at, acts))
            if acts
                .split_once('/')
                .is_some_and(|(p, h)| is_id(p) && is_id(h)) =>
        {
            at
        }
        _ => machine,
    }
}

/// The id of a spec for ACTS: the first 16 bytes of the SHA-256 of `person NUL hub NUL kind NUL name NUL machine`.
fn id_of(acts: &ActsFor, spec: &WriterSpec) -> WriterId {
    let mut h = Sha256::new();
    for part in [
        acts.person.as_str(),
        &acts.hub,
        spec.kind.word(),
        &spec.name,
    ] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    h.update(spec.machine.as_bytes());
    let d = h.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&d[..16]);
    WriterId(id)
}

/// Makes the row of the spec for ACTS when it is not there; its id.
pub(crate) fn register(
    c: &Connection,
    acts: &ActsFor,
    spec: &WriterSpec,
) -> villa::Result<WriterId> {
    let id = id_of(acts, spec);
    c.execute(
        "insert or ignore into writers(id, kind, name, machine) values (?1, ?2, ?3, ?4)",
        (
            &id.0[..],
            spec.kind.word(),
            &spec.name,
            acts.on(&spec.machine),
        ),
    )
    .map_err(db)?;
    Ok(id)
}

/// The row of an editor run's writer `id`, which no hub computed: its name is the id.
pub(crate) fn register_editor(c: &Connection, id: WriterId) -> villa::Result<()> {
    let name = hex(&id.0);
    c.execute(
        "insert or ignore into writers(id, kind, name, machine) values (?1, ?2, ?3, ?4)",
        (&id.0[..], WriterKind::Person.word(), name, EDITOR_MACHINE),
    )
    .map_err(db)?;
    Ok(())
}

/// The ids of the writers of `kind` on `machine`, those of an older version too.
pub(crate) fn all_of(
    c: &Connection,
    kind: WriterKind,
    machine: &str,
) -> villa::Result<Vec<WriterId>> {
    let mut st = c
        .prepare(
            "select id from writers where kind = ?1 \
             and (machine = ?2 or substr(machine, 1, length(?2) + 1) = ?2 || char(31))",
        )
        .map_err(db)?;
    let rows = st
        .query_map((kind.word(), machine), |r| r.get::<_, Vec<u8>>(0))
        .map_err(db)?;
    let mut out = Vec::new();
    for id in rows {
        let id = <[u8; 16]>::try_from(id.map_err(db)?.as_slice())
            .map_err(|_| villa::Error::invalid("a writer's id in streams.db does not read"))?;
        out.push(WriterId(id));
    }
    Ok(out)
}

/// The spec of a registered writer.
pub(crate) fn lookup(c: &Connection, id: WriterId) -> villa::Result<Option<WriterSpec>> {
    let mut st = c
        .prepare("select kind, name, machine from writers where id = ?1")
        .map_err(db)?;
    let mut rows = st.query([&id.0[..]]).map_err(db)?;
    let Some(r) = rows.next().map_err(db)? else {
        return Ok(None);
    };
    let word: String = r.get(0).map_err(db)?;
    let Some(kind) = WriterKind::of(&word) else {
        return Err(villa::Error::invalid(format!(
            "the writers' registry has a kind this reader does not know: {word}"
        )));
    };
    let machine: String = r.get(2).map_err(db)?;
    Ok(Some(WriterSpec {
        kind,
        name: r.get(1).map_err(db)?,
        machine: machine_of(&machine).to_owned(),
    }))
}
