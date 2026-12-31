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
        let root = self.project_of(path);
        let link = self.link.as_ref().filter(|l| l.connection().is_some())?;
        more["root"] = json!(root);
        more["path"] = json!(path);
        let number = ASKED.fetch_add(1, Ordering::Relaxed);
        let call = link.hub().call::<_, Value>(method, &more, DEADLINE);
        let (tx, got) = mpsc::channel();
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:lsp", async move {
            let answer = call.await.and_then(|v| {
                serde_json::from_value::<LspAnswer>(v)
                    .map_err(|e| villa::Error::invalid(e.to_string()))
            });
            if tx.send(answer.map(make)).is_ok() {
                link.tell(told(number));
            }
        })
        .detach("a question to a language server");
        Some(Asked { number, got })
    }
}
