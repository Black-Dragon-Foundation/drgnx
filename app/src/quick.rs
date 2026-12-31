//! Quick open's list (docs/guide/palette.md): the hub ranks the project's files for the typed text (`search/files`); with
//! no hub the card lists the files that the Explorer holds. [`Quick`] is the one owner of what was asked and what was
//! answered; the frame thread never waits for the hub.
//!
//! One request runs at a time: while it runs, only the newest text waits. An answer counts only for the card, the
//! project and the text it was asked for ([`Quick::current`] says it). Enter on a text with no answer yet waits for that
//! answer; the hub going away ends the wait.

use std::path::{Path, PathBuf};

use runstav::methods::search::FilesAnswer;
use serde_json::json;

use crate::frame::{App, Changed};
use crate::palette::Mode;

/// The hub's answer to one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
    pub ask: u64,
    pub result: Result<Vec<String>, String>,
}

/// What one request was made for.
struct Asked {
    ask: u64,
    /// The number of the connection that it was asked on ([`erindi::Hub::connection`]).
    connection: u64,
    card: u64,
    root: PathBuf,
    query: String,
}

#[derive(Default)]
pub(crate) struct Quick {
    /// The number of the last request.
    asks: u64,
    /// The card open now: each open and close is another one.
    card: u64,
    running: Option<Asked>,
    /// The last answer, and what it was asked for.
    answer: Option<(Asked, Result<Vec<String>, String>)>,
    /// The rows are the files that the Explorer holds, with this line under them.
    held: Option<String>,
    /// Enter was pressed for a text that has no answer yet.
    pub(crate) enter: bool,
}

impl Quick {
    /// A card opened or closed: what was answered and what was waited for ends with the old one.
    pub(crate) fn new_card(&mut self) {
        self.card += 1;
        self.forget();
    }

    /// What was answered and what was waited for is no longer so: another card or project, or no hub.
    pub(crate) fn forget(&mut self) {
        self.answer = None;
        self.held = None;
        self.enter = false;
    }

    /// The Explorer listed again: the rows that are its files are made again.
    pub(crate) fn listed(&mut self) {
        self.held = None;
    }

    /// The answer for the card open now, the project ROOT and the text QUERY, when it is the one held.
    fn current(&self, root: &Path, query: &str) -> Option<&Result<Vec<String>, String>> {
        self.answer
            .as_ref()
            .filter(|(a, _)| a.card == self.card && a.root == root && a.query == query)
            .map(|(_, result)| result)
    }

    /// Whether the rows are the files that the Explorer holds: the card looks through them itself.
    pub(crate) fn is_held(&self) -> bool {
        self.held.is_some()
    }

    /// The rows are those of the text QUERY in the project ROOT, or of no hub at all.
    pub(crate) fn fresh(&self, root: Option<&Path>, query: &str) -> bool {
        self.held.is_some() || root.is_some_and(|r| self.current(r, query).is_some())
    }
}

impl App {
    /// Bring the rows of the card to the typed text: from the last answer, from the Explorer, or by asking the hub.
    pub(crate) fn quick_sync(&mut self) {
        self.quick_files();
        self.card_fill();
    }

