//! The install's layout and its two links (design §6.1): `versions/<id>/`, `current`, `previous` and the stable
//! `bin/drgnx`. A link is made beside the old one and renamed over it, so a reader finds one version or the other.

use std::path::{Path, PathBuf};

use super::manifest::Manifest;

/// The folders of one install, under the data folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub root: PathBuf,
}

/// The hub's program in a version from before the rename, and in a version of today.
pub const OLD_PROGRAM: &str = "ratatoskr";
pub const PROGRAM: &str = "drgnx";

/// The name of the hub's program in the version that MANIFEST names. A version from before the rename can hold
/// `bin/drgnx` as its editor, so the old program's file decides.
pub fn program_in(manifest: &Manifest) -> &'static str {
    if manifest
        .sha256
        .contains_key(&Path::new("bin").join(OLD_PROGRAM))
    {
        OLD_PROGRAM
    } else {
        PROGRAM
    }
}

/// The name of the hub's program in version ID. A version with no readable manifest is one from before the rename.
pub fn program_of(b: &saman::Blocking, layout: &Layout, id: &str) -> &'static str {
    Manifest::read(b, &layout.version(id)).map_or(OLD_PROGRAM, |m| program_in(&m))
}

pub use runstav::install::version_id;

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

    /// The path of the program of a version of today.
    pub fn stable(&self) -> PathBuf {
        self.root.join("bin").join(PROGRAM)
    }

    /// The path that the user, the supervisor and the editor run: the stable path of the program of the version that
    /// `current` names.
    pub fn stable_of(&self, b: &saman::Blocking) -> PathBuf {
        let name = self
            .current_id(b)
            .map_or(PROGRAM, |id| program_of(b, self, &id));
        self.root.join("bin").join(name)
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
            "no version {id} under {}. When {install} names it, put that folder back from a backup; with none, move \
             {install} to another place and run the command again: it says how to choose the folder of each store",
            layout.versions().display(),
            install = runstav::install::path(&layout.root).display()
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
    drop_links(b, layout, id)
}

/// The stable paths of commands that version ID does not ship taken out: a link through `current`, as [`swap`] makes
/// it, is one of ours.
fn drop_links(b: &saman::Blocking, layout: &Layout, id: &str) -> villa::Result<()> {
    let commands = commands_of(b, layout, id);
    let bin = layout.root.join("bin");
    let entries = eitri::fs::read_dir(b, &bin)
        .map_err(|e| villa::Error::io(format!("{}: {e}", bin.display())))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let ours = Path::new("../current/bin").join(&name);
        if !commands.contains(&name)
            && eitri::fs::read_link(b, entry.path()).is_ok_and(|to| to == ours)
        {
            eitri::fs::remove_file(b, entry.path())
                .map_err(|e| villa::Error::io(format!("{}: {e}", entry.path().display())))?;
        }
    }
    Ok(())
}

/// The commands version ID ships: the files its manifest lists directly under `bin/`, and the hub's program. A
/// version with no readable manifest ships the program of before the rename alone.
pub fn commands_of(b: &saman::Blocking, layout: &Layout, id: &str) -> Vec<String> {
    let Ok(m) = Manifest::read(b, &layout.version(id)) else {
        return vec![OLD_PROGRAM.to_string()];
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
    let program = program_in(&m);
    if !names.iter().any(|n| n == program) {
        names.push(program.to_string());
    }
    names.sort();
    names
}

/// `previous` made current again, and the version that was current now `previous`.
pub fn swap_back(b: &saman::Blocking, layout: &Layout) -> villa::Result<()> {
    let Some(back) = layout.previous_id(b) else {
        return Err(villa::Error::invalid("there is no previous version"));
    };
    swap(b, layout, &back)
}
