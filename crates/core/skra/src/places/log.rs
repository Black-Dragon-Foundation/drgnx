//! The files of the remembered places: `<dir>/NNNNNNNN.places`, each a head, one `Whole` and groups of changes.
//!
//! The highest number whose `Whole` is whole counts. A new file is written beside the old ones as `NNNNNNNN.new`, synced,
//! and named; then the older ones go. So a crash leaves the old file, or both, and never none. A file of a newer format is
//! not read, not written and not removed. The last file of the format before stays until the first normal end, so that an
//! update that goes back finds its places.

use std::fs::{File, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::FORMAT;
use super::record::{Change, Rec, Whole, decode, group, head, head_format, whole};
use crate::frame::{frame, unframe};
use crate::segment::refused;

const ENDING: &str = ".places";
const NEW: &str = ".new";
const DAMAGED: &str = ".damaged";
/// The largest file that is read.
const MOST: u64 = 64 << 20;
/// The groups of a file are this long, and longer than its `Whole`, before a new file is made.
const GROUPS_MOST: u64 = 256 << 10;

/// What a start found.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// No drgnx wrote here, or only a newer one.
    Never,
    Places(Box<Whole>),
    /// There is a file, and nothing of it can be read.
    Damaged,
}

/// One file of the folder.
struct Part {
    no: u64,
    path: PathBuf,
    is: Is,
}

enum Is {
    /// Of this format, or of the one before it.
    Ours {
        format: u64,
    },
    Newer,
    /// Its head cannot be read.
    Bad,
}

/// The log, open for its one writer. It makes no file before the first write.
pub struct PlacesLog {
    dir: PathBuf,
    format: u64,
    /// The file that takes the groups; none before the first write, and after one that failed.
    file: Option<File>,
    /// The highest number that is in the folder.
    last: u64,
    /// The bytes of the head and the `Whole` of `file`, and of the groups behind them.
    whole: u64,
    groups: u64,
    /// The last file of the format before.
    older: Option<PathBuf>,
}

/// What a start reads.
pub struct Read {
    pub log: PlacesLog,
    pub found: Found,
    /// The bytes behind the last whole group, which were not read.
    pub cut: u64,
}

impl PlacesLog {
    /// Read the folder DIR. The caller has its lock.
    pub fn open(b: &saman::Blocking, dir: &Path) -> villa::Result<Read> {
        PlacesLog::open_as(b, dir, FORMAT)
    }

    /// [`PlacesLog::open`], as a program whose own format is FORMAT: for a test of an update, and of the way back.
    pub fn open_as(b: &saman::Blocking, dir: &Path, format: u64) -> villa::Result<Read> {
        eitri::fs::create_dir_all(b, dir)?;
        eitri::fs::set_permissions(b, dir, Permissions::from_mode(0o700))?;
        let mut log = PlacesLog {
            dir: dir.to_path_buf(),
            format,
            file: None,
            last: 0,
            whole: 0,
            groups: 0,
            older: None,
        };
        let mut parts = log.parts(b)?;
        parts.reverse();
        log.last = parts.first().map_or(0, |p| p.no);
        let (mut found, mut cut) = (Found::Never, 0);
        for part in &parts {
            match part.is {
                Is::Newer => continue,
                Is::Bad => {}
                Is::Ours { format: of } => {
                    let bytes = eitri::fs::read_capped(b, &part.path, MOST)?;
                    if let Some((now, left)) = read(&bytes) {
                        if of != format {
                            log.older = Some(part.path.clone());
                        }
                        (found, cut) = (Found::Places(Box::new(now)), left);
                        break;
                    }
                }
            }
            found = Found::Damaged;
        }
        if found == Found::Damaged {
            for part in parts.iter().filter(|p| !matches!(p.is, Is::Newer)) {
                eitri::fs::rename_unsynced(b, &part.path, part.path.with_extension("damaged"))?;
            }
        }
        Ok(Read { log, found, cut })
    }

    /// The files of the folder, by their numbers. What a crash left of a new file goes.
    fn parts(&self, b: &saman::Blocking) -> villa::Result<Vec<Part>> {
        let mut out = Vec::new();
        for entry in eitri::fs::read_dir(b, &self.dir)? {
            let path = entry?.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.ends_with(NEW) {
                eitri::fs::remove_file(b, &path)?;
                continue;
            }
            let Some(no) = name.strip_suffix(ENDING).and_then(|n| n.parse().ok()) else {
                continue;
            };
            let bytes = eitri::fs::read_capped(b, &path, MOST)?;
            let is = match unframe(&bytes).and_then(|(p, _)| head_format(p)) {
                Some(n) if n > self.format => Is::Newer,
                Some(n) if n + 1 >= self.format => Is::Ours { format: n },
                _ => Is::Bad,
            };
            out.push(Part { no, path, is });
        }
        out.sort_by_key(|p| p.no);
        Ok(out)
    }

