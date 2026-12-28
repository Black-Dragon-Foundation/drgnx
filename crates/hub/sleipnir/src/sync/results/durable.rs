//! The sync of the parts of ended builds: their files and the names of them on the disk, then the record. It writes only
//! those parts, never the whole file system, and no job waits for it: a result can be read before.

use std::collections::BTreeSet;
use std::path::Path;

use forseti::results::{Event, Part};

use super::files::{Seen, closed, seen};
use super::{dir_of, lose_part};
use crate::artifact::blobs::flush_all;
use crate::sync::register::{PARTS, Register};

/// What one sync did.
#[derive(Clone, Debug, PartialEq)]
pub struct Synced {
    pub parts: usize,
    pub bytes: u64,
    pub secs: f64,
}

impl std::fmt::Display for Synced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} part(s) on the disk: {} bytes in {:.2} s",
            self.parts, self.bytes, self.secs
        )
    }
}

/// One sync of all the parts under ROOT that owe one now; a part that is closed after its start waits for the next. None: no
/// part owes one. A part whose files are not as its job left them is lost, with each result that has it.
pub fn sync(b: &saman::Blocking, root: &Path) -> villa::Result<Option<Synced>> {
    let mut reg = Register::open(b, root)?;
    let owed: Vec<Part> = reg.results().owed_sync().into_iter().cloned().collect();
    let lap = stund::Lap::start();
    let (mut good, mut bad) = (vec![], vec![]);
    let (mut files, mut dirs, mut bytes) = (vec![], vec![], 0);
    for p in owed {
        let dir = dir_of(root, &p);
        match seen(b, &dir) {
            Seen::Same(l) => {
                files.extend(l.files);
                dirs.extend(l.dirs);
                dirs.push(dir);
                bytes += l.bytes;
                good.push(p);
            }
            Seen::Blind => {}
            Seen::Changed => bad.push(p),
        }
    }
    if good.is_empty() && bad.is_empty() {
        return Ok(None);
    }
    if !good.is_empty() {
        flush_all(b, files)?;
        dirs.push(root.join(PARTS));
        eitri::commit_metadata(b, &dirs)?;
    }
    let done = Synced {
        parts: good.len(),
        bytes,
        secs: lap.secs(),
    };
    reg.results_step(b, |s| {
        for p in &bad {
            lose_part(s, p)?;
        }
        s.event(&Event::Synced { parts: good })
    })?;
    annall::eline!("sleipnir serve: the results of builds: {done}");
    Ok(Some(done))
}

/// The parts of REG that no sync can make durable: the runner could not read all of their files when they were closed.
pub fn blind(b: &saman::Blocking, reg: &Register) -> BTreeSet<Part> {
    let owed = reg.results().owed_sync().into_iter();
    owed.filter(|p| closed(b, &dir_of(reg.root(), p)).is_ok_and(|c| c.stamp.is_none()))
        .cloned()
        .collect()
}
