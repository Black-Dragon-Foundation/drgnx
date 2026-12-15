//! The mtimes of a job's source against the folder it borrows (docs/develop/sleipnir.md, "Stale mtimes"); used by the output
//! pool ([`super::outputs`]).

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, UTIME_NOW, utimensat};

/// The mtime of a source file: seconds and nanoseconds.
pub(super) type Stamp = (i64, i64);

/// The mtime of PATH (a link itself, never what it names).
fn stamp_of(b: &saman::Blocking, path: &Path) -> Option<Stamp> {
    let m = eitri::fs::symlink_metadata(b, path).ok()?;
    Some((m.mtime(), m.mtime_nsec()))
}

/// Makes the mtimes of the SOURCE tree agree with the folder the job borrows, so the tool takes no old output for current
/// and no current output for old. A file equal to the folder's MANIFEST gets back the time it had when the folder was built
/// (TIMES: whichever checkout wrote the file since, a new slot instance among them); a file that differs, a new file, and
/// every file when there is no manifest (and the folder has files) get mtime now. Returns how many got now, and the time of
/// every file as the job will see it.
pub(super) fn sync_mtimes(
    b: &saman::Blocking,
    src: &Path,
    tree: &[(String, String)],
    (manifest, times): (Option<&BTreeMap<String, String>>, &BTreeMap<String, Stamp>),
    has_files: bool,
) -> (usize, BTreeMap<String, Stamp>) {
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: UTIME_NOW as _,
    };
    let touch_now = Timestamps {
        last_access: now,
        last_modification: now,
    };
    let (mut touched, mut seen) = (0, BTreeMap::new());
    for (path, blob) in tree {
        let full = src.join(path);
        let equal = manifest.is_some_and(|m| m.get(path) == Some(blob));
        let built_against = if equal {
            times.get(path).copied()
        } else {
            None
        };
        if let Some((sec, nsec)) = built_against {
            if stamp_of(b, &full) != Some((sec, nsec)) {
                let t = Timespec {
                    tv_sec: sec,
                    tv_nsec: nsec,
                };
                let at = Timestamps {
                    last_access: t,
                    last_modification: t,
                };
                // a file that cannot be set keeps its time: the tool then builds it again, never takes it for current
                annall::done(
                    utimensat(CWD, &full, &at, AtFlags::SYMLINK_NOFOLLOW),
                    "give a source file back the time its folder was built against",
                );
            }
        } else if !equal
            && (manifest.is_some() || has_files)
            && utimensat(CWD, &full, &touch_now, AtFlags::SYMLINK_NOFOLLOW).is_ok()
        {
            touched += 1;
        }
        if let Some(s) = stamp_of(b, &full) {
            seen.insert(path.clone(), s);
        }
    }
    (touched, seen)
}
