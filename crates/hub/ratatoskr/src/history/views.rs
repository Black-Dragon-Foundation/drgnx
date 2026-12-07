//! The history as views: `history/blame` (who wrote a range of a file's text, in which record and step) and
//! `history/hunks` (what changed on a branch since a record, numbered as `git diff --unified=0` numbers it).  Both read
//! the project's `history.db`; neither writes.  User only.

use super::{Hub, Tree, capture};
use crate::agents::session::{internal, invalid};
use crate::dispatch::Caller;
use crate::front::Front;
use runstav::methods::history as w;
use runstav::wire::Error;
use std::ops::Range;
use std::path::{Path, PathBuf};
use verdandi::OpId;

fn store(e: verdandi::Error) -> Error {
    match e {
        verdandi::Error::Refused(m) => invalid("history", m),
        verdandi::Error::NotFound(m) => invalid("history", format!("not found: {m}")),
        e => internal(e.to_string()),
    }
}

fn n(v: usize) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

impl Hub {
    /// Who wrote the characters RANGE of REL's document in TREE's branch, one span per run of one author's text made in
    /// one record.  Text of the base and typing no record holds yet are left out; a range past the text is cut.
    pub fn blame(
        &self,
        tree: &Tree,
        rel: &str,
        range: Range<usize>,
    ) -> verdandi::Result<Vec<w::BlameSpan>> {
        let mut g = self.lock();
        let branch = tree.branch_in(&mut g.h)?;
        let doc = g.h.doc_for(rel)?;
        let len =
            g.h.activate(doc, branch, || {
                Ok(capture::base_text(tree, rel).unwrap_or_default())
            })?
            .text()
            .chars()
            .count();
        let range = range.start.min(len)..range.end.min(len);
        let mut out = Vec::new();
        for b in g.h.blame(doc, branch, range)? {
            let author = g.h.author_of(b.peer)?;
            let rec = g.h.op(b.op)?;
            out.push(w::BlameSpan {
                start: n(b.range.start),
                end: n(b.range.end),
                author,
                record: b.op.0,
                session: rec.cause.session,
                step: rec.cause.step,
            });
        }
        Ok(out)
    }

    /// What changed on the history branch BRANCH since record SINCE; none when this project's history holds no such
    /// branch.
    pub fn hunks_since(
        &self,
        branch: &str,
        since: i64,
    ) -> verdandi::Result<Option<Vec<w::FileHunks>>> {
        let mut g = self.lock();
        let Some(b) = g.h.find_branch(branch)? else {
            return Ok(None);
        };
        let files = g.h.hunks(b, OpId(since))?;
        Ok(Some(
            files
                .into_iter()
                .map(|f| w::FileHunks {
                    path: f.path,
                    hunks: f
                        .hunks
                        .into_iter()
                        .map(|h| w::LineHunk {
                            old_start: n(h.old_start),
                            old_count: n(h.old_count),
                            new_start: n(h.new_start),
                            new_count: n(h.new_count),
                        })
                        .collect(),
                })
                .collect(),
        ))
    }
}

/// The whole-file blames kept, oldest dropped first.
#[derive(Default)]
pub struct BlameCache(std::collections::VecDeque<(Vec<u8>, w::GitBlamed)>);

impl BlameCache {
    const KEPT: usize = 16;

    fn get(&self, key: &[u8]) -> Option<w::GitBlamed> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, b)| b.clone())
    }

    fn put(&mut self, key: Vec<u8>, b: w::GitBlamed) {
        self.0.retain(|(k, _)| *k != key);
        if self.0.len() == Self::KEPT {
            self.0.pop_front();
        }
        self.0.push_back((key, b));
    }
}

const UNCOMMITTED: &str = "0000000000000000000000000000000000000000";

/// `git blame --porcelain`'s answer as the commits it names and, per line, the index of its commit.  Lines git calls
/// not committed yet are one commit of zeros authored by `You`, as the editor words them.
fn parse_blame(out: &[u8]) -> Option<(Vec<w::BlameCommit>, Vec<u32>)> {
    let text = String::from_utf8_lossy(out);
    let mut commits: Vec<w::BlameCommit> = Vec::new();
    let mut index: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut lines: Vec<u32> = Vec::new();
    let mut current: Option<u32> = None;
    for l in text.split('\n') {
        if l.starts_with('\t') {
            continue;
        }
        let mut f = l.split(' ');
        let (Some(sha), Some(_orig), Some(fin)) = (f.next(), f.next(), f.next()) else {
            // a key line of the commit just named
            if let (Some(i), Some((k, v))) = (current, l.split_once(' ')) {
                let c = &mut commits[i as usize];
                match k {
                    "author" if c.sha != UNCOMMITTED => c.author = v.to_owned(),
                    "author-time" if c.sha != UNCOMMITTED => c.time = v.parse().ok(),
                    "summary" if c.sha != UNCOMMITTED => c.summary = v.to_owned(),
                    _ => {}
                }
            }
            continue;
        };
        if sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            let fin: usize = fin.parse().ok()?;
            let i = *index.entry(sha.to_owned()).or_insert_with(|| {
                let none = sha == UNCOMMITTED;
                commits.push(w::BlameCommit {
                    sha: sha.to_owned(),
                    author: if none { "You".into() } else { String::new() },
                    time: None,
                    summary: if none {
                        "Uncommitted changes".into()
                    } else {
                        String::new()
                    },
                });
                u32::try_from(commits.len() - 1).unwrap_or(u32::MAX)
            });
            current = Some(i);
            if lines.len() < fin {
                lines.resize(fin, i);
            }
            lines[fin - 1] = i;
        } else if let (Some(i), Some((k, v))) = (current, l.split_once(' ')) {
            let c = &mut commits[i as usize];
            match k {
                "author" if c.sha != UNCOMMITTED => c.author = v.to_owned(),
                "author-time" if c.sha != UNCOMMITTED => c.time = v.parse().ok(),
                "summary" if c.sha != UNCOMMITTED => c.summary = v.to_owned(),
                _ => {}
            }
        }
    }
    Some((commits, lines))
}

/// How many lines TEXT has (a last line without its newline counts).
fn line_count(text: &str) -> usize {
    text.lines().count()
}

