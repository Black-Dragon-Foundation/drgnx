//! Made-up states of the page `Delete a text`, for the pictures (`crate::scene`). Nothing here was looked for.

use std::path::PathBuf;
use std::sync::Arc;

use hulda::Secret;

use super::places::{Found, Place};
use super::{Done, Stage, Text};
use crate::frame::App;

/// It looks like a key, and is none.
const TEXT: &str = "demo-key-0123456789-0123456789-abc";

/// The places of the approved picture.
fn places() -> Vec<Found> {
    let config = || PathBuf::from("/projects/drgnx/src/config.rs");
    let set = Found {
        link: "Delete the whole set".to_owned(),
        ..Found::new(
            Place::Set(PathBuf::from("/backup/pre-9")),
            "package",
            "Backups that drgnx made before an update",
            "1 set".to_owned(),
        )
    };
    vec![
        Found::new(
            Place::Clipboard,
            "clipboard",
            "Clipboard",
            "1 piece".to_owned(),
        ),
        Found::new(
            Place::History(config()),
            "history",
            "History of config.rs",
            "2 changes".to_owned(),
        ),
        Found::new(
            Place::Hub("1".to_owned()),
            "shield",
            "The hub",
            "3 records of config.rs".to_owned(),
        ),
        Found::new(
            Place::Unsaved(config()),
            "file-code",
            "Unsaved text of config.rs",
            "delete it in the window".to_owned(),
        ),
        Found::new(
            Place::File(config()),
            "file-code",
            "The file config.rs, line 12",
            "delete it in the file".to_owned(),
        ),
        Found::new(
            Place::Commit("7310cfb".to_owned()),
            "git-commit-horizontal",
            "Commit 7310cfb",
            "git keeps it".to_owned(),
        ),
        set,
    ]
}

/// More places than the approved picture has: each other kind, and a name that is too long.
fn more() -> Vec<Found> {
    let long = "reconnect-after-the-server-was-busy-and-said-when-to-come-again.rs";
    let file = PathBuf::from("/projects/drgnx/src").join(long);
    let mut out = places();
    let rest = [
        Found::new(
            Place::Aside(file.clone()),
            "history",
            format!("Text of {long} that was set aside"),
            "not saved".to_owned(),
        ),
        Found::new(
            Place::Damaged(PathBuf::from("/journal/1")),
            "history",
            "Damaged history of config.rs",
            "it goes as a whole".to_owned(),
        ),
        Found::new(
            Place::Replaced {
                file: file.clone(),
                kept: PathBuf::from("/kept/1"),
            },
            "file-text",
            "Copy of config.rs from before a save",
            "the whole copy".to_owned(),
        ),
        Found::new(
            Place::Unread(file),
            "file-text",
            long,
            "drgnx could not look there".to_owned(),
        ),
        Found::new(
            Place::Session("s1".to_owned()),
            "bot",
            "Work of an agent, session s1",
            "its steps and messages keep it".to_owned(),
        ),
    ];
    out.extend(rest);
    out.sort_by_key(|f| f.place.rank());
    out
}

impl App {
    /// The page of window OS shows the state STATE.
    pub(crate) fn hold_forget(&mut self, os: u64, state: &str) -> villa::Result<()> {
        self.open_forget(os, None, None)?;
        let revision = self.pieces.revision();
        let v = self.forgets.open.values_mut().find(|v| v.os == os);
        let v = v.ok_or_else(|| villa::Error::internal("The page is not there."))?;
        if state == "asks" {
            return Ok(());
        }
        let text: Text = Arc::new(Secret::new(TEXT.to_owned()));
        (v.text, v.pieces) = (text, Some(revision));
        v.stage = match state {
            "looks" => Stage::Looks(0),
            _ => Stage::Shows,
        };
        v.places = match state {
            "looks" | "done" => Vec::new(),
            "many" => more(),
            "failed" => places().split_off(1),
            _ => places(),
        };
        let failed = ["the history of config.rs".to_owned()];
        v.done = match state {
            "done" => Some(Done {
                places: 3,
                failed: Vec::new(),
            }),
            "failed" => Some(Done {
                places: 1,
                failed: failed.to_vec(),
            }),
            _ => None,
        };
        if state == "set" {
            v.asks = Some(PathBuf::from("/backup/pre-9"));
        }
        let tab = self.current_tab(os);
        self.keys_to(os, tab);
        if state == "set" {
            // the answer that changes nothing takes the keyboard
            self.docs.documents().clear_focus(os);
        }
        Ok(())
    }
}
