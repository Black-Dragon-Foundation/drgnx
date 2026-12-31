//! The one holder of the closed processes that colour a file whose parser is not ours (`colours/*`). One for each open
//! file of each connection, at most [`WORKERS_MOST`] in the hub: one more ends the one that was asked longest ago. The
//! hub keeps no text: what a process had is sent again by the editor. They are not counted in the index's limit, and no
//! question of one file waits for another.

use crate::front::Front;
use hrafn::chunk::worker::WorkerSpec;
use hrafn::chunk::worker::colours::{Colours, Edit};
use runstav::methods::colours::{
    ColourRow, ColoursClose, ColoursOpen, ColoursOpened, ColoursRows, ColoursRowsAnswer,
};
use runstav::methods::{Empty, Params};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// The processes there are at once.
const WORKERS_MOST: usize = 4;
/// The failures of one file after which it has no colours until it is opened again.
const FAILS_MOST: u32 = 2;
/// About the most bytes of rows in one answer: what does not fit is asked for again.
const ANSWER_MOST: usize = 700 << 10;

const FAILED: &str = "Colours stopped: the parser failed two times.";
const NO_COLOURS: &str = "This extension brings no colours that drgnx can use.";
const NO_SANDBOX: &str = "This computer has no closed process for it: plain text.";

/// What a start of a process gave.
pub(crate) enum Made {
    Worker(Box<Colours>),
    /// There are no colours for this, in words: not a failure of a process.
    Off(String),
    Failed,
}

/// Starts the process of a language at a hash of its extension.
pub(crate) type Make<'a> = dyn Fn(&saman::Blocking, &str, &str) -> Made + 'a;

/// What the holder knows of one file.
#[derive(Default)]
struct File {
    language: String,
    hash: String,
    /// The version of the text that the process has.
    version: u64,
    worker: Option<Box<Colours>>,
    /// A part was taken and the last one was not.
    coming: bool,
    fails: u32,
    off: Option<String>,
}

impl File {
    /// The process failed: the next open starts one more, the second failure is the last.
    fn failed(&mut self) {
        self.worker = None;
        self.coming = false;
        self.fails += 1;
        if self.fails >= FAILS_MOST {
            self.off = Some(FAILED.to_owned());
        }
    }
}

#[derive(Default)]
struct Slot {
    /// One question of the file at a time: its holder takes [`Slot::file`] out, waits for the process, and puts it back.
    turn: saman::Serial,
    file: Mutex<File>,
    /// The language of its last open: known also while the file is out at work.
    language: Mutex<String>,
    /// The number of its last question.
    used: AtomicU64,
    /// It has a process.
    has: AtomicBool,
    /// Its process is to end after the question that runs now.
    evict: AtomicBool,
}

impl Slot {
    /// Ends the process of FILE when another file asked for its place.
    fn settle(&self, file: &mut File) {
        if self.evict.swap(false, Ordering::SeqCst) {
            file.worker = None;
        }
        self.has.store(file.worker.is_some(), Ordering::SeqCst);
    }
}

#[derive(Default)]
pub(crate) struct Holder {
    /// By (connection, the editor's number of the file).
    slots: Mutex<BTreeMap<(u64, u64), Arc<Slot>>>,
    asked: AtomicU64,
    launch: OnceLock<Arc<dyn hrafn::chunk::worker::Launch>>,
}

impl Holder {
    /// Makes room for the process of SLOT.
    fn room(&self, slot: &Arc<Slot>) {
        let slots = saman::lock(&self.slots);
        let mut others: Vec<&Arc<Slot>> = slots
            .values()
            .filter(|s| !Arc::ptr_eq(s, slot) && s.has.load(Ordering::SeqCst))
            .collect();
        others.sort_by_key(|s| s.used.load(Ordering::SeqCst));
        let over = (others.len() + 1).saturating_sub(WORKERS_MOST);
        for old in others.into_iter().take(over) {
            old.has.store(false, Ordering::SeqCst);
            old.evict.store(true, Ordering::SeqCst);
            // one that is at work now ends its process itself, after its answer: nothing waits for it
            if let Some(_turn) = old.turn.try_enter() {
                old.settle(&mut saman::lock(&old.file));
            }
        }
    }

