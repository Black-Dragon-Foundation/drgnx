//! `file.save` (docs/develop/ui.md, "The view block"): the save command. Its `bod` handler returns its action; the
//! documents apply it, because a handler does not see them. The save goes through the document store
//! (docs/develop/documents.md, "The document store"): the UI thread takes the job under the store's lock
//! (`DocStore::save_job`), the work pool writes the file off it (`SaveJob::run`, on a file thread) and lands the
//! receipt under it (`DocStore::saved`, the journal's save point). A refusal (a read-only document, one with no file) is a
//! notice, never an error; a failed write is the state of the document, which the app shows above the text. A save that is
//! asked while one runs is made when that one ends.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use serde_json::Value;
use skjal::{DocState, SaveFailed};
use skra::DocId;
use tafl::{Engine, Obj};
use tidindi::Notices;

use crate::host::Documents;
use crate::view::ViewModel;

/// The action `file.save`'s handler returns.
const SAVE: &str = "save";

bod::command! {
    id: "file.save",
    title: "Save the file",
    doc: "Write the document of the focused view to its file. The file is written on the work pool, so typing goes on while it is written; an edit made meanwhile stays unsaved and comes back after a restart. A save during a save is made when that one ends. A read-only document and a document with no file each show a notice. A write that failed shows above the text.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::File, 2, 1).short("Save").typed_first(),
    handler: |_cx, _args| Ok(Value::String(SAVE.into())),
}

/// How a save ended: the files with a text that it set aside, or why it did not come to its end.
type Ended = Result<Vec<PathBuf>, SaveFailed>;

/// A save on the pool: its task writes the file, lands the receipt in the store, puts its result in `done` (the one place
/// the result is kept) and then calls the wake.
pub(crate) struct Pending {
    doc: DocId,
    pool: Arc<saman::Executor>,
    task: saman::Task<()>,
    done: Arc<Mutex<Option<Ended>>>,
    /// The user asked for a save of the document while this one ran.
    again: bool,
}

/// The notice of a save that did not come to its end: ERR's message. WRITTEN: the new text is in the file all the same.
fn notice(err: &villa::Error, written: bool) -> tidindi::Notice {
    let level = match err.kind() {
        villa::Kind::Refused | villa::Kind::Invalid => tidindi::Level::Warning,
        _ => tidindi::Level::Error,
    };
    let title = if written {
        "The file was written, but the save did not end."
    } else {
        "The file was not saved."
    };
    tidindi::Notice {
        source: "editor".into(),
        level,
        title: title.into(),
        text: err.to_string(),
        ..tidindi::Notice::default()
    }
}

/// Run `file.save` on REGISTRY for view V's document: save it, or post why not on NOTICES.
pub fn run(
    registry: &bod::Registry,
    docs: &mut Documents,
    e: &mut Engine,
    v: Obj<ViewModel>,
    notices: &Notices,
) -> villa::Result<()> {
    let action = registry.run("file.save", Value::Null, &mut bod::Cx::user())?;
    if action.as_str() != Some(SAVE) {
        return Ok(());
    }
    let doc = docs.view_doc(v)?;
    let saving = matches!(docs.text.store.doc_state(doc), Ok(DocState::Saving { .. }));
    match docs.text.saves.iter_mut().find(|p| saving && p.doc == doc) {
        Some(p) => p.again = true,
        None => docs.start_save(e.pool(), doc, notices),
    }
    Ok(())
}

/// The notice of a save that found another text at its path and set it aside: KEPT is the file that has it now. Its path is
/// the last line, and the app has a button that copies it.
pub fn kept_beside(kept: &Path) -> tidindi::Notice {
    let kept = kept.display();
    tidindi::Notice {
        source: "editor".into(),
        level: tidindi::Level::Warning,
        title: "Another text of the file is kept".into(),
        text: format!(
            "The file is saved. A text that came to its place at the same time is kept in:\n{kept}"
        ),
        actions: vec![tidindi::Action {
            id: "notices.copy-path".into(),
            label: "Copy the path".into(),
        }],
        ..tidindi::Notice::default()
    }
}

/// What a finished save has to say, posted on NOTICES. A failure that the state of the document SAYS is no notice: the view
/// of the text shows it. Whether the save came to its end.
fn post(res: Ended, says: bool, notices: &Notices) -> bool {
    match res {
        Ok(kept) => {
            for kept in &kept {
                notices.post(kept_beside(kept));
            }
            true
        }
        Err(failed) => {
            if failed.written || !says {
                notices.post(notice(&failed.error, failed.written));
            }
            false
        }
    }
}

/// How the save of P ended, whose task JOINED: a task that ended with no result (it panicked) says why itself.
fn ended(p: &Pending, joined: villa::Result<()>) -> Ended {
    let done = saman::lock(&p.done).take();
    done.unwrap_or_else(|| joined.map(|()| Vec::new()).map_err(SaveFailed::from))
}

