//! The sessions' edit-history port (`einherjar::history`) on the streams service: a session is one writer
//! (`agent_writer`, the same across its process epochs), its writes are takes of the stream of its task (or the branch's
//! trunk) with the step's cause, and a session that has ended writes nothing.
//!
//! A session's write (`on_agent_write`) renames the file and records it in one call of the store, and a claim reads the
//! disk in a call of its own: what a claim reads is always what the stream was told.
//!
//! A record of the port is a place in a stream's list: the number of events the list has after a take. `newest_caused`
//! gives the place after the newest take of a session; `boundary` the length of the branch's trunk now.

use bru::Top;
use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::AsFd;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::snapshot::Held;
use einherjar::history::{EditHistory, Flight, Landing, Start, StepClaim, TreeHistory};
use runstav::methods::files::Privacy;
use skra::TaskId;
use spor::{Cause, RepoBranch, TakeFrom};

use super::Service;
use super::door::tool_writer;
use super::edit::{Agent, By, agent_writer, take_disk, whole_text_events};
use crate::git_actions::run::{As, LOCAL, git};

/// The outside writer of the text the disk held before a session's first write to a file: the base, which blame leaves out
/// (no record wrote it).
pub(crate) const DISK_BASE: &str = "disk";

/// Whether writer `spec` is the disk's outside writer (the registry names an outside tool `outside:<tool>`).
pub(super) fn is_disk_base(spec: &spor::WriterSpec) -> bool {
    matches!(spec.kind, spor::WriterKind::Outside)
        && (spec.name == DISK_BASE || spec.name.strip_prefix("outside:") == Some(DISK_BASE))
}

/// Whether session `sid` has ended (its `Life` is `Ended`): read from the session's row, never written here.
pub type Ended = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The streams as the sessions reach them.
pub struct Sessions {
    svc: Arc<Service>,
    ended: Ended,
}

impl Sessions {
    pub fn new(svc: Arc<Service>, ended: Ended) -> Sessions {
        Sessions { svc, ended }
    }
}

impl EditHistory for Sessions {
    fn of_tree(&self, b: &saman::Blocking, root: &Path) -> Option<Arc<dyn TreeHistory>> {
        let top = Top::of(b, root);
        let opened = self
            .svc
            .opened_branch(root)
            .or_else(|| self.svc.opened_branch(top.dir()));
        // a checkout with no branch and no editor has no history
        opened.clone().or_else(|| head_branch(b, top.dir()))?;
        Some(Arc::new(InTree {
            svc: self.svc.clone(),
            ended: self.ended.clone(),
            prefix: top.prefix_of(root).to_path_buf(),
            top,
            dir: root.to_path_buf(),
            opened,
            born: crate::clock::wall_secs(),
        }))
    }
}

/// The text of the `HEAD` file of the checkout `root`: its `.git/HEAD`, or, in a linked worktree (its `.git` is a file that
/// names the git folder, one of the repository's `worktrees/` folders), that folder's `HEAD`.
fn head_file(b: &saman::Blocking, root: &Path) -> Option<Vec<u8>> {
    use std::os::fd::AsFd;
    let dir = eitri::fs::open(b, root).ok()?;
    if let Ok(head) = eitri::read_regular(b, dir.as_fd(), Path::new(".git/HEAD"), 4096) {
        return Some(head);
    }
    let link = eitri::read_regular(b, dir.as_fd(), Path::new(".git"), 4096).ok()?;
    let link = String::from_utf8(link).ok()?;
    let target = Path::new(link.trim().strip_prefix("gitdir: ")?);
    let target = root.join(target);
    // only a linked worktree's folder of a repository: `<repo>/.git/worktrees/<name>`
    let in_worktrees = target.parent().and_then(|p| p.file_name()) == Some("worktrees".as_ref());
    if !in_worktrees {
        return None;
    }
    let git = eitri::fs::open(b, &target).ok()?;
    eitri::read_regular(b, git.as_fd(), Path::new("HEAD"), 4096).ok()
}

/// The branch the folder's `HEAD` names (read through `eitri`: no link followed, no git run there); none for a detached
/// head or a name that is not a plain branch name.
pub fn head_branch(b: &saman::Blocking, root: &Path) -> Option<String> {
    let head = head_file(b, root)?;
    let name = String::from_utf8(head)
        .ok()?
        .trim_end()
        .strip_prefix("ref: refs/heads/")?
        .to_owned();
    let plain = !name.is_empty()
        && !name.starts_with('-')
        && name
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != ".." && !p.starts_with('.'))
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+'));
    plain.then_some(name)
}

