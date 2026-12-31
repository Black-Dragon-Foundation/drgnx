//! The measure of the shadow repositories of one checkpoints folder, against `agents.checkpoint-cap`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Bytes under DIR (files only).
fn size_of(b: &saman::Blocking, dir: &Path) -> u64 {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return 0;
    };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => size_of(b, &e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// What each folder of the shadow repositories held at the last measure. A folder is listed again only when it changed
/// (a file came or went, which is every write of git: it writes a new file and renames it), so a measure after one edit
/// costs a look at each folder, and not one at each object.
#[derive(Debug, Default)]
pub struct Sizes {
    held: HashMap<PathBuf, Listed>,
    /// The files that were looked at (the tests' measure of the work).
    looked: u64,
}

#[derive(Debug)]
struct Listed {
    changed: std::time::SystemTime,
    /// The bytes of its own files.
    files: u64,
    folders: Vec<PathBuf>,
}

impl Sizes {
    /// The size of REPOS together.
    pub fn of(&mut self, b: &saman::Blocking, repos: &[PathBuf]) -> u64 {
        repos.iter().map(|r| self.folder(b, r)).sum()
    }

    /// How many files the measures so far have looked at.
    pub fn looked(&self) -> u64 {
        self.looked
    }

    fn folder(&mut self, b: &saman::Blocking, dir: &Path) -> u64 {
        let Ok(changed) = eitri::fs::metadata(b, dir).and_then(|m| m.modified()) else {
            self.held.remove(dir);
            return 0;
        };
        let (files, folders) = match self.held.get(dir).filter(|h| h.changed == changed) {
            Some(h) => (h.files, h.folders.clone()),
            None => {
                let (mut files, mut folders) = (0, Vec::new());
                for e in eitri::fs::read_dir(b, dir).into_iter().flatten().flatten() {
                    match e.metadata() {
                        Ok(m) if m.is_dir() => folders.push(e.path()),
                        Ok(m) => {
                            files += m.len();
                            self.looked += 1;
                        }
                        Err(_) => {}
                    }
                }
                let held = Listed {
                    changed,
                    files,
                    folders: folders.clone(),
                };
                self.held.insert(dir.to_path_buf(), held);
                (files, folders)
            }
        };
        files + folders.iter().map(|f| self.folder(b, f)).sum::<u64>()
    }
}

/// The size of REPOS together.
pub fn size(b: &saman::Blocking, repos: &[PathBuf]) -> u64 {
    repos.iter().map(|r| size_of(b, r)).sum()
}
