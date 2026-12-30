//! The check of a word that can name a file: its true name is inside the checkout, no link leads out, and it is not
//! private ([`norn::deny::why_private`]). All that the disk does not answer fails.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// The most names that a `*` or a walk of a folder reads before the command asks.
const MOST_NAMES: usize = 5_000;

/// Where a command runs.
pub struct Place<'a> {
    /// The checkout, by its true name.
    pub root: &'a Path,
    /// The folder of the call, by its true name.
    pub folder: &'a Path,
    /// The deny list's reason for a path ([`norn::deny::DenyList::refusal`]).
    pub listed: &'a dyn Fn(&Path) -> Option<String>,
}

/// The true name of FULL; a name that is not there yet keeps its own words. None when the disk does not say, and for a
/// link that leads nowhere.
fn resolve(b: &saman::Blocking, full: &Path) -> Option<PathBuf> {
    match eitri::fs::canonicalize(b, full) {
        Ok(path) => Some(path),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if eitri::fs::symlink_metadata(b, full).is_ok() {
                return None;
            }
            Some(resolve(b, full.parent()?)?.join(full.file_name()?))
        }
        Err(_) => None,
    }
}

/// Whether NAME is one of PATTERN's, a `*` standing for any characters.
fn matches(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == name,
        Some((head, rest)) => name.strip_prefix(head).is_some_and(|tail| {
            (0..=tail.len())
                .filter(|at| tail.is_char_boundary(*at))
                .any(|at| matches(rest, &tail[at..]))
        }),
    }
}

impl Place<'_> {
    fn private(&self, b: &saman::Blocking, path: &Path) -> bool {
        norn::deny::why_private(b, path, (self.listed)(path)).is_some()
    }

    /// The true name of PATH, read from the folder of the call, when it may be named.
    pub fn name(&self, b: &saman::Blocking, path: &str) -> Option<PathBuf> {
        let written = self.folder.join(path);
        let path = resolve(b, &written)?;
        (path.starts_with(self.root) && !self.private(b, &written) && !self.private(b, &path))
            .then_some(path)
    }

    /// The names that PATTERN stands for; none when there are too many, or for `**`, which some shells read as all
    /// folders.
    fn expand(&self, b: &saman::Blocking, pattern: &str) -> Option<Vec<PathBuf>> {
        if pattern.contains("**") {
            return None;
        }
        let mut found = vec![self.folder.to_path_buf()];
        for part in Path::new(pattern).components() {
            let part = part.as_os_str().to_str()?;
            if !part.contains('*') {
                found.iter_mut().for_each(|path| path.push(part));
                continue;
            }
            let mut next = Vec::new();
            for folder in &found {
                let entries = match eitri::fs::read_dir(b, folder) {
                    Ok(entries) => entries,
                    Err(e)
                        if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
                    {
                        continue;
                    }
                    Err(_) => return None,
                };
                for entry in entries {
                    let name = entry.ok()?.file_name();
                    if matches(part, name.to_str()?) {
                        next.push(folder.join(name));
                    }
                    if next.len() > MOST_NAMES {
                        return None;
                    }
                }
            }
            found = next;
        }
        Some(found)
    }

    /// Whether WORD may stand in a command: it, its part after `=` and its part after the first `:` (`HEAD:.env`) each
    /// name something that may be named; with a `*` (GLOB), each name that it stands for.
    pub fn word(&self, b: &saman::Blocking, word: &str, glob: bool) -> bool {
        let after = [word.split_once('='), word.split_once(':')];
        std::iter::once(word)
            .chain(after.into_iter().flatten().map(|(_, rest)| rest))
            .filter(|w| !w.is_empty())
            .all(|w| {
                if !(glob && w.contains('*')) {
                    return self.name(b, w).is_some();
                }
                self.expand(b, w).is_some_and(|names| {
                    names
                        .iter()
                        .all(|n| n.to_str().is_some_and(|n| self.name(b, n).is_some()))
                })
            })
    }

    /// Whether WORD names a file that is there.
    pub fn there(&self, b: &saman::Blocking, word: &str) -> bool {
        eitri::fs::symlink_metadata(b, self.folder.join(word)).is_ok()
    }

    /// Whether WORD is a file of the project: it exists, inside the checkout by its true name, not private, not a file
    /// that starts programs, with only letters, digits, `.`, `_`, `-` and `/`, and no `-` in front.
    pub fn file_of_project(&self, b: &saman::Blocking, word: &str) -> bool {
        !word.starts_with('-')
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-/".contains(c))
            && self.name(b, word).is_some_and(|path| {
                eitri::fs::is_file(b, &path)
                    && path
                        .strip_prefix(self.root)
                        .is_ok_and(|rel| !starts_programs(rel))
            })
    }

    /// PATH from the top of the checkout, when a rule for files may cover its change: a name inside it that is not
    /// private, not of git's or an agent's own folder, and not a file that starts programs.
    pub fn changed(&self, b: &saman::Blocking, path: &str) -> Option<PathBuf> {
        const OWN: [&str; 4] = [".git", ".claude", ".codex", ".gemini"];
        let path = self.name(b, path)?;
        let rel = path.strip_prefix(self.root).ok()?;
        let own = rel
            .components()
            .any(|c| OWN.iter().any(|of| c.as_os_str().eq_ignore_ascii_case(of)));
        (!own && !starts_programs(rel)).then(|| rel.to_path_buf())
    }

    /// Whether the folder DIR holds a private file at any depth (`.git` aside), or is too large to say.
    pub fn holds_private(&self, b: &saman::Blocking, dir: &Path) -> bool {
        let mut folders = vec![dir.to_path_buf()];
        let mut seen = 0;
        while let Some(folder) = folders.pop() {
            let Ok(entries) = eitri::fs::read_dir(b, &folder) else {
                return true;
            };
            for entry in entries {
                seen += 1;
                let Ok(entry) = entry else { return true };
                let Ok(kind) = entry.file_type() else {
                    return true;
                };
                if entry.file_name() == ".git" {
                    continue;
                }
                if seen > MOST_NAMES || (!kind.is_dir() && self.private(b, &entry.path())) {
                    return true;
                }
                if kind.is_dir() {
                    folders.push(entry.path());
                }
            }
        }
        false
    }
}

/// Whether REL (relative to its project) is a file that starts programs: CI and build files, scripts, hooks and the
/// settings that run a command. At each depth, upper and lower case the same. The user runs these later with no
/// sandbox, so no rule for files covers one.
pub fn starts_programs(rel: &Path) -> bool {
    const FOLDERS: [&str; 4] = [".github", ".githooks", ".husky", ".drgnx"];
    const NAMES: [&str; 17] = [
        ".gitlab-ci.yml",
        "dockerfile",
        "makefile",
        "gnumakefile",
        "justfile",
        "build.rs",
        "cargo.toml",
        "rust-toolchain.toml",
        "package.json",
        ".npmrc",
        "conftest.py",
        "pytest.ini",
        "pyproject.toml",
        "setup.py",
        ".envrc",
        "mise.toml",
        ".gitattributes",
    ];
    let names: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    let Some((name, folders)) = names.split_last() else {
        return false;
    };
    let in_folder = |of: &str, file: &str| folders.last().is_some_and(|f| f == of) && name == file;
    names.iter().any(|n| FOLDERS.contains(&n.as_str()))
        || NAMES.contains(&name.as_str())
        || name == ".gitmodules"
        || name.ends_with(".mk")
        || name.ends_with(".sh")
        || in_folder(".cargo", "config.toml")
        || in_folder(".cargo", "config")
        || in_folder(".vscode", "tasks.json")
}
