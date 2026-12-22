//! The writable layers of a container job, mounted by the runner itself (docs/develop/sleipnir.md, "The job's own
//! mounts"): the attempt's layer over its source (`/work`), each output folder's layer and each `cow` use.
//!
//! podman's overlay volume (`-v SRC:DST:O,upperdir=U,workdir=W`) mounts with no `volatile`, so its unmount at the
//! container's end runs the kernel's `ovl_sync_fs`: a sync of the whole upper file system, every job's dirty pages, on
//! the job's path (8 s for 268 MB, the proof of 2026-12-22). The runner mounts each layer with `volatile` instead, in
//! podman's user and mount namespace (`podman unshare mount`, as a view's stack is mounted), and binds the mount point
//! into the container (`-v POINT:DST:rw`).
//!
//! - **Durability** is not the mount's: a layer that a merge keeps is made durable by the quiet-band sync (the "Known
//!   durable" rule), and a layer that no sync covered goes at a reboot with its folder.
//! - **One mount per work folder:** the kernel refuses a work folder that a `volatile` mount used and that a crash left
//!   (`work/incompat/volatile`). A work folder is mounted once in its life: [`mount`] refuses one that is not empty.
//! - **Label:** the container's own SELinux mount label (`podman create`, then its `MountLabel`), passed as `context=`:
//!   the files keep the private label that podman's own volume gave them, with no relabel (the user, 2026-12-22,
//!   option B).
//! - **The mount point** is the work folder's sibling [`point`]; the owner of the layer unmounts it by its record, at
//!   the attempt's end and at a restart, never by what the files show.

use std::path::{Path, PathBuf};

/// The mark that a test build writes at a mount point in place of a mount.
#[cfg(test)]
pub const TEST_MARK: &str = ".own-mount";

/// A layer to mount: its lower folders (top first, read-only), its upper folder and the kernel's work folder.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OwnMount {
    pub lowers: Vec<PathBuf>,
    pub upper: PathBuf,
    pub work: PathBuf,
}

/// A mount, an unmount or a podman call of the start waits no longer than this.
const PODMAN_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// The mount point of the layer whose work folder is WORK: `WORK.mnt` beside it.
pub fn point(work: &Path) -> PathBuf {
    let mut name = work.file_name().unwrap_or_default().to_os_string();
    name.push(".mnt");
    work.with_file_name(name)
}

/// P as an overlay option can carry it: UTF-8, with no `,`, `:`, `"` or `\`.
fn carried(p: &Path) -> villa::Result<&str> {
    p.to_str()
        .filter(|s| !s.contains([',', ':', '"', '\\']))
        .ok_or_else(|| {
            villa::Error::refused(format!(
                "{}: an overlay option can't carry this path",
                p.display()
            ))
        })
}

/// The overlay option of M, `volatile`, with the mount label LABEL (`context=`) when one is given. A path an option can't
/// carry, or a label with other than SELinux's characters, is refused.
pub fn options(m: &OwnMount, label: Option<&str>) -> villa::Result<String> {
    let mut words = vec![];
    for l in &m.lowers {
        words.push(format!("lowerdir+={}", carried(l)?));
    }
    words.push(format!("upperdir={}", carried(&m.upper)?));
    words.push(format!("workdir={}", carried(&m.work)?));
    // podman's user namespace keeps the overlay's own attributes as `user.overlay.*`
    words.push("userxattr".into());
    // no sync of the upper file system at the unmount: durability is the quiet-band sync's (module doc)
    words.push("volatile".into());
    if let Some(l) = label {
        if l.is_empty()
            || !l
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | ',' | '.' | '-'))
        {
            return Err(villa::Error::refused(format!(
                "{l:?}: not a mount label this option carries"
            )));
        }
        words.push(format!("context=\"{l}\""));
    }
    Ok(words.join(","))
}

