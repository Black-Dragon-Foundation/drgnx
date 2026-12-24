//! A session's overlay of its worktree (agent workbench spec §5.4, plan Task 9): the changes an agent made by handle and
//! by operation, kept off the disk until `commit`. The overlay's texts are a stream (a fork of the branch's trunk, made by
//! [`StreamEvent::Overlay`]); its state is one row of `overlay`, written only by [`crate::transition`]. [`step`] is the one
//! table of which event moves which state.
//!
//! A restart keeps every state but `Ended` as the row says; `Checked`'s token stays valid while the overlay's hash equals it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use skra::StreamId;
use urdr::Connection;

use crate::db;
use crate::store::Store;
use crate::stream_state::StreamEvent;

/// The state of one overlay. BASE is, for each path the overlay touched, the hash of the disk's text when it was first touched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayState {
    /// Made, with no change in it.
    Empty,
    /// Changes are in it (CHANGES calls changed it).
    Open {
        changes: u32,
        base: BTreeMap<String, String>,
    },
    /// `check` saw it: TOKEN is the overlay's hash then, AT the wall-clock time of the check (ms; an integer, so the events keep `Eq`).
    Checked {
        token: String,
        at: u64,
        base: BTreeMap<String, String>,
    },
    /// A commit of the texts of TOKEN is writing the files: no change goes in until it ends. It ends by `Committed`,
    /// `CommitFailed` or `DiskDiffers`; a restart of the hub makes it `Open`.
    Committing {
        token: String,
        at: u64,
        base: BTreeMap<String, String>,
    },
    /// The disk's text of FILES is not the text the overlay was made on: a `commit` refuses, a `rebase` or a `discard` goes on.
    Diverged {
        files: Vec<String>,
        base: BTreeMap<String, String>,
    },
    /// The overlay is over.
    Ended { why: EndWhy },
}

/// How an overlay ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndWhy {
    /// Written to the disk (and committed in git, when the call had a message).
    Committed {
        commit: Option<String>,
    },
    Discarded,
}

/// What happens to an overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayEvent {
    /// A call changed files: each path with the hash of the disk's text it was first made on.
    Changed {
        paths: Vec<(String, String)>,
    },
    /// `check` saw the overlay and gave TOKEN, at AT.
    Checked {
        token: String,
        at: u64,
    },
    /// The disk's text of FILES is not what the overlay was made on.
    DiskDiffers {
        files: Vec<String>,
    },
    /// The overlay was applied again on the disk's text: BASE has the new disk hash of each path.
    Rebased {
        base: BTreeMap<String, String>,
    },
    /// A commit of the texts that `check` gave TOKEN begins.
    CommitStarted {
        token: String,
    },
    /// The commit wrote nothing, or not all: the overlay is as `check` saw it.
    CommitFailed,
    /// The files were written (COMMIT is the git commit, when there is one).
    Committed {
        commit: Option<String>,
    },
    Discarded,
    /// The session that owns it ended. The overlay stays until `commit` or `discard`.
    SessionGone,
    /// The hub started again.
    Restart,
}

/// An event that a state does not take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub state: &'static str,
    pub event: &'static str,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "an overlay that is {} does not take {}",
            self.state, self.event
        )
    }
}

impl OverlayState {
    /// The state's word.
    pub fn word(&self) -> &'static str {
        match self {
            OverlayState::Empty => "empty",
            OverlayState::Open { .. } => "open",
            OverlayState::Checked { .. } => "checked",
            OverlayState::Committing { .. } => "committing",
            OverlayState::Diverged { .. } => "diverged",
            OverlayState::Ended { .. } => "ended",
        }
    }
}

impl OverlayEvent {
    /// The event's word.
    pub fn word(&self) -> &'static str {
        match self {
            OverlayEvent::Changed { .. } => "changed",
            OverlayEvent::Checked { .. } => "checked",
            OverlayEvent::DiskDiffers { .. } => "disk-differs",
            OverlayEvent::Rebased { .. } => "rebased",
            OverlayEvent::CommitStarted { .. } => "commit-started",
            OverlayEvent::CommitFailed => "commit-failed",
            OverlayEvent::Committed { .. } => "committed",
            OverlayEvent::Discarded => "discarded",
            OverlayEvent::SessionGone => "session-gone",
            OverlayEvent::Restart => "restart",
        }
    }
}

