//! Questions to the language server of a file (docs/develop/hub.md, "Language servers"): one way to ask for each part
//! of the editor that does, and what an error says about the server's state. No answer is kept here.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

use runstav::methods::lsp::LspAnswer;
use serde_json::{Value, json};

use crate::explorer::DEADLINE;
use crate::frame::App;
use crate::link::Msg;

static ASKED: AtomicU64 = AtomicU64::new(0);

/// An answer that is not of its method's shape.
pub(crate) fn unread(e: serde_json::Error) -> villa::Error {
    villa::Error::invalid(e.to_string())
}

/// The answer of an `lsp/*` method.
pub(crate) fn lsp_answer(v: Value) -> villa::Result<LspAnswer> {
    serde_json::from_value(v).map_err(unread)
}

/// A question that has no answer yet.
pub(crate) struct Asked<T> {
    pub number: u64,
    got: mpsc::Receiver<villa::Result<T>>,
}

impl<T> Asked<T> {
    /// The answer, once the message with its number came.
    pub fn take(&self) -> Option<villa::Result<T>> {
        self.got.try_recv().ok()
    }
}

/// The words of E that say in which state the server is, to show them; none for a file that no server reads and for a
/// question that failed.
pub(crate) fn state_of(e: &villa::Error) -> Option<String> {
    let said = e.to_string();
    said.starts_with("the server is").then_some(said)
}

impl App {
    /// The server of the file PATH is asked METHOD with the fields of MORE; none when the hub is away. MAKE reads the
    /// answer off the window's thread, and TOLD makes the message that says it came.
    pub(crate) fn lsp_ask<T: Send + 'static>(
        &mut self,
        method: &'static str,
        path: &Path,
        mut more: Value,
        told: fn(u64) -> Msg,
        make: impl FnOnce(LspAnswer) -> T + Send + 'static,
    ) -> Option<Asked<T>> {
        // a name that is not UTF-8 cannot be said to the hub
        more["path"] = json!(path.to_str()?);
        more["root"] = json!(self.project_of(path));
        self.hub_ask(method, more, told, |v| lsp_answer(v).map(make))
    }

    /// The hub is asked METHOD with PARAMS, as [`App::lsp_ask`] does; READ makes T of the answer's JSON.
    pub(crate) fn hub_ask<T: Send + 'static>(
        &mut self,
        method: &'static str,
        more: Value,
        told: fn(u64) -> Msg,
        read: impl FnOnce(Value) -> villa::Result<T> + Send + 'static,
    ) -> Option<Asked<T>> {
        let link = self.link.as_ref().filter(|l| l.connection().is_some())?;
        let number = ASKED.fetch_add(1, Ordering::Relaxed);
        let call = link.hub().call::<_, Value>(method, &more, DEADLINE);
        let (tx, got) = mpsc::channel();
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:lsp", async move {
            if tx.send(call.await.and_then(read)).is_ok() {
                link.tell(told(number));
            }
        })
        .detach("a question to a language server");
        Some(Asked { number, got })
    }
}