impl Hub {
    /// Git's blame of REL of TREE, whole file, for the text the editor's tracked buffer of it holds (unsaved typing
    /// included; else the file as it is).  One `git blame` child per distinct (path, HEAD, text): the answer is kept.
    /// A file git does not hold is all uncommitted.  Lines an agent wrote, from the edit history, ride along.
    pub fn git_blame(&self, tree: &Tree, rel: &str) -> verdandi::Result<w::GitBlamed> {
        let mirror = self.mirror_text(tree, rel)?;
        let key = {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            h.update(tree.root.as_os_str().as_encoded_bytes());
            h.update([0]);
            h.update(rel.as_bytes());
            h.update([0]);
            h.update(tree.base.as_deref().unwrap_or("").as_bytes());
            h.update([0]);
            match &mirror {
                Some(t) => h.update(t.as_bytes()),
                None => {
                    // the file as it is: its size and time stand for its text
                    let m = std::fs::metadata(tree.root.join(rel)).ok();
                    let t = m.as_ref().and_then(|m| m.modified().ok());
                    h.update(format!("{:?}{:?}", m.map(|m| m.len()), t));
                }
            }
            h.finalize().to_vec()
        };
        let cached = {
            let c = saman::lock(&self.blame_cache);
            c.get(&key)
        };
        if let Some(b) = cached {
            return Ok(b);
        }
        let bytes = mirror.as_ref().map(|t| t.as_bytes().to_vec());
        let blamed =
            match super::blob::blame_porcelain(&tree.git_dir, &tree.root, rel, bytes.as_deref()) {
                Ok(out) => parse_blame(&out).ok_or_else(|| {
                    verdandi::Error::Refused("git blame gave output it could not read".into())
                })?,
                // git holds no such file (new, untracked): every line is the user's, not committed
                Err(e)
                    if e.message().contains("no such path")
                        || e.message().contains("does not exist") =>
                {
                    let n = match &mirror {
                        Some(t) => line_count(t),
                        None => eitri::fs::read_to_string(tree.root.join(rel))
                            .map_or(0, |t| line_count(&t)),
                    };
                    (
                        vec![w::BlameCommit {
                            sha: UNCOMMITTED.into(),
                            author: "You".into(),
                            time: None,
                            summary: "Uncommitted changes".into(),
                        }],
                        vec![0; n],
                    )
                }
                Err(e) => return Err(verdandi::Error::Refused(format!("git blame: {e}"))),
            };
        let agents = match &mirror {
            Some(t) => self.agent_lines(tree, rel, t)?,
            None => Vec::new(),
        };
        let out = w::GitBlamed {
            head: tree.base.clone(),
            commits: blamed.0,
            lines: blamed.1,
            agents,
        };
        {
            let mut c = saman::lock(&self.blame_cache);
            c.put(key, out.clone());
        }
        Ok(out)
    }

    /// ITEMS (end-of-line diagnostics of the editor's tracked buffer of REL of TREE) fitted for a window WIDTH columns
    /// wide (`editor::marks::eol_fit`, the column of each one's line end counting tabs of TAB columns); none when no
    /// buffer of it is tracked or the text is over the marks' limit.
    pub fn eol_fit(
        &self,
        tree: &Tree,
        rel: &str,
        width: usize,
        tab: u32,
        items: &[w::EolItem],
    ) -> verdandi::Result<Option<Vec<w::EolFitted>>> {
        use crate::editor::marks;
        let Some(text) = self.mirror_text(tree, rel)? else {
            return Ok(None);
        };
        let positions: Vec<i64> = items.iter().map(|i| i.pos).collect();
        let Some(columns) = marks::eol_columns(&text, &positions, tab) else {
            return Ok(None);
        };
        Ok(Some(
            items
                .iter()
                .zip(columns)
                .map(|(i, column)| w::EolFitted {
                    key: i.key,
                    text: marks::eol_fit(&i.text, column, width),
                })
                .collect(),
        ))
    }

    /// Where LINES of the editor's tracked buffer of REL of TREE start in the text the hub holds, and just after them
    /// (`editor::marks::Lines`); none when no buffer of it is tracked or the text is over the marks' limit.
    pub fn line_positions(
        &self,
        tree: &Tree,
        rel: &str,
        lines: &[u32],
    ) -> verdandi::Result<Option<Vec<w::LinePosition>>> {
        let Some(text) = self.mirror_text(tree, rel)? else {
            return Ok(None);
        };
        let Some(at) = crate::editor::marks::Lines::of(&text) else {
            return Ok(None);
        };
        Ok(Some(
            lines
                .iter()
                .map(|l| w::LinePosition {
                    line: *l,
                    pos: at.start(*l),
                    end: at.after(*l),
                })
                .collect(),
        ))
    }

    /// The inline blame of the line the position POS (Emacs's) is on in the editor's tracked buffer of REL of TREE,
    /// fitted to WIDTH columns (`editor::marks::blame_text`); empty when no buffer of it is tracked, the text is over
    /// the marks' limit, the line is the empty last one, or there is no room.
    pub fn blame_line(
        &self,
        tree: &Tree,
        rel: &str,
        pos: i64,
        width: usize,
        now: f64,
    ) -> verdandi::Result<w::BlamedLine> {
        use crate::editor::marks;
        let none = w::BlamedLine {
            text: None,
            sha: None,
            time: None,
        };
        let Some(text) = self.mirror_text(tree, rel)? else {
            return Ok(none);
        };
        if !marks::within_limit(text.len()) {
            return Ok(none);
        }
        let line = marks::line_number_at(&text, pos);
        // the empty line after the last line break has no blame
        if line > line_count(&text) {
            return Ok(none);
        }
        let blamed = self.git_blame(tree, rel)?;
        let Some(commit) = blamed
            .lines
            .get(line - 1)
            .and_then(|i| blamed.commits.get(*i as usize))
        else {
            return Ok(none);
        };
        let agent = blamed
            .agents
            .iter()
            .find(|a| (a.from..=a.to).contains(&n(line)));
        Ok(w::BlamedLine {
            text: marks::blame_text(commit, agent, now, width),
            sha: Some(commit.sha.clone()),
            time: commit.time,
        })
    }

    /// The lines of TEXT (REL's document of TREE) that agents wrote, from the history's blame.
    fn agent_lines(
        &self,
        tree: &Tree,
        rel: &str,
        text: &str,
    ) -> verdandi::Result<Vec<w::AgentLines>> {
        let total = text.chars().count();
        let spans = self.blame(tree, rel, 0..total)?;
        // the char offset each line starts at
        let mut starts = vec![0usize];
        for (i, ch) in text.chars().enumerate() {
            if ch == '\n' {
                starts.push(i + 1);
            }
        }
        let line_of = |off: usize| starts.partition_point(|s| *s <= off);
        let mut out: Vec<w::AgentLines> = Vec::new();
        for s in spans {
            let is_agent = s
                .author
                .as_ref()
                .and_then(|a| a.get("kind"))
                .and_then(|k| k.as_str())
                == Some("agent");
            if !is_agent || s.end <= s.start {
                continue;
            }
            let (from, to) = (
                line_of(usize::try_from(s.start).unwrap_or(0)),
                line_of(usize::try_from(s.end - 1).unwrap_or(0)),
            );
            out.push(w::AgentLines {
                from: n(from),
                to: n(to),
                session: s.session,
                step: s.step,
            });
        }
        Ok(out)
    }

