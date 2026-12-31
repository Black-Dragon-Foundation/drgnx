//! The page of one terminal: a line that says its state, the field of a search while one runs, and the grid. What it
//! shows is the text of another program: no agent reads it.

use std::sync::Arc;

use kvardi::Lp;
use mynd::cells::Cells;
use mynd::{Pad, Role, Size, Style, Ui};
use tafl::State;

/// The models of one page.
#[derive(Clone, Copy)]
pub(super) struct Core {
    pub grid: State<Arc<Cells>>,
    /// What the program's state says, over the grid; empty: nothing to say.
    pub head: State<String>,
    /// The words of the search.
    pub find: State<String>,
    pub finding: State<bool>,
}

/// The name of the grid of the terminal ID: how the app finds its size.
pub(super) fn name(id: &str) -> String {
    format!("terminal:{id}")
}

/// The page of the terminal ID, as the document DOC.
pub(super) fn install(docs: &mut mynd::Documents, doc: &str, id: &str, core: Core) {
    let id = id.to_owned();
    docs.register(doc, move |ui, _| {
        let id = id.clone();
        ui.column(move |ui| {
            ui.when(
                move |r| !core.head.get(r).is_empty(),
                move |ui| line(ui, core.head),
            );
            ui.when(
                move |r| core.finding.get(r),
                move |ui| {
                    ui.row(move |ui| {
                        ui.input(core.find)
                            .label("Find in the terminal")
                            .hint("Find in the terminal")
                            .group("terminal-find")
                            .tag("terminal-find")
                            .width(Size::Fill(1.0));
                    })
                    .pad(Pad::xy(8.0, 4.0))
                    .width(Size::Fill(1.0));
                },
            );
            let id = id.clone();
            ui.column(move |ui| {
                let id = id.clone();
                ui.switch(
                    move |r| core.grid.get(r).clone(),
                    move |ui, grid: &Arc<Cells>| {
                        ui.cells(&name(&id), std::rc::Rc::new(Cells::clone(grid)))
                            .width(Size::Fill(1.0))
                            .height(Size::Fill(1.0));
                    },
                );
            })
            .pad(Pad::xy(12.0, 6.0))
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0))
        .user_only();
        Ok(())
    });
}

fn line(ui: &mut Ui, words: State<String>) {
    ui.row(move |ui| {
        ui.text(move |r| words.get(r).clone())
            .style(Style::Small)
            .role(Role::Status);
    })
    .pad(Pad::xy(12.0, 4.0))
    .height(Lp(24.0))
    .width(Size::Fill(1.0));
}

/// A page whose terminal is not there any more.
pub(super) fn gone(docs: &mut mynd::Documents, doc: &str) {
    docs.register(doc, |ui, _| {
        ui.column(|ui| {
            ui.text(|_| "This terminal has ended.".to_owned())
                .style(Style::Small);
        })
        .pad(Pad::xy(12.0, 6.0))
        .width(Size::Fill(1.0));
        Ok(())
    });
}
