//! What git has for a file, read from git's own files: a record of the journal says on which branch its text was made
//! (`skra::Head`), and a text that changed on the disk may be another branch's ([`Git`]). No git runs, and nothing here is
//! on the UI thread.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use skra::{GitAtWork, Head};

/// How often a file is read again when `HEAD` moved under the read. Each move is an event too, so a later look follows.
const READS: usize = 3;

/// Where HEAD is: the branch, or the commit when it is on none.
pub fn place(head: &Head) -> Option<&str> {
    head.branch.as_deref().or(head.commit.as_deref())
}

/// What git had when a file was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Git {
    /// None: git's `HEAD` could not be read.
    pub head: Option<Head>,
    /// The length and the time of git's index: another one when git wrote the files of another branch.
    index: Option<(u64, SystemTime)>,
    /// git was at work (it held the lock of its index).
    works: bool,
    /// The file is not newer than the index: git may have written it last.
    by_git: bool,
}

impl Git {
    /// A `HEAD` that a record says, with nothing known of the index.
    pub fn at(head: Head) -> Git {
        Git {
            head: Some(head),
            index: None,
            works: false,
            by_git: false,
        }
    }

    fn now(b: &saman::Blocking, git: &Path, file: &Path) -> Git {
        let index = eitri::fs::metadata(b, git.join("index")).ok();
        let time = |m: &std::fs::Metadata| m.modified().ok();
        let written = index.as_ref().and_then(time);
        let of_file = eitri::fs::metadata(b, file).ok().as_ref().and_then(time);
        Git {
            head: head_in(b, git),
            index: index.map(|m| m.len()).zip(written),
            works: eitri::fs::present(b, git.join("index.lock")),
            by_git: of_file.zip(written).is_some_and(|(f, i)| f <= i),
        }
    }

    /// What a restart needs of this look to say [`Git::wrote`] again; none when it says no.
    pub(crate) fn at_work(&self) -> Option<GitAtWork> {
        let index = self.index.filter(|_| self.by_git).and_then(|(len, time)| {
            let since = time.duration_since(SystemTime::UNIX_EPOCH).ok()?;
            Some((len, since.as_secs(), since.subsec_nanos()))
        });
        (self.works || index.is_some()).then_some(GitAtWork {
            works: self.works,
            index,
        })
    }

    /// The look that `seen` was made from ([`Git::at_work`]).
    pub(crate) fn of_at_work(seen: GitAtWork) -> Git {
        let index = seen.index.and_then(|(len, secs, nanos)| {
            let time =
                SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs, nanos % 1_000_000_000))?;
            Some((len, time))
        });
        Git {
            head: None,
            index,
            works: seen.works,
            by_git: index.is_some(),
        }
    }

    /// Whether the file that was read at this moment had the text of the branch that git is on at the moment `later`: git
    /// writes the files first, then its index, and `HEAD` last.
    pub fn wrote(&self, later: &Git) -> bool {
        self.works || self.by_git && self.index.is_some() && self.index == later.index
    }
}

/// What `read` gives of the file `file`, and what git had at that moment; none when no git has the file.
pub fn with_git<T>(
    b: &saman::Blocking,
    file: &Path,
    mut read: impl FnMut() -> T,
) -> (T, Option<Git>) {
    let Some(git) = git_dir(b, file) else {
        return (read(), None);
    };
    let mut left = READS;
    loop {
        let before = head_in(b, &git);
        let got = read();
        let now = Git::now(b, &git, file);
        left -= 1;
        if now.head == before || left == 0 {
            return (got, Some(now));
        }
    }
}

/// A file of git larger than this is no `HEAD` and no ref; `packed-refs` may have many lines.
const MOST: u64 = 16 << 20;

fn text(b: &saman::Blocking, path: &Path) -> Option<String> {
    if !eitri::fs::metadata(b, path).is_ok_and(|m| m.is_file() && m.len() <= MOST) {
        return None;
    }
    let text = eitri::fs::read_to_string(b, path).ok()?;
    Some(text.trim_end().to_owned())
}