    /// The hunks of the editor's tracked buffer of REL of TREE against HEAD's text of it (a file HEAD does not hold is
    /// all added), each with HEAD's lines it replaces; none when no buffer of it is tracked.
    pub fn hunks_head(&self, tree: &Tree, rel: &str) -> verdandi::Result<Option<Vec<w::HeadHunk>>> {
        let Some(now) = self.mirror_text(tree, rel)? else {
            return Ok(None);
        };
        let old = super::blob::text_at(&tree.git_dir, &tree.root, "HEAD", rel)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        Ok(Some(head_hunks(&old, &now)?))
    }

    /// [`Hub::hunks_head`] and the gutter marks the hunks make in the buffer's text (`editor::marks`).
    #[allow(clippy::type_complexity)]
    pub fn hunks_marked(
        &self,
        tree: &Tree,
        rel: &str,
    ) -> verdandi::Result<Option<(Vec<w::HeadHunk>, Vec<w::HunkMark>)>> {
        let Some(now) = self.mirror_text(tree, rel)? else {
            return Ok(None);
        };
        let old = super::blob::text_at(&tree.git_dir, &tree.root, "HEAD", rel)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let hunks = head_hunks(&old, &now)?;
        let marks = crate::editor::marks::hunk_marks(&now, &hunks);
        Ok(Some((hunks, marks)))
    }

    /// Stage the hunk of the tracked buffer of REL that starts at line NEW_START: the index gets its text with that
    /// hunk applied to what the index holds (other staged hunks stay), the work tree is not touched.  False when the
    /// buffer is not tracked or has no such hunk against the index.
    pub fn stage_hunk(&self, tree: &Tree, rel: &str, new_start: i64) -> verdandi::Result<bool> {
        let Some(now) = self.mirror_text(tree, rel)? else {
            return Ok(false);
        };
        let (mode, index) = match super::blob::index_entry(&tree.git_dir, &tree.root, rel) {
            Some((m, b)) => (m, String::from_utf8_lossy(&b).into_owned()),
            None => ("100644".to_owned(), String::new()),
        };
        let hunks = head_hunks(&index, &now)?;
        let Some(h) = hunks.iter().find(|h| h.new_start == new_start) else {
            return Ok(false);
        };
        let lines: Vec<&str> = index.split_inclusive('\n').collect();
        let new: Vec<&str> = now.split_inclusive('\n').collect();
        let from = |n: i64| usize::try_from(n).unwrap_or(0);
        // git numbers an empty side by the line before it
        let first_old = if h.old_count == 0 {
            from(h.old_start)
        } else {
            from(h.old_start) - 1
        };
        let first_new = if h.new_count == 0 {
            from(h.new_start)
        } else {
            from(h.new_start) - 1
        };
        let mut out = String::new();
        out.extend(lines[..first_old.min(lines.len())].iter().copied());
        out.extend(
            new[first_new.min(new.len())..(first_new + from(h.new_count)).min(new.len())]
                .iter()
                .copied(),
        );
        out.extend(
            lines[(first_old + from(h.old_count)).min(lines.len())..]
                .iter()
                .copied(),
        );
        super::blob::stage_bytes(&tree.git_dir, &tree.root, rel, &mode, out.as_bytes())
            .map_err(|e| verdandi::Error::Refused(format!("git: {e}")))?;
        Ok(true)
    }
}

/// NOW with HUNKS taken back: each hunk's text still there replaced by what it deleted, on its lines (a hunk whose
/// text is gone puts what it deleted back where it was).  Last lines first, so earlier line numbers stay right.
fn without_hunks(now: &str, hunks: &mut [verdandi::OpHunk]) -> String {
    let mut lines: Vec<String> = now.split_inclusive('\n').map(str::to_owned).collect();
    hunks.sort_by_key(|h| std::cmp::Reverse((h.start_line, h.op)));
    for h in hunks.iter() {
        let lo = h.start_line.saturating_sub(1).min(lines.len());
        let hi = h.end_line.clamp(lo, lines.len());
        let seg: String = lines[lo..hi].concat();
        let back = if h.text.is_empty() {
            format!("{}{seg}", h.deleted)
        } else if let Some(at) = seg.find(&h.text) {
            format!("{}{}{}", &seg[..at], h.deleted, &seg[at + h.text.len()..])
        } else {
            continue;
        };
        lines.splice(lo..hi, std::iter::once(back));
    }
    lines.concat()
}

/// OLD against NEW as hunks with OLD's replaced lines.
fn head_hunks(old: &str, new: &str) -> verdandi::Result<Vec<w::HeadHunk>> {
    let lines: Vec<&str> = old.split_inclusive('\n').collect();
    Ok(verdandi::threeway::diff_hunks(old, new)?
        .into_iter()
        .map(|(os, oc, ns, nc)| {
            let first = if oc == 0 { os } else { os.saturating_sub(1) };
            w::HeadHunk {
                old_start: n(os),
                old_count: n(oc),
                new_start: n(ns),
                new_count: n(nc),
                old_lines: lines
                    .iter()
                    .skip(first)
                    .take(oc)
                    .map(|l| (*l).to_owned())
                    .collect(),
            }
        })
        .collect())
}

/// One file an agent's worktree changed against its branch's base, with the lines added and removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditCount {
    pub path: String,
    pub plus: u32,
    pub minus: u32,
    /// The file is not in the base commit at all (the agent made it).
    pub untracked: bool,
}

impl Hub {
    /// The files TREE's branch changed against the branch's base and their line counts, with the base commit; none
    /// while the history holds no such branch.  Text files only: whole-file versions (binary, large, generated, locks)
    /// are not in the document store.
    pub fn edits_against_base(
        &self,
        tree: &Tree,
    ) -> verdandi::Result<Option<(String, Vec<EditCount>)>> {
        let mut g = self.lock();
        let Some(branch) = g.h.find_branch(&tree.branch_name())? else {
            return Ok(None);
        };
        let base = g.h.base_of(branch)?.or_else(|| tree.base.clone());
        let files = g.h.hunks(branch, OpId(0))?;
        let count = |v: i64| u32::try_from(v).unwrap_or(u32::MAX);
        let out = files
            .into_iter()
            .map(|f| EditCount {
                untracked: base.as_deref().is_none_or(|b| {
                    super::blob::text_at(&tree.git_dir, &tree.root, b, &f.path).is_none()
                }),
                plus: f.hunks.iter().map(|h| count(n(h.new_count))).sum(),
                minus: f.hunks.iter().map(|h| count(n(h.old_count))).sum(),
                path: f.path,
            })
            .collect();
        Ok(Some((base.unwrap_or_default(), out)))
    }

