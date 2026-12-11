//! The writers' registry: the same `(kind, name, machine)` is always the same `WriterId`, kept in `streams.db`.

use sha2::{Digest, Sha256};
use skra::WriterId;
use urdr::Connection;

use crate::db;
use crate::types::{WriterKind, WriterSpec};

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