    /// Write CHANGES as one group; they are in NOW, which is all that is known at this time. SYNC: they are on the disk
    /// when this returns. After an error nothing is written behind what is torn: the next write makes a new file.
    pub fn write(
        &mut self,
        b: &saman::Blocking,
        changes: &[Change],
        now: &Whole,
        sync: bool,
    ) -> villa::Result<()> {
        if self.wants_whole() {
            return self.anew(b, now);
        }
        self.append(b, changes, sync)
    }

    /// Whether the next write must be a new file ([`PlacesLog::anew`]).
    pub fn wants_whole(&self) -> bool {
        self.file.is_none() || (self.groups > GROUPS_MOST && self.groups > self.whole)
    }

    /// [`PlacesLog::write`] behind the groups of the file, which must be there.
    pub fn append(
        &mut self,
        b: &saman::Blocking,
        changes: &[Change],
        sync: bool,
    ) -> villa::Result<()> {
        let Some(mut file) = self.file.take() else {
            return Err(villa::Error::internal("The places have no file."));
        };
        let mut bytes = Vec::new();
        frame(&group(changes), &mut bytes);
        refused(&self.dir)?;
        file.write_all(&bytes)?;
        if sync {
            eitri::sync::data(b, &file)?;
        }
        self.groups += bytes.len() as u64;
        self.file = Some(file);
        Ok(())
    }

    /// Write a new file with NOW, and take the older ones away.
    pub fn anew(&mut self, b: &saman::Blocking, now: &Whole) -> villa::Result<()> {
        self.file = None;
        refused(&self.dir)?;
        let no = self.last + 1;
        let (new, path) = (self.path(no, NEW), self.path(no, ENDING));
        let mut bytes = Vec::new();
        frame(&head(self.format), &mut bytes);
        frame(&whole(now), &mut bytes);
        remove(b, &new)?;
        let mut file = eitri::create_exclusive(b, &new, 0o600)?;
        file.write_all(&bytes)?;
        eitri::sync::data(b, &file)?;
        eitri::fs::rename_unsynced(b, &new, &path)?;
        self.last = no;
        eitri::sync::dir(b, &self.dir)?;
        (self.whole, self.groups) = (bytes.len() as u64, 0);
        self.file = Some(file);
        // only now: the new file has all that they have
        for part in self.parts(b)? {
            let keep = matches!(part.is, Is::Newer) || self.older.as_ref() == Some(&part.path);
            if part.no < no && !keep {
                eitri::fs::remove_file(b, &part.path)?;
            }
        }
        Ok(())
    }

    /// What was remembered before NOW is on the disk no more, also not in a file of the format before, or in a damaged one.
    pub fn forget(&mut self, b: &saman::Blocking, now: &Whole) -> villa::Result<()> {
        self.older = None;
        self.anew(b, now)?;
        for entry in eitri::fs::read_dir(b, &self.dir)? {
            let path = entry?.path();
            if path.to_string_lossy().ends_with(DAMAGED) {
                eitri::fs::remove_file(b, &path)?;
            }
        }
        eitri::sync::dir(b, &self.dir)?;
        Ok(())
    }

    /// This version came to a normal end: the file of the format before is not needed any more.
    pub fn ended(&mut self, b: &saman::Blocking) -> villa::Result<()> {
        match self.older.take() {
            Some(path) => remove(b, &path),
            None => Ok(()),
        }
    }

    fn path(&self, no: u64, ending: &str) -> PathBuf {
        self.dir.join(format!("{no:08}{ending}"))
    }
}

/// The places in the BYTES of a file, up to the first frame that is not whole, and the bytes behind it. None: it has no
/// whole `Whole`.
fn read(bytes: &[u8]) -> Option<(Whole, u64)> {
    let (_, mut at) = unframe(bytes)?;
    let (payload, n) = bytes.get(at..).and_then(unframe)?;
    let Some(Rec::Whole(mut now)) = decode(payload) else {
        return None;
    };
    at += n;
    while let Some((payload, n)) = bytes.get(at..).and_then(unframe) {
        let Some(Rec::Group(changes)) = decode(payload) else {
            break;
        };
        changes.iter().for_each(|c| now.apply(c));
        at += n;
    }
    Some((*now, (bytes.len() - at) as u64))
}

fn remove(b: &saman::Blocking, path: &Path) -> villa::Result<()> {
    match eitri::fs::remove_file(b, path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
