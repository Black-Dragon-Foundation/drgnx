//! The 3-way check a revert is compared with, and the conflict count a caller asks for ([`conflicts`]): `git
//! merge-file -p` over three temporary files in a private folder (no repository, so no tree is touched and no
//! repository config is read).

use crate::{Error, Result};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::time::Duration;

/// How long a `git` over three small temporary files may take.
const GIT_DEADLINE: Duration = Duration::from_secs(120);

/// `git ARGS` in DIR with no config of the user's or the system's and no repository (`GIT_DIR` is not passed on).
fn git(dir: &Path, args: &[&str]) -> Result<draugr::Output> {
    let spec = draugr::Spec {
        program: "git".into(),
        args: args.iter().map(OsString::from).collect(),
        env: draugr::env::build(
            &["PATH"],
            &[],
            &[
                ("GIT_CONFIG_GLOBAL", OsStr::new("/dev/null")),
                ("GIT_CONFIG_SYSTEM", OsStr::new("/dev/null")),
            ],
        ),
        cwd: Some(dir.to_path_buf()),
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    Ok(draugr::run(spec, GIT_DEADLINE)?)
}

/// Write each of FILES (name, text) in DIR.
fn write_files(dir: &Path, files: &[(&str, &str)]) -> Result<()> {
    for (name, text) in files {
        eitri::replace_file(&dir.join(name), text.as_bytes()).map_err(std::io::Error::from)?;
    }
    Ok(())
}

/// The hunks `git diff --no-index --unified=0` gives for OLD to NEW (git's numbers): (old start, old count, new start,
/// new count).
pub fn diff_hunks(old: &str, new: &str) -> Result<Vec<(usize, usize, usize, usize)>> {
    let dir = tempfile::Builder::new().prefix("verdandi-diff").tempdir()?;
    write_files(dir.path(), &[("old", old), ("new", new)])?;
    let out = git(
        dir.path(),
        &[
            "diff",
            "--no-index",
            "--no-color",
            "--unified=0",
            "old",
            "new",
        ],
    )?;
    // 0: no difference, 1: a difference
    if !matches!(out.status.code(), Some(0 | 1)) {
        return Err(Error::Refused("git diff failed".into()));
    }
    let bad = || Error::Refused("git diff gave a hunk header it could not read".into());
    let num = |s: &str| -> Option<(usize, usize)> {
        let s = s.trim_start_matches(['-', '+']);
        match s.split_once(',') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut hunks = Vec::new();
    for l in text.lines().filter(|l| l.starts_with("@@ ")) {
        let mut w = l.split_whitespace().skip(1);
        let (o, n) = (
            w.next().and_then(num).ok_or_else(bad)?,
            w.next().and_then(num).ok_or_else(bad)?,
        );
        hunks.push((o.0, o.1, n.0, n.1));
    }
    Ok(hunks)
}

/// The 3-way merge of OURS and THEIRS from BASE: (clean, merged text).  A conflicted merge's text has git's markers.
pub(crate) fn merge(base: &str, ours: &str, theirs: &str) -> Result<(bool, String)> {
    let (n, text) = merge_file(base, ours, theirs)?;
    Ok((
        n == 0,
        String::from_utf8(text)
            .map_err(|_| Error::Refused("git merge-file gave text that is not UTF-8".into()))?,
    ))
}

/// How many conflicting hunks the 3-way merge of OURS and THEIRS from BASE has (`git merge-file`; 0: clean).  Git counts
/// at most 127; more is an error.
pub fn conflicts(base: &str, ours: &str, theirs: &str) -> Result<usize> {
    merge_file(base, ours, theirs).map(|(n, _)| n)
}

/// `git merge-file -p` over OURS, BASE and THEIRS: its conflict count and its output.
fn merge_file(base: &str, ours: &str, theirs: &str) -> Result<(usize, Vec<u8>)> {
    let dir = tempfile::Builder::new().prefix("verdandi-3way").tempdir()?;
    write_files(
        dir.path(),
        &[("ours", ours), ("base", base), ("theirs", theirs)],
    )?;
    let out = git(dir.path(), &["merge-file", "-p", "ours", "base", "theirs"])?;
    // the exit status is the number of conflicts (at most 127); above that, an error
    match out.status.code() {
        Some(n @ 0..=127) => Ok((n as usize, out.stdout)),
        _ => Err(Error::Refused("git merge-file failed".into())),
    }
}
