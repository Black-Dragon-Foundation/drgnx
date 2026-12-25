//! The projects' edit histories are the hub's: a runner's applied changes go to it over the link, one version for a
//! patch. A file can be larger than a line, so its bytes go first, in parts, and the record that names them follows.

use crate::link::Link;
use leidangr::exec::ReturnedHistory;
use leidangr::port::{HistoryFile, HistoryHeld, HistoryPart, HistoryRecord, hub};
use leidangr::runners::returned::{Unrecorded, Writes};
use runstav::line::MAX_HUB_LINE;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The bytes of one part: a byte is at most four characters of its line (`255,`), and the line has more than the bytes.
const PART: usize = MAX_HUB_LINE / 5;

pub(super) struct History {
    link: Arc<Link>,
    /// The number of the next record, so the parts of two records that cross the link together stay apart.
    next: AtomicU64,
}

impl History {
    pub(super) fn new(link: Arc<Link>) -> History {
        History {
            link,
            next: AtomicU64::new(0),
        }
    }

    /// A call from a blocking thread. A write has no bound: it ends with the link.
    fn ask(&self, method: &str, params: Value) -> Result<Value, Unrecorded> {
        let gone = || Unrecorded::NoAnswer("the hub does not answer".to_string());
        let asked = self.link.call(method, params, None).map_err(|_| gone())?;
        match asked.blocking_recv() {
            Ok(Ok(answer)) => Ok(answer.result),
            Ok(Err(e)) => Err(Unrecorded::Failed(e.message)),
            Err(_) => Err(gone()),
        }
    }
}

impl ReturnedHistory for History {
    fn record(
        &self,
        _b: &saman::Blocking,
        tree: &Path,
        writes: &Writes,
        session: Option<&str>,
        runner: &str,
        at: f64,
    ) -> Result<(), Unrecorded> {
        let record = self.next.fetch_add(1, Ordering::Relaxed);
        let mut files = Vec::with_capacity(writes.len());
        for (file, (path, bytes)) in (0u32..).zip(writes) {
            for part in bytes.iter().flat_map(|bytes| bytes.chunks(PART)) {
                let part = HistoryPart {
                    record,
                    file,
                    bytes: part.to_vec(),
                };
                self.ask(hub::HISTORY_PART, json!(part))?;
            }
            files.push(HistoryFile {
                path: path.clone(),
                size: bytes.as_ref().map(|bytes| bytes.len() as u64),
            });
        }
        let record = HistoryRecord {
            record,
            tree: tree.to_path_buf(),
            files,
            session: session.map(str::to_string),
            runner: runner.to_string(),
            at,
        };
        self.ask(hub::HISTORY_RECORD, json!(record)).map(drop)
    }

    /// With no answer the patch counts as held: it is kept, and nothing is written.
    fn patch_returned(&self, _b: &saman::Blocking, sid: &str, job: &str) -> bool {
        let asked = HistoryHeld {
            sid: sid.to_string(),
            job: job.to_string(),
        };
        self.ask(hub::HISTORY_HELD, json!(asked))
            .ok()
            .and_then(|held| held.as_bool())
            .unwrap_or(true)
    }
}
