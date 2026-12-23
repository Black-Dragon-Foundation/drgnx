//! Linux's file system facts: a file clone by the kernel's ioctl, an overlay's opaque directories, and the overlay
//! probe (unshare and mount).

use std::fs;
use std::path::Path;

/// How long the overlay probe's tools may make no progress.
const MOUNT_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

/// The code the probe's script ends with when the kernel refuses the overlay mount itself: an answer, not a failure.
const REFUSED: i32 = 32;

/// Makes TO a clone of FROM by the file system's reflink (both open): false where the file system can't.
pub fn clone_file(_b: &saman::Blocking, to: &fs::File, from: &fs::File) -> bool {
    rustix::fs::ioctl_ficlone(to, from).is_ok()
}

/// A clone that makes its own destination (APFS's `clonefile`): Linux has none, it clones into an open file.
pub fn clone_new(_from: &fs::File, _to: &Path) -> bool {
    false
}

/// A directory the job made anew over a lower one of the same name: nothing of the lower one shows through.
pub fn opaque_dir(_b: &saman::Blocking, path: &Path) -> bool {
    ["user.overlay.opaque", "trusted.overlay.opaque"]
        .iter()
        .any(|name| {
            let mut v = [0u8; 1];
            rustix::fs::lgetxattr(path, *name, &mut v).is_ok_and(|n| n == 1 && v[0] == b'y')
        })
}

/// Whether a rootless overlay of a folder of TMP mounts in a user namespace, as podman's `:O` volume does, and the
/// deepest read-only stack of lower folders that mounts there (the settle scheduler's stack bound,
/// [`forseti::share::ShareFacts::stack_max`]); none where the kernel refuses the overlay, an error where the probe
/// failed. One process, run in a folder laid out as a pool folder (`o1` with its `layers/lK/upper` and its `data`): the
/// overlay first, then the stacks of [`crate::sync::share::stack_probe_options`], each with the option a real stack of
/// that depth has.
pub fn overlay_probe(b: &saman::Blocking, tmp: &Path) -> villa::Result<Option<u32>> {
    let uppers = crate::sync::share::PROBE_UPPERS;
    let paths = ["lower", "upper", "work", "merged"].map(|n| tmp.join(n));
    let folder = tmp.join("o1");
    let made: Vec<std::path::PathBuf> = (0..uppers)
        .map(|i| folder.join(format!("layers/l{i}/upper")))
        .chain([folder.join("data"), folder.join("layers/probe/lower")])
        .collect();
    for p in paths.iter().chain(&made) {
        eitri::fs::create_dir_all(b, p)
            .map_err(|e| villa::Error::io(format!("a folder for the mounts: {e}")))?;
    }
    let mut args: Vec<std::ffi::OsString> = ["-Urm", "sh", "-c"]
        .iter()
        .map(std::ffi::OsString::from)
        .collect();
    // run in the folder: $1..$4 the overlay's folders (from the folder), then pairs of a depth and its option; it prints
    // the deepest stack that mounted
    args.push(
        format!(
            "mount -t overlay overlay -o \"lowerdir=$1,upperdir=$2,workdir=$3,userxattr\" \"$4\" || exit {REFUSED}; \
             shift 4; d=0; while [ $# -ge 2 ]; do mount -t overlay overlay -o \"$2\" layers/probe/lower \
             || break; umount layers/probe/lower || break; d=$1; shift 2; done; echo $d"
        )
        .into(),
    );
    args.push("sh".into());
    args.extend(["../lower", "../upper", "../work", "../merged"].map(std::ffi::OsString::from));
    for (n, option) in crate::sync::share::stack_probe_options() {
        args.push(n.to_string().into());
        args.push(option.into());
    }
    let out = crate::tool::limited_in(
        b,
        Path::new("unshare"),
        &args,
        &[],
        Some(&folder),
        MOUNT_LIMIT,
    );
    // the kernel makes `work/work` with mode 0: opened, so that the probe's folder can be removed
    open_work(b, &paths[2].join("work"));
    answer(out)
}

/// What the overlay probe's process says, from how it ended (OUT): the deepest stack that mounts, or none where the
/// kernel refuses an overlay (what `mount` said goes to the log, also where no stack of two mounts). An error names the
/// step that failed: then nothing is known of the file system.
fn answer(out: villa::Result<crate::tool::Output>) -> villa::Result<Option<u32>> {
    let o = out.map_err(|e| villa::Error::io(format!("the probe's process: {e}")))?;
    let said = String::from_utf8_lossy(&o.stderr);
    let said = said.trim();
    if o.status.code() == Some(REFUSED) {
        annall::eline!("sleipnir: share probe: no overlay mounts: {said}");
        return Ok(None);
    }
    if !o.status.success() {
        return Err(villa::Error::io(format!(
            "the user namespace of the mounts ({}): {said}",
            o.status
        )));
    }
    let stdout = String::from_utf8_lossy(&o.stdout);
    let depth: u32 = stdout.trim().parse().map_err(|_| {
        villa::Error::io(format!(
            "the probe's script printed no depth, but {:?}: {said}",
            stdout.trim()
        ))
    })?;
    if depth == 0 {
        annall::eline!("sleipnir: share probe: an overlay mounts, and no stack: {said}");
    }
    Ok(Some(depth))
}

/// The kernel's own folder W of an overlay's work folder, mode 0, opened for its owner.
pub fn open_work(b: &saman::Blocking, w: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(e) = eitri::fs::set_permissions(b, w, std::fs::Permissions::from_mode(0o700))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        annall::eline!("sleipnir: share probe: {}: {e}", w.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] (desktop, 2026-12-22: the settle log said "at the stack bound 0" 42 times in a day where stacks mounted) A probe
    // that failed is an error that names its step and its cause; only the kernel's refusal of the mount says that the file
    // system does not overlay, and only a number says how deep it stacks.
    #[test]
    fn a_failed_probe_is_an_error_and_not_a_file_system_that_stacks_nothing() {
        use std::os::unix::process::ExitStatusExt;
        let ended = |code: i32, stdout: &str, stderr: &str| {
            answer(Ok(crate::tool::Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: stdout.into(),
                stderr: stderr.into(),
            }))
        };
        assert_eq!(ended(0, "8\n", "").ok(), Some(Some(8)));
        assert_eq!(ended(0, "0\n", "").ok(), Some(Some(0)));
        assert_eq!(ended(REFUSED, "", "mount: denied").ok(), Some(None));
        let said = |r: villa::Result<Option<u32>>, words: &[&str]| {
            let e = r.map_err(|e| e.to_string()).expect_err("a failed probe");
            for w in words {
                assert!(e.contains(w), "{w:?} is not in {e:?}");
            }
        };
        said(
            ended(1, "", "unshare: unshare failed: no space"),
            &["the user namespace", "unshare failed: no space"],
        );
        said(ended(0, "", ""), &["no depth"]);
        said(
            answer(Err(villa::Error::timeout(
                "unshare made no progress for 20s",
            ))),
            &["the probe's process", "made no progress for 20s"],
        );
    }
}