/// M mounted at its [`point`] (made if it is not there) with the mount label LABEL, in podman's user and mount
/// namespace. A work folder that is not empty was mounted before: refused, before any process runs. Returns the point.
pub fn mount(b: &saman::Blocking, m: &OwnMount, label: Option<&str>) -> villa::Result<PathBuf> {
    let at = point(&m.work);
    let opts = options(m, label)?;
    let used = eitri::fs::read_dir(b, &m.work)
        .map_err(|e| villa::Error::io(format!("{}: {e}", m.work.display())))?
        .next()
        .is_some();
    if used {
        return Err(villa::Error::refused(format!(
            "{}: the work folder was mounted before (a layer's work folder is mounted once)",
            m.work.display()
        )));
    }
    eitri::fs::create_dir_all(b, &at)
        .map_err(|e| villa::Error::io(format!("{}: {e}", at.display())))?;
    #[cfg(test)]
    {
        // as the kernel does: a mounted work folder is never empty again
        eitri::fs::create_dir_all(b, m.work.join("work"))
            .map_err(|e| villa::Error::io(format!("{}: {e}", m.work.display())))?;
        eitri::replace_file(b, &at.join(TEST_MARK), opts.as_bytes())
            .map_err(|e| villa::Error::io(format!("{}: {e}", at.display())))?;
        Ok(at)
    }
    #[cfg(not(test))]
    {
        let args: [&std::ffi::OsStr; 8] = [
            "unshare".as_ref(),
            "mount".as_ref(),
            "-t".as_ref(),
            "overlay".as_ref(),
            "overlay".as_ref(),
            "-o".as_ref(),
            opts.as_ref(),
            at.as_os_str(),
        ];
        let out = crate::tool::limited(b, Path::new("podman"), &args, &[], PODMAN_LIMIT)
            .map_err(|e| villa::Error::io(format!("{}: the layer's mount: {e}", at.display())))?;
        if out.status.success() {
            Ok(at)
        } else {
            Err(villa::Error::io(format!(
                "{}: the layer's mount: {}",
                at.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }
}

/// The layer mounted at AT unmounted (a `volatile` mount: no sync, milliseconds). One that is not mounted is no error;
/// any other failure is said, never fatal: the cleanup or the restart tries again by its record.
pub fn unmount(b: &saman::Blocking, at: &Path) {
    #[cfg(test)]
    {
        if let Err(e) = eitri::fs::remove_file(b, at.join(TEST_MARK))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            annall::eline!("the runner's own mount {}: {e}", at.display());
        }
    }
    #[cfg(not(test))]
    {
        let args = [
            std::ffi::OsStr::new("unshare"),
            "umount".as_ref(),
            at.as_os_str(),
        ];
        match crate::tool::limited(b, Path::new("podman"), &args, &[], PODMAN_LIMIT) {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                if !err.contains("not mounted") && !err.contains("no mount point") {
                    annall::eline!("the runner's own mount {}: {}", at.display(), err.trim());
                }
            }
            Err(e) => annall::eline!("the runner's own mount {}: {e}", at.display()),
        }
    }
}

/// Each of MOUNTS unmounted ([`unmount`]), the last mounted first.
pub fn unmount_all(b: &saman::Blocking, mounts: &[OwnMount]) {
    for m in mounts.iter().rev() {
        unmount(b, &point(&m.work));
    }
}

/// The container that PODMAN makes from CREATE for the layers MOUNTS, with the variables ENV: its ID.
fn made(
    b: &saman::Blocking,
    podman: &Path,
    create: &[String],
    env: &[(&str, &str)],
    _mounts: &[OwnMount],
) -> villa::Result<String> {
    // ENV is the command's own (the create takes a pass-through `-e NAME` from it, the job's deadline)
    let out = crate::tool::limited(b, podman, create, env, PODMAN_LIMIT)?;
    if !out.status.success() {
        return Err(villa::Error::io(format!(
            "podman create: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The work folder of each of MOUNTS, unmounted, made new for one more mount of its layer.
pub fn renew(_: &saman::Blocking, _: &[OwnMount]) -> villa::Result<()> {
    Ok(())
}

/// The container made from CREATE (`podman create ...`, after `podman`, with the variables ENV) and its layers MOUNTS mounted with its own mount
/// label (option B, the user 2026-12-22: podman picks the container's private label, the mounts carry it, no relabel).
/// Returns the container's ID, for `podman start -a`. A failure takes back what it did: the mounts made, the container.
pub fn create_and_mount(
    b: &saman::Blocking,
    create: &[String],
    env: &[(&str, &str)],
    mounts: &[OwnMount],
) -> villa::Result<String> {
    let said = |what: &str, out: &crate::tool::Output| {
        villa::Error::io(format!(
            "{what}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    };
    let id = made(b, Path::new("podman"), create, env, mounts)?;
    let undo = |done: &[OwnMount]| {
        unmount_all(b, done);
        if let Err(e) = crate::tool::limited(
            b,
            Path::new("podman"),
            &["rm", "-f", &id],
            &[],
            PODMAN_LIMIT,
        ) {
            annall::eline!("the container {id}: {e}");
        }
    };
    let label = match crate::tool::limited(
        b,
        Path::new("podman"),
        &["inspect", "-f", "{{.MountLabel}}", &id],
        &[],
        PODMAN_LIMIT,
    ) {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        Ok(o) => {
            undo(&[]);
            return Err(said("podman inspect", &o));
        }
        Err(e) => {
            undo(&[]);
            return Err(e);
        }
    };
    // a container with no confinement (`label=disable`) has no mount label: the mounts carry none
    let label = (!label.is_empty()).then_some(label.as_str());
    for (i, m) in mounts.iter().enumerate() {
        if let Err(e) = mount(b, m, label) {
            undo(&mounts[..i]);
            return Err(e);
        }
    }
    Ok(id)
}

#[cfg(test)]
#[path = "ownmount_tests.rs"]
mod tests;