    fn used(&self, slot: &Slot) {
        let number = self.asked.fetch_add(1, Ordering::SeqCst) + 1;
        slot.used.store(number, Ordering::SeqCst);
    }

    pub(crate) fn open(
        &self,
        b: &saman::Blocking,
        make: &Make<'_>,
        conn: u64,
        p: &ColoursOpen,
    ) -> ColoursOpened {
        let slot = saman::lock(&self.slots)
            .entry((conn, p.file))
            .or_default()
            .clone();
        saman::lock(&slot.language).clone_from(&p.language);
        let _turn = slot.turn.enter(b);
        let mut file = std::mem::take(&mut *saman::lock(&slot.file));
        if file.language != p.language || file.hash != p.hash {
            file = File {
                language: p.language.clone(),
                hash: p.hash.clone(),
                ..File::default()
            };
        }
        self.used(&slot);
        let said = self.take(b, make, &slot, &mut file, p);
        slot.settle(&mut file);
        *saman::lock(&slot.file) = file;
        said
    }

    fn take(
        &self,
        b: &saman::Blocking,
        make: &Make<'_>,
        slot: &Arc<Slot>,
        file: &mut File,
        p: &ColoursOpen,
    ) -> ColoursOpened {
        // why the file is off, else that the text is to be sent again
        let not_taken = |file: &File| ColoursOpened {
            off: file.off.clone(),
            text_again: file.off.is_none(),
        };
        if file.off.is_some() {
            return not_taken(file);
        }
        if file.worker.is_none() {
            // the process ended between two parts: the parts before this one are gone with it
            if std::mem::take(&mut file.coming) {
                return not_taken(file);
            }
            self.room(slot);
            slot.has.store(true, Ordering::SeqCst);
            match make(b, &file.language, &file.hash) {
                Made::Worker(worker) => file.worker = Some(worker),
                Made::Off(why) => file.off = Some(why),
                Made::Failed => file.failed(),
            }
        }
        let Some(worker) = file.worker.as_mut() else {
            return not_taken(file);
        };
        if let Err(e) = worker.text(b, &p.part, p.last) {
            tracing::info!("colours: {}: {}", file.language, e.message());
            file.failed();
            return not_taken(file);
        }
        file.coming = !p.last;
        if p.last {
            file.version = p.version;
        }
        ColoursOpened::default()
    }

    pub(crate) fn rows(&self, b: &saman::Blocking, conn: u64, p: ColoursRows) -> ColoursRowsAnswer {
        let version = p.version;
        // why the file is off, else that the text is to be sent again
        let none = |off: Option<String>| ColoursRowsAnswer {
            version,
            rows: Vec::new(),
            text_again: off.is_none(),
            off,
        };
        let Some(slot) = saman::lock(&self.slots).get(&(conn, p.file)).cloned() else {
            return none(None);
        };
        let _turn = slot.turn.enter(b);
        let mut file = std::mem::take(&mut *saman::lock(&slot.file));
        self.used(&slot);
        // a text out of step, or one that is not whole, is no text to edit
        if file.version != p.before || file.coming {
            file.worker = None;
            file.coming = false;
        }
        let Some(worker) = file.worker.as_mut() else {
            slot.settle(&mut file);
            let off = file.off.clone();
            *saman::lock(&slot.file) = file;
            return none(off);
        };
        let edits = p
            .edits
            .into_iter()
            .map(|e| Edit {
                at: usize::try_from(e.at).unwrap_or(usize::MAX),
                del: usize::try_from(e.del).unwrap_or(usize::MAX),
                ins: e.ins,
            })
            .collect();
        let want: Vec<_> = p.want.iter().map(|[a, z]| *a..*z).collect();
        let answer = match worker.rows(b, edits, &want) {
            Ok(rows) => {
                file.version = version;
                let mut size = 0;
                let rows = rows
                    .into_iter()
                    .map(|r| ColourRow {
                        row: r.row,
                        spans: r
                            .spans
                            .into_iter()
                            .map(|(start, len, colour)| [start, len, u32::from(colour)])
                            .collect(),
                    })
                    .take_while(|r| {
                        // the first row always goes
                        let first = size == 0;
                        size += 32 + r.spans.len() * 24;
                        first || size <= ANSWER_MOST
                    })
                    .collect();
                ColoursRowsAnswer {
                    version,
                    rows,
                    ..ColoursRowsAnswer::default()
                }
            }
            Err(e) => {
                tracing::info!("colours: {}: {}", file.language, e.message());
                file.failed();
                none(file.off.clone())
            }
        };
        slot.settle(&mut file);
        *saman::lock(&slot.file) = file;
        answer
    }

