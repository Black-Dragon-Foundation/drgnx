//! A stream's worktree: its files on disk under `<service folder>/worktrees/<stream id>`, made from the stream's text on need,
//! with one state (`spor::WorktreeState`, a row of the store) and one owner of that state: the store's `transition`.

use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::AsFd;
use std::path::{Component, Path, PathBuf};

use skra::{StreamId, WriterId};
use spor::{Cause, Store, WorktreeState, WriterKind, WriterSpec, WtEvent};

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

/// The files of a stream's text, as its worktree holds them.
type Files = BTreeMap<PathBuf, Vec<u8>>;

/// What a walk of a stream gives its worktree.
#[derive(Default)]
struct Walked {
    files: Files,
    /// Files with no text in the store. The worktree keeps what it has at these paths.
    left_out: BTreeSet<PathBuf>,
}

fn files_of(b: &saman::Blocking, st: &mut Store, s: StreamId) -> villa::Result<Walked> {
    let walk = st.walk(b, s)?;
    for (path, why) in &walk.left_out {
        tracing::info!(path = %path.display(), "streams: a worktree leaves a file out: {why}");
    }
    let mut walked = Walked {
        left_out: walk.left_out.into_keys().collect(),
        ..Walked::default()
    };
    for path in walk.files.into_keys() {
        if !plain(&path) {
            continue;
        }
        if let Some(bytes) = st.text(b, s, &path)? {
            walked.files.insert(path, bytes);
        }
    }
    Ok(walked)
}

/// Whether stream `s` has no worktree, by its state.
fn fresh(st: &mut Store, s: StreamId) -> villa::Result<bool> {
    Ok(matches!(
        st.worktree_state(s)?,
        WorktreeState::Absent | WorktreeState::Dropped { .. }
    ))
}

/// Writer `w` holds the worktree of stream `s`, if there is one.
fn attach(st: &mut Store, s: StreamId, w: WriterId) -> villa::Result<()> {
    if matches!(st.worktree_state(s)?, WorktreeState::Materialised { .. }) {
        st.worktree_event(s, &WtEvent::Attach(w))?;
    }
    Ok(())
}

/// What the store's thread did with a worktree that was written beside its place.
enum Placed {
    /// The worktree is there; the value holds what it replaced, to drop off this thread.
    Done(eitri::fs::Staged),
    /// The stream has other texts now: the folder, those texts, and what to write.
    Changed(eitri::fs::Staged, Walked, Vec<(PathBuf, Option<Vec<u8>>)>),
}

/// The folder MADE, a staged folder and what it holds, put at `dir` as the worktree of stream `s`, held by `w`.
fn place(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    w: WriterId,
    dir: &Path,
    made: (eitri::fs::Staged, Walked),
    again: bool,
) -> villa::Result<Placed> {
    let (mut staged, written) = made;
    let new = fresh(st, s)?;
    // another caller made it meanwhile
    if !new && eitri::fs::present(b, dir) {
        attach(st, s, w)?;
        return Ok(Placed::Done(staged));
    }
    let now = files_of(b, st, s)?;
    let gone = written
        .files
        .keys()
        .filter(|p| !now.files.contains_key(*p) && !now.left_out.contains(*p));
    let mut changes: Vec<_> = gone.map(|p| (p.clone(), None)).collect();
    let other = now
        .files
        .iter()
        .filter(|(p, text)| written.files.get(*p) != Some(*text));
    changes.extend(other.map(|(p, text)| (p.clone(), Some(text.clone()))));
    if !changes.is_empty() {
        if again {
            return Ok(Placed::Changed(staged, now, changes));
        }
        for (path, bytes) in &changes {
            staged.put(b, path, bytes.as_deref())?;
        }
        staged.sync(b)?;
    }
    // a left-out file that the folder has already keeps its bytes in the one that takes its place. No link is followed:
    // one could lead to a file that nobody may copy, so the folder stays as it is then
    for path in now.left_out.iter().filter(|p| plain(p)) {
        match eitri::fs::symlink_metadata(b, dir.join(path)) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                st.note_kept(s, path, None);
                continue;
            }
            Err(e) => return Err(e.into()),
        }
        let folder = eitri::fs::open(b, dir)?;
        let bytes = eitri::read_regular(b, folder.as_fd(), path, 64 << 20).map_err(|e| {
            villa::Error::refused(format!(
                "{}: the worktree cannot be made again with this file: {e}",
                path.display()
            ))
        })?;
        staged.put(b, path, Some(&bytes))?;
        st.note_kept(s, path, Some(&bytes));
        staged.sync(b)?;
    }
    staged.publish(b)?;
    for (path, bytes) in &now.files {
        wrote(b, st, s, dir, path, bytes)?;
    }
    if new {
        let at = st.stream_version(b, s)?;
        st.worktree_event(s, &WtEvent::Materialised { at })?;
    }
    attach(st, s, w)?;
    Ok(Placed::Done(staged))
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

