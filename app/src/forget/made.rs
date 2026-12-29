//! Made-up states of the page `Delete a text`, for the pictures (`crate::scene`). Nothing here was looked for.

use std::path::PathBuf;
use std::sync::Arc;

use hulda::Secret;

use super::places::{
    Found, Place, WHOLE_COPY, WHOLE_HISTORY, WHOLE_TEXT, aside_name, copy_name, damaged_name,
};
use super::{Done, Stage, Text};
use crate::frame::App;

/// It looks like a key, and is none.
const TEXT: &str = "demo-key-0123456789-0123456789-abc";

fn config() -> PathBuf {
    PathBuf::from("/projects/drgnx/src/config.rs")
}

/// The places of the approved picture.
fn places() -> Vec<Found> {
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
            aside_name(long),
            WHOLE_TEXT.to_owned(),
        ),
        Found::new(
            Place::Damaged(PathBuf::from("/journal/1")),
            "history",
            damaged_name(Some("config.rs")),
            WHOLE_HISTORY.to_owned(),
        ),
        Found::new(
            Place::Replaced {
                file: file.clone(),
                kept: PathBuf::from("/kept/1"),
            },
            "file-text",
            copy_name("config.rs"),
            WHOLE_COPY.to_owned(),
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
            "many" | "whole" => more(),
            // what went is not there, and the rest still has the text
            "failed" => {
                let stays = |f: &Found| !f.place.on() || f.place == Place::History(config());
                places().into_iter().filter(stays).collect()
            }
            "some" => more().into_iter().filter(|f| !f.place.on()).collect(),
            _ => places(),
        };
        if state == "whole" {
            // the user selected two of those that go as a whole
            let whole = |f: &&mut Found| matches!(f.place, Place::Aside(_) | Place::Damaged(_));
            v.places.iter_mut().filter(whole).for_each(|f| f.on = true);
        }
        let went = places().into_iter().filter(|f| f.on);
        let went = went.map(|f| (f.place, f.name)).collect();
        v.done = match state {
            "done" | "some" => Some(Done {
                places: went,
                failed: Vec::new(),
            }),
            "failed" => Some(Done {
                places: went,
                failed: vec![Place::History(config())],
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
