//! The git methods that read the text of a file an editor has open (`git/blame`, `git/blame/line`, `git/stage-hunk`,
//! `history/hunks/head`, `history/eol-fit`, `history/line-positions`): they used to read the edit history's tracked buffer;
//! now the text is the one the streams service holds for the file (the editor's journal), and the lines an agent wrote
//! come from the stream's authors. The wire names and shapes are the same.

use runstav::methods::history as w;
use std::path::PathBuf;

/// A checkout git answers about: its folder, its git folder and the commit its head names.
pub struct Checkout {
    pub root: PathBuf,
    pub git_dir: PathBuf,
    pub head: Option<String>,
}

impl Checkout {
    pub fn new(root: &std::path::Path, git_dir: &std::path::Path, head: Option<&str>) -> Checkout {
        Checkout {
            root: root.to_path_buf(),
            git_dir: git_dir.to_path_buf(),
            head: head.map(str::to_owned),
        }
    }

    /// Git's blame of REL, whole file, for TEXT (the open buffer's: unsaved typing included; none: the file as it is). One
    /// answer; lines an agent wrote (AGENTS) ride along. A file git does not hold is all uncommitted.
    pub fn git_blame(
        &self,
        b: &saman::Blocking,
        rel: &str,
        text: Option<&str>,
        agents: Vec<w::AgentLines>,
    ) -> villa::Result<w::GitBlamed> {
        use crate::git_actions::blob;
        let blamed =
            match blob::blame_porcelain(b, &self.git_dir, &self.root, rel, text.map(str::as_bytes))
            {
                Ok(out) => parse_blame(&out).ok_or_else(|| {
                    villa::Error::invalid("git blame gave output it could not read")
                })?,
                // git holds no such file (new, untracked): every line is the user's, not committed
                Err(e)
                    if e.message().contains("no such path")
                        || e.message().contains("does not exist") =>
                {
                    let n = match text {
                        Some(t) => t.lines().count(),
                        None => eitri::fs::read_to_string(b, self.root.join(rel))
                            .map_or(0, |t| t.lines().count()),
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
                Err(e) => return Err(villa::Error::invalid(format!("git blame: {e}"))),
            };
        Ok(w::GitBlamed {
            head: self.head.clone(),
            commits: blamed.0,
            lines_from: 1,
            lines: blamed.1,
            agents,
            next: None,
            remaining: None,
        })
    }

    /// Stage the hunk of TEXT (REL's open buffer) that starts at line NEW_START: the index gets its text with that hunk
    /// applied to what the index holds; the work tree is not touched. False when there is no such hunk against the index.
    /// SHOWN is what the user saw of the hunk (its lines in the index, then its lines in the buffer): when the text
    /// moved since, nothing is staged.
    pub fn stage_hunk(
        &self,
        b2: &saman::Blocking,
        rel: &str,
        text: &str,
        new_start: i64,
        shown: (&str, &str),
    ) -> villa::Result<bool> {
        use crate::git_actions::blob;
        use std::os::unix::fs::PermissionsExt as _;
        // a text that is not UTF-8 reached the editor with other bytes: to write it back would change them
        let not_utf8 = || villa::Error::invalid("the file is not UTF-8: stage it whole");
        let file = self.root.join(rel);
        if eitri::fs::read(b2, &file).is_ok_and(|bytes| std::str::from_utf8(&bytes).is_err()) {
            return Err(not_utf8());
        }
        let (mode, index) = match blob::index_entry(b2, &self.git_dir, &self.root, rel)? {
            Some((m, b)) => (m, String::from_utf8(b).map_err(|_| not_utf8())?),
            None => {
                let runs = eitri::fs::metadata(b2, &file)
                    .is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
                let mode = if runs { "100755" } else { "100644" };
                (mode.to_owned(), String::new())
            }
        };
        let hunks = head_hunks(&index, text);
        let Some(h) = hunks.iter().find(|h| h.new_start == new_start) else {
            return Ok(false);
        };
        let lines: Vec<&str> = index.split_inclusive('\n').collect();
        let new: Vec<&str> = text.split_inclusive('\n').collect();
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
        let old_end = (first_old + from(h.old_count)).min(lines.len());
        let new_end = (first_new + from(h.new_count)).min(new.len());
        let was = &lines[first_old.min(lines.len())..old_end];
        let is = &new[first_new.min(new.len())..new_end];
        if (was.concat().as_str(), is.concat().as_str()) != shown {
            return Err(villa::Error::invalid(
                "the text changed since the hunk was shown: look again",
            ));
        }
        let mut out = String::new();
        out.extend(lines[..first_old.min(lines.len())].iter().copied());
        out.extend(is.iter().copied());
        out.extend(lines[old_end..].iter().copied());
        blob::stage_bytes(b2, &self.git_dir, &self.root, rel, &mode, out.as_bytes())
            .map_err(|e| villa::Error::invalid(format!("git: {e}")))?;
        Ok(true)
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
        let header = match (f.next(), f.next(), f.next()) {
            (Some(sha), Some(_), Some(fin))
                if sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                Some((sha, fin))
            }
            _ => None,
        };
        let Some((sha, fin)) = header else {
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
    }
    Some((commits, lines))
}

/// OLD against NEW as hunks with OLD's replaced lines, numbered as `git diff --unified=0` numbers them (an empty side
/// by the line before it).
pub(crate) fn head_hunks(old: &str, new: &str) -> Vec<w::HeadHunk> {
    use similar::DiffOp;
    let n = |v: usize| i64::try_from(v).unwrap_or(i64::MAX);
    let lines = spor::diff::lines(old);
    let mut out = Vec::new();
    for op in spor::diff::line_ops(&lines, &spor::diff::lines(new), None) {
        let (os, oc, ns, nc) = match op {
            DiffOp::Equal { .. } => continue,
            DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => (old_index + 1, old_len, new_index, 0),
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => (old_index, 0, new_index + 1, new_len),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => (old_index + 1, old_len, new_index + 1, new_len),
        };
        let first = if oc == 0 { os } else { os - 1 };
        out.push(w::HeadHunk {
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
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::Checkout;
    use std::path::Path;

    fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
        let out = crate::proc::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output(b)
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn repo(b: &saman::Blocking, text: &str) -> (tempfile::TempDir, Checkout) {
        let dir = tempfile::tempdir().unwrap();
        git(b, dir.path(), &["init", "-q", "-b", "main"]);
        eitri::fs::write(b, dir.path().join("a.txt"), text).unwrap();
        git(b, dir.path(), &["add", "."]);
        git(b, dir.path(), &["commit", "-q", "-m", "base"]);
        let head = git(b, dir.path(), &["rev-parse", "HEAD"]);
        let co = Checkout::new(dir.path(), &dir.path().join(".git"), Some(&head));
        (dir, co)
    }

    /// One row each for blame and stage hunk, carried from the edit history's views: the same answers.
    #[test]
    fn the_git_methods_answer_as_before_after_the_move() {
        saman::entry(|b2| {
            // blame: a line of the second commit, the commits listed once each, the unsaved line uncommitted
            let (dir, co) = repo(b2, "one\ntwo\nthree\n");
            eitri::fs::write(b2, dir.path().join("a.txt"), "one\nTWO\nthree\n").unwrap();
            git(b2, dir.path(), &["add", "."]);
            git(b2, dir.path(), &["commit", "-q", "-m", "second"]);
            let b = co.git_blame(b2, "a.txt", None, Vec::new()).unwrap();
            assert_eq!(b.lines.len(), 3);
            let say = |i: usize| b.commits[b.lines[i] as usize].summary.as_str();
            assert_eq!((say(0), say(1), say(2)), ("base", "second", "base"));
            let c = &b.commits[b.lines[1] as usize];
            assert_eq!(c.author, "t");
            assert!(c.time.is_some());
            assert_eq!(c.sha.len(), 40);
            assert_eq!(b.commits.len(), 2);
            let typed = co
                .git_blame(b2, "a.txt", Some("one\ntyped\nTWO\nthree\n"), Vec::new())
                .unwrap();
            assert_eq!(typed.lines.len(), 4, "the buffer's lines, not the file's");
            let u = &typed.commits[typed.lines[1] as usize];
            assert_eq!(u.summary, "Uncommitted changes");
            assert_eq!((u.author.as_str(), u.time), ("You", None));
            // stage hunk: only the append goes in the index, then the first hunk on top; the work tree is not touched
            let (dir, co) = repo(b2, "a\nb\nc\nd\n");
            let now = "a\nB\nc\nd\ne\n";
            // Catches: a hunk that is not what the user saw any more
            assert!(
                co.stage_hunk(b2, "a.txt", now, 2, ("b\n", "other\n"))
                    .is_err()
            );
            assert!(co.stage_hunk(b2, "a.txt", now, 5, ("", "e\n")).unwrap());
            assert_eq!(git(b2, dir.path(), &["show", ":a.txt"]), "a\nb\nc\nd\ne");
            assert!(co.stage_hunk(b2, "a.txt", now, 2, ("b\n", "B\n")).unwrap());
            assert_eq!(git(b2, dir.path(), &["show", ":a.txt"]), "a\nB\nc\nd\ne");
            assert_eq!(
                eitri::fs::read_to_string(b2, dir.path().join("a.txt")).unwrap(),
                "a\nb\nc\nd\n"
            );
            assert!(!co.stage_hunk(b2, "a.txt", now, 3, ("", "")).unwrap());
        })
        .unwrap();
    }
}
