//! Linux's file system facts: a file clone by the kernel's ioctl, an overlay's opaque directories, and the overlay
//! probe (unshare and mount).

use std::fs;
use std::path::Path;

/// How long the overlay probe's tools may make no progress.
const MOUNT_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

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

/// The deepest read-only stack of lower folders that an overlay mounts in TMP (laid out as a pool folder: `o1` with its
/// `layers/lK/upper` and its `data`): the overlay first, then the stacks of [`crate::sync::share::stack_probe_options`],
/// each with the option a real stack of that depth has. `(whether an overlay mounts, the deepest stack)`; one process.
pub fn overlay_probe(b: &saman::Blocking, tmp: &Path) -> (bool, u32) {
    let uppers = crate::sync::share::PROBE_UPPERS;
    let paths = ["lower", "upper", "work", "merged"].map(|n| tmp.join(n));
    let folder = tmp.join("o1");
    let made: Vec<std::path::PathBuf> = (0..uppers)
        .map(|i| folder.join(format!("layers/l{i}/upper")))
        .chain([folder.join("data"), folder.join("layers/probe/lower")])
        .collect();
    if paths
        .iter()
        .chain(&made)
        .any(|p| eitri::fs::create_dir_all(b, p).is_err())
    {
        return (false, 0);
    }
    let mut args: Vec<std::ffi::OsString> = ["-Urm", "sh", "-c"]
        .iter()
        .map(std::ffi::OsString::from)
        .collect();
    // run in the folder: $1..$4 the overlay's folders (from the folder), then pairs of a depth and its option; it prints
    // the deepest stack that mounted
    args.push(
        "mount -t overlay overlay -o \"lowerdir=$1,upperdir=$2,workdir=$3,userxattr\" \"$4\" || exit 1; \
         shift 4; d=0; while [ $# -ge 2 ]; do mount -t overlay overlay -o \"$2\" layers/probe/lower 2>/dev/null \
         || break; umount layers/probe/lower || break; d=$1; shift 2; done; echo $d"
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
    match out {
        Ok(o) if o.status.success() => (
            true,
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse()
                .unwrap_or(0),
        ),
        _ => (false, 0),
    }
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
