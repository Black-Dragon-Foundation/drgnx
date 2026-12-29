//! The content hashes of the file anchors (work tracking §5.12): what a look at the anchored files found, written by
//! this module alone.
//!
//! An anchor without a hash is not pinned yet. A write and a confirm unpin, because they say that the memory is true of
//! the files as they are now; the next look pins the content id of each file. A later look that finds another content
//! (or no file) makes the record stale.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;
use urdr::Connection;
use urdr::graph::entity::{self, Changes};
use urdr::graph::{Class, Tx};

use super::{Anchor, Memory, Scope, list, live_row, read};
use crate::lifecycle::Refused;
use crate::lifecycle::validity::{self, Event, State};
use crate::scope::Caller;

/// One file anchor of an active memory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAnchor {
    pub id: String,
    pub path: String,
    /// The first [`super::ANCHOR_HASH_HEX`] digits of the content id it was pinned at.
    pub hash: Option<String>,
}

/// What a look found of an anchored file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Found {
    /// The first content id of an anchor that had none.
    Pin(String),
    /// Another content than the pinned one, or no file.
    Changed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    /// The anchor as the look read it: a record that changed since is left alone.
    pub anchor: FileAnchor,
    pub found: Found,
}

/// The file anchors of the memories that are active and not stale already.
pub fn anchored(conn: &Connection) -> Result<Vec<FileAnchor>, Refused> {
    let mut out = Vec::new();
    for m in list(conn, None, Some("active"))? {
        if matches!(m.state, State::Active { .. }) {
            out.extend(file_anchors(&m));
        }
    }
    Ok(out)
}

/// The most memories that a read names; the rest are a count.
const ABOUT_LINES: usize = 5;

/// The paths of the current memories' file and symbol anchors that FILE ends with, component by component: the only
/// ones that can mean it. Each path once.
pub fn ending(conn: &Connection, file: &Path) -> Result<Vec<String>, Refused> {
    let mut out = BTreeSet::new();
    for m in list(conn, None, Some("active"))? {
        out.extend(
            m.fields
                .anchors
                .iter()
                .filter_map(anchored_path)
                .filter(|p| file.ends_with(p))
                .map(str::to_owned),
        );
    }
    Ok(out.into_iter().collect())
}

/// The file that A names, of a file or a symbol anchor.
fn anchored_path(a: &Anchor) -> Option<&str> {
    match a {
        Anchor::File { path, .. } | Anchor::Symbol { path, .. } => Some(path),
        Anchor::Commit(_) | Anchor::Flag(_) | Anchor::Crate(_) => None,
    }
}

/// What a read of a file of PROJECT says about it, when the anchor paths PATHS mean it: one line for each current memory
/// that anchors one of them, at most [`ABOUT_LINES`], then how many more there are and the first of those. A memory of
/// another project and a memory that must not be recalled are not named.
pub fn about(
    conn: &Connection,
    paths: &[String],
    project: Option<&str>,
) -> Result<Vec<String>, Refused> {
    let mut found = Vec::new();
    for m in list(conn, None, Some("active"))? {
        let anchored = m
            .fields
            .anchors
            .iter()
            .filter_map(anchored_path)
            .any(|path| paths.iter().any(|p| p == path));
        let here = match &m.fields.scope {
            Scope::Org => true,
            Scope::Project(name) => Some(name.as_str()) == project,
        };
        if anchored && here && !m.fields.do_not_recall {
            found.push(m);
        }
    }
    let mut lines: Vec<String> = found
        .iter()
        .take(ABOUT_LINES)
        .map(|m| {
            let stale = match &m.state {
                State::Stale { anchor, .. } => format!(" (stale: {anchor} changed)"),
                _ => String::new(),
            };
            format!("memory {}: {}{stale}", m.id, m.fields.description)
        })
        .collect();
    if let Some(next) = found.get(ABOUT_LINES) {
        lines.push(format!(
            "+{} more: memory op=read id={}",
            found.len() - ABOUT_LINES,
            next.id
        ));
    }
    Ok(lines)
}

fn file_anchors(m: &Memory) -> impl Iterator<Item = FileAnchor> {
    m.fields.anchors.iter().filter_map(|a| match a {
        Anchor::File { path, hash } => Some(FileAnchor {
            id: m.id.clone(),
            path: path.clone(),
            hash: hash.clone(),
        }),
        _ => None,
    })
}

/// Writes what a look found. A verdict about a record that is not active any more, or about an anchor that is not as
/// the look read it, does nothing: the change that made it so starts another look.
pub fn settle(tx: &mut Tx<'_>, verdicts: &[Verdict]) -> Result<(), Refused> {
    let now = tx.at();
    // the hub looked, so the hub is the one who says that the code changed
    let hub = Caller {
        class: Class::System,
        actor: "hub".into(),
        ..Caller::user()
    };
    for v in verdicts {
        let Some(mut m) = read(tx.sql(), &v.anchor.id)? else {
            continue;
        };
        if !matches!(m.state, State::Active { .. }) {
            continue;
        }
        let Some(at) = file_anchors(&m).position(|a| a == v.anchor) else {
            continue;
        };
        match &v.found {
            Found::Pin(content) => {
                let files = m
                    .fields
                    .anchors
                    .iter_mut()
                    .filter(|a| matches!(a, Anchor::File { .. }));
                if let Some(Anchor::File { hash, .. }) = files.into_iter().nth(at) {
                    *hash = Some(content.clone());
                }
                store(tx, &m.id, &m.fields.anchors)?;
            }
            Found::Changed => {
                let anchor = Anchor::File {
                    path: v.anchor.path.clone(),
                    hash: v.anchor.hash.clone(),
                };
                validity::transition(
                    tx,
                    &v.anchor.id,
                    Event::AnchorChanged(anchor.as_text()),
                    &hub,
                    now,
                )?;
            }
        }
    }
    Ok(())
}

/// Takes the hashes from the anchors of memory ID: the next look pins the content of now.
pub(super) fn unpin(tx: &mut Tx<'_>, id: &str) -> Result<(), Refused> {
    let Some(mut m) = read(tx.sql(), id)? else {
        return Ok(());
    };
    let mut pinned = false;
    for a in &mut m.fields.anchors {
        pinned |= clear(a);
    }
    if pinned {
        store(tx, id, &m.fields.anchors)?;
    }
    Ok(())
}

/// A without its hash; whether it had one.
pub(super) fn clear(a: &mut Anchor) -> bool {
    match a {
        Anchor::File { hash, .. } | Anchor::Symbol { hash, .. } => hash.take().is_some(),
        Anchor::Commit(_) | Anchor::Flag(_) | Anchor::Crate(_) => false,
    }
}

/// The anchors of memory ID written. The record's `modified` time stays: a pin changes nothing that the memory says.
fn store(tx: &mut Tx<'_>, id: &str, anchors: &[Anchor]) -> Result<(), Refused> {
    let e = live_row(tx, id)?;
    let anchors: Vec<String> = anchors.iter().map(Anchor::as_text).collect();
    entity::update(
        tx,
        e.n,
        None,
        Changes {
            data_patch: Some(json!({ "anchors": anchors })),
            ..Changes::default()
        },
    )?;
    Ok(())
}
