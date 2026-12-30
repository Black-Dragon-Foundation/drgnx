//! The commands of the remembered places (docs/guide/remembered-places.md): forget them, and open the last closed tab again.

use serde_json::json;
use smidja::Origin;
use tidindi::{Action, DedupTag, Level, Notice};

use super::state;
use crate::frame::{App, Changed};

bod::command! {
    id: "places.forget",
    title: "Forget all remembered places…",
    doc: "Forget the tabs and places of the projects that are not open, the closed tabs, and the last commands of the palette. What is open now stays, and no file changes. It asks first.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::File, 5, 1),
    handler: |_cx, _args| Ok(json!({ "places": "forget" })),
}

bod::command! {
    id: "places.forget-now",
    title: "Forget the places",
    doc: "The yes to the question of \"Forget all remembered places…\". The button \"Forget\" runs it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "places": "forget-now" })),
}

bod::command! {
    id: "tab.open-closed",
    title: "Open the closed tab again",
    doc: "Open the tab of this window that was closed last, at the place where you were in it. Each use opens the one before. The last 20 are remembered, also after a restart.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    group: bod::Group::at(bod::Menu::File, 4, 2),
    handler: |_cx, _args| Ok(json!({ "tab": "open-closed" })),
}

/// The question before PROJECTS closed projects and TABS closed tabs are forgotten.
pub(crate) fn question(projects: usize, tabs: usize) -> Notice {
    let action = |id: &str, label: &str| Action {
        id: id.to_owned(),
        label: label.to_owned(),
    };
    let s = |n: usize| if n == 1 { "" } else { "s" };
    Notice {
        source: "editor".into(),
        level: Level::Info,
        title: "Forget all remembered places?".to_owned(),
        text: format!(
            "drgnx forgets the tabs and places of {projects} closed project{}, and {tabs} closed tab{}. What is open now \
             stays. Your files do not change.",
            s(projects),
            s(tabs)
        ),
        actions: vec![
            action("places.forget-now", "Forget"),
            action("notices.dismiss", "Keep"),
        ],
        key: Some(DedupTag("places:forget".to_owned())),
        ..Notice::default()
    }
}

impl App {
    /// `places.forget`, which asks, and `places.forget-now`, which does it.
    pub(crate) fn forget_places(&mut self, id: &str) -> Changed {
        if id == "places.forget" {
            let (projects, tabs) = self.restore.writer.read(state::counts);
            self.notices.post(question(projects, tabs));
            return self.all_dirty();
        }
        for os in self.wins.keys().copied().collect::<Vec<_>>() {
            self.forget_closed(os);
        }
        self.palette.set_ran(Vec::new());
        let changes = self.restore.writer.read(state::forget_all);
        self.restore.writer.forget(changes);
        self.mark_places(true);
        self.all_dirty()
    }

    /// `tab.open-closed` in window OS: the tab has its place, and the keys.
    pub(crate) fn open_closed(&mut self, os: u64) -> villa::Result<Changed> {
        self.intent(os, |d, w| d.reopen_closed(w, Origin::User).map(drop))
            .map_err(|_| villa::Error::refused("No closed tab is remembered in this window."))?;
        let tab = self.current_tab(os);
        self.keys_to(os, tab);
        Ok(self.all_dirty())
    }
}