/// Branch `name` of the repository that `dir` is in: what has one trunk. The repository is the true path of its common git
/// folder, read from the files with no git process; of a folder with no git, its own true path.
pub fn repo_branch(b: &saman::Blocking, dir: &Path, name: &str) -> RepoBranch {
    let top = Top::of(b, dir);
    let repo = match stofn::gitdirs::git_dirs(b, top.dir()) {
        Some((_, common)) => common,
        None => eitri::fs::canonicalize(b, top.dir()).unwrap_or_else(|_| top.dir().to_path_buf()),
    };
    RepoBranch {
        repo,
        name: name.to_owned(),
    }
}

/// The task a cause names, when it is a number: the stream of that task is where the write goes (any other cause goes to
/// the branch's trunk).
fn task_of(cause: &Cause) -> Option<TaskId> {
    cause
        .task
        .as_deref()
        .and_then(|t| t.parse::<u64>().ok())
        .map(TaskId)
}

/// The paths git says differ from the head in the checkout `root`, as it would write `status`: changed, added, removed,
/// renamed (both names) and untracked.
fn differing_from_head(b2: &saman::Blocking, root: &Path) -> villa::Result<Vec<PathBuf>> {
    let out = git(
        b2,
        root,
        As::Reader,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        None,
        Some(LOCAL),
        None,
    )?;
    let mut paths = Vec::new();
    let mut fields = out.split(|b| *b == 0).filter(|f| !f.is_empty());
    while let Some(f) = fields.next() {
        let Some(path) = f.get(3..).and_then(|p| std::str::from_utf8(p).ok()) else {
            continue;
        };
        paths.push(PathBuf::from(path));
        // a rename or a copy: the next field is the old name
        if (matches!(f.first(), Some(b'R' | b'C')) || matches!(f.get(1), Some(b'R' | b'C')))
            && let Some(old) = fields.next().and_then(|p| std::str::from_utf8(p).ok())
        {
            paths.push(PathBuf::from(old));
        }
    }
    Ok(paths)
}

/// One checkout's stream: where its sessions write.
struct InTree {
    svc: Arc<Service>,
    ended: Ended,
    /// The checkout's top: where the stream's paths are from.
    top: Top,
    /// The session's folder, and its path from the top: the session's own paths are from here.
    dir: PathBuf,
    prefix: PathBuf,
    /// The branch an editor opened the checkout on: what a detached head keeps.
    opened: Option<String>,
    /// The hub's time this checkout's port was made: a session's step loop makes it once, when the session starts, so a file
    /// older than this was not made by the session.
    born: f64,
}

impl InTree {
    /// Whether the file `rel` was last changed before the session started (an unreadable file: no).
    fn older_than_session(&self, b: &saman::Blocking, rel: &Path) -> bool {
        eitri::fs::symlink_metadata(b, self.top.join(rel))
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .is_some_and(|d| d.as_secs_f64() < self.born)
    }

    /// `rel`'s text in the head commit, when git is asked at all (the tree is plain git) and the head holds it.
    fn head_text(&self, b: &saman::Blocking, rel: &Path) -> Option<String> {
        let out = git(
            b,
            self.top.dir(),
            As::Reader,
            &["show", &format!("HEAD:{}", rel.display())],
            None,
            Some(LOCAL),
            None,
        )
        .ok()?;
        String::from_utf8(out).ok()
    }

    /// The trunk's key as the checkout is now: `HEAD` is read at each use, since a terminal switches branches.
    fn branch(&self, b: &saman::Blocking) -> RepoBranch {
        let name = head_branch(b, self.top.dir())
            .or_else(|| self.opened.clone())
            .unwrap_or_default();
        repo_branch(b, self.top.dir(), &name)
    }

