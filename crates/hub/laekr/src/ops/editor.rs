//! What changed a file of a checkout besides the agent's step: the saves of the editor, out of its journals, and the
//! writes of the hub.  A change that one of them can have made is never the step's alone.
//!
//! A door of the hub or of the editor that changes a file of a checkout names it here: with its new bytes
//! ([`super::Ops::hub_wrote`]), or, when it cannot say which files it wrote, with [`super::Slot::writing`] around the
//! write.  The editor has no operation on the file tree yet: one that is added must do the same.
//!
//! test-pattern: integration (through the review, `review/tests.rs`)

use runstav::methods::review::ReviewWriter;
use skra::Journal;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The most writes of the hub that are held; the oldest go first.
const WRITES: usize = 4000;

/// For each path, its saves: when, and the hash of what each wrote.
pub(super) type Saves = BTreeMap<String, Vec<(u64, [u8; 32])>>;

/// The writes of the hub since it started.  It is held in memory: a step that was open when the hub ended is not
/// recorded ([`super::Ops::after_a_stop`]), so no step is older than the log.
#[derive(Default)]
pub struct HubWrites(std::sync::Mutex<Held>);

#[derive(Default)]
struct Held {
    list: VecDeque<HubWrite>,
    /// A file or a folder that was written, with no word of which bytes, and when the write ended.
    marks: VecDeque<(PathBuf, f64)>,
    /// The writes that go on now.
    open: BTreeMap<u64, PathBuf>,
    next: u64,
    /// The newest entry that the limit removed: a step that began before it is not covered.
    dropped: f64,
}

/// A write of a file or of files below a folder that goes on until this is dropped.
pub struct Writing {
    writes: Arc<HubWrites>,
    id: u64,
}

impl Drop for Writing {
    fn drop(&mut self) {
        let at = crate::clock::wall_secs();
        let mut held = saman::lock(&self.writes.0);
        let Some(path) = held.open.remove(&self.id) else {
            return;
        };
        if held.marks.len() >= WRITES
            && let Some((_, old)) = held.marks.pop_front()
        {
            held.dropped = held.dropped.max(old);
        }
        held.marks.push_back((path, at));
    }
}

#[derive(Clone, Debug)]
pub(super) struct HubWrite {
    pub checkout: PathBuf,
    pub path: String,
    pub at: f64,
    pub writer: ReviewWriter,
    pub hash: Option<[u8; 32]>,
}

impl HubWrites {
    pub(super) fn push(&self, write: HubWrite) {
        let mut held = saman::lock(&self.0);
        if held.list.len() >= WRITES
            && let Some(old) = held.list.pop_front()
        {
            held.dropped = held.dropped.max(old.at);
        }
        held.list.push_back(write);
    }

    pub fn writing(self: &Arc<Self>, path: &Path) -> Writing {
        let mut held = saman::lock(&self.0);
        held.next += 1;
        let id = held.next;
        held.open.insert(id, path.to_path_buf());
        Writing {
            writes: self.clone(),
            id,
        }
    }

    /// Whether something that the log cannot name can have written FILE since SINCE.
    pub fn unsure(&self, file: &Path, since: f64) -> bool {
        let held = saman::lock(&self.0);
        held.dropped >= since && held.dropped > 0.0
            || held.open.values().any(|p| file.starts_with(p))
            || held
                .marks
                .iter()
                .any(|(p, at)| *at >= since && file.starts_with(p))
    }

    /// The writes in CHECKOUT since SINCE, but those of the session SID.
    pub(super) fn since(&self, checkout: &Path, since: f64, sid: &str) -> Vec<HubWrite> {
        saman::lock(&self.0)
            .list
            .iter()
            .filter(|w| w.checkout == checkout && w.at >= since)
            .filter(|w| !matches!(&w.writer, ReviewWriter::Agent { session, .. } if session == sid))
            .cloned()
            .collect()
    }
}

/// The documents of the journals in JOURNALS whose file is one of WANTED under CHECKOUT, each with the file's path there.
fn documents(
    b: &saman::Blocking,
    journals: &Path,
    checkout: &Path,
    wanted: &BTreeSet<String>,
) -> villa::Result<Vec<(skra::DocId, String)>> {
    let mut out = Vec::new();
    for doc in Journal::documents(b, journals)? {
        let Some(file) = Journal::file_of(b, journals, doc) else {
            continue;
        };
        if let Ok(below) = file.strip_prefix(checkout) {
            let below = below.to_string_lossy().into_owned();
            if wanted.contains(&below) {
                out.push((doc, below));
            }
        }
    }
    Ok(out)
}

/// The saves of each of WANTED: when, and the hash of what it wrote.
pub(super) fn saves(
    b: &saman::Blocking,
    journals: &Path,
    checkout: &Path,
    wanted: &BTreeSet<String>,
) -> villa::Result<Saves> {
    let mut out = Saves::new();
    for (doc, path) in documents(b, journals, checkout, wanted)? {
        out.entry(path)
            .or_default()
            .extend(Journal::saves(b, journals, doc)?);
    }
    Ok(out)
}

/// Which of WANTED have text in a window that is not saved.  A journal that cannot say it counts as one that has.
pub(super) fn unsaved(
    b: &saman::Blocking,
    journals: &Path,
    checkout: &Path,
    wanted: &BTreeSet<String>,
) -> villa::Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for (doc, path) in documents(b, journals, checkout, wanted)? {
        let is = match Journal::read_unsaved(b, journals, doc, &|_| Ok(false)) {
            Ok(read) if !read.is_some() => false,
            Ok(read) => match read.draft() {
                Ok(Some(draft)) => draft.file != Some(skra::content_hash(&draft.text)),
                _ => true,
            },
            Err(_) => true,
        };
        if is {
            out.insert(path);
        }
    }
    Ok(out)
}
