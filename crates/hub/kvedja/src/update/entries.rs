//! The editor's desktop entry and icons in the user's XDG data folder. `update` is their one writer: [`settle`] makes them
//! fit the version that `current` names (none for a hub-only build).
//!
//! A file that is not ours is never touched, as with the command links ([`super::links`]): it is named. Ours is what the
//! record `<data>/editor-files.json` says: each path that an update wrote, with the sha256 of what it wrote there. The
//! record decides, not today's text, so an entry of an older version is still ours; a file that the user changed is not. It is
//! written before the files, with the sum of the old content beside the new one, so a stop in between loses nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use runstav::paths::Env;
use stig::Xdg;

use super::editor;
use super::manifest::sha256_of;
use super::swap::Layout;

/// The desktop entry's file name, in `<XDG data>/applications/`.
pub const DESKTOP: &str = "drgnx.desktop";

/// The record's file name, in the data folder.
const RECORD: &str = "editor-files.json";

/// The record.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Record {
    /// Each path with the sums of what an update wrote there.
    ours: BTreeMap<PathBuf, BTreeSet<String>>,
    /// The user's own files in the editor's places that an update has named: each is named once, not at every update.
    theirs: BTreeSet<PathBuf>,
}

/// What [`settle`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub written: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    /// The files that are not ours, in places where the editor's belong, and that no update has named yet.
    pub foreign: Vec<PathBuf>,
}

impl Report {
    /// The lines that need the user, each starting `WARNING`.
    pub fn warnings(&self) -> Vec<String> {
        self.foreign
            .iter()
            .map(|p| {
                format!(
                    "WARNING: {} is not drgnx's file; it is not changed. To have drgnx's there, remove it and run the update again",
                    p.display()
                )
            })
            .collect()
    }
}

/// The XDG data folder of ENV: `XDG_DATA_HOME`, else `<home>/.local/share`.
fn data_home(env: &Env) -> Option<PathBuf> {
    match env.xdg(Xdg::Data) {
        Some(d) => Some(PathBuf::from(d)),
        None => env.home().map(|h| Path::new(h).join(".local/share")),
    }
}

/// PATH as the program of an `Exec` line, by the Desktop Entry Specification: `%` doubled; in double quotes when it holds a
/// reserved character, with `"`, `` ` ``, `$` and a backslash escaped by a backslash; and then the escapes of every string
/// value (a backslash doubled again, and the control characters by name).
fn exec_word(path: &str) -> String {
    const RESERVED: &str = " \t\n\r\"'\\><~|&;$*?#()`";
    let quoted = path.contains(|c| RESERVED.contains(c));
    let mut word = String::new();
    for c in path.chars() {
        match c {
            '%' => word.push('%'),
            '"' | '`' | '$' | '\\' => word.push('\\'),
            _ => {}
        }
        word.push(c);
    }
    if quoted {
        word = format!("\"{word}\"");
    }
    word.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
        .replace('\r', "\\r")
}

/// The desktop entry that starts the editor BIN with one file (`%f`: the editor opens one at a time).
fn desktop_entry(bin: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=drgnx\nComment=The drgnx editor\nExec={} %f\nIcon=drgnx\nTerminal=false\nCategories=Development;TextEditor;\nStartupWMClass=drgnx\n",
        exec_word(&bin.to_string_lossy())
    )
}

/// The files that belong in the data folder DATA for the version `current` names; none for a hub-only build.
fn wanted(
    b: &saman::Blocking,
    layout: &Layout,
    data: &Path,
) -> villa::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let bin = editor::bin_of(layout);
    let mut files = BTreeMap::new();
    if !eitri::fs::is_file(b, &bin) {
        return Ok(files);
    }
    files.insert(
        data.join("applications").join(DESKTOP),
        desktop_entry(&bin).into_bytes(),
    );
    // eitri follows no link: the icons are read from the folder `current` names
    let version = eitri::fs::canonicalize(b, layout.current())
        .map_err(|e| villa::Error::io(format!("{}: {e}", layout.current().display())))?;
    let hicolor = Path::new("icons").join("hicolor");
    let sizes = version.join("share").join(&hicolor);
    let names: Vec<_> = eitri::fs::read_dir(b, &sizes)
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    for size in names {
        let icon = Path::new(&size).join("apps").join("drgnx.png");
        if let Ok(png) = eitri::fs::read(b, sizes.join(&icon)) {
            files.insert(data.join(&hicolor).join(icon), png);
        }
    }
    Ok(files)
}

/// What is at a path now.
enum Now {
    Nothing,
    /// A file, with the sum of its content.
    File(String),
    /// Something else, or a file that does not read: never ours.
    Other,
}

fn now_at(b: &saman::Blocking, path: &Path) -> Now {
    match eitri::fs::symlink_metadata(b, path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Now::Nothing,
        Ok(m) if m.is_file() => {
            eitri::fs::read(b, path).map_or(Now::Other, |have| Now::File(sha256_of(&have)))
        }
        _ => Now::Other,
    }
}

