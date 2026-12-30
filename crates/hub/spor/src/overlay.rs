//! A session's overlay of its worktree (agent workbench spec §5.4, plan Task 9): the changes an agent made by handle and
//! by operation, kept off the disk until `commit`. The overlay's texts are a stream (a fork of the branch's trunk, made by
//! [`StreamEvent::Overlay`]); its state is one row of `overlay`, written only by [`crate::transition`]. [`step`] is the one
//! table of which event moves which state.
//!
//! A restart keeps every state but `Ended` as the row says; a token stays valid while the hash of its files equals it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use skra::StreamId;
use urdr::Connection;

use crate::db;
use crate::store::Store;
use crate::stream_state::StreamEvent;
use crate::types::RepoBranch;

/// What one check saw, which its token names: when (ms) and the files it judged. The token writes exactly those files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    pub at: u64,
    pub paths: BTreeSet<String>,
}

/// The tokens that count: a change or a release of a file drops each one that names it.
pub type Tokens = BTreeMap<String, Checked>;

/// The state of one overlay. BASE is, for each path the overlay touched, the hash of the disk's text when it was first touched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayState {
    /// Made, with no change in it.
    Empty,
    /// Changes are in it (CHANGES calls changed it), and no token names every file.
    Open {
        changes: u32,
        base: BTreeMap<String, String>,
        tokens: Tokens,
    },
    /// One token names every file: `check` saw the overlay as it is.
    Checked {
        base: BTreeMap<String, String>,
        tokens: Tokens,
    },
    /// A commit of the files of TOKEN is writing them: no change goes in until it ends. It ends by `Committed`,
    /// `CommitFailed` or `DiskDiffers`, or a restart of the hub. DIVERGED: the files that differed when it began, none
    /// of them its own.
    Committing {
        token: String,
        base: BTreeMap<String, String>,
        tokens: Tokens,
        diverged: Vec<String>,
    },
    /// The disk's text of FILES is not the text the overlay was made on: a `commit` of one of them refuses, a `rebase`
    /// or a `discard` goes on.
    Diverged {
        files: Vec<String>,
        base: BTreeMap<String, String>,
        tokens: Tokens,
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
    /// `check` saw the files PATHS and gave TOKEN, at AT.
    Checked {
        token: String,
        at: u64,
        paths: Vec<String>,
    },
    /// The disk's text of FILES is not what the overlay was made on.
    DiskDiffers {
        files: Vec<String>,
    },
    /// The overlay was applied again on the disk's text: BASE has the new disk hash of each path.
    Rebased {
        base: BTreeMap<String, String>,
    },
    /// A commit of the files of TOKEN begins.
    CommitStarted {
        token: String,
    },
    /// The commit wrote nothing, or not all.
    CommitFailed,
    /// A commit wrote files (COMMIT is the git commit, when there is one): WRITTEN has the hash of each text it wrote
    /// (or [`ABSENT`]), NOW the hash of the overlay's text of each of them as it is now. A file leaves the overlay only
    /// when the two are the same; else it stays, with the written text as its base. Only
    /// [`Store::overlay_committed`] sends it, which reads NOW.
    Committed {
        commit: Option<String>,
        written: BTreeMap<String, String>,
        now: BTreeMap<String, String>,
    },
    /// A discard dropped PATHS, and the overlay keeps its other files.
    Released {
        paths: Vec<String>,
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
        // an agent reads this when the overlay changed while its call ran: words that say what to do, and the two names
        // stay in `Debug`
        f.write_str(match (self.state, self.event) {
            ("committing", _) => {
                "a commit of this overlay is running: call again when it has answered"
            }
            ("empty" | "ended", _) => "the overlay holds no change: make it with `change`",
            ("diverged", "checked" | "commit-started") => {
                "the disk changed under a file of the overlay: `tx check` with `paths` of your own files names it and the next step"
            }
            _ => "the overlay changed while this call ran: call it again",
        })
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
            OverlayEvent::Released { .. } => "released",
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
    // a restart changes nothing, but a commit that it cut off: its files may be written in part, so no token that
    // names one of them counts, and a new `check` reads the disk
    if matches!(ev, OverlayEvent::Restart) {
        return Ok(match s {
            OverlayState::Committing {
                token,
                base,
                tokens,
                diverged,
            } => {
                let cut: Vec<&String> = tokens
                    .get(token)
                    .map(|c| c.paths.iter().collect())
                    .unwrap_or_default();
                let kept = without(tokens, &cut);
                settle(count(base), base.clone(), kept, diverged.clone())
            }
            _ => s.clone(),
        });
    }
    match s {
        OverlayState::Ended { .. } => Err(refused()),
        OverlayState::Empty => match ev {
            OverlayEvent::Changed { paths } if !paths.is_empty() => Ok(OverlayState::Open {
                changes: 1,
                base: paths.iter().cloned().collect(),
                tokens: Tokens::new(),
            }),
            OverlayEvent::SessionGone => Ok(OverlayState::Empty),
            OverlayEvent::Discarded => Ok(OverlayState::Ended {
                why: EndWhy::Discarded,
            }),
            _ => Err(refused()),
        },
        OverlayState::Open {
            changes,
            base,
            tokens,
        } => live(s, ev, *changes, base, tokens, &[], refused),
        OverlayState::Checked { base, tokens } => {
            live(s, ev, count(base), base, tokens, &[], refused)
        }
        OverlayState::Diverged {
            files,
            base,
            tokens,
        } => live(s, ev, count(base), base, tokens, files, refused),
        OverlayState::Committing {
            base,
            tokens,
            diverged,
            ..
        } => match ev {
            OverlayEvent::Committed {
                commit,
                written,
                now,
            } => committed(commit, written, now, base, tokens, diverged).ok_or_else(refused),
            OverlayEvent::CommitFailed => Ok(settle(
                count(base),
                base.clone(),
                tokens.clone(),
                diverged.clone(),
            )),
            OverlayEvent::DiskDiffers { files } if !files.is_empty() => {
                Ok(OverlayState::Diverged {
                    files: union(diverged, files),
                    base: base.clone(),
                    tokens: tokens.clone(),
                })
            }
            _ => common(s, ev, refused),
        },
    }
}

/// The events of a state with files that no commit is writing: CHANGES calls, the BASE, the TOKENS and the files that
/// have DIVERGED.
fn live(
    s: &OverlayState,
    ev: &OverlayEvent,
    changes: u32,
    base: &BTreeMap<String, String>,
    tokens: &Tokens,
    diverged: &[String],
    refused: impl Fn() -> Refused,
) -> Result<OverlayState, Refused> {
    match ev {
        OverlayEvent::Changed { paths } if !paths.is_empty() => {
            let changed: Vec<&String> = paths.iter().map(|(p, _)| p).collect();
            let (base, tokens) = (first_touch(base, paths), without(tokens, &changed));
            Ok(if diverged.is_empty() {
                OverlayState::Open {
                    changes: changes + 1,
                    base,
                    tokens,
                }
            } else {
                OverlayState::Diverged {
                    files: diverged.to_vec(),
                    base,
                    tokens,
                }
            })
        }
        // a token names files of the overlay only
        OverlayEvent::Checked { token, at, paths }
            if !paths.is_empty()
                && paths
                    .iter()
                    .all(|p| base.contains_key(p) && !diverged.contains(p)) =>
        {
            let mut tokens = tokens.clone();
            let check = Checked {
                at: *at,
                paths: paths.iter().cloned().collect(),
            };
            tokens.insert(token.clone(), check);
            Ok(settle(changes, base.clone(), tokens, diverged.to_vec()))
        }
        OverlayEvent::DiskDiffers { files } if !files.is_empty() => Ok(OverlayState::Diverged {
            files: union(diverged, files),
            base: base.clone(),
            tokens: tokens.clone(),
        }),
        OverlayEvent::Rebased { base: now } => {
            // a file that was applied again, or left, is not what a check saw
            let moved: Vec<&String> = base
                .iter()
                .filter(|(p, h)| now.get(*p) != Some(h))
                .map(|(p, _)| p)
                .collect();
            Ok(settle(
                changes,
                now.clone(),
                without(tokens, &moved),
                Vec::new(),
            ))
        }
        OverlayEvent::Released { paths } => {
            released(paths, changes, base, tokens, diverged).ok_or_else(refused)
        }
        // a commit that was ended under its feet (a restart) wrote all the same
        OverlayEvent::Committed {
            commit,
            written,
            now,
        } => committed(commit, written, now, base, tokens, diverged).ok_or_else(refused),
        OverlayEvent::CommitStarted { token } => match tokens.get(token) {
            Some(c) if !diverged.iter().any(|f| c.paths.contains(f)) => {
                Ok(OverlayState::Committing {
                    token: token.clone(),
                    base: base.clone(),
                    tokens: tokens.clone(),
                    diverged: diverged.to_vec(),
                })
            }
            _ => Err(refused()),
        },
        _ => common(s, ev, refused),
    }
}

/// The state after a commit wrote WRITTEN: each of those files whose overlay text (NOW) is the written one leaves; the
/// others stay, with the written text as their base. None when nothing was written.
fn committed(
    commit: &Option<String>,
    written: &BTreeMap<String, String>,
    now: &BTreeMap<String, String>,
    base: &BTreeMap<String, String>,
    tokens: &Tokens,
    diverged: &[String],
) -> Option<OverlayState> {
    if written.is_empty() {
        return None;
    }
    let mut left = base.clone();
    for (path, hash) in written {
        if now.get(path) == Some(hash) {
            left.remove(path);
        } else if let Some(base) = left.get_mut(path) {
            base.clone_from(hash);
        }
    }
    if left.is_empty() {
        return Some(OverlayState::Ended {
            why: EndWhy::Committed {
                commit: commit.clone(),
            },
        });
    }
    let gone: Vec<&String> = written.keys().collect();
    let diverged = diverged
        .iter()
        .filter(|f| !written.contains_key(*f))
        .cloned()
        .collect();
    Some(settle(count(base), left, without(tokens, &gone), diverged))
}

/// The state without the files PATHS; none when PATHS is empty or no file would be left (that is the end of the
/// overlay, which `Committed` and `Discarded` say).
fn released(
    paths: &[String],
    changes: u32,
    base: &BTreeMap<String, String>,
    tokens: &Tokens,
    diverged: &[String],
) -> Option<OverlayState> {
    let mut base = base.clone();
    base.retain(|p, _| !paths.contains(p));
    if paths.is_empty() || base.is_empty() {
        return None;
    }
    let gone: Vec<&String> = paths.iter().collect();
    let diverged = diverged
        .iter()
        .filter(|f| !paths.contains(f))
        .cloned()
        .collect();
    Some(settle(changes, base, without(tokens, &gone), diverged))
}

/// The state of the files that stay: diverged while one differs, checked when one token names every file, else open.
fn settle(
    changes: u32,
    base: BTreeMap<String, String>,
    tokens: Tokens,
    diverged: Vec<String>,
) -> OverlayState {
    if !diverged.is_empty() {
        OverlayState::Diverged {
            files: diverged,
            base,
            tokens,
        }
    } else if tokens
        .values()
        .any(|c| base.keys().all(|p| c.paths.contains(p)))
    {
        OverlayState::Checked { base, tokens }
    } else {
        OverlayState::Open {
            changes,
            base,
            tokens,
        }
    }
}

/// TOKENS without each one that names a file of PATHS.
fn without(tokens: &Tokens, paths: &[&String]) -> Tokens {
    tokens
        .iter()
        .filter(|(_, c)| !paths.iter().any(|p| c.paths.contains(*p)))
        .map(|(t, c)| (t.clone(), c.clone()))
        .collect()
}

fn union(a: &[String], b: &[String]) -> Vec<String> {
    let all: BTreeSet<&String> = a.iter().chain(b).collect();
    all.into_iter().cloned().collect()
}

fn count(base: &BTreeMap<String, String>) -> u32 {
    base.len().max(1) as u32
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
    let tokens = |t: &Tokens| -> Value {
        t.iter()
            .map(|(token, c)| (token.clone(), json!({ "at": c.at, "paths": c.paths })))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    match s {
        OverlayState::Empty => json!({ "s": "empty" }),
        OverlayState::Open {
            changes,
            base,
            tokens: t,
        } => json!({ "s": "open", "changes": changes, "base": base, "tokens": tokens(t) }),
        OverlayState::Checked { base, tokens: t } => {
            let mut row = json!({ "s": "checked", "base": base, "tokens": tokens(t) });
            // the version before this one reads one `token` of every file: the newest one, after a step back to it
            if let Some((token, check)) = t.iter().max_by_key(|(_, c)| c.at) {
                row["token"] = json!(token);
                row["at"] = json!(check.at);
            }
            row
        }
        OverlayState::Committing {
            token,
            base,
            tokens: t,
            diverged,
        } => json!({
            "s": "committing", "token": token, "at": t.get(token).map_or(0, |c| c.at), "base": base,
            "tokens": tokens(t), "diverged": diverged
        }),
        OverlayState::Diverged {
            files,
            base,
            tokens: t,
        } => json!({ "s": "diverged", "files": files, "base": base, "tokens": tokens(t) }),
        OverlayState::Ended { why } => match why {
            EndWhy::Committed { commit } => {
                json!({ "s": "ended", "why": "committed", "commit": commit })
            }
            EndWhy::Discarded => json!({ "s": "ended", "why": "discarded" }),
        },
    }
}

fn words(v: &Value) -> Option<Vec<String>> {
    v.as_array()?
        .iter()
        .map(|f| f.as_str().map(str::to_owned))
        .collect()
}

/// The tokens of the row V over BASE. A row of a version that kept one `token` and no `tokens` (`checked`, `committing`)
/// has that token for every file of BASE; any other row without `tokens` has none.
fn tokens_of(v: &Value, base: &BTreeMap<String, String>) -> Option<Tokens> {
    if let Some(map) = v.get("tokens") {
        return map
            .as_object()?
            .iter()
            .map(|(token, c)| {
                let at = c.get("at")?.as_u64()?;
                let paths = words(c.get("paths")?)?.into_iter().collect();
                Some((token.clone(), Checked { at, paths }))
            })
            .collect();
    }
    let Some(token) = v.get("token") else {
        return Some(Tokens::new());
    };
    let check = Checked {
        at: v.get("at")?.as_u64()?,
        paths: base.keys().cloned().collect(),
    };
    Some(Tokens::from([(token.as_str()?.to_owned(), check)]))
}

fn from_value(v: &Value) -> Option<OverlayState> {
    let base = |v: &Value| -> Option<BTreeMap<String, String>> {
        v.get("base")?
            .as_object()?
            .iter()
            .map(|(k, h)| Some((k.clone(), h.as_str()?.to_owned())))
            .collect()
    };
    let held = |v: &Value| -> Option<(BTreeMap<String, String>, Tokens)> {
        let base = base(v)?;
        let tokens = tokens_of(v, &base)?;
        Some((base, tokens))
    };
    Some(match v.get("s")?.as_str()? {
        "empty" => OverlayState::Empty,
        "open" => {
            let (base, tokens) = held(v)?;
            OverlayState::Open {
                changes: u32::try_from(v.get("changes")?.as_u64()?).ok()?,
                base,
                tokens,
            }
        }
        "checked" => {
            let (base, tokens) = held(v)?;
            OverlayState::Checked { base, tokens }
        }
        "committing" => {
            let (base, tokens) = held(v)?;
            OverlayState::Committing {
                token: v.get("token")?.as_str()?.to_owned(),
                base,
                tokens,
                diverged: v.get("diverged").map_or(Some(Vec::new()), words)?,
            }
        }
        "diverged" => {
            let (base, tokens) = held(v)?;
            OverlayState::Diverged {
                files: words(v.get("files")?)?,
                base,
                tokens,
            }
        }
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
        branch: &RepoBranch,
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
    /// and changes nothing. A `Committed` is refused here: [`Store::overlay_committed`] sends it.
    pub fn overlay_event(&mut self, s: StreamId, ev: &OverlayEvent) -> villa::Result<OverlayState> {
        if matches!(ev, OverlayEvent::Committed { .. }) {
            return Err(villa::Error::invalid(
                "a commit ends through `overlay_committed`, which reads the overlay's texts",
            ));
        }
        self.apply_event(s, ev)
    }

    /// The end of a commit of overlay stream S that wrote WRITTEN (the hash of each text, or [`ABSENT`]); COMMIT is the
    /// git commit. The hashes of the overlay's texts are read here, in the step that ends the commit: a file whose text
    /// is another one than the written stays in the overlay.
    pub fn overlay_committed(
        &mut self,
        b: &saman::Blocking,
        s: StreamId,
        commit: Option<String>,
        written: BTreeMap<String, String>,
    ) -> villa::Result<OverlayState> {
        let mut now = BTreeMap::new();
        for path in written.keys() {
            // hashes to compare, not a read: a text that is not known does not stop the end of the commit
            let hash = match self.text_held(b, s, std::path::Path::new(path))? {
                Some(bytes) => hash_text(&String::from_utf8_lossy(&bytes)),
                None => ABSENT.to_owned(),
            };
            now.insert(path.clone(), hash);
        }
        let ev = OverlayEvent::Committed {
            commit,
            written,
            now,
        };
        self.apply_event(s, &ev)
    }

    fn apply_event(&mut self, s: StreamId, ev: &OverlayEvent) -> villa::Result<OverlayState> {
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