    /// The typing that waits in the editors' journals is taken first, so that a session's change is not measured from a
    /// text that lacks it. The files of `paths` whose journal does not read are left out: their text is not known.
    fn take_typing(&self, b: &saman::Blocking, paths: &mut Vec<PathBuf>) -> villa::Result<()> {
        let (_, failed) = self.svc.intake_here(b, self.svc.projects())?;
        if failed.is_empty() {
            return Ok(());
        }
        let docs: Vec<skra::DocId> = failed.iter().map(|f| f.0).collect();
        let (branch, top) = (self.branch(b), self.top.clone());
        let held = self.svc.call_sync(b, move |b, st| -> villa::Result<_> {
            let s = st.trunk(&branch)?;
            st.paths(b, s)
        })??;
        paths.retain(|p| {
            !docs.contains(&skra::doc_id_of(&top.join(p)))
                && !held.get(p).is_some_and(|d| docs.contains(d))
        });
        Ok(())
    }

    /// What each of `paths` held in the tree of `start`: none where there was no such file. A path outside the session's
    /// folder, one that the tree cannot say anything of, and a file that is no text are not in the answer.
    fn texts_at(
        &self,
        b: &saman::Blocking,
        start: &Start,
        paths: &[PathBuf],
    ) -> BTreeMap<PathBuf, Option<String>> {
        let mut out = BTreeMap::new();
        for p in paths {
            let Some(rel) = p.strip_prefix(&self.prefix).ok().and_then(Path::to_str) else {
                continue;
            };
            let (root, dir, tree) = (&start.checkpoints, &self.dir, &start.tree);
            let text = match crate::snapshot::held(b, root, dir, tree, rel) {
                Held::No => None,
                Held::NotTold => continue,
                Held::Yes => match crate::snapshot::blob(b, root, dir, tree, rel)
                    .ok()
                    .and_then(|t| String::from_utf8(t).ok())
                {
                    Some(text) => Some(text),
                    None => continue,
                },
            };
            out.insert(p.clone(), text);
        }
        out
    }

    fn live(&self, sid: &str) -> villa::Result<()> {
        if (self.ended)(sid) {
            return Err(villa::Error::refused(format!(
                "session {sid} has ended: it writes nothing"
            )));
        }
        Ok(())
    }

    /// Leaves in PATHS (from the top) those whose text the history may take. Each other file (a secret or ignored one,
    /// or one that nobody can ask about now) is told in its stream, because no undo can change it.
    fn leave_private_out(
        &self,
        b2: &saman::Blocking,
        task: Option<TaskId>,
        paths: &mut Vec<PathBuf>,
    ) -> villa::Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        // asked here and not on the store's thread: the answer can wait for the deny list
        let asked = paths.iter().map(|p| self.top.join(p)).collect();
        let words = (self.svc.hooks().private)(asked)
            .unwrap_or_else(|_| vec![Privacy::NotKnown; paths.len()]);
        let mut words = words.into_iter();
        let mut left = Vec::new();
        paths.retain(|p| match words.next().unwrap_or(Privacy::NotKnown) {
            Privacy::Normal => true,
            word => {
                left.push((p.clone(), word));
                false
            }
        });
        if left.is_empty() {
            return Ok(());
        }
        let branch = self.branch(b2);
        self.svc.call_sync(b2, move |b, st| -> villa::Result<()> {
            let s = st.stream_for(b, task, &branch)?;
            for (rel, word) in left {
                st.notice(
                    s,
                    &format!("no-copy:{}", rel.display()),
                    &no_copy(word, &rel),
                )?;
            }
            Ok(())
        })?
    }
}

/// What a stream says of the file at REL whose text the history does not take, for the word WORD of it.
pub(super) fn no_copy(word: Privacy, rel: &Path) -> String {
    let rel = rel.display();
    match word {
        Privacy::NotKnown => format!(
            "The history keeps no copy of {rel}: the hub cannot ask now whether it is private, so it cannot undo a \
             change of it."
        ),
        _ => format!(
            "The history keeps no copy of {rel} (a secret or ignored file), so it cannot undo a change of it."
        ),
    }
}

impl TreeHistory for InTree {
    fn attach_agent(&self, _flight: Arc<Flight>) -> Box<dyn Send + Sync> {
        // nothing watches the checkout for a session: its edits are taken at its claims and writes only
        Box::new(())
    }

