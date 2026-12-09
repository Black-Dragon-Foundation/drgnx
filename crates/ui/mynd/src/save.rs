//! `file.save` (docs/develop/ui.md, "The view block"): the save command. Its `bod` handler returns its action; the
//! documents apply it, because a handler does not see them. The save goes through the document store
//! (docs/develop/documents.md, "The document store"): the UI thread takes the job under the store's lock
//! (`DocStore::save_job`), the work pool writes the file off it (`SaveJob::run`, on a file thread) and lands the
//! receipt under it (`DocStore::saved`, the journal's save point). A refusal (a read-only document, one with no file) or
//! a failed write is a notice, never an error.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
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
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(Value::String(SAVE.into())),
}

/// A save on the pool: its task writes the file and lands the receipt in the store.
pub(crate) struct Pending {
    pool: Arc<saman::Executor>,
    task: saman::Task<villa::Result<()>>,
}

/// The notice of a save that did not happen: ERR's message.
fn notice(err: &villa::Error) -> tidindi::Notice {
    let level = match err.kind() {
        villa::Kind::Refused | villa::Kind::Invalid => tidindi::Level::Warning,
        _ => tidindi::Level::Error,
    };
    tidindi::Notice {
        source: "editor".into(),
        level,
        title: "The file was not saved.".into(),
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
            notices.post(notice(&err));
            return Ok(());
        }
    };
    let pool = e.pool();
    let task = pool.spawn("mynd-file-save", async move {
        let receipt = saman::blocking::FS
            .run("mynd-file-save", move |_b| job.run())
            .await??;
        store.saved(doc, receipt)
    });
    docs.text.saves.push(Pending { pool, task });
    Ok(())
}

/// The result of finished save P, its failure posted on NOTICES.
fn post(res: villa::Result<villa::Result<()>>, notices: &tidindi::Notices) {
    if let Err(err) = res.and_then(|r| r) {
        notices.post(notice(&err));
    }
}

impl Documents {
    /// How many saves are on the pool, their receipts not landed yet.
    pub fn saves_pending(&self) -> usize {
        self.text.saves.len()
    }

    /// Take the saves that finished, posting each failure on NOTICES. Never waits (the app's loop calls it).
    pub fn land_saves(&mut self, notices: &tidindi::Notices) {
        let (done, running): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut self.text.saves)
            .into_iter()
            .partition(|p| p.task.is_finished());
        self.text.saves = running;
        let mut cx = Context::from_waker(Waker::noop());
        for p in done {
            let mut task = pin!(p.task);
            match task.as_mut().poll(&mut cx) {
                Poll::Ready(res) => post(res, notices),
                Poll::Pending => {
                    tracing::warn!("a finished save gave no result; it is dropped");
                }
            }
        }
    }

    /// Wait for every save on the pool, posting each failure on NOTICES (tests and tools; never on the UI thread).
    pub fn settle_saves(&mut self, notices: &tidindi::Notices) {
        for p in std::mem::take(&mut self.text.saves) {
            post(p.pool.block_on(p.task), notices);
        }
    }
}