/// The state `ev` moves `s` to. A state that does not take the event is a refusal that changes nothing.
pub fn step(s: &OverlayState, ev: &OverlayEvent) -> Result<OverlayState, Refused> {
    let refused = || Refused {
        state: s.word(),
        event: ev.word(),
    };
    // a restart changes nothing, but a commit that it cut off: the files may be written in part, so the overlay is open
    // again and a new `check` reads the disk
    if matches!(ev, OverlayEvent::Restart) {
        return Ok(match s {
            OverlayState::Committing { base, .. } => OverlayState::Open {
                changes: base.len().max(1) as u32,
                base: base.clone(),
            },
            _ => s.clone(),
        });
    }
    match s {
        OverlayState::Ended { .. } => Err(refused()),
        OverlayState::Empty => match ev {
            OverlayEvent::Changed { paths } if !paths.is_empty() => Ok(OverlayState::Open {
                changes: 1,
                base: paths.iter().cloned().collect(),
            }),
            OverlayEvent::SessionGone => Ok(OverlayState::Empty),
            OverlayEvent::Discarded => Ok(OverlayState::Ended {
                why: EndWhy::Discarded,
            }),
            _ => Err(refused()),
        },
        OverlayState::Open { changes, base } => match ev {
            OverlayEvent::Changed { paths } if !paths.is_empty() => Ok(OverlayState::Open {
                changes: changes + 1,
                base: first_touch(base, paths),
            }),
            OverlayEvent::Checked { token, at } => Ok(OverlayState::Checked {
                token: token.clone(),
                at: *at,
                base: base.clone(),
            }),
            OverlayEvent::DiskDiffers { files } if !files.is_empty() => {
                Ok(OverlayState::Diverged {
                    files: files.clone(),
                    base: base.clone(),
                })
            }
            OverlayEvent::Rebased { base } => Ok(OverlayState::Open {
                changes: *changes,
                base: base.clone(),
            }),
            _ => common(s, ev, refused),
        },
        OverlayState::Checked { base, .. } => match ev {
            OverlayEvent::Changed { paths } if !paths.is_empty() => Ok(OverlayState::Open {
                changes: base.len().max(1) as u32 + 1,
                base: first_touch(base, paths),
            }),
            OverlayEvent::Checked { token, at } => Ok(OverlayState::Checked {
                token: token.clone(),
                at: *at,
                base: base.clone(),
            }),
            OverlayEvent::DiskDiffers { files } if !files.is_empty() => {
                Ok(OverlayState::Diverged {
                    files: files.clone(),
                    base: base.clone(),
                })
            }
            OverlayEvent::Rebased { base } => Ok(OverlayState::Open {
                changes: base.len().max(1) as u32,
                base: base.clone(),
            }),
            OverlayEvent::CommitStarted { token: of } => match s {
                OverlayState::Checked { token, at, base } if of == token => {
                    Ok(OverlayState::Committing {
                        token: token.clone(),
                        at: *at,
                        base: base.clone(),
                    })
                }
                _ => Err(refused()),
            },
            _ => common(s, ev, refused),
        },
        OverlayState::Committing { token, at, base } => match ev {
            OverlayEvent::Committed { commit } => Ok(OverlayState::Ended {
                why: EndWhy::Committed {
                    commit: commit.clone(),
                },
            }),
            OverlayEvent::CommitFailed => Ok(OverlayState::Checked {
                token: token.clone(),
                at: *at,
                base: base.clone(),
            }),
            OverlayEvent::DiskDiffers { files } if !files.is_empty() => {
                Ok(OverlayState::Diverged {
                    files: files.clone(),
                    base: base.clone(),
                })
            }
            _ => common(s, ev, refused),
        },
        OverlayState::Diverged { files: held, base } => match ev {
            OverlayEvent::Changed { paths } if !paths.is_empty() => Ok(OverlayState::Diverged {
                files: held.clone(),
                base: first_touch(base, paths),
            }),
            OverlayEvent::DiskDiffers { files } if !files.is_empty() => {
                Ok(OverlayState::Diverged {
                    files: files.clone(),
                    base: base.clone(),
                })
            }
            OverlayEvent::Rebased { base } => Ok(OverlayState::Open {
                changes: base.len().max(1) as u32,
                base: base.clone(),
            }),
            _ => common(s, ev, refused),
        },
    }
}