impl Documents {
    /// Document DOC is saved on POOL, or NOTICES says why not.
    fn start_save(&mut self, pool: Arc<saman::Executor>, doc: DocId, notices: &Notices) {
        let store = self.text.store.clone();
        let job = match store.save_job(doc) {
            Ok(job) => job,
            Err(err) => {
                notices.post(notice(&err, false));
                return;
            }
        };
        let done: Arc<Mutex<Option<Ended>>> = Arc::default();
        let (slot, wake) = (done.clone(), self.text.save_wake.clone());
        let task = pool.spawn("mynd-file-save", async move {
            let written = saman::blocking::FS
                .run("mynd-file-save", move |b| job.run(b))
                .await
                .map_err(SaveFailed::from)
                .and_then(|r| r);
            let res: Ended = match written {
                Ok(receipt) => {
                    if let Some(why) = receipt.unkept() {
                        tracing::warn!("the file is saved, and its journal does not say so: {why}");
                    }
                    let kept = receipt.kept().to_vec();
                    let landed = store.saved(doc, receipt);
                    landed.map(|()| kept).map_err(SaveFailed::from)
                }
                // the state ends the save (`Conflicted`, with the kind and the words)
                Err(failed) => match store.save_failed(doc, &failed) {
                    Ok(()) => Err(failed),
                    Err(why) => Err(why.into()),
                },
            };
            // the result is in place before the wake, so a loop that wakes finds it
            *saman::lock(&slot) = Some(res);
            if let Some(wake) = wake {
                wake();
            }
            // a journal that failed is tried again now, for what is typed next
            if store.trouble(doc).is_some() {
                saman::spawn("mynd-journal-again", async move {
                    let kept = saman::blocking::FS
                        .run("mynd-journal-again", move |b| store.keep(b, doc))
                        .await;
                    if let Err(why) = kept.and_then(|r| r) {
                        tracing::warn!("a journal was not tried again: {why}");
                    }
                })
                .detach("the document says itself whether its journal is well");
            }
        });
        self.text.saves.push(Pending {
            doc,
            pool,
            task,
            done,
            again: false,
        });
    }

    /// The save of P ended with RES: what the state of the document does not say is on NOTICES, and a save that was asked
    /// meanwhile is made when there is something to save. Whether the save came to its end.
    fn save_ended(&mut self, p: Pending, res: Ended, notices: &Notices) -> bool {
        let state = self.text.store.doc_state(p.doc);
        let says = matches!(state, Ok(DocState::Conflicted { .. }));
        let written = post(res, says, notices);
        let more = matches!(state, Ok(DocState::Dirty { .. }));
        if written && p.again && more {
            self.start_save(p.pool, p.doc, notices);
        }
        written
    }

    /// How many saves are on the pool, their receipts not landed yet.
    pub fn saves_pending(&self) -> usize {
        self.text.saves.len()
    }

    /// What a finished save calls from the pool, so that the app's loop wakes and lands it.
    pub fn on_save_done(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.text.save_wake = Some(Arc::new(wake));
    }

    /// Take the saves that finished, posting what the state of the document does not say on NOTICES. Never waits (the
    /// app's loop calls it). The document of each of them, and whether it wrote its file.
    pub fn land_saves(&mut self, notices: &Notices) -> Vec<(DocId, bool)> {
        let mut ended = Vec::new();
        for mut p in std::mem::take(&mut self.text.saves) {
            let mut res = saman::lock(&p.done).take();
            if res.is_none()
                && p.task.is_finished()
                && let Poll::Ready(Err(err)) = Future::poll(
                    Pin::new(&mut p.task),
                    &mut Context::from_waker(Waker::noop()),
                )
            {
                // the task ended without a result (it panicked or was cancelled): the join says why
                res = Some(Err(err.into()));
            }
            match res {
                Some(res) => ended.push((p.doc, self.save_ended(p, res, notices))),
                None => self.text.saves.push(p),
            }
        }
        ended
    }

    /// Wait for every save on the pool, posting each failure on NOTICES (tests and tools; never on the UI thread).
    pub fn settle_saves(&mut self, notices: &Notices) {
        while !self.text.saves.is_empty() {
            let mut p = self.text.saves.remove(0);
            let joined = p.pool.block_on(&mut p.task);
            let res = ended(&p, joined);
            self.save_ended(p, res, notices);
        }
    }

    /// [`Documents::settle_saves`] for the end of an editor that has no window any more: it waits at most LIMIT. A save
    /// that has not ended by then stays pending; its text is in the journal.
    pub fn settle_saves_within(&mut self, notices: &Notices, limit: Duration) {
        let from = stund::Instant::now();
        let mut left = Vec::new();
        while !self.text.saves.is_empty() {
            let mut p = self.text.saves.remove(0);
            let rest = limit.saturating_sub(stund::Instant::now().saturating_duration_since(from));
            let joined = p
                .pool
                .block_on(async { stund::timeout(rest, &mut p.task).await });
            let Ok(joined) = joined else {
                left.push(p);
                continue;
            };
            let res = ended(&p, joined);
            self.save_ended(p, res, notices);
        }
        self.text.saves = left;
    }
}