/// The desktop entry and the icons made to fit the version that `current` names: the missing and the old ones of ours
/// written, the ones of ours that this version has not taken out, every other file left alone and named. A second call
/// changes nothing. Nothing in an environment with no data folder.
pub fn settle(b: &saman::Blocking, env: &Env, layout: &Layout) -> villa::Result<Report> {
    let mut report = Report::default();
    let Some(data) = data_home(env) else {
        return Ok(report);
    };
    let record = layout.root.join(RECORD);
    // no record, or one that does not read: no file is known as ours, and only one with today's content is taken as it
    let had: Record = eitri::fs::read(b, &record)
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default();
    let files = wanted(b, layout, &data)?;
    let mut next = Record::default();
    for (path, bytes) in &files {
        let mut sums = BTreeSet::from([sha256_of(bytes)]);
        match now_at(b, path) {
            Now::Nothing => report.written.push(path.clone()),
            Now::File(sum) if sums.contains(&sum) => {}
            Now::File(sum) if had.ours.get(path).is_some_and(|ours| ours.contains(&sum)) => {
                sums.insert(sum);
                report.written.push(path.clone());
            }
            _ => {
                if !had.theirs.contains(path) {
                    report.foreign.push(path.clone());
                }
                next.theirs.insert(path.clone());
                continue;
            }
        }
        next.ours.insert(path.clone(), sums);
    }
    for (path, sums) in had
        .ours
        .iter()
        .filter(|(path, _)| !files.contains_key(*path))
    {
        if let Now::File(sum) = now_at(b, path)
            && sums.contains(&sum)
        {
            next.ours.insert(path.clone(), sums.clone());
            report.removed.push(path.clone());
        }
    }
    let failed = |path: &Path, e: &dyn std::fmt::Display| {
        villa::Error::io(format!("{}: {e}", path.display()))
    };
    if next != had {
        let text = serde_json::to_string_pretty(&next).map_err(|e| failed(&record, &e))?;
        eitri::fs::write_atomic(b, &record, &text).map_err(|e| failed(&record, &e))?;
    }
    for path in &report.written {
        if let Some(dir) = path.parent() {
            eitri::fs::create_dir_all(b, dir).map_err(|e| failed(dir, &e))?;
        }
        eitri::replace_file_mode(b, path, &files[path], 0o644).map_err(|e| failed(path, &e))?;
    }
    for path in &report.removed {
        eitri::fs::remove_file(b, path).map_err(|e| failed(path, &e))?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: the quoting of the Desktop Entry Specification ("The Exec key"), then the escapes of a string value
    #[test]
    fn a_path_with_special_characters_is_one_word_of_exec() {
        for (path, word) in [
            ("/data/u/bin/drgnx-editor", "/data/u/bin/drgnx-editor"),
            ("/home/a b/x", r#""/home/a b/x""#),
            ("/home/50%/x", "/home/50%%/x"),
            (r#"/a"b/x"#, r#""/a\\"b/x""#),
            (r"/a\b/x", r#""/a\\\\b/x""#),
            ("/a$b`c/x", r#""/a\\$b\\`c/x""#),
            ("/a\nb/x", r#""/a\nb/x""#),
        ] {
            assert_eq!(exec_word(path), word, "{path}");
        }
        let entry = desktop_entry(Path::new("/a b/x"));
        assert!(entry.contains("\nExec=\"/a b/x\" %f\n"), "{entry}");
    }

    /// An entry that an older version wrote with another text is ours by the record: it is brought up to date, and taken out
    /// for a build with no editor. After a change by the user it is the user's.
    #[test]
    fn an_entry_with_an_older_text_is_still_ours() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let p = |s: &str| d.path().join(s).to_string_lossy().into_owned();
            let env = Env::new(&[(stig::HOME_VAR, &p("home"))], 1000);
            let layout = Layout::new(&d.path().join("data"));
            for (id, file) in [("v1", editor::BIN), ("v2", "drgnx")] {
                let bin = layout.version(id).join("bin");
                eitri::fs::create_dir_all(b, &bin).unwrap();
                eitri::fs::write(b, bin.join(file), "x").unwrap();
            }
            let current = |id: &str| super::super::swap::swap(b, &layout, id).unwrap();
            let entry = data_home(&env).unwrap().join("applications").join(DESKTOP);
            eitri::fs::create_dir_all(b, entry.parent().unwrap()).unwrap();
            // what an update of an older version left
            let older = || {
                let sums = BTreeSet::from([sha256_of(b"an older text")]);
                let record = Record {
                    ours: BTreeMap::from([(entry.clone(), sums)]),
                    ..Record::default()
                };
                let text = serde_json::to_string(&record).unwrap();
                eitri::fs::write(b, layout.root.join(RECORD), text).unwrap();
                eitri::fs::write(b, &entry, "an older text").unwrap();
            };
            let settle = || settle(b, &env, &layout).unwrap();

            current("v1");
            older();
            assert_eq!(settle().written, vec![entry.clone()]);
            assert_eq!(settle(), Report::default());

            current("v2");
            older();
            assert_eq!(settle().removed, vec![entry.clone()]);
            assert!(!eitri::fs::present(b, &entry));

            current("v1");
            older();
            eitri::fs::write(b, &entry, "mine").unwrap();
            assert_eq!(settle().foreign, vec![entry.clone()]);
            assert_eq!(settle(), Report::default(), "it is named once");
            assert_eq!(eitri::fs::read(b, &entry).unwrap(), b"mine");
        })
        .unwrap();
    }
}