    /// TREE's base commit: its history branch's base, else the commit its head names now; none for neither.
    pub fn base_commit(&self, tree: &Tree) -> verdandi::Result<Option<String>> {
        let g = self.lock();
        let base = match g.h.find_branch(&tree.branch_name())? {
            Some(b) => g.h.base_of(b)?,
            None => None,
        };
        Ok(base.or_else(|| tree.base.clone()))
    }

    /// REL's change on TREE's branch against the base as a unified diff (`diff --git a/REL b/REL`); empty when it
    /// changed nothing.
    pub fn diff_against_base(&self, tree: &Tree, rel: &str) -> verdandi::Result<String> {
        let mut g = self.lock();
        let (Some(branch), Some(doc)) = (g.h.find_branch(&tree.branch_name())?, g.h.find_doc(rel)?)
        else {
            return Ok(String::new());
        };
        let old = g.h.text_after(doc, branch, OpId(0))?;
        let new = g.h.text(doc, branch)?;
        if old == new {
            return Ok(String::new());
        }
        let (a, b) = (format!("a/{rel}"), format!("b/{rel}"));
        let body = similar::TextDiff::from_lines(&old, &new)
            .unified_diff()
            .header(&a, &b)
            .to_string();
        Ok(format!("diff --git {a} {b}\n{body}"))
    }

    /// Whether TREE's branch holds text that is not SESSION's agent's (the user's checkout a chat works in, with your
    /// uncommitted and untracked files): the session's edits are then its own records, never the branch against its
    /// base.
    pub fn shared_with(&self, tree: &Tree, session: &str) -> verdandi::Result<bool> {
        let g = self.lock();
        match g.h.find_branch(&tree.branch_name())? {
            Some(branch) => g.h.others_on(branch, session),
            None => Ok(false),
        }
    }

    /// SESSION's own changes on TREE, per file: (path, the text with them taken back, the text now).  Only the
    /// session's records count (their hunks still there); your lines around and between them are in both texts.
    fn session_texts(
        &self,
        tree: &Tree,
        session: &str,
        now: f64,
    ) -> verdandi::Result<Vec<(String, String, String)>> {
        let listed = self.op_hunks(tree, None, Some(session), now)?;
        let mut by: std::collections::BTreeMap<String, Vec<verdandi::OpHunk>> =
            std::collections::BTreeMap::new();
        for (h, _) in listed {
            if h.state != verdandi::HunkState::Undone {
                by.entry(h.path.clone()).or_default().push(h);
            }
        }
        let mut g = self.lock();
        let Some(branch) = g.h.find_branch(&tree.branch_name())? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for (path, mut hunks) in by {
            let Some(doc) = g.h.find_doc(&path)? else {
                continue;
            };
            let new = g.h.text(doc, branch)?;
            let old = without_hunks(&new, &mut hunks);
            if old != new {
                out.push((path, old, new));
            }
        }
        Ok(out)
    }

    /// SESSION's own files on TREE with their line counts (see [`Hub::session_texts`]).
    pub fn session_edits(
        &self,
        tree: &Tree,
        session: &str,
        now: f64,
    ) -> verdandi::Result<Vec<EditCount>> {
        let base = self.base_commit(tree)?;
        Ok(self
            .session_texts(tree, session, now)?
            .into_iter()
            .map(|(path, old, new)| {
                let (mut plus, mut minus) = (0u32, 0u32);
                for c in similar::TextDiff::from_lines(&old, &new).iter_all_changes() {
                    match c.tag() {
                        similar::ChangeTag::Insert => plus += 1,
                        similar::ChangeTag::Delete => minus += 1,
                        similar::ChangeTag::Equal => {}
                    }
                }
                EditCount {
                    untracked: base.as_deref().is_none_or(|b| {
                        super::blob::text_at(&tree.git_dir, &tree.root, b, &path).is_none()
                    }),
                    plus,
                    minus,
                    path,
                }
            })
            .collect())
    }

    /// REL's change by SESSION's own records on TREE as a unified diff (`diff --git a/REL b/REL`); empty when they
    /// changed nothing there.
    pub fn session_diff(
        &self,
        tree: &Tree,
        rel: &str,
        session: &str,
        now: f64,
    ) -> verdandi::Result<String> {
        let Some((_, old, new)) = self
            .session_texts(tree, session, now)?
            .into_iter()
            .find(|(p, _, _)| p == rel)
        else {
            return Ok(String::new());
        };
        let (a, b) = (format!("a/{rel}"), format!("b/{rel}"));
        let body = similar::TextDiff::from_lines(&old, &new)
            .unified_diff()
            .header(&a, &b)
            .to_string();
        Ok(format!("diff --git {a} {b}\n{body}"))
    }

    /// REL of TREE as SESSION's agent had it after its newest record at or before step SEQ, with that step (0: before
    /// its first record, the base commit's file).  None when neither the history nor the base holds REL.
    pub fn file_at_step(
        &self,
        tree: &Tree,
        rel: &str,
        session: &str,
        seq: u64,
    ) -> verdandi::Result<Option<(Vec<u8>, u64)>> {
        let mut g = self.lock();
        let branch = g.h.find_branch(&tree.branch_name())?;
        // the newest record of the session at or before the step (steps only grow within a session)
        let mut at = None;
        if let (Some(_), Some(last)) = (branch, g.h.last_op()?) {
            for id in (1..=last.0).rev() {
                let cause = g.h.op(OpId(id))?.cause;
                if cause.session.as_deref() != Some(session) {
                    continue;
                }
                if let Some(step) = cause.step.as_deref().and_then(|s| s.parse::<u64>().ok())
                    && step <= seq
                {
                    at = Some((OpId(id), step));
                    break;
                }
            }
        }
        let base = match branch {
            Some(b) => g.h.base_of(b)?.or_else(|| tree.base.clone()),
            None => tree.base.clone(),
        };
        let from_base = || {
            base.as_deref()
                .and_then(|b| super::blob::text_at(&tree.git_dir, &tree.root, b, rel))
        };
        let step = at.map_or(0, |a| a.1);
        if let (Some(branch), Some(doc), Some((op, _))) = (branch, g.h.find_doc(rel)?, at) {
            let text = g.h.text_after(doc, branch, op)?;
            // a path the base lacks and the agent had not yet made (or removed): nothing there
            let there = !text.is_empty() || from_base().is_some();
            return Ok(there.then(|| (text.into_bytes(), step)));
        }
        Ok(from_base().map(|b| (b, step)))
    }
}

fn hub_dir(f: &Front) -> Result<PathBuf, Error> {
    f.dirs
        .get()
        .map(|d| d.hub.clone())
        .ok_or_else(|| internal("the hub has no state folder"))
}