/// The events of every state that is not over: the end of its session changes nothing, a discard ends it.
fn common(
    s: &OverlayState,
    ev: &OverlayEvent,
    refused: impl Fn() -> Refused,
) -> Result<OverlayState, Refused> {
    match ev {
        OverlayEvent::SessionGone => Ok(s.clone()),
        OverlayEvent::Discarded => Ok(OverlayState::Ended {
            why: EndWhy::Discarded,
        }),
        _ => Err(refused()),
    }
}

/// BASE with the paths of PATHS that it has not: the hash of the disk's text is the one of the first touch.
fn first_touch(
    base: &BTreeMap<String, String>,
    paths: &[(String, String)],
) -> BTreeMap<String, String> {
    let mut out = base.clone();
    for (p, h) in paths {
        out.entry(p.clone()).or_insert_with(|| h.clone());
    }
    out
}

/// The token's input: the overlay's texts (a path with no text is a file the overlay deletes), as one hash of each path and
/// the hash of its text, in path order.
pub fn overlay_hash(texts: &BTreeMap<String, Option<String>>) -> String {
    let mut h = Sha256::new();
    for (path, text) in texts {
        h.update((path.len() as u64).to_le_bytes());
        h.update(path.as_bytes());
        match text {
            Some(t) => {
                h.update([1u8]);
                h.update(Sha256::digest(t.as_bytes()));
            }
            None => h.update([0u8]),
        }
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The hash that `base` and the token keep of a text: the disk's text when the overlay first touched a path, and each text of
/// [`overlay_hash`].
pub fn text_hash(t: &str) -> String {
    hash_text(t)
}

/// The `base` hash of a path that was not on the disk when the overlay first touched it (a new file).
pub const ABSENT: &str = "absent";

fn hash_text(t: &str) -> String {
    let d = Sha256::digest(t.as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// The row's `data` for STATE, and its word.
pub(crate) fn to_json(s: &OverlayState) -> Value {
    let base = |b: &BTreeMap<String, String>| json!(b);
    match s {
        OverlayState::Empty => json!({ "s": "empty" }),
        OverlayState::Open { changes, base: b } => {
            json!({ "s": "open", "changes": changes, "base": base(b) })
        }
        OverlayState::Checked { token, at, base: b } => {
            json!({ "s": "checked", "token": token, "at": at, "base": base(b) })
        }
        OverlayState::Committing { token, at, base: b } => {
            json!({ "s": "committing", "token": token, "at": at, "base": base(b) })
        }
        OverlayState::Diverged { files, base: b } => {
            json!({ "s": "diverged", "files": files, "base": base(b) })
        }
        OverlayState::Ended { why } => match why {
            EndWhy::Committed { commit } => {
                json!({ "s": "ended", "why": "committed", "commit": commit })
            }
            EndWhy::Discarded => json!({ "s": "ended", "why": "discarded" }),
        },
    }
}

fn from_value(v: &Value) -> Option<OverlayState> {
    let base = |v: &Value| -> Option<BTreeMap<String, String>> {
        v.get("base")?
            .as_object()?
            .iter()
            .map(|(k, h)| Some((k.clone(), h.as_str()?.to_owned())))
            .collect()
    };
    Some(match v.get("s")?.as_str()? {
        "empty" => OverlayState::Empty,
        "open" => OverlayState::Open {
            changes: u32::try_from(v.get("changes")?.as_u64()?).ok()?,
            base: base(v)?,
        },
        "checked" => OverlayState::Checked {
            token: v.get("token")?.as_str()?.to_owned(),
            at: v.get("at")?.as_u64()?,
            base: base(v)?,
        },
        "committing" => OverlayState::Committing {
            token: v.get("token")?.as_str()?.to_owned(),
            at: v.get("at")?.as_u64()?,
            base: base(v)?,
        },
        "diverged" => OverlayState::Diverged {
            files: v
                .get("files")?
                .as_array()?
                .iter()
                .map(|f| f.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
            base: base(v)?,
        },
        "ended" => OverlayState::Ended {
            why: match v.get("why")?.as_str()? {
                "committed" => EndWhy::Committed {
                    commit: v.get("commit").and_then(Value::as_str).map(str::to_owned),
                },
                "discarded" => EndWhy::Discarded,
                _ => return None,
            },
        },
        _ => return None,
    })
}

/// A state text that does not read back is the store's fault, never a default.
pub(crate) fn from_json(text: &str) -> villa::Result<OverlayState> {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| from_value(&v))
        .ok_or_else(|| {
            villa::Error::invalid("an overlay's state in streams.db is not one this reader knows")
        })
}

/// What `transition` does for [`StreamEvent::Overlay`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayCmd {
    /// A new overlay `s` for KEY in WORKTREE, a fork of PARENT (the branch's trunk) at BASE.
    Open {
        key: String,
        worktree: String,
        parent: StreamId,
        base: skra::Version,
    },
    /// An event of the overlay.
    Event(OverlayEvent),
}

/// The state in the row of overlay stream `s`; none when it has no row.
pub(crate) fn read_state(c: &Connection, s: StreamId) -> villa::Result<Option<OverlayState>> {
    let mut st = c
        .prepare("select data from overlay where stream = ?1")
        .map_err(db)?;
    let mut rows = st.query([s.0 as i64]).map_err(db)?;
    match rows.next().map_err(db)? {
        Some(r) => Ok(Some(from_json(&r.get::<_, String>(0).map_err(db)?)?)),
        None => Ok(None),
    }
}

impl Store {
    /// The overlay of KEY in WORKTREE that is not over: its stream, none when the key has none.
    pub fn overlay_of(&self, key: &str, worktree: &str) -> villa::Result<Option<StreamId>> {
        let found = self
            .owned
            .conn()
            .query_row(
                "select stream from overlay where key = ?1 and worktree = ?2 and state != 'ended' \
                 order by stream desc limit 1",
                (key, worktree),
                |r| r.get::<_, i64>(0),
            )
            .map(|id| Some(StreamId(id as u64)));
        match found {
            Ok(id) => Ok(id),
            Err(urdr::SqliteError::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(db(e)),
        }
    }

    /// Every overlay that is not over: its key, its worktree and its stream.
    pub fn overlays_live(&self) -> villa::Result<Vec<(String, String, StreamId)>> {
        let mut st = self
            .owned
            .conn()
            .prepare("select key, worktree, stream from overlay where state != 'ended'")
            .map_err(db)?;
        let rows = st
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, StreamId(r.get::<_, i64>(2)? as u64)))
            })
            .map_err(db)?;
        rows.collect::<Result<_, _>>().map_err(db)
    }

    /// The overlay of KEY in WORKTREE: made as a fork of BRANCH's trunk when it has none that is not over.
    pub fn overlay_open(
        &mut self,
        b: &saman::Blocking,
        key: &str,
        worktree: &str,
        branch: &str,
    ) -> villa::Result<StreamId> {
        if let Some(s) = self.overlay_of(key, worktree)? {
            return Ok(s);
        }
        let parent = self.trunk(branch)?;
        let base = self.stream_version(b, parent)?;
        let id = self.next_stream_id()?;
        let open = OverlayCmd::Open {
            key: key.to_owned(),
            worktree: worktree.to_owned(),
            parent,
            base,
        };
        self.run(
            id,
            &StreamEvent::Overlay(open),
            &[id, parent],
            BTreeSet::new(),
        )?;
        Ok(id)
    }

    /// The state of overlay stream S (`Empty` for a stream that is no overlay).
    pub fn overlay_state(&self, s: StreamId) -> villa::Result<OverlayState> {
        Ok(read_state(self.owned.conn(), s)?.unwrap_or(OverlayState::Empty))
    }

    /// Applies EV to overlay stream S (one commit); the state after it. An event that the state does not take is a conflict
    /// and changes nothing.
    pub fn overlay_event(&mut self, s: StreamId, ev: &OverlayEvent) -> villa::Result<OverlayState> {
        self.run(
            s,
            &StreamEvent::Overlay(OverlayCmd::Event(ev.clone())),
            &[s],
            BTreeSet::new(),
        )?;
        self.overlay_state(s)
    }

    /// Every overlay that is not over: its stream, key, worktree and state.
    pub fn overlays(&self) -> villa::Result<Vec<(StreamId, String, String, OverlayState)>> {
        let mut st = self
            .owned
            .conn()
            .prepare(
                "select stream, key, worktree, data from overlay where state != 'ended' order by stream",
            )
            .map_err(db)?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(db)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, key, worktree, data) = row.map_err(db)?;
            out.push((StreamId(id as u64), key, worktree, from_json(&data)?));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
