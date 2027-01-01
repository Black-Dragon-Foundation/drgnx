//! A session's conversation files that lie in the temporary folder (the stand-ins in its scratch, and the copies that
//! an older release made there) go into its kept folder (`agent-files/SID`), which a restart of the computer keeps.
//! Every session is treated the same: an older release left no mark that tells a copy of your conversation from a
//! session's own one.

use super::{CLAUDE_OWN, CODEX_OWN, copy_private, kept_dir, scratch_path};
use runstav::paths::{self, Env};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// In a kept folder that [`keep_scratch`] made: the session had no copy of yours before, so a sandbox that cannot
/// bind the folder starts it without it.
pub(super) const RESCUED: &str = "rescued";

/// The file beside a kept folder that could not be made: it says why. `drgnx doctor` reads it.
pub fn not_kept(hub: &Path, sid: &str) -> PathBuf {
    hub.join("agent-files").join(format!("{sid}.failed"))
}

/// The command lines of the programs that run (Linux; none where they cannot be read): a sandbox names the folders it
/// binds there.
pub fn running_commands(b: &saman::Blocking) -> Vec<Vec<u8>> {
    let Ok(rd) = eitri::fs::read_dir(b, crate::platform::PROC) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .bytes()
                .all(|c| c.is_ascii_digit())
        })
        .filter_map(|e| eitri::fs::read(b, e.path().join("cmdline")).ok())
        .collect()
}

/// Every regular file under DIR, relative to it; a link is not followed and not taken.
fn files_under(b: &saman::Blocking, dir: &Path, under: &Path, out: &mut Vec<PathBuf>) {
    let here = dir.join(under);
    if !eitri::fs::symlink_metadata(b, &here).is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(rd) = eitri::fs::read_dir(b, &here) else {
        return;
    };
    for e in rd.flatten() {
        let rel = under.join(e.file_name());
        match e.file_type() {
            Ok(t) if t.is_dir() => files_under(b, dir, &rel, out),
            Ok(t) if t.is_file() => out.push(rel),
            _ => {}
        }
    }
}

/// The conversation files of SCRATCH: Claude's transcripts (its subagents' and its tools' results too), Codex's session
/// files. Claude's `memory` folder is the program's own and is not taken.
fn conversation_files(b: &saman::Blocking, scratch: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut claude = Vec::new();
    files_under(b, &scratch.join(CLAUDE_OWN), Path::new(""), &mut claude);
    out.extend(
        claude
            .into_iter()
            .filter(|f| {
                f.extension().is_some_and(|x| x == "jsonl")
                    || f.components()
                        .any(|c| c.as_os_str() == "subagents" || c.as_os_str() == "tool-results")
            })
            .map(|f| Path::new(CLAUDE_OWN).join(f)),
    );
    // `login` holds the sign-in too: only its `sessions` folder is looked at
    if eitri::fs::symlink_metadata(b, scratch.join("login")).is_ok_and(|m| m.is_dir()) {
        let mut codex = Vec::new();
        files_under(b, &scratch.join(CODEX_OWN), Path::new(""), &mut codex);
        out.extend(codex.into_iter().map(|f| Path::new(CODEX_OWN).join(f)));
    }
    out
}

/// Session SID's conversation files of the temporary folder copied into its kept folder, whole or not at all
/// (`SID.N.part`, written to the disk, renamed). Nothing when the kept folder is there, when there are no files, or
/// when one of RUNNING names its scratch: its program writes there still, and the next launch copies it. True: made.
/// A copy that fails leaves a line in [`not_kept`].
pub fn keep_scratch(
    b: &saman::Blocking,
    env: &Env,
    sid: &str,
    running: &[Vec<u8>],
) -> villa::Result<bool> {
    static PARTS: AtomicU64 = AtomicU64::new(0);
    let hub = paths::state_dir(env).join("hub");
    let kept = kept_dir(&hub, sid);
    if eitri::fs::present(b, &kept) {
        return Ok(false);
    }
    let scratch = scratch_path(env, sid);
    let files = conversation_files(b, &scratch);
    if files.is_empty() {
        return Ok(false);
    }
    let needle = scratch.as_os_str().as_encoded_bytes();
    let at_work = |c: &Vec<u8>| {
        c.windows(needle.len() + 1)
            .any(|w| w.starts_with(needle) && matches!(w.last(), Some(b'/' | 0)))
    };
    if running.iter().any(at_work) {
        return Ok(false);
    }
    let n = PARTS.fetch_add(1, Ordering::Relaxed);
    let part = kept.with_file_name(format!("{sid}.{n}.part"));
    let failed = |p: &Path, e: std::io::Error| villa::Error::io(format!("{}: {e}", p.display()));
    let copied = || -> villa::Result<bool> {
        for rel in &files {
            let to = part.join(rel);
            if let Some(parent) = to.parent() {
                paths::private_dir(b, parent).map_err(|e| failed(parent, e))?;
            }
            copy_private(b, &scratch.join(rel), &to)?;
        }
        let mark = part.join(RESCUED);
        eitri::replace_file_mode(b, &mark, b"", 0o600)
            .map_err(|e| villa::Error::io(format!("{}: {e}", mark.display())))?;
        // another copy of this session came first: it stays
        match eitri::fs::rename(b, &part, &kept) {
            Ok(()) => Ok(true),
            Err(_) if eitri::fs::present(b, &kept) => Ok(false),
            Err(e) => Err(failed(&kept, e)),
        }
    };
    let done = copied();
    if !matches!(done, Ok(true))
        && let Err(e) = eitri::fs::remove_dir_all(b, &part)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("a copy that was cut off stays until the next start: {e}");
    }
    let note = not_kept(&hub, sid);
    match &done {
        Ok(_) => {
            if let Err(e) = eitri::fs::remove_file(b, &note)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(sid, "an old note of a copy that failed stays: {e}");
            }
        }
        Err(why) => {
            tracing::warn!(
                sid,
                "the session's conversation stays in the temporary folder only: {why}"
            );
            let said = paths::private_dir(b, &hub.join("agent-files"))
                .map_err(|e| e.to_string())
                .and_then(|()| {
                    eitri::replace_file_mode(b, &note, why.message().as_bytes(), 0o600)
                        .map_err(|e| e.to_string())
                });
            if let Err(e) = said {
                tracing::warn!(sid, "that could not be noted for `drgnx doctor`: {e}");
            }
        }
    }
    done
}
