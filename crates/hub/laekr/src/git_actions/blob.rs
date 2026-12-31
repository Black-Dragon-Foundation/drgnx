//! Git object ids for what the history records, always through a git directory the caller names (the run's trusted
//! store for a tree a sandboxed agent worked in, never plain git inside such a tree).  The bytes come from the caller
//! (read through `eitri`), never from a second read of the path.

use std::io::Write;
use std::path::Path;
use std::process::Stdio;

fn base(git_dir: &Path, work_tree: &Path) -> crate::proc::Command {
    let mut c = crate::proc::Command::new("git");
    c.arg("--git-dir")
        .arg(git_dir)
        .arg("--work-tree")
        .arg(work_tree)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C");
    c
}

fn run(
    b: &saman::Blocking,
    mut c: crate::proc::Command,
    input: Option<&[u8]>,
) -> villa::Result<Vec<u8>> {
    use crate::proc::Io;
    let feed = if input.is_some() { Io::Pipe } else { Io::Null };
    let mut child = c
        .spawn(b, feed, Io::Pipe, Io::Pipe)
        .map_err(|e| villa::Error::io(e.to_string()))?;
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
        // a broken pipe is git's own error, reported by its exit status
        annall::done(stdin.write_all(bytes), "blob");
    }
    let out = child
        .wait_with_output()
        .map_err(|e| villa::Error::io(e.to_string()))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(villa::Error::io(
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ))
    }
}

/// The blob id of BYTES as git would store the file REL of WORK_TREE: the repository's filters and object format
/// (`git hash-object --path`).
pub fn hash_object(
    b: &saman::Blocking,
    git_dir: &Path,
    work_tree: &Path,
    rel: &str,
    bytes: &[u8],
) -> villa::Result<String> {
    let mut c = base(git_dir, work_tree);
    c.args(["hash-object", "--stdin", "--path", rel]);
    Ok(String::from_utf8_lossy(&run(b, c, Some(bytes))?)
        .trim()
        .to_owned())
}

/// The blob id of BYTES with no filter (a link's target).
pub fn hash_raw(
    b: &saman::Blocking,
    git_dir: &Path,
    work_tree: &Path,
    bytes: &[u8],
) -> villa::Result<String> {
    let mut c = base(git_dir, work_tree);
    c.args(["hash-object", "--stdin", "--no-filters"]);
    Ok(String::from_utf8_lossy(&run(b, c, Some(bytes))?)
        .trim()
        .to_owned())
}

/// REL's content at COMMIT, or none when it is not there.
pub fn text_at(
    b: &saman::Blocking,
    git_dir: &Path,
    work_tree: &Path,
    commit: &str,
    rel: &str,
) -> Option<Vec<u8>> {
    let mut c = base(git_dir, work_tree);
    c.args(["cat-file", "blob", &format!("{commit}:{rel}")]);
    run(b, c, None).ok()
}

/// The blob id of REL at each of NAMES (commits or trees), none where it is no file. The answer must fit in a pipe: the
/// caller gives some hundred names at most.
pub fn ids_at(
    b: &saman::Blocking,
    git_dir: &Path,
    work_tree: &Path,
    names: &[String],
    rel: &str,
) -> villa::Result<Vec<Option<String>>> {
    let mut c = base(git_dir, work_tree);
    c.args(["cat-file", "--batch-check=%(objectname) %(objecttype)"]);
    let asked: String = names.iter().map(|n| format!("{n}:{rel}\n")).collect();
    let out = run(b, c, Some(asked.as_bytes()))?;
    Ok(String::from_utf8_lossy(&out)
        .lines()
        .map(|line| line.strip_suffix(" blob").map(str::to_owned))
        .collect())
}

/// The bytes of the blob ID.
pub fn read(
    b: &saman::Blocking,
    git_dir: &Path,
    work_tree: &Path,
    id: &str,
) -> villa::Result<Vec<u8>> {
    let mut c = base(git_dir, work_tree);
    c.args(["cat-file", "blob", id]);
    run(b, c, None)
}

/// `git blame --porcelain` of REL, of CONTENTS when given (the text of an editor's buffer, read from stdin) in place
/// of the file's.  An error is git's own message.
pub fn blame_porcelain(
    b: &saman::Blocking,
    git_dir: &Path,
    work_tree: &Path,
    rel: &str,
    contents: Option<&[u8]>,
) -> villa::Result<Vec<u8>> {
    let mut c = base(git_dir, work_tree);
    c.args(["blame", "--porcelain"]);
    if contents.is_some() {
        c.args(["--contents", "-"]);
    }
    c.args(["--", rel]);
    let deadline = Some(BLAME_DEADLINE);
    stofn::git::run(b, c, work_tree, contents, deadline, None)
}

/// How long one blame may take.
const BLAME_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