/// A file after its put-back: why it was not put back, and what to tell of a text that the write set aside.
pub(super) type Returned = (PutBack, Option<String>, Option<String>);

/// The files of BACK put back under DIR, each by the safe write: with each, why it was not.
pub(super) fn write_back(b: &saman::Blocking, dir: &Path, back: Vec<PutBack>) -> Vec<Returned> {
    let mut out = Vec::new();
    for file in back {
        let abs = dir.join(&file.rel);
        let parents = match (abs.parent(), &file.current) {
            (Some(parent), Some(_)) => eitri::fs::create_dir_all(b, parent),
            _ => Ok(()),
        };
        let mut kept = None;
        let why = match parents {
            Err(e) => Some(e.to_string()),
            Ok(()) => match eitri::safe::write(
                b,
                &eitri::safe::Request {
                    path: &abs,
                    expected: file.found,
                    new: file.current.as_deref(),
                    mode: None,
                    op: "put-back",
                    root: Some(dir),
                },
            ) {
                Ok(done) => {
                    kept = eitri::safe::kept_note(&done.into_parts().1);
                    None
                }
                // an earlier put-back, or the agent itself, has put the file there
                Err(refused) if is_there(&refused, file.current.as_deref()) => None,
                Err(refused) => Some(refused.to_string()),
            },
        };
        out.push((file, why, kept));
    }
    out
}

/// Whether the refusal of a put-back says that the file is already as CURRENT has it.
fn is_there(refused: &eitri::safe::Refused, current: Option<&[u8]>) -> bool {
    match current {
        Some(bytes) => refused.is_saved_already(eitri::safe::id(bytes)),
        None => refused.why == eitri::safe::Why::Gone && refused.kept.is_empty(),
    }
}

