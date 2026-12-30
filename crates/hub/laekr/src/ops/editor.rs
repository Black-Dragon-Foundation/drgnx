//! What changed a file of a checkout besides the agent's step: the saves of the editor, out of its journals, and the
//! writes of the hub.  A change that one of them can have made is never the step's alone.
//!
//! test-pattern: integration (through the review, `review/tests.rs`)

use runstav::methods::review::ReviewWriter;
use skra::Journal;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The most writes of the hub that are held; the oldest go first.
const WRITES: usize = 4000;

/// For each path, its saves: when, and the hash of what each wrote.
pub(super) type Saves = BTreeMap<String, Vec<(u64, [u8; 32])>>;

/// The writes of the hub since it started: each commit of an overlay.
#[derive(Default)]
pub(super) struct HubWrites(std::sync::Mutex<std::collections::VecDeque<HubWrite>>);

#[derive(Clone, Debug)]
pub(super) struct HubWrite {
    pub checkout: PathBuf,
    pub path: String,
    pub at: f64,
    pub writer: ReviewWriter,
    pub hash: Option<[u8; 32]>,
}

impl HubWrites {
    pub fn push(&self, write: HubWrite) {
        let mut held = saman::lock(&self.0);
        if held.len() >= WRITES {
            held.pop_front();
        }
        held.push_back(write);
    }

    /// The writes in CHECKOUT since SINCE, but those of the session SID.
    pub fn since(&self, checkout: &Path, since: f64, sid: &str) -> Vec<HubWrite> {
        saman::lock(&self.0)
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
