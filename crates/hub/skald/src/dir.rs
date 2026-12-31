//! A pack folder, checked whole (`ratatoskr packs check`): the manifest, every file it names, `highlights.scm`, and no
//! symlink leaving the folder.

use std::path::{Path, PathBuf};

use crate::check::{Claims, Problem, ProblemKind, Source, check, p};
use crate::highlights;
use crate::manifest::{Manifest, PackError, extension_of, read, read_extension};

/// The manifest's file in a pack folder.
pub const MANIFEST: &str = "pack.toml";
/// The file that names the parts of an extension folder.
pub const EXTENSION: &str = "extension.toml";

/// The language manifest of the folder DIR: of its `extension.toml` and the part it names, or of a lone `pack.toml`.
pub fn manifest_of(b: &saman::Blocking, dir: &Path) -> Result<Manifest, PackError> {
    let unread = |file: &str, e: std::io::Error| PackError {
        path: Some(file.to_owned()),
        message: format!("{file}: {e}"),
    };
    if eitri::fs::symlink_metadata(b, dir.join(EXTENSION)).is_err() {
        let part = eitri::fs::read(b, dir.join(MANIFEST)).map_err(|e| unread(MANIFEST, e))?;
        return read(&part);
    }
    let top = eitri::fs::read(b, dir.join(EXTENSION)).map_err(|e| unread(EXTENSION, e))?;
    let extension = extension_of(&top)?;
    let mut refused = None;
    let agent = extension.parts.agent.and_then(|named| {
        let read = Some(named.as_str())
            .filter(|p| crate::check::safe_rel(p) && inside(b, dir, &dir.join(p)))
            .ok_or_else(|| "extension.toml names no agent part inside its folder".to_owned())
            .and_then(|p| eitri::fs::read(b, dir.join(p)).map_err(|e| format!("{p}: {e}")))
            .and_then(|bytes| {
                crate::agent::read(&extension.id, &bytes).map_err(|e| e.message().to_owned())
            });
        match read {
            Ok(agent) => Some(agent),
            Err(why) => {
                refused = Some(why);
                None
            }
        }
    });
    let named = extension
        .parts
        .language
        .filter(|p| crate::check::safe_rel(p));
    let mut manifest = match named {
        Some(named) => {
            let part = eitri::fs::read(b, dir.join(&named)).map_err(|e| unread(&named, e))?;
            read_extension(&top, &part)?
        }
        // an extension that brings only an agent program has no language to describe
        None if agent.is_some() || refused.is_some() => {
            read_extension(&top, b"schema = 1\nsummary = \"An agent program.\"\n")?
        }
        None => {
            return Err(PackError {
                path: Some("parts.language".into()),
                message: "extension.toml names no language part inside its folder".into(),
            });
        }
    };
    manifest.agent = agent;
    manifest.agent_refused = refused;
    Ok(manifest)
}

#[derive(Debug)]
pub struct Report {
    pub manifest: Option<Manifest>,
    pub problems: Vec<Problem>,
}

/// The files of the tree under DIR (relative, `/`-separated), and the symlinks among them that leave it.
fn walk(b: &saman::Blocking, root: &Path, dir: &Path, problems: &mut Vec<Problem>, depth: usize) {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(meta) = eitri::fs::symlink_metadata(b, &path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            if !inside(b, root, &path) {
                problems.push(p(ProblemKind::Tree, rel, "a symlink leaving the pack"));
            }
        } else if meta.is_dir() && depth < 16 {
            walk(b, root, &path, problems, depth + 1);
        }
    }
}

fn inside(b: &saman::Blocking, root: &Path, file: &Path) -> bool {
    match (
        eitri::fs::canonicalize(b, root),
        eitri::fs::canonicalize(b, file),
    ) {
        (Ok(r), Ok(f)) => f.starts_with(r),
        _ => false,
    }
}

/// Reads REL under DIR for the field AT: a problem when it is missing, or a symlink out of DIR.
fn file(
    b: &saman::Blocking,
    dir: &Path,
    rel: &str,
    at: &str,
    problems: &mut Vec<Problem>,
) -> Option<String> {
    let path: PathBuf = dir.join(rel);
    let Ok(meta) = eitri::fs::symlink_metadata(b, &path) else {
        problems.push(p(
            ProblemKind::Missing,
            at,
            format!("{rel} is not in the pack"),
        ));
        return None;
    };
    if meta.file_type().is_symlink() && !inside(b, dir, &path) {
        problems.push(p(
            ProblemKind::Tree,
            at,
            format!("{rel} is a symlink leaving the pack"),
        ));
        return None;
    }
    if meta.len() > 4 << 20 {
        problems.push(p(ProblemKind::Schema, at, format!("{rel} is over 4 MiB")));
        return None;
    }
    match eitri::read_string(b, &path, 4 << 20) {
        Ok(t) => Some(t),
        Err(e) => {
            problems.push(p(ProblemKind::Missing, at, format!("{rel}: {e}")));
            None
        }
    }
}

pub fn check_dir(b: &saman::Blocking, dir: &Path, source: Source, claims: &Claims) -> Report {
    let mut problems = Vec::new();
    let manifest = match manifest_of(b, dir) {
        Err(e) => {
            let missing = e.path.as_deref().is_some_and(|f| {
                [MANIFEST, EXTENSION].contains(&f)
                    && eitri::fs::symlink_metadata(b, dir.join(f)).is_err()
            });
            problems.push(p(
                if missing {
                    ProblemKind::Missing
                } else {
                    ProblemKind::Schema
                },
                e.path.clone().unwrap_or_else(|| MANIFEST.into()),
                e.message,
            ));
            None
        }
        Ok(m) => Some(m),
    };
    walk(b, dir, dir, &mut problems, 0);
    if let Some(m) = &manifest {
        problems.extend(check(m, source, claims));
        let named = [
            (
                "hrafn.tags",
                m.hrafn.as_ref().and_then(|h| h.tags.as_deref()),
            ),
            (
                "hrafn.chunks",
                m.hrafn.as_ref().and_then(|h| h.chunks.as_deref()),
            ),
            (
                "inline.query",
                m.inline.as_ref().and_then(|i| i.query.as_deref()),
            ),
        ];
        for (at, rel) in named {
            if let Some(rel) = rel
                && !problems.iter().any(|q| q.path == at)
            {
                file(b, dir, rel, at, &mut problems);
            }
        }
        // A folder with no grammar gives a name, endings and an icon only: it has no text that a query can read.
        let generic = !m.grammars.is_empty() && m.mode.as_ref().is_some_and(|m| m.generic);
        let hl = "queries/highlights.scm";
        let present = eitri::fs::symlink_metadata(b, dir.join(hl)).is_ok();
        if present && m.grammars.is_empty() {
            problems.push(p(
                ProblemKind::Highlights,
                hl,
                "the pack pins no grammar, so nothing reads this query",
            ));
        } else if (generic || present)
            && let Some(text) = file(b, dir, hl, hl, &mut problems)
        {
            for why in highlights::check(&text) {
                problems.push(p(ProblemKind::Highlights, hl, why));
            }
        }
    }
    Report { manifest, problems }
}