/// The folder of git's own files for the checkout that `file` is in; none when it is in none.
pub fn git_dir(b: &saman::Blocking, file: &Path) -> Option<PathBuf> {
    let top = file
        .ancestors()
        .skip(1)
        .find(|a| eitri::fs::symlink_metadata(b, a.join(".git")).is_ok())?;
    let dot = top.join(".git");
    if eitri::fs::is_dir(b, &dot) {
        return Some(dot);
    }
    // a linked worktree, or a submodule
    Some(top.join(text(b, &dot)?.strip_prefix("gitdir: ")?))
}

/// The branch and the commit that the checkout of `file` is at; none when it is in no checkout.
pub fn head_of(b: &saman::Blocking, file: &Path) -> Option<Head> {
    head_in(b, &git_dir(b, file)?)
}

/// [`head_of`] for git's folder `git` ([`git_dir`]).
pub fn head_in(b: &saman::Blocking, git: &Path) -> Option<Head> {
    let head = text(b, &git.join("HEAD"))?;
    let Some(name) = head.strip_prefix("ref: ") else {
        return Some(Head {
            branch: None,
            commit: Some(head),
        });
    };
    let plain = |p: &str| !p.is_empty() && p != "." && p != "..";
    if !name.starts_with("refs/") || !name.split('/').all(plain) {
        return None;
    }
    let refs = match text(b, &git.join("commondir")) {
        Some(common) => git.join(common),
        None => git.to_path_buf(),
    };
    let packed = || {
        text(b, &refs.join("packed-refs"))?.lines().find_map(|l| {
            let (id, of) = l.split_once(' ')?;
            (of == name).then(|| id.to_owned())
        })
    };
    Some(Head {
        branch: Some(name.to_owned()),
        commit: text(b, &refs.join(name)).or_else(packed),
    })
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D) over a folder as git writes it, in a temp folder. No git runs.

    use super::*;

    fn put(b: &saman::Blocking, path: PathBuf, text: &str) {
        eitri::fs::create_dir_all(b, path.parent().expect("a folder")).expect("the folder");
        eitri::replace_file(b, &path, text.as_bytes()).expect("write");
    }

    fn head(branch: Option<&str>, commit: Option<&str>) -> Option<Head> {
        Some(Head {
            branch: branch.map(Into::into),
            commit: commit.map(Into::into),
        })
    }

    #[test]
    fn the_head_of_a_file_is_the_one_that_git_has() {
        saman::entry(|b| {
            let sb = raun::Sandbox::new();
            let top = sb.home().join("work");
            let file = top.join("src/a.rs");
            assert_eq!(head_of(b, &file), None, "no git");
            let git = top.join(".git");
            let main = Some("refs/heads/main");
            put(b, git.join("HEAD"), "ref: refs/heads/main\n");
            assert_eq!(head_of(b, &file), head(main, None), "no commit yet");
            put(
                b,
                git.join("packed-refs"),
                "# pack-refs with: peeled\nbbb refs/heads/main2\naaa refs/heads/main\n",
            );
            assert_eq!(head_of(b, &file), head(main, Some("aaa")), "packed");
            put(b, git.join("refs/heads/main"), "ccc\n");
            assert_eq!(head_of(b, &file), head(main, Some("ccc")), "the newer one");
            put(b, git.join("HEAD"), "ddd\n");
            assert_eq!(head_of(b, &file), head(None, Some("ddd")), "detached");

            // a linked worktree has a HEAD of its own, and the refs of the main one
            let other = sb.home().join("other");
            let its = git.join("worktrees/other");
            put(
                b,
                other.join(".git"),
                &format!("gitdir: {}\n", its.display()),
            );
            put(b, its.join("HEAD"), "ref: refs/heads/main\n");
            put(b, its.join("commondir"), "../..\n");
            assert_eq!(head_of(b, &other.join("b.rs")), head(main, Some("ccc")));
            // a name that leads out of the refs is none
            put(b, its.join("HEAD"), "ref: refs/../../secret\n");
            assert_eq!(head_of(b, &other.join("b.rs")), None);
        })
        .unwrap();
    }
}
