//! A stream's worktree: its files on disk under `<service folder>/worktrees/<stream id>`, made from the stream's text on need,
//! with one state (`spor::WorktreeState`, a row of the store) and one owner of that state: the store's `transition`.

use std::path::{Component, Path, PathBuf};

use skra::{StreamId, WriterId};
use spor::{Cause, Store, WorktreeState, WriterKind, WriterSpec, WtEvent};

use super::disk::remove_tree;
use super::door::tool_writer;
use super::edit::{Agent, By, agent_writer, take_disk};
use super::{Hooks, Service, door, paths};

/// Why a worktree is wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    Build,
    Test,
    Index,
    Agent,
}

impl Need {
    /// The name of the hub writer that holds the worktree for this need.
    fn word(self) -> &'static str {
        match self {
            Need::Build => "build",
            Need::Test => "test",
            Need::Index => "index",
            Need::Agent => "agent",
        }
    }
}

/// A write that an agent made in its worktree outside its task's declared paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    pub agent: String,
    pub stream: StreamId,
    /// Relative to the worktree.
    pub path: PathBuf,
}

/// Whether `rel` is a plain relative path (no `..`, no root).
fn plain(rel: &Path) -> bool {
    !rel.is_absolute() && rel.components().all(|c| matches!(c, Component::Normal(_)))
}

/// The stream's own text `bytes` of `rel` is on disk under `dir` now: a change after it is one of that text.
fn wrote(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    dir: &Path,
    rel: &Path,
    bytes: &[u8],
) -> villa::Result<()> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Ok(());
    };
    let hub = tool_writer(st, "worktree", dir)?;
    match take_disk(b, st, s, rel, Some(text), By(hub, None), &Cause::default()) {
        // a file the stream holds as bytes has no text to note
        Err(e) if e.kind() == villa::Kind::Refused => Ok(()),
        other => other.map(|_| ()),
    }
}

/// The files of stream `s`'s text written under `dir`, which is made again from nothing.
fn materialise(b: &saman::Blocking, st: &mut Store, s: StreamId, dir: &Path) -> villa::Result<()> {
    if let (Some(parent), Some(name)) = (dir.parent(), dir.file_name().and_then(|n| n.to_str())) {
        eitri::fs::create_dir_all(b, parent)?;
        remove_tree(b, parent, name)?;
    }
    eitri::fs::create_dir_all(b, dir)?;
    for path in st.paths(b, s)?.into_keys() {
        if !plain(&path) {
            continue;
        }
        let Some(bytes) = st.text(b, s, &path)? else {
            continue;
        };
        let abs = dir.join(&path);
        if let Some(p) = abs.parent() {
            eitri::fs::create_dir_all(b, p)?;
        }
        // the folder is new: a write that only makes a file can take no text away
        eitri::fs::write_new(b, &abs, &bytes)?;
        wrote(b, st, s, dir, &path, &bytes)?;
    }
    Ok(())
}

/// The agent that is attached to stream `s`'s worktree: the first writer of kind agent or outside.
pub(super) fn agent_of(st: &mut Store, s: StreamId) -> Option<Agent> {
    let WorktreeState::Materialised { writers, .. } = st.worktree_state(s).ok()? else {
        return None;
    };
    writers.into_iter().find_map(|w| {
        let spec = st.writer_of(w)?;
        matches!(spec.kind, WriterKind::Agent | WriterKind::Outside).then(|| Agent {
            root: door::folder_of(&spec),
            sid: spec.name,
        })
    })
}

/// A file outside the declared paths that goes back to the stream's text.
pub(super) struct PutBack {
    rel: PathBuf,
    /// The text that was found on disk (none: no file): what the write must still find.
    found: Option<eitri::safe::Id>,
    /// The stream's text (none: the stream has no such file).
    current: Option<Vec<u8>>,
}

/// The files of BACK put back under DIR, each by the safe write: with each, why it was not.
pub(super) fn write_back(
    b: &saman::Blocking,
    dir: &Path,
    back: Vec<PutBack>,
) -> Vec<(PutBack, Option<String>)> {
    let mut out = Vec::new();
    for file in back {
        let abs = dir.join(&file.rel);
        let parents = match (abs.parent(), &file.current) {
            (Some(parent), Some(_)) => eitri::fs::create_dir_all(b, parent),
            _ => Ok(()),
        };
        let why = match parents {
            Err(e) => Some(e.to_string()),
            Ok(()) => eitri::safe::write(
                b,
                &eitri::safe::Request {
                    path: &abs,
                    expected: file.found,
                    new: file.current.as_deref(),
                    mode: None,
                    op: "put-back",
                    root: Some(dir),
                },
            )
            .err()
            .map(|refused| refused.to_string()),
        };
        out.push((file, why));
    }
    out
}

/// What [`write_back`] did, noted in the store: the stream's text is on disk, and the agent is told.
pub(super) fn record_back(
    b: &saman::Blocking,
    st: &mut Store,
    who: &Agent,
    dir: &Path,
    s: StreamId,
    done: Vec<(PutBack, Option<String>)>,
) -> villa::Result<()> {
    for (file, why) in done {
        let outcome = match why {
            None => {
                // the stream can have another text since the write began: the old one is then not taken back into it,
                // and the next look at the file puts the new one there
                if let Some(bytes) = &file.current
                    && st.text(b, s, &file.rel)?.as_ref() == Some(bytes)
                {
                    wrote(b, st, s, dir, &file.rel, bytes)?;
                }
                "the file was put back".to_owned()
            }
            Some(why) => format!("the file could not be put back: {why}"),
        };
        st.notice(
            s,
            &format!("outside-write:{}:{}", who.sid, file.rel.display()),
            &format!(
                "{} wrote {} outside the files its task declares; {outcome}.",
                who.sid,
                file.rel.display()
            ),
        )?;
    }
    Ok(())
}

