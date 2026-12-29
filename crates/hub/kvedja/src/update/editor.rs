//! The editor in the install (viewer Task 27): a version folder may hold `bin/drgnx-editor` (the editor, built from the
//! same commit as the hub) and `share/icons/hicolor/<size>/apps/drgnx.png`; the manifest lists them like every other
//! file. The check step runs `drgnx-editor --self-check` after the hub's own check. One rule judges a failure: the new
//! editor is at fault when the editor of the version before (`previous`) passes its self-check here, and then the update
//! rolls back as for a hub failure. In every other case (no editor before, or one that does not work either) the machine may
//! lack a library or a font, the user loses no editor, and the hub is good: the update stays, and it and `doctor` say so.
//! The desktop entry and the icons are [`super::entries`]'s. A version with no `bin/drgnx-editor` is a hub-only build.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use stig::Xdg;

use super::swap::Layout;

/// The editor's file name in a version's `bin/`.
pub const BIN: &str = "drgnx-editor";

/// How long `drgnx-editor --self-check` may take in an update.
const SELF_CHECK: Duration = Duration::from_secs(15);

/// The editor of the version `current` names.
pub fn bin_of(layout: &Layout) -> PathBuf {
    layout.current().join("bin").join(BIN)
}

/// What a self-check of an editor says.
#[derive(Debug, PartialEq, Eq)]
enum Works {
    Yes,
    /// It does not, with the line that says why: the editor's own, or the system's loader's.
    No(String),
    /// No answer in time: nothing is known of it.
    Unknown(Duration),
}

impl Works {
    /// The line for the user; none when the editor works.
    fn warning(&self) -> Option<String> {
        match self {
            Works::Yes => None,
            Works::No(why) => Some(format!(
                "WARNING: the editor does not work on this machine: {why}. The hub does not need it. If the line names a library or a font, install it. `drgnx doctor` says this until the editor works."
            )),
            Works::Unknown(limit) => Some(format!(
                "WARNING: it is not known whether the editor works on this machine: its self-check gave no answer in {} s. To see what it says: drgnx-editor --self-check",
                limit.as_secs_f32()
            )),
        }
    }
}

/// `drgnx-editor --self-check` of the editor BIN, for at most LIMIT. It makes the font cache in the editor's cache folder, or
/// in CACHE when that is given.
fn works(b: &saman::Blocking, bin: &Path, limit: Duration, cache: Option<&Path>) -> Works {
    let mut cmd = stofn::proc::Command::new(bin);
    cmd.args(["--self-check"]).deadline(limit);
    if let Some(dir) = cache {
        cmd.env(Xdg::Cache.var(), dir);
    }
    let out = match cmd.output(b) {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => return Works::Unknown(limit),
        Err(e) => return Works::No(format!("it did not run: {e}")),
    };
    if out.status.success() {
        return Works::Yes;
    }
    let said = [&out.stderr, &out.stdout]
        .iter()
        .map(|b| String::from_utf8_lossy(b))
        .find_map(|t| t.lines().find(|l| !l.trim().is_empty()).map(str::to_owned))
        .unwrap_or_else(|| format!("it exited with {}", out.status));
    Works::No(said)
}

/// The self-check of the current version's editor, by the module's rule: Ok when it passes and for a version with no
/// editor, Ok with a warning when the version is not at fault, and an error (roll back) when the editor of the version
/// before works here.
pub fn check(b: &saman::Blocking, layout: &Layout) -> villa::Result<Option<String>> {
    check_within(b, layout, SELF_CHECK)
}

fn check_within(
    b: &saman::Blocking,
    layout: &Layout,
    limit: Duration,
) -> villa::Result<Option<String>> {
    let bin = bin_of(layout);
    if !eitri::fs::is_file(b, &bin) {
        return Ok(None);
    }
    let mut new = works(b, &bin, limit, None);
    if new == Works::Yes {
        return Ok(None);
    }
    let before = layout
        .previous_id(b)
        .map(|id| layout.version(&id).join("bin").join(BIN))
        .filter(|old| eitri::fs::is_file(b, old));
    if before.is_some_and(|old| works(b, &old, limit, None) == Works::Yes) {
        // the first of the two pays for a cold font cache: a new editor that gave no answer is asked once more, now that the
        // old one has made the cache whole
        if matches!(new, Works::Unknown(_)) {
            new = works(b, &bin, limit, None);
        }
        let why = match new {
            Works::Yes => return Ok(None),
            Works::No(why) => why,
            Works::Unknown(limit) => format!("no answer in {} s, twice", limit.as_secs_f32()),
        };
        return Err(villa::Error::invalid(format!(
            "the editor failed its self-check: {why}"
        )));
    }
    Ok(new.warning())
}

