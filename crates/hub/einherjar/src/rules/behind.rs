//! The file behind a command (docs/develop/coordination.md, "Rules of a project"): `make`, `npm`, a script and a
//! program of the project do what a file says, so a rule keeps the hash of that file and asks when it changes. The hash
//! is a notice and not a limit: the program starts after the check, and a file that it calls can change.

use std::io::ErrorKind;
use std::path::Path;

use fylgja::rules::Behind;
use sha2::{Digest, Sha256};

/// The make files, in the order that make takes the first of.
const MAKE_FILES: [&str; 3] = ["GNUmakefile", "makefile", "Makefile"];

/// Programs whose first plain word names the file that they run.
const INTERPRETERS: [&str; 9] = [
    "python", "python3", "node", "bash", "sh", "zsh", "perl", "ruby", "deno",
];

/// The most bytes of a file that is hashed: a larger one gets no rule.
const MOST_BYTES: u64 = 4 << 20;

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The bytes of the file at PATH; the inner none when nothing is there. None: it cannot be followed (it leaves ROOT, it
/// is not a file, it is too large, or the disk does not say).
fn bytes(b: &saman::Blocking, root: &Path, path: &Path) -> Option<Option<Vec<u8>>> {
    let real = match eitri::fs::canonicalize(b, path) {
        Ok(real) => real,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return eitri::fs::symlink_metadata(b, path)
                .is_err()
                .then_some(None);
        }
        Err(_) => return None,
    };
    let meta = eitri::fs::metadata(b, &real).ok()?;
    if !real.starts_with(root) || !meta.is_file() || meta.len() > MOST_BYTES {
        return None;
    }
    eitri::fs::read(b, &real).ok().map(Some)
}

/// The files that are not in NOW as they are in AT_YES: other bytes, new or gone.
pub fn changed(at_yes: &[Behind], now: &[Behind]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for file in at_yes.iter().chain(now) {
        if !(at_yes.contains(file) && now.contains(file)) && !paths.contains(&file.path) {
            paths.push(file.path.clone());
        }
    }
    paths
}

fn named(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Whether the make file TEXT reads another one: its rules are then not all in it.
fn includes(text: &[u8]) -> bool {
    String::from_utf8_lossy(text).lines().any(|line| {
        let word = line.split_whitespace().next();
        matches!(word, Some("include" | "-include" | "sinclude"))
    })
}

/// The files behind the command of WORDS, run in FOLDER of the checkout at ROOT. None: what it runs cannot be followed,
/// so it gets no rule.
pub fn behind(
    b: &saman::Blocking,
    root: &Path,
    folder: &Path,
    words: &[String],
) -> Option<Vec<Behind>> {
    let program = words.first()?.as_str();
    let mut found = Vec::new();
    let mut keep = |path: &Path, bytes: Option<Vec<u8>>| {
        found.push(Behind {
            path: named(root, path),
            hash: bytes.map(|bytes| hash(&bytes)),
        });
    };
    if program == "make" {
        // each of the three: a new one in front of the one that ran takes its place
        for name in MAKE_FILES {
            let path = folder.join(name);
            let text = bytes(b, root, &path)?;
            if text.as_deref().is_some_and(includes) {
                return None;
            }
            keep(&path, text);
        }
    } else if program == "npm" {
        let name = match words.get(1).map(String::as_str) {
            Some("run") => words.get(2)?.as_str(),
            Some("test") => "test",
            _ => return Some(found),
        };
        let package = folder.join("package.json");
        let json: serde_json::Value = serde_json::from_slice(&bytes(b, root, &package)??).ok()?;
        let entries: Vec<Option<&serde_json::Value>> = ["pre", "", "post"]
            .iter()
            .map(|front| {
                let entry = match *front {
                    "" => name.to_owned(),
                    front => format!("{front}{name}"),
                };
                json.get("scripts").and_then(|s| s.get(entry))
            })
            .collect();
        found.push(Behind {
            path: format!("{}#{name}", named(root, &package)),
            hash: Some(hash(serde_json::to_string(&entries).ok()?.as_bytes())),
        });
        // .npmrc can name the shell that runs the entry
        let mut settings = vec![folder.join(".npmrc")];
        if folder != root {
            settings.push(root.join(".npmrc"));
        }
        for path in settings {
            found.push(Behind {
                path: named(root, &path),
                hash: bytes(b, root, &path)?.map(|bytes| hash(&bytes)),
            });
        }
    } else {
        if program.contains('/') {
            let path = folder.join(program);
            let text = bytes(b, root, &path)?;
            keep(&path, text);
        }
        let base = program.rsplit('/').next().unwrap_or(program);
        if INTERPRETERS.contains(&base)
            && let Some(word) = words.iter().skip(1).find(|w| !w.starts_with('-'))
        {
            let path = folder.join(word);
            let text = bytes(b, root, &path)?;
            keep(&path, text);
        }
    }
    Some(found)
}

/// One mark of the files behind the parts of a command: the card shows it, and a yes with another one is refused.
pub fn seen(parts: &[&[Behind]]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(b";");
        for file in *part {
            digest.update(file.path.as_bytes());
            digest.update([0]);
            digest.update(file.hash.as_deref().unwrap_or("-").as_bytes());
            digest.update([0]);
        }
    }
    digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