    /// Ends the process of one file.
    pub(crate) fn close(&self, conn: u64, file: u64) {
        let slot = saman::lock(&self.slots).remove(&(conn, file));
        drop(slot);
    }

    /// The extension of LANGUAGE goes: the processes of its files have ended when this returns, also one that is at work
    /// now (its question is waited for).
    pub(crate) fn forget(&self, b: &saman::Blocking, language: &str) {
        let of: Vec<Arc<Slot>> = {
            let mut slots = saman::lock(&self.slots);
            let keys: Vec<(u64, u64)> = slots
                .iter()
                .filter(|(_, s)| *saman::lock(&s.language) == language)
                .map(|(k, _)| *k)
                .collect();
            keys.iter().filter_map(|k| slots.remove(k)).collect()
        };
        for slot in of {
            let _turn = slot.turn.enter(b);
            let worker = saman::lock(&slot.file).worker.take();
            drop(worker);
        }
    }

    /// The connection CONN ended: its files, to be dropped where a process may be waited for.
    pub(crate) fn gone(&self, conn: u64) -> impl Send + 'static {
        let mut slots = saman::lock(&self.slots);
        let of: Vec<(u64, u64)> = slots
            .range((conn, 0)..=(conn, u64::MAX))
            .map(|(k, _)| *k)
            .collect();
        of.iter()
            .filter_map(|k| slots.remove(k))
            .collect::<Vec<Arc<Slot>>>()
    }
}

/// The `colours/*` methods of the connection CONN.
pub(crate) async fn serve(f: &Front, conn: u64, p: Params) -> crate::language_servers::Asked {
    let holder = f.colours.clone();
    let packs = f.packs.clone();
    let done: Result<Value, Error> = match p {
        Params::ColoursOpen(p) => {
            on_blocking(move |b| {
                let Some(env) = packs.env() else {
                    return Err(Error::new(ErrorCode::Internal, "the hub is starting"));
                };
                let launch = holder
                    .launch
                    .get_or_init(|| crate::parse_worker::launcher(b, env))
                    .clone();
                let shelf = packs.shelf();
                let make = |b: &saman::Blocking, language: &str, hash: &str| {
                    let (spec, query): (WorkerSpec, String) =
                        match shelf.colour_source(b, language, hash) {
                            Ok(source) => source,
                            Err(why) => return Made::Off(why),
                        };
                    let started = Colours::start(b, launch.as_ref(), &spec, query);
                    shelf.colour_started(language, hash, started.is_ok());
                    match started {
                        Ok(Some(worker)) => Made::Worker(Box::new(worker)),
                        Ok(None) => Made::Off(NO_COLOURS.to_owned()),
                        Err(e) => {
                            tracing::warn!(
                                "colours: {language}: the process did not start: {}",
                                e.message()
                            );
                            if e.message().contains("sandbox") {
                                Made::Off(NO_SANDBOX.to_owned())
                            } else {
                                Made::Failed
                            }
                        }
                    }
                };
                Ok(json!(holder.open(b, &make, conn, &p)))
            })
            .await
        }
        Params::ColoursRows(p) => on_blocking(move |b| Ok(json!(holder.rows(b, conn, p)))).await,
        Params::ColoursClose(ColoursClose { file }) => {
            on_blocking(move |_| {
                holder.close(conn, file);
                Ok(json!(Empty {}))
            })
            .await
        }
        p => return Err(Box::new(p)),
    };
    Ok(done)
}

async fn on_blocking(
    act: impl FnOnce(&saman::Blocking) -> Result<Value, Error> + Send + 'static,
) -> Result<Value, Error> {
    crate::clock::blocking(act)
        .await
        .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?
}

#[cfg(test)]
mod tests;