/// `doctor`'s `editor`, asked now for at most LIMIT: `{state: "works"|"fails"|"unknown", line?}`, the line for the user; none
/// for a version with no editor. It writes in no folder of the user's: a font cache that the check makes goes into a
/// temporary folder that is removed at the end. A machine that is slow is `unknown`, which is no fault and no warning.
pub fn doctor(b: &saman::Blocking, layout: &Layout, limit: Duration) -> Option<Value> {
    let bin = bin_of(layout);
    if !eitri::fs::is_file(b, &bin) {
        return None;
    }
    let Ok(cache) = tempfile::Builder::new().prefix("drgnx-doctor-").tempdir() else {
        return Some(unknown());
    };
    Some(match works(b, &bin, limit, Some(cache.path())) {
        Works::Yes => json!({"state": "works"}),
        Works::Unknown(_) => unknown(),
        no => json!({"state": "fails", "line": no.warning()}),
    })
}

/// [`doctor`]'s answer when there was none in time.
pub fn unknown() -> Value {
    json!({
        "state": "unknown",
        "line": "editor: its self-check gave no answer in time; to see what it says: drgnx-editor --self-check",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The version ID in LAYOUT, with an editor whose self-check is the shell line DOES.
    fn version(b: &saman::Blocking, layout: &Layout, id: &str, does: &str) {
        let bin = layout.version(id).join("bin");
        eitri::fs::create_dir_all(b, &bin).unwrap();
        let script = format!("#!/bin/sh\n{does}\n");
        eitri::replace_file_mode(b, &bin.join(BIN), script.as_bytes(), 0o755).unwrap();
        super::super::swap::swap(b, layout, id).unwrap();
    }

    /// "No answer" is not "it works": an old editor that says nothing in time does not make the new one guilty, and the
    /// doctor says that it does not know.
    #[test]
    fn an_editor_that_gives_no_answer_is_unknown() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let layout = Layout::new(d.path());
            version(b, &layout, "v1", "exec sleep 600");
            let said = doctor(b, &layout, Duration::from_millis(300)).unwrap();
            assert_eq!(said["state"], "unknown", "{said}");
            assert!(!said.to_string().contains("WARNING"), "{said}");

            version(b, &layout, "v2", "echo no font >&2; exit 1");
            let end = check_within(b, &layout, Duration::from_millis(300));
            assert!(matches!(end, Ok(Some(_))), "{end:?}");
        })
        .unwrap();
    }

    /// The new editor finds a cold font cache and gives no answer; the old one makes the cache. That is no fault of the new.
    #[test]
    fn a_cold_font_cache_is_no_fault_of_the_new_editor() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let layout = Layout::new(&d.path().join("data"));
            let warm = d.path().join("warm");
            version(b, &layout, "v1", &format!("touch {}", warm.display()));
            let cold = format!("[ -e {} ] || exec sleep 600", warm.display());
            version(b, &layout, "v2", &cold);
            let end = check_within(b, &layout, Duration::from_secs(3));
            assert!(matches!(end, Ok(None)), "{end:?}");
        })
        .unwrap();
    }

    /// The doctor reads only: a cache that the editor's check writes is in no folder of the user's, and it is gone after.
    #[test]
    fn the_doctors_question_leaves_no_file() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let layout = Layout::new(&d.path().join("data"));
            let told = d.path().join("told");
            let writes = format!(
                "echo \"$XDG_CACHE_HOME\" > {}; mkdir -p \"$XDG_CACHE_HOME/fontconfig\"",
                told.display()
            );
            version(b, &layout, "v1", &writes);
            let said = doctor(b, &layout, Duration::from_secs(10)).unwrap();
            assert_eq!(said["state"], "works", "{said}");
            let cache = eitri::fs::read_to_string(b, &told).unwrap();
            assert!(cache.contains("drgnx-doctor-"), "{cache}");
            assert!(!eitri::fs::present(b, cache.trim()), "{cache}");
        })
        .unwrap();
    }
}
