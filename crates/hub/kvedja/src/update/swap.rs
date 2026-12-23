//! The install's layout and its two links (design §6.1): `versions/<id>/`, `current`, `previous` and the stable
//! `bin/ratatoskr`. A link is made beside the old one and renamed over it, so a reader finds one version or the other.

use std::path::{Path, PathBuf};

/// The folders of one install, under the data folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub root: PathBuf,
}

/// The name of a version's folder.
pub fn version_id(commit: &str, build_id: &str) -> String {
    format!("{commit}-{build_id}")
}

impl Layout {
    pub fn new(root: &Path) -> Layout {
        Layout {
            root: root.to_path_buf(),
        }
    }

    /// Makes the install's folder private ([`runstav::paths::private_dir`]; made when it is not there): the update's lock is
    /// in it, and a reader believes a lock only in a private folder. SAY is told when the mode of a folder that was there
    /// changes. Only the folder itself is corrected, never one above it.
    pub fn make_private(&self, b: &saman::Blocking, say: &dyn Fn(&str)) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        // with no "/" at its end, so that a link is refused and not followed
        let root: PathBuf = self.root.components().collect();
        let was = eitri::fs::symlink_metadata(b, &root)
            .ok()
            .map(|m| m.permissions().mode() & 0o777);
        runstav::paths::private_dir(b, &root)?;
        if let Some(was) = was.filter(|m| *m != 0o700) {
            say(&format!(
                "{} is now private (mode 700, it was {was:o})",
                root.display()
            ));
        }
        Ok(())
    }

    pub fn versions(&self) -> PathBuf {
        self.root.join("versions")
    }

    pub fn version(&self, id: &str) -> PathBuf {
        self.versions().join(id)
    }

    /// Where a version is made before it takes its name.
    pub fn staging(&self, id: &str) -> PathBuf {
        self.versions().join(format!("{id}.new"))
    }

    pub fn current(&self) -> PathBuf {
        self.root.join("current")
    }

    pub fn previous(&self) -> PathBuf {
        self.root.join("previous")
    }

    /// The path that the user, the supervisor and the editor run.
    pub fn stable(&self) -> PathBuf {
        self.root.join("bin").join("ratatoskr")
    }

    pub fn backup_root(&self) -> PathBuf {
        self.root.join("backup")
    }

    pub fn lock(&self) -> PathBuf {
        self.root.join("update.lock")
    }

    /// The gate that keeps a hub start out of an update's window ([`super::gate`]).
    pub fn gate(&self) -> PathBuf {
        self.root.join("update.gate")
    }

    /// The version folder the link LINK names (none: no link, or not a link into `versions/`).
    fn target_of(&self, b: &saman::Blocking, link: &Path) -> Option<String> {
        let to = eitri::fs::read_link(b, link).ok()?;
        to.file_name().map(|n| n.to_string_lossy().into_owned())
    }

    pub fn current_id(&self, b: &saman::Blocking) -> Option<String> {
        self.target_of(b, &self.current())
    }

    pub fn previous_id(&self, b: &saman::Blocking) -> Option<String> {
        self.target_of(b, &self.previous())
    }
}

/// The link NAME in the folder DIR made to hold TARGET, renamed over an old one.
pub(super) fn set_link(
    b: &saman::Blocking,
    dir: &Path,
    name: &str,
    target: &str,
) -> villa::Result<()> {
    eitri::fs::create_dir_all(b, dir)
        .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
    let pinned = eitri::open_path(b, dir, eitri::Kind::Dir)?;
    eitri::symlink_beneath(
        b,
        std::os::fd::AsFd::as_fd(&pinned.fd),
        Path::new(name),
        target.as_bytes(),
    )?;
    Ok(())
}

/// `current` made to name version ID, the version it named before now `previous`, and the stable path made (it is the
/// same link every time: `bin/ratatoskr -> ../current/bin/ratatoskr`). The version folder must be there.
pub fn swap(b: &saman::Blocking, layout: &Layout, id: &str) -> villa::Result<()> {
    if !eitri::fs::is_dir(b, layout.version(id)) {
        return Err(villa::Error::invalid(format!(
            "no version {id} under {}",
            layout.versions().display()
        )));
    }
    // previous first: a crash in between leaves `current` and `previous` the same, never a `current` that has no
    // `previous` to go back to
    if let Some(old) = layout.current_id(b)
        && old != id
    {
        set_link(b, &layout.root, "previous", &format!("versions/{old}"))?;
    }
    set_link(b, &layout.root, "current", &format!("versions/{id}"))?;
    // the stable path of every command the version ships (`bin/NAME -> ../current/bin/NAME`: the same link every time);
    // the user's own command links lead to these, so a swap of `current` changes what they run
    for name in commands_of(b, layout, id) {
        set_link(
            b,
            &layout.root.join("bin"),
            &name,
            &format!("../current/bin/{name}"),
        )?;
    }
    Ok(())
}

/// The commands version ID ships: the files its manifest lists directly under `bin/`. A version with no readable
/// manifest ships `ratatoskr`, the one command every build has.
pub fn commands_of(b: &saman::Blocking, layout: &Layout, id: &str) -> Vec<String> {
    let Ok(m) = super::manifest::Manifest::read(b, &layout.version(id)) else {
        return vec!["ratatoskr".to_string()];
    };
    let mut names: Vec<String> = m
        .sha256
        .keys()
        .filter_map(|p| {
            let rest = p.strip_prefix("bin").ok()?;
            let mut parts = rest.components();
            let name = parts.next()?.as_os_str().to_str()?.to_string();
            parts.next().is_none().then_some(name)
        })
        .collect();
    if !names.iter().any(|n| n == "ratatoskr") {
        names.push("ratatoskr".to_string());
    }
    names.sort();
    names
}

/// `previous` made current again, and the version that was current now `previous` (so another `--back` returns).
pub fn swap_back(b: &saman::Blocking, layout: &Layout) -> villa::Result<()> {
    let Some(back) = layout.previous_id(b) else {
        return Err(villa::Error::invalid("there is no previous version"));
    };
    swap(b, layout, &back)
}