/// What [`write_back`] did, noted in the store: the stream's text is on disk, and the agent is told.
pub(super) fn record_back(
    b: &saman::Blocking,
    st: &mut Store,
    who: &Agent,
    dir: &Path,
    s: StreamId,
    done: Vec<Returned>,
) -> villa::Result<()> {
    for (file, why, kept) in done {
        let mut outcome = match why {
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
        if let Some(kept) = kept {
            outcome = format!("{outcome}, and {kept}");
        }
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
        // a file that a walk leaves out is never taken and never put back: the store has no text to put
        if st.left_out(b2, s, rel)? {
            // the hub's own write of the file that it kept is no change
            let ours = eitri::fs::open(b2, dir)
                .ok()
                .and_then(|f| eitri::read_regular(b2, f.as_fd(), rel, 64 << 20).ok())
                .is_some_and(|bytes| st.is_kept(s, rel, &bytes));
            if !ours {
                st.notice(
                    s,
                    &format!("not-taken:{}", rel.display()),
                    &format!(
                        "A change of {} in a worktree was not taken: the hub keeps no text of this file.",
                        rel.display()
                    ),
                )?;
            }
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
    /// [`Service::release`]. The files are written off the store's thread.
    pub async fn worktree(&self, s: StreamId, why: Need) -> villa::Result<PathBuf> {
        let dir = self.worktree_path(s);
        let at = dir.clone();
        let (w, files) = self
            .call(move |b, st| -> villa::Result<(WriterId, Option<Walked>)> {
                let w = st.writer(WriterSpec {
                    kind: WriterKind::Hub,
                    name: why.word().into(),
                    machine: "hub".into(),
                })?;
                if fresh(st, s)? || !eitri::fs::present(b, &at) {
                    return Ok((w, Some(files_of(b, st, s)?)));
                }
                attach(st, s, w)?;
                Ok((w, None))
            })
            .await??;
        if let Some(files) = files {
            self.make_worktree(s, w, &dir, files).await?;
        }
        if why == Need::Agent {
            self.watch_path(&dir);
        }
        Ok(dir)
    }

    /// The worktree of stream `s` made at `dir` with FILES: they are written and synced beside it, and it takes its place
    /// in one step on the store's thread, when the stream still has these texts.
    async fn make_worktree(
        &self,
        s: StreamId,
        w: WriterId,
        dir: &Path,
        files: Walked,
    ) -> villa::Result<()> {
        let at = dir.to_path_buf();
        let (mut staged, mut files) = crate::clock::blocking(move |b| -> villa::Result<_> {
            let staged = eitri::fs::Staged::start(b, &at)?;
            for (path, bytes) in &files.files {
                staged.put(b, path, Some(bytes))?;
            }
            staged.sync(b)?;
            Ok((staged, files))
        })
        .await??;
        // a text that changed while its file was written is written again; after three rounds, on the store's thread
        let mut round = 1;
        loop {
            let at = dir.to_path_buf();
            let placed = self
                .call(move |b, st| place(b, st, s, w, &at, (staged, files), round < 3))
                .await??;
            match placed {
                Placed::Done(done) => {
                    // what the folder replaced goes off the store's thread
                    crate::clock::blocking(move |_| drop(done)).await?;
                    return Ok(());
                }
                Placed::Changed(again, now, changes) => {
                    (staged, files) = crate::clock::blocking(move |b| -> villa::Result<_> {
                        for (path, bytes) in &changes {
                            again.put(b, path, bytes.as_deref())?;
                        }
                        again.sync(b)?;
                        Ok((again, now))
                    })
                    .await??;
                    round += 1;
                }
            }
        }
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

#[cfg(test)]
mod put_back_tests {
    //! test-pattern: real disk (a temporary folder), no other program.
    use super::*;

    /// A second put-back of a file finds the text that the first one put there: the file was put back.
    #[test]
    fn a_second_put_back_of_a_file_counts_as_put_back() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            eitri::fs::write(b, d.path().join("a.txt"), "new\n").unwrap();
            let back = PutBack {
                rel: PathBuf::from("a.txt"),
                found: Some(eitri::safe::id(b"old\n")),
                current: Some(b"new\n".to_vec()),
            };
            let done = write_back(b, d.path(), vec![back]);
            assert_eq!(done[0].1, None);
        })
        .unwrap();
    }

    /// A side file that an earlier write left beside the file holds a text of its own: the put-back says where it is.
    #[test]
    fn a_put_back_tells_of_a_text_that_its_write_set_aside() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            eitri::fs::write(b, d.path().join("a.txt"), "old\n").unwrap();
            eitri::fs::write(b, d.path().join(".a.txt.drgnx-save"), "unseen\n").unwrap();
            let back = PutBack {
                rel: PathBuf::from("a.txt"),
                found: Some(eitri::safe::id(b"old\n")),
                current: Some(b"new\n".to_vec()),
            };
            let done = write_back(b, d.path(), vec![back]);
            assert_eq!(done[0].1, None);
            assert!(done[0].2.is_some(), "the text set aside is told");
        })
        .unwrap();
    }
}