/// `history/blame`.
pub async fn blame(f: &Front, c: &Caller, p: w::BlameParams) -> Result<w::Blamed, Error> {
    super::revert::user_only(c)?;
    let (Ok(start), Ok(end)) = (usize::try_from(p.start), usize::try_from(p.end)) else {
        return Err(invalid("start", "offsets are not negative"));
    };
    if end < start {
        return Err(invalid("end", "the range ends before it starts"));
    }
    let (hub, tree) = f
        .core
        .history
        .of_tree_async(&hub_dir(f)?, Path::new(&p.worktree_root))
        .await?;
    let spans = crate::clock::blocking(move || hub.blame(&tree, &p.path, start..end))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(store)?;
    Ok(w::Blamed { spans })
}

/// `history/hunks`: in whichever project's history holds the branch.
pub async fn hunks(
    f: &Front,
    c: &Caller,
    p: w::BranchHunksParams,
) -> Result<w::BranchHunks, Error> {
    super::revert::user_only(c)?;
    for hub in f.core.history.all(&hub_dir(f)?) {
        let (branch, since) = (p.branch.clone(), p.since);
        let found = crate::clock::blocking(move || hub.hunks_since(&branch, since))
            .await
            .map_err(|e| internal(e.to_string()))?
            .map_err(store)?;
        if let Some(files) = found {
            return Ok(w::BranchHunks { files });
        }
    }
    Err(invalid(
        "branch",
        format!("no project's history holds {}", p.branch),
    ))
}

/// `git/blame`.
pub async fn git_blame(f: &Front, c: &Caller, p: w::GitBlameParams) -> Result<w::GitBlamed, Error> {
    super::revert::user_only(c)?;
    let (hub, tree) = f
        .core
        .history
        .of_tree_async(&hub_dir(f)?, Path::new(&p.worktree_root))
        .await?;
    crate::clock::blocking(move || hub.git_blame(&tree, &p.path))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(store)
}

/// `history/eol-fit`.
pub async fn eol_fit(f: &Front, c: &Caller, p: w::EolFitParams) -> Result<w::EolFits, Error> {
    super::revert::user_only(c)?;
    let (hub, tree) = f
        .core
        .history
        .of_tree_async(&hub_dir(f)?, Path::new(&p.worktree_root))
        .await?;
    let (width, tab) = (p.width as usize, p.tab_width);
    let found = crate::clock::blocking(move || hub.eol_fit(&tree, &p.path, width, tab, &p.items))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(store)?;
    Ok(match found {
        Some(items) => w::EolFits {
            tracked: true,
            items,
        },
        None => w::EolFits {
            tracked: false,
            items: Vec::new(),
        },
    })
}

/// `history/line-positions`.
pub async fn line_positions(
    f: &Front,
    c: &Caller,
    p: w::LinePositionsParams,
) -> Result<w::LinePositions, Error> {
    super::revert::user_only(c)?;
    let (hub, tree) = f
        .core
        .history
        .of_tree_async(&hub_dir(f)?, Path::new(&p.worktree_root))
        .await?;
    let found = crate::clock::blocking(move || hub.line_positions(&tree, &p.path, &p.lines))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(store)?;
    Ok(match found {
        Some(positions) => w::LinePositions {
            tracked: true,
            positions,
        },
        None => w::LinePositions {
            tracked: false,
            positions: Vec::new(),
        },
    })
}

/// `git/blame/line`.
pub async fn git_blame_line(
    f: &Front,
    c: &Caller,
    p: w::GitBlameLineParams,
) -> Result<w::BlamedLine, Error> {
    super::revert::user_only(c)?;
    let (hub, tree) = f
        .core
        .history
        .of_tree_async(&hub_dir(f)?, Path::new(&p.worktree_root))
        .await?;
    let width = usize::try_from(p.width).unwrap_or(0);
    let now = crate::clock::wall_secs();
    crate::clock::blocking(move || hub.blame_line(&tree, &p.path, p.pos, width, now))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(store)
}

/// `git/stage-hunk`.
pub async fn stage_hunk(f: &Front, c: &Caller, p: w::StageHunkParams) -> Result<w::Staged, Error> {
    super::revert::user_only(c)?;
    let (hub, tree) = f
        .core
        .history
        .of_tree_async(&hub_dir(f)?, Path::new(&p.worktree_root))
        .await?;
    let staged = crate::clock::blocking(move || hub.stage_hunk(&tree, &p.path, p.new_start))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(store)?;
    Ok(w::Staged { staged })
}

/// `history/hunks/head`.
pub async fn hunks_head(
    f: &Front,
    c: &Caller,
    p: w::HeadHunksParams,
) -> Result<w::HeadHunks, Error> {
    super::revert::user_only(c)?;
    let (hub, tree) = f
        .core
        .history
        .of_tree_async(&hub_dir(f)?, Path::new(&p.worktree_root))
        .await?;
    let found = crate::clock::blocking(move || hub.hunks_marked(&tree, &p.path))
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(store)?;
    Ok(match found {
        Some((hunks, marks)) => w::HeadHunks {
            tracked: true,
            hunks,
            marks,
        },
        None => w::HeadHunks {
            tracked: false,
            hunks: Vec::new(),
            marks: Vec::new(),
        },
    })
}

#[cfg(test)]
mod tests {
    use crate::history::{Hub, Tree};
    use std::path::Path;
    use verdandi::Cause;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = crate::proc::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    struct Fx {
        _repo: tempfile::TempDir,
        _hist: tempfile::TempDir,
        hub: Hub,
        tree: Tree,
    }

    fn fx(text: &str) -> Fx {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        eitri::fs::write(repo.path().join("a.txt"), text).unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-q", "-m", "base"]);
        let head = git(repo.path(), &["rev-parse", "HEAD"]);
        let hist = tempfile::tempdir().unwrap();
        let hub = Hub::open(hist.path()).unwrap();
        let tree = Tree::new(repo.path(), &repo.path().join(".git"), Some(&head));
        Fx {
            _repo: repo,
            _hist: hist,
            hub,
            tree,
        }
    }

    fn cause(session: &str, step: &str) -> Cause {
        Cause {
            session: Some(session.into()),
            step: Some(step.into()),
            ..Cause::default()
        }
    }