/// The files `changed` in stream `s`'s worktree `dir`, as `check_worktree` takes them, on the store's thread: the
/// violations, and the files that must go back.
pub(super) fn check_inner(
    b2: &saman::Blocking,
    st: &mut Store,
    hooks: &Hooks,
    who: &Agent,
    dir: &Path,
    s: StreamId,
    changed: &[PathBuf],
) -> villa::Result<(Vec<Violation>, Vec<PutBack>)> {
    let task = st.stream(s)?.task;
    let declared = task.and_then(|t| (hooks.declared)(t)).unwrap_or_default();
    let w = agent_writer(st, who)?;
    if matches!(st.worktree_state(s)?, WorktreeState::Materialised { .. }) {
        st.worktree_event(s, &WtEvent::Attach(w))?;
    }
    let mut out = Vec::new();
    let mut back = Vec::new();
    for rel in changed {
        // the hub's own write under way is no write of the agent: its rename needs the file
        if !plain(rel) || einherjar::pair::disk::is_temporary(rel) {
            continue;
        }
        let abs = dir.join(rel);
        let disk = match eitri::fs::read(b2, &abs) {
            Ok(b) => Some(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                tracing::debug!(path = %abs.display(), "streams: a changed path is not read: {e}");
                continue;
            }
        };
        let current = st.text(b2, s, rel)?;
        if disk == current {
            continue;
        }
        if !paths::allowed(&declared, rel) {
            // the write of the file syncs: it runs off the store's thread ([`write_back`])
            back.push(PutBack {
                rel: rel.clone(),
                found: disk.as_deref().map(eitri::safe::id),
                current,
            });
            out.push(Violation {
                agent: who.sid.clone(),
                stream: s,
                path: rel.clone(),
            });
            continue;
        }
        let text = match &disk {
            Some(b) => match std::str::from_utf8(b) {
                Ok(t) => Some(t),
                Err(_) => continue,
            },
            None => None,
        };
        let cause = Cause {
            session: Some(who.sid.clone()),
            task: task.map(|t| t.0.to_string()),
            ..Cause::default()
        };
        take_disk(b2, st, s, rel, text, By(w, task), &cause)?;
    }
    Ok((out, back))
}

impl Service {
    /// The folder of stream `s`'s worktree (a pure function of the id).
    pub fn worktree_path(&self, s: StreamId) -> PathBuf {
        self.dir.join("worktrees").join(s.0.to_string())
    }

    /// The worktree of stream `s`, made from the stream's text when it is not on disk. The caller's need holds it until
    /// [`Service::release`].
    pub async fn worktree(&self, s: StreamId, why: Need) -> villa::Result<PathBuf> {
        let dir = self.worktree_path(s);
        let at = dir.clone();
        self.call(move |b, st| -> villa::Result<()> {
            let w = st.writer(WriterSpec {
                kind: WriterKind::Hub,
                name: why.word().into(),
                machine: "hub".into(),
            })?;
            let fresh = matches!(
                st.worktree_state(s)?,
                WorktreeState::Absent | WorktreeState::Dropped { .. }
            );
            if fresh || !eitri::fs::present(b, &at) {
                materialise(b, st, s, &at)?;
            }
            if fresh {
                let at = st.stream_version(b, s)?;
                st.worktree_event(s, &WtEvent::Materialised { at })?;
            }
            if matches!(st.worktree_state(s)?, WorktreeState::Materialised { .. }) {
                st.worktree_event(s, &WtEvent::Attach(w))?;
            }
            Ok(())
        })
        .await??;
        if why == Need::Agent {
            self.watch_path(&dir);
        }
        Ok(dir)
    }

    /// Writer `w` leaves the worktree; it is idle from now.
    pub async fn release(&self, s: StreamId, w: WriterId) -> villa::Result<()> {
        self.call(move |_b, st| -> villa::Result<()> {
            if matches!(st.worktree_state(s)?, WorktreeState::Materialised { .. }) {
                st.worktree_event(s, &WtEvent::Release(w))?;
            }
            Ok(())
        })
        .await?
    }

    /// The files `changed` under stream `s`'s worktree, written by `who` directly on the disk: a file inside the task's
    /// declared paths is taken as `who`'s edit; one outside is restored from the stream (no event), and one notice and one
    /// hook call name the agent and the path.
    pub async fn check_worktree(
        &self,
        s: StreamId,
        who: &Agent,
        changed: &[PathBuf],
    ) -> villa::Result<Vec<Violation>> {
        let (hooks, who, changed, dir) = (
            self.hooks(),
            who.clone(),
            changed.to_vec(),
            self.worktree_path(s),
        );
        let h = hooks.clone();
        let (w, d) = (who.clone(), dir.clone());
        let (found, back) = self
            .call(move |b, st| check_inner(b, st, &h, &w, &d, s, &changed))
            .await??;
        if !back.is_empty() {
            let d = dir.clone();
            let done = crate::clock::blocking(move |b| write_back(b, &d, back)).await?;
            self.call(move |b, st| record_back(b, st, &who, &dir, s, done))
                .await??;
        }
        for v in &found {
            (hooks.note)(v);
        }
        Ok(found)
    }
}
