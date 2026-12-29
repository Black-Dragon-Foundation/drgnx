//! `<data>/last-update.toml`: how the last `update` ended, so that the editor can tell the user about an update that was
//! rolled back. `update` is its one writer (the editor only reads it); the file is made whole through a rename.

use std::path::{Path, PathBuf};

use super::{Step, UpdateEnd};

/// The file's name in the data folder.
pub const FILE: &str = "last-update.toml";

/// The file's schema number.
const SCHEMA: i64 = 1;

/// Where the file is, for the data folder DATA.
pub fn path(data: &Path) -> PathBuf {
    data.join(FILE)
}

/// How an update that wanted VERSION (a commit; none when it was not named) ended, as the file's text.
pub fn text(version: Option<&str>, end: &UpdateEnd) -> String {
    let mut doc = toml_edit::DocumentMut::new();
    doc["schema"] = toml_edit::value(SCHEMA);
    if let Some(v) = version {
        doc["version"] = toml_edit::value(v);
    }
    match end {
        UpdateEnd::Done { warnings } => {
            doc["result"] = toml_edit::value("done");
            doc["warnings"] = toml_edit::value(i64::from(*warnings));
        }
        UpdateEnd::Refused { at, why, .. } => {
            doc["result"] = toml_edit::value("refused");
            doc["step"] = toml_edit::value(step_name(*at));
            doc["why"] = toml_edit::value(why.as_str());
        }
        UpdateEnd::RolledBack { why } => {
            doc["result"] = toml_edit::value("rolled-back");
            doc["step"] = toml_edit::value(step_name(Step::RollBack));
            doc["why"] = toml_edit::value(why.as_str());
        }
    }
    doc.to_string()
}

/// The version whose update ended with it current and not checked ([`UpdateEnd::Refused`] at the roll back), as the user or
/// its manifest named it (empty: not named). None: the last update did not end so.
pub fn not_passed(b: &saman::Blocking, data: &Path) -> Option<String> {
    let doc: toml_edit::DocumentMut = eitri::fs::read_to_string(b, path(data))
        .ok()?
        .parse()
        .ok()?;
    let word = |key: &str| doc.get(key).and_then(|v| v.as_str()).unwrap_or_default();
    (word("result") == "refused" && word("step") == step_name(Step::RollBack))
        .then(|| word("version").to_owned())
}

/// The step as the file names it: lower case, one word.
fn step_name(s: Step) -> String {
    format!("{s:?}").to_lowercase()
}

/// The end of an update written to DATA's file. The caller says it and goes on when this fails: an update that worked is
/// not undone by a file that could not be written.
pub fn write(
    b: &saman::Blocking,
    data: &Path,
    version: Option<&str>,
    end: &UpdateEnd,
) -> villa::Result<()> {
    eitri::fs::create_dir_all(b, data)
        .map_err(|e| villa::Error::io(format!("{}: {e}", data.display())))?;
    let file = path(data);
    eitri::fs::write_atomic(b, &file, &text(version, end))
        .map_err(|e| villa::Error::io(format!("{}: {e}", file.display())))
}
