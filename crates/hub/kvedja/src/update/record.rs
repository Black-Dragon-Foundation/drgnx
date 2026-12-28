//! The one writer of the state file ([`runstav::install`]), and the two links made from it. The file is the truth: the
//! links are made again from it before each start, so a lost rename of a link costs nothing.

use std::path::Path;

use runstav::install::{self, State};

use super::swap::{self, Layout};

/// STATE written under the data folder DATA: whole, to a file beside it that is flushed, renamed over the old one, and
/// the folder flushed. A reader finds the old state or this one.
pub fn write(b: &saman::Blocking, data: &Path, state: &State) -> villa::Result<()> {
    let at = install::path(data);
    let wrong = |e: &dyn std::fmt::Display| villa::Error::io(format!("{}: {e}", at.display()));
    let text = serde_json::to_vec_pretty(state).map_err(|e| wrong(&e))?;
    let absolute = std::path::absolute(&at).map_err(|e| wrong(&e))?;
    eitri::replace_file(b, &absolute, &text).map_err(|e| wrong(&e))
}

/// `current` made to name STATE's current version and `previous` its checked one before; with none, `previous` is
/// removed, so that the old program's `--back` finds nothing.
pub fn links(b: &saman::Blocking, layout: &Layout, state: &State) -> villa::Result<()> {
    swap::swap(b, layout, &state.current.id)?;
    match &state.before {
        Some(before) if before.id != state.current.id => swap::set_link(
            b,
            &layout.root,
            "previous",
            &format!("versions/{}", before.id),
        ),
        _ => {
            let previous = layout.previous();
            match eitri::fs::remove_file(b, &previous) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    Err(villa::Error::io(format!("{}: {e}", previous.display())))
                }
                _ => Ok(()),
            }
        }
    }
}