    // pattern: D
    #[test]
    fn blame_names_the_step_of_each_run() {
        let f = fx("one\ntwo\n");
        f.hub
            .on_agent_write(
                &f.tree,
                "a.txt",
                b"one\nTWO\n",
                "s1",
                cause("s1", "7"),
                10.0,
            )
            .unwrap();
        let second = f
            .hub
            .on_agent_write(
                &f.tree,
                "a.txt",
                b"one\nTWO\nthree\n",
                "s2",
                cause("s2", "9"),
                11.0,
            )
            .unwrap();
        let spans = f.hub.blame(&f.tree, "a.txt", 0..14).unwrap();
        let by = |s: &str| spans.iter().find(|x| x.session.as_deref() == Some(s));
        let (a, b) = (by("s1").expect("s1's run"), by("s2").expect("s2's run"));
        assert_eq!(a.step.as_deref(), Some("7"));
        assert_eq!(b.step.as_deref(), Some("9"));
        assert_eq!((b.start, b.end), (8, 14), "three\\n");
        assert!(a.start >= 4 && a.end <= 8, "{a:?}");
        assert_eq!(b.record, second[0].op);
        assert_eq!(b.author.as_ref().unwrap()["kind"], "agent");
        assert_eq!(b.author.as_ref().unwrap()["session"], "s2");
        // the base's text has no author, and a range is cut to what was asked
        assert!(spans.iter().all(|s| s.start >= 4), "{spans:?}");
        assert!(f.hub.blame(&f.tree, "a.txt", 0..4).unwrap().is_empty());
        assert!(
            f.hub
                .blame(&f.tree, "a.txt", 8..99)
                .unwrap()
                .iter()
                .all(|s| s.end <= 14)
        );
    }

    /// `@@ -a,b +c,d @@` headers of `git diff --unified=0`, the counts defaulting to 1.
    fn git_hunks(old: &str, new: &str) -> Vec<(i64, i64, i64, i64)> {
        let dir = tempfile::tempdir().unwrap();
        eitri::fs::write(dir.path().join("old"), old).unwrap();
        eitri::fs::write(dir.path().join("new"), new).unwrap();
        let out = git(
            dir.path(),
            &["diff", "--no-index", "--unified=0", "old", "new"],
        );
        let num = |s: &str| {
            let (a, b) = s.split_once(',').unwrap_or((s, "1"));
            (a.parse::<i64>().unwrap(), b.parse::<i64>().unwrap())
        };
        out.lines()
            .filter_map(|l| l.strip_prefix("@@ -"))
            .map(|l| {
                let (old, rest) = l.split_once(" +").unwrap();
                let new = rest.split_once(" @@").unwrap().0;
                let (o, n) = (num(old), num(new));
                (o.0, o.1, n.0, n.1)
            })
            .collect()
    }

