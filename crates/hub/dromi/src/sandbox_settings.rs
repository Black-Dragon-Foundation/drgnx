//! Your settings files and a job's sandbox (unified settings design §13; docs/develop/gleipnir.md, "Your settings
//! files"): [`closed_config_targets`], the true paths of the files drgnx loads as you, for `Context.closed`, and
//! [`settings_pins`], read-only binds over the existing `.drgnx/` (the project's `settings.toml`) of a job's write
//! roots. Nothing calls them for a job yet: phase 6's job spec builder will (`sandbox run --settings-guards`
//! applies both for the escape rows).

use gleipnir::{BackendKind, Bind, Mode};
use std::path::{Component, Path, PathBuf};

/// The files and the folders in your config folder that drgnx reads or loads as you: the user's and the machine's
/// settings, the project-local files (`projects/`), and the workspaces.
pub const CONFIG_FILES: &[&str] = &[
    "settings.toml",
    "machine.toml",
    "projects",
    "config.el",
    "custom.el",
    "described.el",
    "workspaces",
];

/// The folders of [`CONFIG_FILES`] whose entries are closed one by one too (an unfolded stow tree links its files), and
/// how deep the links go: `projects/<id>/settings.toml` is two levels down.
const CONFIG_DIRS: &[(&str, u32)] = &[("projects", 2), ("workspaces", 1)];

/// The targets of the links among the entries of DIR, and, DEPTH levels down, of those in its folders.
fn linked_entries(b: &saman::Blocking, dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in entries.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_symlink() {
            out.extend(followed(b, &e.path(), &mut 0));
        }
        if depth > 1 && (kind.is_dir() || kind.is_symlink()) {
            linked_entries(b, &e.path(), depth - 1, out);
        }
    }
}

/// What [`settings_pins`] pins in each write root, when it exists: the folder's drgnx settings
/// (`.drgnx/settings.toml`).
pub const PINNED: &[&str] = &[".drgnx"];

/// How many links one name may go through (the kernel's `MAXSYMLINKS`); a longer chain is a loop.
const MAX_LINKS: u32 = 40;

/// What the check and the doctor say where pins cannot hold.
pub const REDUCED_CANNOT_PIN: &str = "the reduced tier cannot pin .drgnx/ read-only in a job's write roots (it has \
     no mount namespace): the review gate guards it, so its settings apply only after you review them; its network is narrowed to the relay's ports, not isolated, and the command lines of \
     your other processes are readable (it has no pid namespace)";

/// The true paths of [`CONFIG_FILES`] in `config_dir`, for `Context.closed`: a write root that holds one is refused
/// (`Rule::ExposesUser`) in every tier. Each name is taken as a shell resolves it: `..` first collapsed, then every
/// link followed as the kernel does, a dangling one too (a stow link whose target is not there yet still names the
/// place it would be made); a part that does not exist is kept as written. Each entry of `projects/` and
/// `workspaces/` that is a link adds its target (a per-file stow link). One that cannot be named (not UTF-8, a loop)
/// is left out. Sorted, once each.
pub fn closed_config_targets(b: &saman::Blocking, config_dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = CONFIG_FILES
        .iter()
        .map(|f| config_dir.join(f))
        .filter_map(|p| followed(b, &lexical(&p), &mut 0))
        .collect();
    // Each entry of those folders too: an unfolded stow tree links its files one by one, out of the folder.
    for (dir, depth) in CONFIG_DIRS {
        if let Some(d) = followed(b, &lexical(&config_dir.join(dir)), &mut 0) {
            linked_entries(b, &d, *depth, &mut out);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// `p` with `.` dropped and `..` taken off the name before it, as `expand-file-name` does: nothing is looked up.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// `p` with every link followed as the kernel does (a link's `..` from its true folder), a dangling one too, and the
/// part that does not exist kept as written. `None` for a relative or non-UTF-8 name, or more than [`MAX_LINKS`]
/// links.
fn followed(b: &saman::Blocking, p: &Path, links: &mut u32) -> Option<PathBuf> {
    p.to_str()?;
    if !p.is_absolute() {
        return None;
    }
    let mut out = PathBuf::from("/");
    for c in p.components() {
        match c {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => {
                out.push(name);
                // A link is followed; anything else, there or not, stays as written.
                if let Ok(m) = eitri::fs::symlink_metadata(b, &out)
                    && m.file_type().is_symlink()
                {
                    *links += 1;
                    if *links > MAX_LINKS {
                        return None;
                    }
                    let target = eitri::fs::read_link(b, &out).ok()?;
                    out.pop();
                    out = followed(b, &out.join(target), links)?;
                }
            }
            Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// `Bind { mode: Ro, source: p, dest: p }` for each existing `.dir-locals.el`, `.dir-locals-2.el` and `.drgnx/` in
/// each of `write_roots` (true names, as in a validated spec), so a job can neither change nor replace them; missing
/// ones are not pinned. One that is a link is pinned at its target when that lies in a write root (elsewhere it is
/// not writable); the link itself stays replaceable, as a missing file stays creatable. Each place once.
pub fn settings_pins(b2: &saman::Blocking, write_roots: &[PathBuf]) -> Vec<Bind> {
    let mut out: Vec<Bind> = Vec::new();
    for root in write_roots {
        for name in PINNED {
            let Some(p) = pin_source(b2, &root.join(name), write_roots) else {
                continue;
            };
            if !out.iter().any(|b| b.source == p) {
                out.push(Bind {
                    mode: Mode::Ro,
                    source: p.clone(),
                    dest: p,
                });
            }
        }
    }
    out
}

/// What to pin for `p`: itself, its target when it is a link into one of `roots`, or nothing.
fn pin_source(b: &saman::Blocking, p: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let meta = eitri::fs::symlink_metadata(b, p).ok()?;
    if !meta.file_type().is_symlink() {
        return Some(p.to_path_buf());
    }
    let target = eitri::fs::canonicalize(b, p).ok()?;
    roots
        .iter()
        .any(|r| target.starts_with(r))
        .then_some(target)
}

/// What `sandbox check` and the doctor add for `backend`: [`REDUCED_CANNOT_PIN`] for the reduced tier, else nothing.
pub fn pins_note(backend: BackendKind) -> Option<&'static str> {
    (backend == BackendKind::Reduced).then_some(REDUCED_CANNOT_PIN)
}

#[cfg(test)]
mod tests;