/// The commits of HEAD that changed REL, the newest first: name, time in seconds and subject.
pub fn log_of(
    b: &saman::Blocking,
    git_dir: &Path,
    work_tree: &Path,
    rel: &str,
    limit: u32,
) -> villa::Result<Vec<(String, u64, String)>> {
    let mut c = base(git_dir, work_tree);
    let max = format!("--max-count={limit}");
    let rel = stofn::git::literal(rel);
    c.args(["log", "--format=%H%x09%ct%x09%s", &max, "--", &rel]);
    let out = run(b, c, None)?;
    Ok(String::from_utf8_lossy(&out)
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let sha = parts.next()?.to_owned();
            let at = parts.next()?.parse().ok()?;
            Some((sha, at, parts.next().unwrap_or_default().to_owned()))
        })
        .collect())
}

/// REL's content in the index with the file's mode, or none when the index does not hold it. An error when REL is in
/// conflict: it has no one content then.
pub fn index_entry(
    b: &saman::Blocking,
    git_dir: &Path,
    work_tree: &Path,
    rel: &str,
) -> villa::Result<Option<(String, Vec<u8>)>> {
    let mut c = base(git_dir, work_tree);
    let name = stofn::git::literal(rel);
    c.args(["ls-files", "-s", "-z", "--", &name]);
    let rows = String::from_utf8_lossy(&run(b, c, None)?).into_owned();
    let mut entry = None;
    for row in rows.split_terminator('\0') {
        // `mode sha stage<TAB>path`
        let mut fields = row.split([' ', '\t']);
        let (Some(mode), Some(sha), Some(stage)) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(villa::Error::io(
                "git ls-files gave a row it could not read",
            ));
        };
        if stage != "0" {
            return Err(villa::Error::invalid(
                "the file is in conflict: settle it first",
            ));
        }
        entry = Some((mode.to_owned(), sha.to_owned()));
    }
    let Some((mode, sha)) = entry else {
        return Ok(None);
    };
    let mut c = base(git_dir, work_tree);
    c.args(["cat-file", "blob", &sha]);
    Ok(Some((mode, run(b, c, None)?)))
}

/// Put BYTES in the index as REL with MODE (the blob is written to the object store first).
pub fn stage_bytes(
    b: &saman::Blocking,
    git_dir: &Path,
    work_tree: &Path,
    rel: &str,
    mode: &str,
    bytes: &[u8],
) -> villa::Result<()> {
    let mut c = base(git_dir, work_tree);
    c.args(["hash-object", "-w", "--stdin", "--path", rel]);
    let sha = String::from_utf8_lossy(&run(b, c, Some(bytes))?)
        .trim()
        .to_owned();
    let mut c = base(git_dir, work_tree);
    c.args([
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("{mode},{sha},{rel}"),
    ]);
    run(b, c, None).map(|_| ())
}

/// The paths that differ between the commits OLD and NEW.
pub fn changed_paths(
    b: &saman::Blocking,
    git_dir: &Path,
    work_tree: &Path,
    old: &str,
    new: &str,
) -> villa::Result<Vec<String>> {
    let mut c = base(git_dir, work_tree);
    c.args([
        "diff-tree",
        "-r",
        "--name-only",
        "--no-renames",
        "-z",
        old,
        new,
    ]);
    let out = run(b, c, None)?;
    Ok(String::from_utf8_lossy(&out)
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect())
}

/// The paths of the work tree that differ from its head: changed, deleted and untracked (not ignored) files.
pub fn dirty_paths(
    b: &saman::Blocking,
    git_dir: &Path,
    work_tree: &Path,
) -> villa::Result<Vec<String>> {
    let mut c = base(git_dir, work_tree);
    c.current_dir(work_tree).args([
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--no-renames",
    ]);
    let out = run(b, c, None)?;
    // `-z` with no renames: one "XY path" per record
    Ok(String::from_utf8_lossy(&out)
        .split('\0')
        .filter_map(|r| r.get(3..))
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Whether git ignores REL (`.gitignore` and the like).
pub fn is_ignored(b: &saman::Blocking, git_dir: &Path, work_tree: &Path, rel: &str) -> bool {
    let mut c = base(git_dir, work_tree);
    c.args(["check-ignore", "-q", "--no-index", "--", rel]);
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c.status(b).is_ok_and(|s| s.success())
}

/// Whether REL is generated code by `.gitattributes` (`linguist-generated`).
pub fn is_generated(b: &saman::Blocking, git_dir: &Path, work_tree: &Path, rel: &str) -> bool {
    let mut c = base(git_dir, work_tree);
    c.args(["check-attr", "linguist-generated", "--", rel]);
    run(b, c, None).is_ok_and(|o| {
        let s = String::from_utf8_lossy(&o);
        let v = s.rsplit(": ").next().unwrap_or("").trim();
        v == "set" || v == "true"
    })
}
