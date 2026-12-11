//! The writing styles (`ai.writing-style`, docs/guide/writing-style.md): text the hub gives to every agent session and
//! to the chat role, so that the agent writes its prose in one style.
//!
//! A style is a Markdown file with a front matter (`name` and `description`) and then the instruction text.  The hub
//! ships its styles ([`BUILTIN`]); a user adds a style as `<config>/styles/<name>.md`, and a user file with the name of a
//! shipped style replaces it.  The text is bounded ([`MAX_BYTES`]) and holds no `{{` (DeepSeek Harness reads `{{name}}` in
//! a persona suffix as a variable and stops its boot on an unknown one).

use std::path::{Path, PathBuf};

/// The most bytes of a style's text: Antigravity CLI cuts a rule file at 24,000 bytes.
pub const MAX_BYTES: usize = 16 * 1024;

/// The longest name of a style.
const NAME_MAX: usize = 40;

/// The styles the hub ships, `(name, file)`.
pub const BUILTIN: &[(&str, &str)] = &[(
    "ste100",
    include_str!("../../../../settings/styles/ste100.md"),
)];

/// One style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Style {
    pub name: String,
    pub description: String,
    /// The instruction text the agent gets.
    pub text: String,
}

/// Whether NAME is a style name: 1 to 40 characters, lower case ASCII letters, digits and `-`, not starting with `-`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The style that FILE (the text of the file called NAME) holds.  The front matter must name NAME, and the text must
/// be present, at most [`MAX_BYTES`], and hold no `{{`.
pub fn parse(name: &str, file: &str) -> villa::Result<Style> {
    let bad = |why: &str| villa::Error::invalid(format!("the style {name:?}: {why}"));
    if !valid_name(name) {
        return Err(bad(
            "a name is 1 to 40 characters: lower case letters, digits and -",
        ));
    }
    let rest = file
        .strip_prefix("---\n")
        .ok_or_else(|| bad("the file starts with a front matter (---)"))?;
    let (head, body) = rest
        .split_once("\n---\n")
        .ok_or_else(|| bad("the front matter ends with a line ---"))?;
    let (mut named, mut description) = (None, None);
    for line in head.lines() {
        match line.split_once(':') {
            Some(("name", v)) => named = Some(v.trim()),
            Some(("description", v)) => description = Some(v.trim()),
            _ => {}
        }
    }
    if named != Some(name) {
        return Err(bad("the front matter names another style (name:)"));
    }
    let text = body.trim();
    if text.is_empty() {
        return Err(bad("the text is empty"));
    }
    if text.len() > MAX_BYTES {
        return Err(bad(&format!(
            "the text has {} bytes: at most {MAX_BYTES} (16 KiB)",
            text.len()
        )));
    }
    if text.contains("{{") {
        return Err(bad(
            "the text holds {{: DeepSeek Harness reads it as a variable",
        ));
    }
    Ok(Style {
        name: name.to_string(),
        description: description.unwrap_or_default().to_string(),
        text: text.to_string(),
    })
}

/// The folder of the user's styles: `styles` in the config folder.
pub fn user_dir() -> PathBuf {
    stig::config().join("styles")
}

/// The names of the styles that exist with the user's folder DIR: the shipped ones, then the user's, sorted, each once.
pub fn names_in(b: &saman::Blocking, dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = BUILTIN.iter().map(|(n, _)| (*n).to_string()).collect();
    if let Ok(entries) = eitri::fs::read_dir(b, dir) {
        for entry in entries.flatten() {
            let file = entry.file_name();
            let Some(stem) = file.to_str().and_then(|f| f.strip_suffix(".md")) else {
                continue;
            };
            if valid_name(stem) && !names.iter().any(|n| n == stem) {
                names.push(stem.to_string());
            }
        }
    }
    names.sort();
    names
}

/// The style NAME with the user's folder DIR: the user's file of that name, else the shipped style.  An unknown name is
/// refused with the names that exist.
pub fn resolve_in(b: &saman::Blocking, dir: &Path, name: &str) -> villa::Result<Style> {
    let file = dir.join(format!("{name}.md"));
    if valid_name(name) && eitri::fs::is_file(b, &file) {
        let text = eitri::read_string(b, &file, (MAX_BYTES * 2) as u64)?;
        return parse(name, &text);
    }
    match BUILTIN.iter().find(|(n, _)| *n == name) {
        Some((_, text)) => parse(name, text),
        None => Err(villa::Error::invalid(format!(
            "no writing style {name:?}: the styles are {}",
            names_in(b, dir).join(", ")
        ))),
    }
}

/// [`resolve_in`] with the user's folder of this profile ([`user_dir`]).
pub fn resolve(b: &saman::Blocking, name: &str) -> villa::Result<Style> {
    resolve_in(b, &user_dir(), name)
}

/// The style of the setting value NAME: none for the empty name (no style), else [`resolve_in`].
pub fn of_setting_in(b: &saman::Blocking, dir: &Path, name: &str) -> villa::Result<Option<Style>> {
    if name.is_empty() {
        return Ok(None);
    }
    resolve_in(b, dir, name).map(Some)
}

/// [`of_setting_in`] with [`user_dir`].
pub fn of_setting(b: &saman::Blocking, name: &str) -> villa::Result<Option<Style>> {
    of_setting_in(b, &user_dir(), name)
}
