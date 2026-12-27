//! The writers' registry: the same `(kind, name, machine)` is always the same `WriterId`, kept in `streams.db`.

use sha2::{Digest, Sha256};
use skra::WriterId;
use urdr::Connection;

use crate::db;
use crate::types::{EDITOR_MACHINE, WriterKind, WriterSpec};

/// The id of a spec: the first 16 bytes of the SHA-256 of `kind NUL name NUL machine`.
pub(crate) fn id_of(spec: &WriterSpec) -> WriterId {
    let mut h = Sha256::new();
    h.update(spec.kind.word().as_bytes());
    h.update([0]);
    h.update(spec.name.as_bytes());
    h.update([0]);
    h.update(spec.machine.as_bytes());
    let d = h.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&d[..16]);
    WriterId(id)
}

/// Makes the spec's row when it is not there; its id.
pub(crate) fn register(c: &Connection, spec: &WriterSpec) -> villa::Result<WriterId> {
    let id = id_of(spec);
    c.execute(
        "insert or ignore into writers(id, kind, name, machine) values (?1, ?2, ?3, ?4)",
        (&id.0[..], spec.kind.word(), &spec.name, &spec.machine),
    )
    .map_err(db)?;
    Ok(id)
}

/// The row of an editor run's writer `id`, which no hub computed: its name is the id.
pub(crate) fn register_editor(c: &Connection, id: WriterId) -> villa::Result<()> {
    let name: String = id.0.iter().map(|b| format!("{b:02x}")).collect();
    c.execute(
        "insert or ignore into writers(id, kind, name, machine) values (?1, ?2, ?3, ?4)",
        (&id.0[..], WriterKind::Person.word(), name, EDITOR_MACHINE),
    )
    .map_err(db)?;
    Ok(())
}

/// The ids of the writers of `kind` on `machine`.
pub(crate) fn all_of(
    c: &Connection,
    kind: WriterKind,
    machine: &str,
) -> villa::Result<Vec<WriterId>> {
    let mut st = c
        .prepare("select id from writers where kind = ?1 and machine = ?2")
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
    Ok(Some(WriterSpec {
        kind,
        name: r.get(1).map_err(db)?,
        machine: r.get(2).map_err(db)?,
    }))
}
