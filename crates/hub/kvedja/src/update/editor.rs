//! The editor in the install (viewer Task 27): a version folder may hold `bin/drgnx-editor` (the editor, built from the
//! same commit as the hub) and `share/icons/hicolor/<size>/apps/drgnx.png`; the manifest lists them like every other
//! file. The check step runs `drgnx-editor --self-check` after the hub's own check, and a failure rolls the update back
//! as a hub failure does. After a good check, `update` is the one writer of the desktop entry and the icons: they point
//! at `current`. A version with no `bin/drgnx-editor` is a hub-only build: nothing is checked, and the entry and the icons
//! that an update wrote before are taken out ([`remove_entries`]). A machine that lacks a system library of the editor (a
//! server with no desktop) keeps its update: the update says so and goes on.

use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::paths::Env;
use stig::Xdg;

use super::swap::Layout;

/// The editor's file name in a version's `bin/`.
pub const BIN: &str = "drgnx-editor";

/// The desktop entry's file name, in `<XDG data>/applications/`.
pub const DESKTOP: &str = "drgnx.desktop";

/// How long `drgnx-editor --self-check` may take before the check says it failed.
const SELF_CHECK: Duration = Duration::from_secs(15);

/// The editor of the version `current` names.
pub fn bin_of(layout: &Layout) -> PathBuf {
    layout.current().join("bin").join(BIN)
}

/// The exit code of the system's loader when it cannot start a program.
const NOT_LOADED: i32 = 127;

/// The words of the loader (glibc's) for a library that the machine does not have.
const NO_LIBRARY: &str = "error while loading shared libraries";

/// `drgnx-editor --self-check` of the current version: Ok when it exits 0, or when the version has no editor. The error names the
/// line the editor said, so the user sees which part failed. Ok with a line: this machine has not a library that the editor
/// needs, so no build of the editor can start here; that is no fault of the version, and the line is for the user.
pub fn check(b2: &saman::Blocking, layout: &Layout) -> villa::Result<Option<String>> {
    let bin = bin_of(layout);
    if !eitri::fs::is_file(b2, &bin) {
        return Ok(None);
    }
    let out = stofn::proc::Command::new(&bin)
        .args(["--self-check"])
        .deadline(SELF_CHECK)
        .output(b2)
        .map_err(|e| villa::Error::io(format!("the editor did not run: {}: {e}", bin.display())))?;
    if out.status.success() {
        return Ok(None);
    }
    let said = [&out.stderr, &out.stdout]
        .iter()
        .map(|b| String::from_utf8_lossy(b))
        .find_map(|t| t.lines().find(|l| !l.trim().is_empty()).map(str::to_owned))
        .unwrap_or_else(|| format!("it exited with {}", out.status));
    if out.status.code() == Some(NOT_LOADED) && said.contains(NO_LIBRARY) {
        return Ok(Some(said));
    }
    Err(villa::Error::invalid(format!(
        "the editor failed its self-check: {said}"
    )))
}

/// The XDG data folder of ENV: `XDG_DATA_HOME`, else `<home>/.local/share`.
fn data_home(env: &Env) -> Option<PathBuf> {
    match env.xdg(Xdg::Data) {
        Some(d) => Some(PathBuf::from(d)),
        None => env.home().map(|h| Path::new(h).join(".local/share")),
    }
}

/// The desktop entry that starts the version `current` names.
fn desktop_entry(bin: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=drgnx\nComment=The drgnx editor\nExec={} %F\nIcon=drgnx\nTerminal=false\nCategories=Development;TextEditor;\nStartupWMClass=drgnx\n",
        bin.display()
    )
}

/// BYTES at PATH, made only when the file is not so already: whether it wrote.
fn put(b: &saman::Blocking, path: &Path, bytes: &[u8]) -> villa::Result<bool> {
    if eitri::fs::read(b, path).is_ok_and(|have| have == bytes) {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        eitri::fs::create_dir_all(b, dir)
            .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
    }
    eitri::fs::write(b, path, bytes)
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    Ok(true)
}

/// The desktop entry and the icons of the version `current` names, written to the user's XDG data folder: each file
/// only when its content differs (so a second update of the same editor writes nothing). The files written, in order.
/// Nothing for a version with no editor, or an environment with no data folder.
pub fn install_entries(
    b: &saman::Blocking,
    env: &Env,
    layout: &Layout,
) -> villa::Result<Vec<PathBuf>> {
    let bin = bin_of(layout);
    let (true, Some(data)) = (eitri::fs::is_file(b, &bin), data_home(env)) else {
        return Ok(Vec::new());
    };
    let mut written = Vec::new();
    let entry = data.join("applications").join(DESKTOP);
    if put(b, &entry, desktop_entry(&bin).as_bytes())? {
        written.push(entry);
    }
    // eitri follows no link: the icons are read from the folder `current` names
    let version = eitri::fs::canonicalize(b, layout.current())
        .map_err(|e| villa::Error::io(format!("{}: {e}", layout.current().display())))?;
    let sizes = version.join("share").join("icons").join("hicolor");
    let mut names: Vec<_> = eitri::fs::read_dir(b, &sizes)
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    names.sort();
    for size in names {
        let Ok(png) = eitri::fs::read(b, sizes.join(&size).join("apps").join("drgnx.png")) else {
            continue;
        };
        let dest = data
            .join("icons")
            .join("hicolor")
            .join(&size)
            .join("apps")
            .join("drgnx.png");
        if put(b, &dest, &png)? {
            written.push(dest);
        }
    }
    Ok(written)
}

/// The desktop entry and the icons that an update wrote, taken out of the user's XDG data folder when the version `current`
/// names has no editor (`update --back` to a hub-only build): the entry would start a program that is not there. The files
/// removed, in order. Only an entry with the text that the update writes is taken out, and the icons go with it; the entry
/// goes last, so a stop in between leaves it for the next update. Nothing for a version with an editor.
pub fn remove_entries(
    b: &saman::Blocking,
    env: &Env,
    layout: &Layout,
) -> villa::Result<Vec<PathBuf>> {
    let bin = bin_of(layout);
    let (false, Some(data)) = (eitri::fs::is_file(b, &bin), data_home(env)) else {
        return Ok(Vec::new());
    };
    let entry = data.join("applications").join(DESKTOP);
    if !eitri::fs::read(b, &entry).is_ok_and(|have| have == desktop_entry(&bin).as_bytes()) {
        return Ok(Vec::new());
    }
    let mut gone: Vec<PathBuf> = eitri::fs::read_dir(b, data.join("icons").join("hicolor"))
        .map(|d| {
            d.flatten()
                .map(|e| e.path().join("apps").join("drgnx.png"))
                .collect()
        })
        .unwrap_or_default();
    gone.retain(|p| eitri::fs::is_file(b, p));
    gone.sort();
    gone.push(entry);
    for path in &gone {
        eitri::fs::remove_file(b, path)
            .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    }
    Ok(gone)
}
