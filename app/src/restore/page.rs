//! What the place of a tab says that came back and has no text: its file is not there, may not be read, or waits for the
//! user because drgnx stopped two times at its start (docs/develop/restore.md, "The safe start").

use kvardi::Lp;
use mynd::Ink;
use mynd::kit::size;
use serde_json::json;
use skra::places::Place;
use smidja::TabId;

use crate::frame::{App, Changed};
use crate::palette::Mode;

/// The room above and beside the words, and how wide they are at most (the pictures of `restore-look`).
const TOP: f32 = 56.0;
const SIDE: f32 = 40.0;
const MOST: f32 = 460.0;

bod::command! {
    id: "tab.open-held",
    title: "Open the file",
    doc: "Read and show the file of a tab that waits because drgnx stopped two times while it opened your files. A click on the button in the tab runs it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "tab": "open-held" })),
}

bod::command! {
    id: "places.open-all",
    title: "Open all as before",
    doc: "Open the files of all tabs that wait because drgnx stopped two times at its start. If drgnx stops again, the next start waits again.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "places": "open-all" })),
}

bod::command! {
    id: "file.find-moved",
    title: "Find the file",
    doc: "Look with quick open for the name of a file that is not where it was. A click on the button in the tab runs it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "file": "find-moved" })),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    /// The file waits for the user.
    Held,
    NotThere,
    NoRight,
}

/// The line that the user was at in PLACE, as an editor counts them.
pub(crate) fn line_of(place: &Place) -> u32 {
    let cursor = place.selections.last().map(|(_, head)| head.line);
    cursor.unwrap_or(place.top.line).saturating_add(1)
}

/// What a [`Page`] says of its file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Of {
    pub(crate) name: String,
    /// The path as its project has it.
    pub(crate) path: String,
    pub(crate) line: u32,
}

impl Page {
    /// The page of the file OF; its buttons act on the tab's place TAB.
    pub(crate) fn draw(self, ui: &mut mynd::Ui, of: &Of, tab: tafl::AnyObj) {
        let (name, line) = (&of.name, of.line);
        let plain = |words: &str| (Ink::Plain, words.to_owned());
        let (title, words, buttons) = match self {
            Page::Held => (
                format!("{name} is not open yet"),
                vec![plain(
                    "drgnx stopped two times while it opened your files. One of these files may be the cause, so \
                     drgnx reads each one only when you open it. \u{201c}Open all as before\u{201d} can make drgnx \
                     stop again.",
                )],
                [
                    ("tab.open-held", format!("Open {name}")),
                    ("places.open-all", "Open all as before".to_owned()),
                ],
            ),
            Page::NotThere => (
                "This file is not there now".to_owned(),
                vec![
                    plain(&format!("You were at line {line} of ")),
                    (Ink::Code, of.path.clone()),
                    plain(". If the file comes back, it opens here at the same place."),
                ],
                [
                    ("file.find-moved", format!("Find {name}")),
                    ("file.stop-wait", "Close the tab".to_owned()),
                ],
            ),
            Page::NoRight => (
                "drgnx cannot read this file".to_owned(),
                vec![plain(&format!(
                    "The file is there, but you have no right to read it. You were at line {line}."
                ))],
                [
                    ("file.read-again", "Try again".to_owned()),
                    ("file.stop-wait", "Close the tab".to_owned()),
                ],
            ),
        };
        let icon = match self {
            Page::Held => crate::explorer::file_icon(name),
            Page::NotThere | Page::NoRight => "file",
        };
        ui.row(move |ui| {
            ui.empty_state_rich(icon, &title, &words, move |ui| {
                let [(first, open), (second, other)] = &buttons;
                ui.button_any(first, Some(tab)).words(open);
                ui.button_any(second, Some(tab)).words(other).quiet();
            })
            .pad(mynd::Pad {
                left: 0.0,
                top: TOP,
                right: 0.0,
                bottom: 0.0,
            })
            .gap(Lp(size::S2))
            .at_most(Lp(MOST));
        })
        .pad(mynd::Pad::xy(SIDE, 0.0))
        .width(mynd::Size::Fill(1.0))
        .height(mynd::Size::Fill(1.0));
    }
}

impl App {
    /// A button of a [`Page`] in window OS, whose tab has the place ARG.
    pub(crate) fn page_press(&mut self, os: u64, id: &str, arg: Option<tafl::AnyObj>) -> Changed {
        if id == "places.open-all" {
            self.open_all_held();
            return self.all_dirty();
        }
        let Some(tab) = arg.and_then(|a| self.tab_of_place(a)) else {
            return Changed::Nothing;
        };
        if id == "tab.open-held" {
            self.open_held(tab);
            return self.all_dirty();
        }
        self.find_moved(os, tab)
    }

    /// Quick open looks for the name of the file of tab TAB.
    fn find_moved(&mut self, os: u64, tab: TabId) -> Changed {
        let path = self.path_of_tab(tab);
        let Some(name) = path.as_deref().and_then(|p| p.file_name()) else {
            return Changed::Nothing;
        };
        let name = name.to_string_lossy().into_owned();
        let changed = self.palette_open(os, Mode::Files);
        self.palette_set_field(os, &name);
        self.palette_typed("");
        changed
    }
}