    fn claim(&self, b2: &saman::Blocking, step: StepClaim<'_>) -> villa::Result<()> {
        let StepClaim {
            reports,
            named,
            plain_git,
            sid,
            cause,
            end: _,
            start,
        } = step;
        self.live(sid)?;
        // a session names a file from its folder; git names one from the top, as a stream does
        let mut paths: Vec<PathBuf> = named.iter().map(|p| self.prefix.join(p)).collect();
        let by_name: BTreeSet<PathBuf> = paths.iter().cloned().collect();
        if plain_git {
            paths.extend(differing_from_head(b2, self.top.dir())?);
        }
        // git lists the temporary file of a write that waits for its call of the store
        paths.retain(|p| {
            !p.is_absolute()
                && p.components().all(|c| matches!(c, Component::Normal(_)))
                && !einherjar::pair::disk::is_temporary(p)
        });
        paths.sort();
        paths.dedup();
        self.leave_private_out(b2, task_of(&cause), &mut paths)?;
        if paths.is_empty() {
            return Ok(());
        }
        // what each file held when the call was about to run, where the hub has a tree from then
        let started: BTreeMap<PathBuf, Option<String>> = start
            .map(|start| self.texts_at(b2, start, &paths))
            .unwrap_or_default();
        let before_run = start.is_some_and(|s| s.before_run);
        let reports: Vec<(PathBuf, einherjar::history::Report)> = reports
            .iter()
            .map(|r| (self.prefix.join(&r.path), r.clone()))
            .collect();
        let mark = start.map_or(0, |s| usize::try_from(s.mark).unwrap_or(0));
        // before the bases: it leaves out the files that hold typing which was not read, and those are nobody's change here
        self.take_typing(b2, &mut paths)?;
        if paths.is_empty() {
            return Ok(());
        }
        // a file the stream lacks has a text the agent's change is measured from: the disk's own when it is older than the
        // session (the user's, never the agent's), else the head's (git) when the tree is plain git
        let bases: Vec<(PathBuf, Option<String>, bool)> = paths
            .iter()
            .map(|p| {
                let before = self.older_than_session(b2, p);
                let head = (plain_git && !before)
                    .then(|| self.head_text(b2, p))
                    .flatten();
                (p.clone(), head, before)
            })
            .collect();
        let (branch, top, who) = (
            self.branch(b2),
            self.top.clone(),
            Agent {
                sid: sid.to_owned(),
                root: Some(self.top.dir().to_path_buf()),
            },
        );
        let task = task_of(&cause);
        self.svc.call_sync(b2, move |b, st| -> villa::Result<()> {
            let s = st.stream_for(b, task, &branch)?;
            let w = agent_writer(st, &who)?;
            let mut moved_on = BTreeSet::new();
            let mut rest = Vec::new();
            let then = st.version_at(b, s, mark)?;
            for (p, head, before) in bases {
                if let Some(text) = started.get(&p) {
                    // what was on disk when the call was about to run is the disk's, unless the stream has moved on
                    let doc = st.paths(b, s)?.get(&p).copied();
                    let moved = match doc {
                        Some(d) => !st.events(b, s, Some(d), &then)?.is_empty(),
                        None => false,
                    };
                    if moved {
                        moved_on.insert(p.clone());
                    }
                    if !moved
                        && (doc.is_some() || text.is_some())
                        && !st.not_known_for_disk_at(s, &p)?
                    {
                        let disk = tool_writer(st, DISK_BASE, top.dir())?;
                        let by = By(disk, None);
                        match take_disk(b, st, s, &p, text.as_deref(), by, &Cause::default()) {
                            // a file held as bytes
                            Err(e) if e.kind() == villa::Kind::Refused => {}
                            other => {
                                other?;
                            }
                        }
                    }
                    rest.push(p);
                    continue;
                }
                // a file with a mark gets no base either: the take below leaves it out and says so
                if !st.paths(b, s)?.contains_key(&p) && !st.not_known_for_disk_at(s, &p)? {
                    let base = if before {
                        eitri::fs::open(b, top.dir()).ok().and_then(|dir| {
                            eitri::read_regular(b, dir.as_fd(), &p, 64 << 20)
                                .ok()
                                .and_then(|b| String::from_utf8(b).ok())
                        })
                    } else {
                        head
                    };
                    if let Some(base) = base.filter(|b| !b.is_empty()) {
                        let disk = tool_writer(st, DISK_BASE, top.dir())?;
                        if before {
                            let text = Some(base.as_str());
                            take_disk(b, st, s, &p, text, By(disk, None), &Cause::default())?;
                        } else {
                            // the head's text is the base only: it is not what is on disk
                            let evs =
                                whole_text_events(b, st, s, By(disk, None), &p, Some(&base), None)?;
                            if !evs.is_empty() {
                                st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)?;
                            }
                        }
                    }
                    if before {
                        continue;
                    }
                }
                rest.push(p);
            }
            // a change is the agent's alone where the call named the file and either its report is the whole change, or the
            // tree from before the call has the file and the stream has not moved; every other can be the user's too
            let (mut sure, mut unsure) = (Vec::new(), Vec::new());
            for p in rest {
                let mut alone = by_name.contains(&p)
                    && before_run
                    && started.contains_key(&p)
                    && !moved_on.contains(&p);
                // the stream has no text to compare a report with for a file with a mark; the take below leaves it out
                if !alone && by_name.contains(&p) && !st.left_out(b, s, &p)? {
                    let before = st.text(b, s, &p)?.and_then(|t| String::from_utf8(t).ok());
                    let now = eitri::fs::read_to_string(b, top.join(&p)).ok();
                    alone = reports
                        .iter()
                        .any(|(at, r)| *at == p && r.explains(before.as_deref(), now.as_deref()));
                }
                match alone && !cause.unsure {
                    true => sure.push(p),
                    false => unsure.push(p),
                }
            }
            if !sure.is_empty() {
                bru::take_disk_dir(b, st, s, &top, &sure, w, &cause)?;
            }
            if !unsure.is_empty() {
                let cause = Cause {
                    unsure: true,
                    ..cause
                };
                bru::take_disk_dir(b, st, s, &top, &unsure, w, &cause)?;
            }
            Ok(())
        })?
    }

    fn mark(&self, b2: &saman::Blocking, cause: &Cause) -> villa::Result<i64> {
        let (branch, task) = (self.branch(b2), task_of(cause));
        let len = self
            .svc
            .call_sync(b2, move |b, st| -> villa::Result<usize> {
                let s = st.stream_for(b, task, &branch)?;
                st.list_len(b, s)
            })??;
        i64::try_from(len).map_err(|_| villa::Error::internal("a stream list is longer than i64"))
    }

    fn newest_caused(
        &self,
        b2: &saman::Blocking,
        sid: &str,
        _end: f64,
        step: Option<i64>,
    ) -> Option<i64> {
        let (sid, step) = (sid.to_owned(), step.map(|n| n.to_string()));
        self.svc
            .call_sync(b2, move |b, st| -> villa::Result<Option<i64>> {
                let mut newest: Option<(u64, usize)> = None;
                for stream in st.streams()? {
                    for t in st.takes(b, stream.id)? {
                        let mine = t.cause.session.as_deref() == Some(sid.as_str())
                            && t.cause.step.as_deref() != Some("undo")
                            && step
                                .as_ref()
                                .is_none_or(|n| t.cause.step.as_deref() == Some(n.as_str()));
                        if mine && newest.is_none_or(|(s, at)| (stream.id.0, t.index) >= (s, at)) {
                            newest = Some((stream.id.0, t.index + t.count));
                        }
                    }
                }
                Ok(newest.and_then(|(_, at)| i64::try_from(at).ok()))
            })
            .ok()?
            .ok()?
    }

    fn boundary(&self, b2: &saman::Blocking, _now: f64) -> villa::Result<i64> {
        let branch = self.branch(b2);
        let len = self
            .svc
            .call_sync(b2, move |b, st| -> villa::Result<usize> {
                let s = st.trunk(&branch)?;
                st.list_len(b, s)
            })??;
        i64::try_from(len).map_err(|_| villa::Error::internal("a stream list is longer than i64"))
    }

    fn changes_since(
        &self,
        b2: &saman::Blocking,
        since: i64,
    ) -> villa::Result<(String, Vec<String>)> {
        let (branch, len) = (self.branch(b2), usize::try_from(since).unwrap_or(0));
        self.svc.call_sync(b2, move |b, st| -> villa::Result<_> {
            let s = st.trunk(&branch)?;
            let (then, now) = (st.version_at(b, s, len)?, st.stream_version(b, s)?);
            let (mut diff, mut tracked) = (String::new(), Vec::new());
            for (path, doc) in st.paths(b, s)? {
                // named in the diff itself, which its reader reads
                if st.not_known(doc)? {
                    diff.push_str(&format!(
                        "# not shown: {}: the hub does not know the editor's text of this file\n",
                        path.display()
                    ));
                    continue;
                }
                let before: String = st.doc_at(b, s, doc, &then)?.text.into_iter().collect();
                let after: String = st.doc_at(b, s, doc, &now)?.text.into_iter().collect();
                if before == after {
                    continue;
                }
                let rel = path.to_string_lossy().into_owned();
                // the content rule, over the whole text: a key can be typed in parts, and no line of the diff may
                // show one; the file counts as covered, so no other diff shows it either
                let secret = |t: &str| stig::secret::content(t.as_bytes());
                if secret(&before) || secret(&after) {
                    diff.push_str(&format!(
                        "# not shown: {rel}: it has a secret inside (a key or a token)\n"
                    ));
                    tracked.push(rel);
                    continue;
                }
                let (a, b) = (format!("a/{rel}"), format!("b/{rel}"));
                diff.push_str(&format!("diff --git {a} {b}\n"));
                diff.push_str(
                    &similar::TextDiff::from_lines(&before, &after)
                        .unified_diff()
                        .header(&a, &b)
                        .to_string(),
                );
                tracked.push(rel);
            }
            Ok((diff, tracked))
        })?
    }

    fn note_cause(&self, cause: Cause) {
        self.svc.note_cause(self.top.dir(), cause);
    }

    fn on_agent_write(
        &self,
        b2: &saman::Blocking,
        rel: &str,
        bytes: &[u8],
        sid: &str,
        cause: Cause,
        landing: &Arc<Landing>,
    ) -> villa::Result<()> {
        self.live(sid)?;
        // a file that is not text is taken at the step's claim, as bytes
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Ok(());
        };
        let mut rels = vec![self.prefix.join(rel)];
        self.leave_private_out(b2, task_of(&cause), &mut rels)?;
        self.take_typing(b2, &mut rels)?;
        // a file whose journal does not read is left out; the write still lands
        let Some(rel) = rels.pop() else {
            landing.land(b2);
            return Ok(());
        };
        let (branch, text) = (self.branch(b2), text.to_owned());
        let who = Agent {
            sid: sid.to_owned(),
            root: Some(self.top.dir().to_path_buf()),
        };
        let task = task_of(&cause);
        let (top, landing) = (self.top.clone(), landing.clone());
        // the rename and the record are one call of the store: a claim reads the disk in a call of its own, so it never
        // sees the one without the other. Only the safe write's compare and exchange run here (no sync, no wait)
        let done = self.svc.call_sync(b2, move |b, st| -> villa::Result<()> {
            let s = st.stream_for(b, task, &branch)?;
            // the file as it is comes first, as the disk's: an outside change before this write is not the agent's, and
            // the agent's change is then of the text that it had on disk.  A file that the stream and the disk do not
            // have, or an empty one, has no such text
            let was = eitri::fs::open(b, top.dir()).ok().and_then(|dir| {
                eitri::read_regular(b, dir.as_fd(), &rel, 64 << 20)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
            });
            // the text of a file with a mark takes no change, also not one of the disk: the check below says so
            if let Some(was) = was
                && !st.not_known_for_disk_at(s, &rel)?
                && was != text
                && (!was.is_empty() || st.paths(b, s)?.contains_key(&rel))
            {
                let disk = tool_writer(st, DISK_BASE, top.dir())?;
                let cause = Cause::default();
                match take_disk(b, st, s, &rel, Some(&was), By(disk, None), &cause) {
                    // a file held as bytes: the claim takes it
                    Err(e) if e.kind() == villa::Kind::Refused => {}
                    other => {
                        other?;
                    }
                }
            }
            let w = agent_writer(st, &who)?;
            // a write that does not land has no record: the stream never says what the disk does not hold
            if !landing.land(b) {
                return Ok(());
            }
            // the file holds the write, the stream does not: the session's write says so
            if st.not_known_for_disk_at(s, &rel)? {
                st.notice(
                    s,
                    &format!("not-taken:{}", rel.display()),
                    &format!(
                        "A session's write of {} is in the file, and not in the history: the hub does not know the \
                         editor's text of this file. Save it in the editor, or choose in the strip above it.",
                        rel.display()
                    ),
                )?;
                return Ok(());
            }
            take_disk(b, st, s, &rel, Some(&text), By(w, task), &cause)?;
            Ok(())
        })?;
        match done {
            // a file held as bytes: the claim takes it
            Err(e) if e.kind() == villa::Kind::Refused => Ok(()),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests;