    // pattern: D
    #[test]
    fn hunks_view_equals_git_diff() {
        let f = fx("a\nb\nc\n");
        let first = f
            .hub
            .on_agent_write(&f.tree, "a.txt", b"a\nB\nc\n", "s1", cause("s1", "1"), 10.0)
            .unwrap();
        f.hub
            .on_agent_write(
                &f.tree,
                "a.txt",
                b"a\nB\nc\nd\n",
                "s1",
                cause("s1", "2"),
                11.0,
            )
            .unwrap();
        let branch = f.tree.branch_name();
        let files = f
            .hub
            .hunks_since(&branch, first[0].op)
            .unwrap()
            .expect("the branch");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "a.txt");
        let got: Vec<_> = files[0]
            .hunks
            .iter()
            .map(|h| (h.old_start, h.old_count, h.new_start, h.new_count))
            .collect();
        assert_eq!(got, git_hunks("a\nB\nc\n", "a\nB\nc\nd\n"));
        assert_eq!(got, [(3, 0, 4, 1)]);
        // a branch this project's history does not hold
        assert!(f.hub.hunks_since("wt/none", first[0].op).unwrap().is_none());
    }

    /// A tracked buffer of REL holding TEXT as the editor sent it (a batch against the file's committed text).
    fn tracked(f: &Fx, rel: &str, now: &str, origin: &str) {
        let home = tempfile::tempdir().unwrap();
        let deny = norn::deny::DenyList::load(home.path(), home.path());
        f.hub.register(&f.tree, rel, "b1", &deny, 1.0).unwrap();
        let old = eitri::fs::read_to_string(f.tree.root.join(rel)).unwrap_or_default();
        let (start, old_len) = (0, old.chars().count());
        let hash = crate::history::methods::hash(now);
        let change = crate::history::methods::BatchChange {
            start,
            old_len,
            inserted: now.into(),
            origin: origin.into(),
        };
        let r = f.hub.batch("b1", &[change], Some(&hash), 1, 5.0).unwrap();
        assert_eq!(r, crate::history::methods::BatchReply::Ok);
    }

    fn commit_file(f: &Fx, rel: &str, text: &str, msg: &str) {
        eitri::fs::write(f.tree.root.join(rel), text).unwrap();
        git(&f.tree.root, &["add", "."]);
        git(&f.tree.root, &["commit", "-q", "-m", msg]);
    }

    // pattern: D
    #[test]
    fn git_blame_names_the_commit_of_each_line_in_one_answer() {
        let f = fx("one\ntwo\nthree\n");
        commit_file(&f, "a.txt", "one\nTWO\nthree\n", "second");
        let b = f.hub.git_blame(&f.tree, "a.txt").unwrap();
        assert_eq!(b.lines.len(), 3);
        let say = |i: usize| b.commits[b.lines[i] as usize].summary.as_str();
        assert_eq!((say(0), say(1), say(2)), ("base", "second", "base"));
        let c = &b.commits[b.lines[1] as usize];
        assert_eq!(c.author, "t");
        assert!(c.time.is_some());
        assert_eq!(c.sha.len(), 40);
        // the commits are listed once each
        assert_eq!(b.commits.len(), 2);
        assert!(b.agents.is_empty());
    }

    // pattern: D
    #[test]
    fn git_blame_of_a_tracked_buffer_has_its_unsaved_lines_uncommitted() {
        let f = fx("one\ntwo\n");
        tracked(&f, "a.txt", "one\ntyped\ntwo\n", "user");
        let b = f.hub.git_blame(&f.tree, "a.txt").unwrap();
        assert_eq!(b.lines.len(), 3, "the buffer's lines, not the file's");
        let c = |i: usize| &b.commits[b.lines[i] as usize];
        assert_eq!(c(0).summary, "base");
        assert_eq!(c(1).summary, "Uncommitted changes");
        assert_eq!((c(1).author.as_str(), c(1).time), ("You", None));
        assert!(c(1).sha.chars().all(|x| x == '0'));
        assert_eq!(c(2).summary, "base");
        // the same text again is answered from the cache: one entry, the same answer
        assert_eq!(f.hub.git_blame(&f.tree, "a.txt").unwrap(), b);
    }

    // pattern: D
    #[test]
    fn git_blame_of_a_file_git_does_not_hold_is_all_uncommitted() {
        let f = fx("one\n");
        eitri::fs::write(f.tree.root.join("new.txt"), "x\ny\n").unwrap();
        let b = f.hub.git_blame(&f.tree, "new.txt").unwrap();
        assert_eq!(b.lines, vec![0, 0]);
        assert_eq!(b.commits[0].summary, "Uncommitted changes");
    }

    // pattern: D
    #[test]
    fn git_blame_lines_an_agent_wrote_ride_along() {
        let f = fx("one\ntwo\n");
        tracked(&f, "a.txt", "one\ntwo\n", "user");
        let h = crate::history::methods::hash("one\ntwo\nthree\nfour\n");
        let change = crate::history::methods::BatchChange {
            start: 8,
            old_len: 0,
            inserted: "three\nfour\n".into(),
            origin: "agent:s1#7".into(),
        };
        f.hub.batch("b1", &[change], Some(&h), 2, 6.0).unwrap();
        // typing no record holds yet is left out of the history's blame: let the agent's change settle
        f.hub.settle_due(1_000.0).unwrap();
        let b = f.hub.git_blame(&f.tree, "a.txt").unwrap();
        assert_eq!(b.lines.len(), 4);
        assert_eq!(b.agents.len(), 1, "{:?}", b.agents);
        let a = &b.agents[0];
        assert_eq!((a.from, a.to), (3, 4));
        assert_eq!(a.session.as_deref(), Some("s1"));
        assert_eq!(a.step.as_deref(), Some("7"));
    }

    // pattern: D
    #[test]
    fn hunks_against_head_equal_git_diff() {
        let f = fx("a\nb\nc\nd\n");
        let now = "a\nB\nc\nd\ne\n";
        tracked(&f, "a.txt", now, "user");
        let got = f
            .hub
            .hunks_head(&f.tree, "a.txt")
            .unwrap()
            .expect("tracked");
        let got: Vec<_> = got
            .iter()
            .map(|h| (h.old_start, h.old_count, h.new_start, h.new_count))
            .collect();
        assert_eq!(got, git_hunks("a\nb\nc\nd\n", now));
        assert_eq!(got, [(2, 1, 2, 1), (4, 0, 5, 1)]);
        // HEAD's lines a hunk replaces ride along: what a revert puts back
        let olds: Vec<_> = f
            .hub
            .hunks_head(&f.tree, "a.txt")
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|h| h.old_lines)
            .collect();
        assert_eq!(olds, vec![vec!["b\n".to_owned()], Vec::<String>::new()]);
        // no buffer of a file: nothing computed
        assert!(f.hub.hunks_head(&f.tree, "other.txt").unwrap().is_none());
    }

    // pattern: D
    #[test]
    fn end_of_line_diagnostics_come_back_fitted_for_the_unsaved_text() {
        use crate::editor::marks;
        let f = fx("a\n");
        tracked(&f, "a.txt", "ab\nlong line of code here\n", "user");
        let item = |key, pos, text: &str| runstav::methods::history::EolItem {
            key,
            pos,
            text: text.into(),
        };
        // a long text on the short first line fits more than on the second, whose end is at column 22
        let long = "x".repeat(60);
        let got = f
            .hub
            .eol_fit(
                &f.tree,
                "a.txt",
                50,
                8,
                &[item(1, 1, &long), item(2, 8, &long), item(3, 4, "ok")],
            )
            .unwrap()
            .expect("tracked");
        let len = |i: usize| got[i].text.chars().count();
        assert_eq!((got[0].key, got[1].key, got[2].key), (1, 2, 3));
        assert_eq!(len(0), 44); // 50 - 2 - 4
        assert_eq!(len(1), 24); // 50 - 22 - 4
        assert_eq!(got[2].text, "ok");
        assert!(
            f.hub
                .eol_fit(&f.tree, "other.txt", 50, 8, &[])
                .unwrap()
                .is_none()
        );
        marks::with_limit(3, || {
            assert!(
                f.hub
                    .eol_fit(&f.tree, "a.txt", 50, 8, &[item(1, 1, "x")])
                    .unwrap()
                    .is_none()
            );
        });
    }

    // pattern: D
    #[test]
    fn lines_of_the_unsaved_text_come_as_positions() {
        use crate::editor::marks;
        let f = fx("a\nb\nc\n");
        // the buffer holds text the file does not: its lines are the ones asked for
        tracked(&f, "a.txt", "one\ntwo\nthree\nfour", "user");
        let got = f
            .hub
            .line_positions(&f.tree, "a.txt", &[1, 3, 4, 9])
            .unwrap()
            .expect("tracked");
        let got: Vec<_> = got.iter().map(|p| (p.line, p.pos, p.end)).collect();
        // the last line ends at the end of the text; a line past it is the last
        assert_eq!(got, [(1, 1, 5), (3, 9, 15), (4, 15, 19), (9, 15, 19)]);
        assert!(
            f.hub
                .line_positions(&f.tree, "other.txt", &[1])
                .unwrap()
                .is_none()
        );
        marks::with_limit(3, || {
            assert!(
                f.hub
                    .line_positions(&f.tree, "a.txt", &[1])
                    .unwrap()
                    .is_none()
            );
        });
    }

    // pattern: D
    #[test]
    fn a_line_asks_for_its_blame_text_by_position() {
        let f = fx("one\ntwo\n");
        // the buffer: line 2 changed since the commit
        tracked(&f, "a.txt", "one\nTWO\n", "user");
        let now = 4_000_000_000.0;
        // position 1 is line 1, committed by "t" (the fixture's author); position 5 is line 2, not committed
        let l1 = f.hub.blame_line(&f.tree, "a.txt", 1, 60, now).unwrap();
        assert!(l1.text.as_deref().unwrap().starts_with("t, "), "{l1:?}");
        assert!(l1.text.as_deref().unwrap().ends_with("· base"), "{l1:?}");
        assert!(l1.time.is_some());
        let l2 = f.hub.blame_line(&f.tree, "a.txt", 5, 60, now).unwrap();
        assert_eq!(l2.text.as_deref(), Some("You · Uncommitted changes"));
        assert!(l2.time.is_none());
        // the empty line after the last break, too little room, an untracked file: no text
        assert!(
            f.hub
                .blame_line(&f.tree, "a.txt", 9, 60, now)
                .unwrap()
                .text
                .is_none()
        );
        assert!(
            f.hub
                .blame_line(&f.tree, "a.txt", 1, 10, now)
                .unwrap()
                .text
                .is_none()
        );
        assert!(
            f.hub
                .blame_line(&f.tree, "other.txt", 1, 60, now)
                .unwrap()
                .sha
                .is_none()
        );
    }

    // pattern: D
    #[test]
    fn a_buffer_over_the_marks_limit_gets_no_marks_and_no_blame() {
        use crate::editor::marks;
        let f = fx("a\nb\nc\nd\n");
        let now = "a\nB\nc\nd\ne\n";
        tracked(&f, "a.txt", now, "user");
        // under the limit: marks and blame come
        assert!(
            !f.hub
                .hunks_marked(&f.tree, "a.txt")
                .unwrap()
                .unwrap()
                .1
                .is_empty()
        );
        assert!(
            f.hub
                .blame_line(&f.tree, "a.txt", 1, 60, 4e9)
                .unwrap()
                .text
                .is_some()
        );
        // one byte under the text's size: both are empty, the hunks (Show, Revert, Stage Change) still come
        marks::with_limit(now.len() - 1, || {
            let (hunks, m) = f.hub.hunks_marked(&f.tree, "a.txt").unwrap().unwrap();
            assert_eq!(hunks.len(), 2);
            assert!(m.is_empty());
            let l = f.hub.blame_line(&f.tree, "a.txt", 1, 60, 4e9).unwrap();
            assert!(l.text.is_none() && l.sha.is_none());
        });
    }

    // pattern: D
    #[test]
    fn the_hunks_answer_carries_the_marks_in_the_buffers_positions() {
        let f = fx("a\nb\nc\nd\n");
        tracked(&f, "a.txt", "a\nB\nc\nd\ne\n", "user");
        let (hunks, marks) = f.hub.hunks_marked(&f.tree, "a.txt").unwrap().unwrap();
        assert_eq!(hunks.len(), 2);
        let got: Vec<_> = marks.iter().map(|m| (m.line, m.pos)).collect();
        assert_eq!(got, [(2, 3), (5, 9)]);
        assert!(f.hub.hunks_marked(&f.tree, "other.txt").unwrap().is_none());
    }

    // pattern: D
    #[test]
    fn staging_one_hunk_puts_only_it_in_the_index() {
        let f = fx("a\nb\nc\nd\n");
        tracked(&f, "a.txt", "a\nB\nc\nd\ne\n", "user");
        // the append (the second hunk), not the change of b
        assert!(f.hub.stage_hunk(&f.tree, "a.txt", 5).unwrap());
        assert_eq!(git(&f.tree.root, &["show", ":a.txt"]), "a\nb\nc\nd\ne");
        // the first hunk goes on top of what is staged already
        assert!(f.hub.stage_hunk(&f.tree, "a.txt", 2).unwrap());
        assert_eq!(git(&f.tree.root, &["show", ":a.txt"]), "a\nB\nc\nd\ne");
        // the work tree was not touched, and a hunk that is not there is no change
        assert_eq!(
            eitri::fs::read_to_string(f.tree.root.join("a.txt")).unwrap(),
            "a\nb\nc\nd\n"
        );
        assert!(!f.hub.stage_hunk(&f.tree, "a.txt", 3).unwrap());
    }

    // pattern: D
    #[test]
    fn staging_a_deletion_and_a_new_file() {
        let f = fx("a\nb\nc\n");
        tracked(&f, "a.txt", "a\nc\n", "user");
        let h = f.hub.hunks_head(&f.tree, "a.txt").unwrap().unwrap();
        assert_eq!((h[0].old_start, h[0].old_count, h[0].new_count), (2, 1, 0));
        assert!(f.hub.stage_hunk(&f.tree, "a.txt", h[0].new_start).unwrap());
        assert_eq!(git(&f.tree.root, &["show", ":a.txt"]), "a\nc");
        eitri::fs::write(f.tree.root.join("new.txt"), "").unwrap();
        let home = tempfile::tempdir().unwrap();
        let deny = norn::deny::DenyList::load(home.path(), home.path());
        f.hub
            .register(&f.tree, "new.txt", "b2", &deny, 1.0)
            .unwrap();
        let ch = crate::history::methods::BatchChange {
            start: 0,
            old_len: 0,
            inserted: "x\ny\n".into(),
            origin: "user".into(),
        };
        f.hub
            .batch(
                "b2",
                &[ch],
                Some(&crate::history::methods::hash("x\ny\n")),
                1,
                5.0,
            )
            .unwrap();
        assert!(f.hub.stage_hunk(&f.tree, "new.txt", 1).unwrap());
        assert_eq!(git(&f.tree.root, &["show", ":new.txt"]), "x\ny");
    }

    // pattern: D
    #[test]
    fn hunks_against_head_of_a_new_file_are_all_its_lines() {
        let f = fx("one\n");
        eitri::fs::write(f.tree.root.join("new.txt"), "").unwrap();
        tracked(&f, "new.txt", "x\ny\nz\n", "user");
        let got = f
            .hub
            .hunks_head(&f.tree, "new.txt")
            .unwrap()
            .expect("tracked");
        assert_eq!(got.len(), 1);
        assert_eq!(
            (
                got[0].old_start,
                got[0].old_count,
                got[0].new_start,
                got[0].new_count
            ),
            (0, 0, 1, 3)
        );
    }

    /// Measured, not asserted (`cargo test -p ratatoskr --lib -- --ignored --nocapture large_file_blame`): a 50 000
    /// line file with 60 commits, the old way (one `git blame -L N,N` child per line asked) and the whole file in one
    /// answer, cold and from the cache.
    #[test]
    #[ignore = "timing: measures blame's ways on a large file"]
    fn large_file_blame_times() {
        let f = fx("x\n");
        let lines = 50_000;
        let mut text: Vec<String> = (0..lines).map(|i| format!("line {i}")).collect();
        commit_file(&f, "a.txt", &(text.join("\n") + "\n"), "big");
        for c in 0..60 {
            for k in 0..50 {
                let at = (c * 797 + k * 13) % lines;
                text[at] = format!("line {at} changed in {c}");
            }
            commit_file(
                &f,
                "a.txt",
                &(text.join("\n") + "\n"),
                &format!("change {c}"),
            );
        }
        let t0 = crate::clock::real_now();
        let n = 8;
        for k in 0..n {
            let line = 1 + (k * 6151) % lines;
            let out =
                super::super::blob::blame_porcelain(&f.tree.git_dir, &f.tree.root, "a.txt", None);
            let _only_when_used_elsewhere = (&out, &line);
        }
        let whole_git = t0.elapsed() / n as u32;
        let t1 = crate::clock::real_now();
        for k in 0..n {
            let line = 1 + (k * 6151) % lines;
            let mut c = crate::proc::Command::new("git");
            c.args([
                "blame",
                "--porcelain",
                "-L",
                &format!("{line},{line}"),
                "--",
                "a.txt",
            ])
            .current_dir(&f.tree.root);
            assert!(c.output().unwrap().status.success());
        }
        let per_line = t1.elapsed() / n as u32;
        let t2 = crate::clock::real_now();
        let b = f.hub.git_blame(&f.tree, "a.txt").unwrap();
        let cold = t2.elapsed();
        let t3 = crate::clock::real_now();
        f.hub.git_blame(&f.tree, "a.txt").unwrap();
        let cached = t3.elapsed();
        assert_eq!(b.lines.len(), lines);
        annall::out_line(&format!(
            "BLAME-TIMES per-line child (old, each uncached line): {per_line:?}; whole file raw git: {whole_git:?}; hub cold: {cold:?}; hub cached: {cached:?}"
        ));
    }
}
