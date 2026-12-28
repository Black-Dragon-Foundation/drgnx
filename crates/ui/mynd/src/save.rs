//! `file.save` (docs/develop/ui.md, "The view block"): the save command. Its `bod` handler returns its action; the
//! documents apply it, because a handler does not see them. The save goes through the document store
//! (docs/develop/documents.md, "The document store"): the UI thread takes the job under the store's lock
//! (`DocStore::save_job`), the work pool writes the file off it (`SaveJob::run`, on a file thread) and lands the
//! receipt under it (`DocStore::saved`, the journal's save point). A refusal (a read-only document, one with no file) or
//! a failed write is a notice, never an error.

use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use serde_json::Value;
use tafl::{Engine, Obj};

use crate::host::Documents;
use crate::view::ViewModel;

/// The action `file.save`'s handler returns.
const SAVE: &str = "save";

bod::command! {
    id: "file.save",
    title: "Save the file",
    doc: "Write the document of the focused view to its file. The file is written on the work pool, so typing goes on while it is written; an edit made meanwhile stays unsaved and comes back after a restart. A read-only document, a document with no file and a failed write each show a notice.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(Value::String(SAVE.into())),
}

/// How a save ended: what to tell of a text that it set aside, or why it did not come to its end.
type Ended = Result<Option<String>, skjal::SaveFailed>;

/// A save on the pool: its task writes the file, lands the receipt in the store, puts its result in `done` (the one place
/// the result is kept) and then calls the wake.
pub(crate) struct Pending {
    pool: Arc<saman::Executor>,
    task: saman::Task<()>,
    done: Arc<Mutex<Option<Ended>>>,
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
    notices: &tidindi::Notices,
) -> villa::Result<()> {
    let action = registry.run("file.save", Value::Null, &mut bod::Cx::user())?;
    if action.as_str() != Some(SAVE) {
        return Ok(());
    }
    let doc = docs.view_doc(v)?;
    let store = docs.text.store.clone();
    let job = match store.save_job(doc) {
        Ok(job) => job,
        Err(err) => {
            notices.post(notice(&err, false));
            return Ok(());
        }
    };
    let pool = e.pool();
    let done: Arc<Mutex<Option<Ended>>> = Arc::default();
    let (slot, wake) = (done.clone(), docs.text.save_wake.clone());
    let task = pool.spawn("mynd-file-save", async move {
        let res: Ended = async {
            let written = saman::blocking::FS
                .run("mynd-file-save", move |b| job.run(b))
                .await
                .map_err(skjal::SaveFailed::from)
                .and_then(|r| r);
            match written {
                Ok(receipt) => {
                    let kept = receipt.kept_note();
                    store.saved(doc, receipt)?;
                    Ok(kept)
                }
                Err(failed) => {
                    // the state ends the save (`Conflicted`, with the kind); the failure is the one notice
                    store.save_failed(doc, &failed)?;
                    Err(failed)
                }
            }
        }
        .await;
        // the result is in place before the wake, so a loop that wakes finds it
        *saman::lock(&slot) = Some(res);
        if let Some(wake) = wake {
            wake();
        }
    });
    docs.text.saves.push(Pending { pool, task, done });
    Ok(())
}

/// What a finished save has to say, posted on NOTICES.
fn post(res: Ended, notices: &tidindi::Notices) {
    match res {
        Ok(None) => {}
        Ok(Some(kept)) => {
            notices.post(tidindi::Notice {
                source: "editor".into(),
                level: tidindi::Level::Warning,
                title: "The file was saved, and a text is kept beside it.".into(),
                text: kept,
                ..tidindi::Notice::default()
            });
        }
        Err(failed) => {
            notices.post(notice(&failed.error, failed.written));
        }
    }
}

impl Documents {
    /// How many saves are on the pool, their receipts not landed yet.
    pub fn saves_pending(&self) -> usize {
        self.text.saves.len()
    }

    /// What a finished save calls from the pool, so that the app's loop wakes and lands it at its next frame.
    pub fn on_save_done(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.text.save_wake = Some(Arc::new(wake));
    }

    /// Take the saves that finished, posting each failure on NOTICES. Never waits (the app's loop calls it).
    pub fn land_saves(&mut self, notices: &tidindi::Notices) {
        let mut running = Vec::new();
        for p in std::mem::take(&mut self.text.saves) {
            if let Some(res) = saman::lock(&p.done).take() {
                post(res, notices);
            } else if p.task.is_finished() {
                // the task ended without a result (it panicked or was cancelled): the join says why
                let mut task = pin!(p.task);
                if let Poll::Ready(Err(err)) =
                    task.as_mut().poll(&mut Context::from_waker(Waker::noop()))
                {
                    post(Err(err.into()), notices);
                }
            } else {
                running.push(p);
            }
        }
        self.text.saves = running;
    }

    /// Wait for every save on the pool, posting each failure on NOTICES (tests and tools; never on the UI thread).
    pub fn settle_saves(&mut self, notices: &tidindi::Notices) {
        for p in std::mem::take(&mut self.text.saves) {
            let joined = p.pool.block_on(p.task);
            let joined = joined.map(|()| None).map_err(skjal::SaveFailed::from);
            post(saman::lock(&p.done).take().unwrap_or(joined), notices);
        }
    }
}
