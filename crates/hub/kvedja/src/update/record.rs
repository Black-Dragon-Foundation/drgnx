//! The one writer of the state file ([`runstav::install`]), and the two links made from it. The file is the truth: the
//! links are made again from it before each start, so a lost rename of a link costs nothing.
//!
//! The writer also keeps the list of the folders that may be deleted: each folder that a version of the file used and
//! that the current version does not use, with what it held when it was left. Nothing else is ever on that list.

use runstav::install::{self, Retired, State};
use runstav::paths::{self, Env};
use runstav::stores::{Kind, Stores};
use std::collections::{BTreeMap, BTreeSet};

use super::folders;
use super::swap::{self, Layout};
use super::way_back;

/// STATE written under ENV's data folder: whole, to a file beside it that is flushed, renamed over the old one, and the
/// folder flushed. A reader finds the old state or this one. The list of the folders that may be deleted is made here.
pub fn write(b: &saman::Blocking, env: &Env, state: &State) -> villa::Result<()> {
    let data = paths::data_dir(env);
    let old = install::read(b, &data)?;
    let mut state = state.clone();
    state.retired = retired(b, env, old.as_ref(), &state)?;
    let at = install::path(&data);
    let wrong = |e: &dyn std::fmt::Display| villa::Error::io(format!("{}: {e}", at.display()));
    let text = serde_json::to_vec_pretty(&state).map_err(|e| wrong(&e))?;
    let absolute = std::path::absolute(&at).map_err(|e| wrong(&e))?;
    eitri::replace_file(b, &absolute, &text).map_err(|e| wrong(&e))
}

/// The list of OLD, and each folder that OLD or STATE names and that STATE's current version does not use.
fn retired(
    b: &saman::Blocking,
    env: &Env,
    old: Option<&State>,
    state: &State,
) -> villa::Result<Vec<Retired>> {
    let now: BTreeSet<(Kind, u32)> = way_back::places_of(&state.current)?;
    let mut listed: BTreeMap<(Kind, u32), Retired> = BTreeMap::new();
    for r in old.iter().flat_map(|s| &s.retired).chain(&state.retired) {
        if let Some(kind) = way_back::kind_of(&r.store) {
            listed.entry((kind, r.number)).or_insert_with(|| r.clone());
        }
    }
    let mut left = way_back::named(old)?;
    left.extend(way_back::named(Some(state))?);
    for (kind, number) in left {
        if now.contains(&(kind, number)) || listed.contains_key(&(kind, number)) {
            continue;
        }
        let at = Stores::first_of(env).in_folder(kind, number);
        let (bytes, changed) = folders::fingerprint(b, &at, kind)?;
        listed.insert(
            (kind, number),
            Retired {
                store: kind.name().to_string(),
                number,
                bytes,
                changed,
            },
        );
    }
    listed.retain(|place, _| !now.contains(place));
    Ok(listed.into_values().collect())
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
