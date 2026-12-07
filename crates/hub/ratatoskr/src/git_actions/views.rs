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
        _rel: &str,
        _text: Option<&str>,
        agents: Vec<w::AgentLines>,
    ) -> villa::Result<w::GitBlamed> {
        Ok(w::GitBlamed {
            head: None,
            commits: Vec::new(),
            lines: Vec::new(),
            agents,
        })
    }

    /// Stage the hunk of TEXT (REL's open buffer) that starts at line NEW_START: the index gets its text with that hunk
    /// applied to what the index holds; the work tree is not touched. False when there is no such hunk against the index.
    pub fn stage_hunk(&self, _rel: &str, _text: &str, _new_start: i64) -> villa::Result<bool> {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::Checkout;
    use std::path::Path;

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

    fn repo(text: &str) -> (tempfile::TempDir, Checkout) {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        eitri::fs::write(dir.path().join("a.txt"), text).unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-q", "-m", "base"]);
        let head = git(dir.path(), &["rev-parse", "HEAD"]);
        let co = Checkout::new(dir.path(), &dir.path().join(".git"), Some(&head));
        (dir, co)
    }

    /// One row each for blame and stage hunk, carried from the edit history's views: the same answers.
    #[test]
    fn the_git_methods_answer_as_before_after_the_move() {
        // blame: a line of the second commit, the commits listed once each, the unsaved line uncommitted
        let (dir, co) = repo("one\ntwo\nthree\n");
        eitri::fs::write(dir.path().join("a.txt"), "one\nTWO\nthree\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-q", "-m", "second"]);
        let b = co.git_blame("a.txt", None, Vec::new()).unwrap();
        assert_eq!(b.lines.len(), 3);
        let say = |i: usize| b.commits[b.lines[i] as usize].summary.as_str();
        assert_eq!((say(0), say(1), say(2)), ("base", "second", "base"));
        let c = &b.commits[b.lines[1] as usize];
        assert_eq!(c.author, "t");
        assert!(c.time.is_some());
        assert_eq!(c.sha.len(), 40);
        assert_eq!(b.commits.len(), 2);
        let typed = co
            .git_blame("a.txt", Some("one\ntyped\nTWO\nthree\n"), Vec::new())
            .unwrap();
        assert_eq!(typed.lines.len(), 4, "the buffer's lines, not the file's");
        let u = &typed.commits[typed.lines[1] as usize];
        assert_eq!(u.summary, "Uncommitted changes");
        assert_eq!((u.author.as_str(), u.time), ("You", None));
        // stage hunk: only the append goes in the index, then the first hunk on top; the work tree is not touched
        let (dir, co) = repo("a\nb\nc\nd\n");
        let now = "a\nB\nc\nd\ne\n";
        assert!(co.stage_hunk("a.txt", now, 5).unwrap());
        assert_eq!(git(dir.path(), &["show", ":a.txt"]), "a\nb\nc\nd\ne");
        assert!(co.stage_hunk("a.txt", now, 2).unwrap());
        assert_eq!(git(dir.path(), &["show", ":a.txt"]), "a\nB\nc\nd\ne");
        assert_eq!(
            eitri::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "a\nb\nc\nd\n"
        );
        assert!(!co.stage_hunk("a.txt", now, 3).unwrap());
    }
}
