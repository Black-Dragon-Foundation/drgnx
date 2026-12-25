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
/// deepest read-only stack of lower folders that mounts there
/// ([`forseti::share::ShareFacts::stack_max`]); none where the kernel refuses the overlay, an error where the probe
/// failed. One process, run in a folder with the uppers and the lowers that the options name: the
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
    // run in the folder: $1 the overlay's option, then pairs of a depth and its option; it prints the deepest stack that
    // mounted
    args.push(
        format!(
            "mount -t overlay overlay -o \"$1\" ../merged || exit {REFUSED}; \
             shift; d=0; while [ $# -ge 2 ]; do mount -t overlay overlay -o \"$2\" layers/probe/lower \
             || break; umount layers/probe/lower || break; d=$1; shift 2; done; echo $d"
        )
        .into(),
    );
    args.push("sh".into());
    args.push(layer_option()?.into());
    for (n, option) in crate::sync::share::stack_probe_options() {
        args.push(n.to_string().into());
        args.push(option.into());
    }
    let out = jord::tool::limited_in(
        b,
        Path::new("unshare"),
        &args,
        &[],
        Some(&folder),
        MOUNT_LIMIT,
    );
    // the kernel makes its folders in `work` with mode 0: opened, so that the probe's folder can be removed
    open_work(b, &paths[2].join("work"));
    answer(out)
}

/// The option of the probe's overlay, its folders named from the probe's `o1`: the one of a job's layer, built by the same
/// code ([`jord::linux::ownmount::options`]), so the probe finds what a job's layer gets. It is `volatile`: the unmount of a
/// writable overlay without it first writes every waiting page of the whole file system, those of the jobs that run too, and
/// the probe ends with one (desktop, 2026-12-24: borrows of 144 s while a build wrote).
fn layer_option() -> villa::Result<String> {
    let layer = jord::linux::ownmount::OwnMount {
        lowers: vec!["../lower".into()],
        upper: Some("../upper".into()),
        work: "../work".into(),
        file: None,
    };
    jord::linux::ownmount::options(&layer, None)
}

/// What the overlay probe's process says, from how it ended (OUT): the deepest stack that mounts, or none where the
/// kernel refuses an overlay (what `mount` said goes to the log, also where no stack of two mounts). An error names the
/// step that failed: then nothing is known of the file system.
fn answer(out: villa::Result<jord::tool::Output>) -> villa::Result<Option<u32>> {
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

/// The kernel's own folder W of an overlay's work folder, mode 0, opened for its owner, with the folders in it (a `volatile`
/// mount leaves `incompat/volatile` there, each with mode 0 too).
pub fn open_work(b: &saman::Blocking, w: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let opened = eitri::fs::set_permissions(b, w, std::fs::Permissions::from_mode(0o700))
        .and_then(|()| eitri::fs::read_dir(b, w));
    match opened {
        Ok(all) => {
            for e in all.flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    open_work(b, &e.path());
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => annall::eline!("sleipnir: share probe: {}: {e}", w.display()),
    }
}

/// Makes the kernel's record AT that a file of a lower folder was removed; whether this system has such a record.
#[cfg(test)]
pub fn make_whiteout(at: &Path) -> bool {
    let (dir, kind) = (rustix::fs::CWD, rustix::fs::FileType::CharacterDevice);
    rustix::fs::mknodat(dir, at, kind, rustix::fs::Mode::empty(), 0).unwrap();
    true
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
            answer(Ok(jord::tool::Output {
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

    // [D] pure (desktop, 2026-12-24: borrows of 144 s while a build wrote) The probe's overlay has the option of a job's
    // layer: with no `volatile` its unmount writes every waiting page of the file system, and the borrow waits for that.
    #[test]
    fn the_probes_overlay_is_volatile_as_a_jobs_layer_is() {
        assert_eq!(
            layer_option().unwrap(),
            "lowerdir+=../lower,upperdir=../upper,workdir=../work,userxattr,volatile"
        );
    }

    // [D] The probe says what a job's layer gets: a depth where the layer's option mounts, and "none" where the kernel
    // refuses the overlay (here: its work folder is its upper folder), never an error.
    #[test]
    fn the_probe_says_yes_where_a_jobs_layer_mounts_and_no_where_the_kernel_refuses_it() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (at, refused) = (d.path().join("yes"), d.path().join("no"));
            let layer = d.path().join("layer");
            for p in [&at, &refused, &layer] {
                eitri::fs::create_dir_all(b, p).unwrap();
            }
            for n in ["lower", "upper", "work", "merged", "o1"] {
                eitri::fs::create_dir_all(b, layer.join(n)).unwrap();
            }
            let option = layer_option().unwrap();
            let mount = ["-Urm", "mount", "-t", "overlay", "overlay", "-o"];
            let args: Vec<&str> = mount.into_iter().chain([&*option, "../merged"]).collect();
            let direct = jord::tool::limited_in(
                b,
                Path::new("unshare"),
                &args,
                &[],
                Some(&layer.join("o1")),
                MOUNT_LIMIT,
            )
            .unwrap();
            let mounts = overlay_probe(b, &at).unwrap();
            assert_eq!(
                mounts.is_some(),
                direct.status.success(),
                "{mounts:?}: {}",
                String::from_utf8_lossy(&direct.stderr)
            );
            eitri::fs::create_dir_all(b, refused.join("upper")).unwrap();
            eitri::fs::symlink(b, "upper", refused.join("work")).unwrap();
            assert_eq!(overlay_probe(b, &refused).unwrap(), None);
        })
        .unwrap();
    }

    // [D] (a `volatile` mount leaves `work/incompat/volatile`, all of mode 0) what the kernel leaves in a work folder can be
    // removed by its owner, so no probe leaves its folder
    #[test]
    fn the_folders_of_a_volatile_mount_can_be_removed() {
        use std::os::unix::fs::PermissionsExt;
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let work = d.path().join("work");
            let inner = work.join("incompat/volatile");
            eitri::fs::create_dir_all(b, &inner).unwrap();
            for p in [&inner, &work.join("incompat"), &work] {
                eitri::fs::set_permissions(b, p, std::fs::Permissions::from_mode(0o0)).unwrap();
            }
            open_work(b, &work);
            let mode = |p: &Path| eitri::fs::metadata(b, p).map(|m| m.permissions().mode() & 0o777);
            assert_eq!(mode(&inner).ok(), Some(0o700), "it is open to its owner");
            eitri::fs::remove_dir_all(b, &work).unwrap();
        })
        .unwrap();
    }
}
