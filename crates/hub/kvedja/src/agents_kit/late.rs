//! Whether the hub still owes a hook session an answer to `agents/can-answer`. A hook that misses the answer's deadline
//! marks its session, and its later calls ask nothing and allow. The hub takes the mark off when its answer is ready, so
//! the next call asks again.
//!
//! The mark is two names of one file in the hook's state folder: the hook writes `asked` before it asks and renames it to
//! `late` when the deadline passes; the hub removes `asked`, or `late` when `asked` is gone. A rename and a removal of
//! one name cannot both succeed, so no order of the two leaves a mark on an answered question.

use std::path::{Path, PathBuf};

use super::events::stamp_path;

const ASKED: &str = "asked";
const LATE: &str = "late";
/// The hub was late to say which files are mirrors, and an edit was refused for it.
const MIRRORS: &str = "mirrors";

fn gone(done: std::io::Result<()>) -> villa::Result<()> {
    match done {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// The hook asks now.
pub fn asking(b: &saman::Blocking, state: &Path, session: &str) -> villa::Result<()> {
    super::events::touch(b, &stamp_path(state, ASKED, session))
}

/// The deadline passed with no answer. An answer that the hub finished meanwhile leaves no mark.
pub fn missed(b: &saman::Blocking, state: &Path, session: &str) -> villa::Result<()> {
    let late = stamp_path(state, LATE, session);
    if let Some(dir) = late.parent() {
        eitri::fs::create_dir_all(b, dir)?;
    }
    gone(eitri::fs::rename_unsynced(
        b,
        stamp_path(state, ASKED, session),
        late,
    ))
}

/// Whether the hub still owes SESSION an answer.
pub fn is_late(b: &saman::Blocking, state: &Path, session: &str) -> bool {
    eitri::fs::is_file(b, stamp_path(state, LATE, session))
}

/// The hub's answer to SESSION is ready.
pub fn answered(b: &saman::Blocking, state: &Path, session: &str) -> villa::Result<()> {
    match eitri::fs::remove_file(b, stamp_path(state, ASKED, session)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            gone(eitri::fs::remove_file(b, stamp_path(state, LATE, session)))
        }
        done => gone(done),
    }
}

/// Whether this is SESSION's first late answer about the mirrors since one in time; the mark is made now. A mark that
/// cannot be made answers no: a refusal that could not be followed by an allow would hold the file for ever.
pub fn first_late(b: &saman::Blocking, state: &Path, session: &str) -> bool {
    let mark = stamp_path(state, MIRRORS, session);
    !eitri::fs::is_file(b, &mark) && super::events::touch(b, &mark).is_ok()
}

/// The hub answered about the mirrors in time.
pub fn in_time(b: &saman::Blocking, state: &Path, session: &str) -> villa::Result<()> {
    gone(eitri::fs::remove_file(
        b,
        stamp_path(state, MIRRORS, session),
    ))
}

/// A fresh start of SESSION: it owes and is owed nothing.
pub fn clear(b: &saman::Blocking, state: &Path, session: &str) -> villa::Result<()> {
    for mark in [ASKED, LATE, MIRRORS] {
        gone(eitri::fs::remove_file(b, stamp_path(state, mark, session)))?;
    }
    Ok(())
}

/// A fresh start of the hub: a question of the hub before it is never answered.
pub fn clear_all(b: &saman::Blocking, state: &Path) -> villa::Result<()> {
    for mark in [ASKED, LATE, MIRRORS] {
        let dir: PathBuf = stamp_path(state, mark, "")
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        gone(eitri::fs::remove_dir_all(b, dir))?;
    }
    Ok(())
}