    /// The files of [`App::quick_sync`].
    fn quick_files(&mut self) {
        // `:N` asks for a line of the file that shows, not for a file
        if self.palette.at.is_none()
            || self.palette.mode() != Mode::Files
            || self.palette_query().starts_with(':')
        {
            return;
        }
        let Some(root) = self.palette_root() else {
            self.quick_held("No project is open.".to_owned());
            return;
        };
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            self.quick_held(
                "The hub is not connected: these are only the files that the Explorer holds."
                    .to_owned(),
            );
            return;
        };
        let query = self.palette_query();
        match self.quick.current(&root, &query).cloned() {
            Some(Ok(files)) => {
                self.quick.held = None;
                let most = self.fixed.found;
                let note = if files.len() >= most {
                    format!("The first {most} files. Type more to narrow the list.")
                } else if files.is_empty() {
                    crate::palette::NO_FILES.to_owned()
                } else {
                    String::new()
                };
                let paths: Vec<PathBuf> = files.iter().map(|f| root.join(f)).collect();
                self.card_files(Some(&root), &paths, note);
            }
            Some(Err(why)) => {
                self.quick_held(format!("The hub could not list the files: {why}"));
            }
            _ => {
                if self.quick.running.is_some() {
                    return;
                }
                self.quick.asks += 1;
                let ask = self.quick.asks;
                self.quick.running = Some(Asked {
                    ask,
                    connection: link.hub().connection(),
                    card: self.quick.card,
                    root: root.clone(),
                    query: query.clone(),
                });
                let params =
                    json!({"root": root.to_string_lossy(), "query": query, "n": self.fixed.found});
                let call = link.hub().call::<_, FilesAnswer>(
                    "search/files",
                    &params,
                    crate::explorer::DEADLINE,
                );
                let link = link.clone();
                link.pool()
                    .clone()
                    .spawn("app:quick-open", async move {
                        let result = call.await.map(|a| a.files).map_err(|e| e.to_string());
                        link.tell(crate::link::Msg::Files(Box::new(Told { ask, result })));
                    })
                    .detach("a request ends with the hub's answer");
            }
        }
    }

    /// The rows are the files the Explorer holds, with NOTE under them (made once, not for each key).
    fn palette_root(&self) -> Option<PathBuf> {
        let at = self.palette.at.and_then(|os| self.project_at(os));
        at.map(|p| p.root().to_path_buf())
    }

    fn quick_held(&mut self, note: String) {
        if self.quick.held.as_ref() == Some(&note) {
            return;
        }
        self.quick.held = Some(note.clone());
        let root = self.palette_root();
        let shown = self.palette.at.and_then(|os| self.explorers.get(&os));
        let files = shown
            .or_else(|| self.explorers.values().next())
            .map(crate::explorer::Explorer::held_files)
            .unwrap_or_default();
        self.card_files(root.as_deref(), &files, note);
    }

    /// Whether ASKED is of another connection than the one that answers now, or none answers.
    fn quick_lost(&self, asked: &Asked) -> bool {
        self.link.as_ref().and_then(crate::link::Link::connection) != Some(asked.connection)
    }

    /// The hub's link changed: a question and an answer belong to one connection. When it is gone, the question has no
    /// answer, and nothing it said is kept (an error is of that connection). The link may be ready again by now: the
    /// connection's number says so, not the state.
    pub(crate) fn quick_hub(&mut self) {
        let kept = self.quick.answer.as_ref().map(|(asked, _)| asked);
        if self
            .link
            .as_ref()
            .and_then(crate::link::Link::connection)
            .is_none()
            || self
                .quick
                .running
                .iter()
                .chain(kept)
                .any(|asked| self.quick_lost(asked))
        {
            self.quick.running = None;
            self.quick.forget();
        }
        self.quick.held = None;
        self.quick_sync();
    }

    /// The hub answered: the rows of the card and text it was asked for, and the Enter that waited for it.
    pub(crate) fn quick_told(&mut self, b: &saman::Blocking, told: &Told) -> Changed {
        let Some(asked) = self.quick.running.take_if(|r| r.ask == told.ask) else {
            return Changed::Nothing;
        };
        // the end of a question whose connection is gone is no answer: the Enter that waited for it ends too
        if self.quick_lost(&asked) {
            self.quick.forget();
            self.quick_sync();
            return Changed::Nothing;
        }
        self.quick.answer = Some((asked, told.result.clone()));
        self.quick_sync();
        if self.palette.at.is_none() {
            return Changed::Nothing;
        }
        // the rows of an open card are other ones now
        let filled = self.all_dirty();
        if !self.quick.enter {
            return filled;
        }
        // the answer for what is typed now, in this card and this project: no other runs
        let query = self.palette_query();
        let Some(root) = self.palette_root() else {
            return filled;
        };
        let Some(result) = self.quick.current(&root, &query) else {
            return filled;
        };
        let answered = result.is_ok();
        self.quick.enter = false;
        // the first row, or the one the user moved to while the answer was on its way, when the answer still has it
        if answered { self.card_enter(b) } else { filled }
    }
}
