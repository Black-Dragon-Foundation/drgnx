//! The short page of an agent of another program (docs/guide/agents-panel.md): the hub knows that it is connected, and no
//! more, so the page says that and offers an agent of drgnx's own in the same folder.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Icon, Obj, Pad, Role, Size, Style, Ui};
use runstav::methods::agent_rows::AgentRow;

use super::start::{Chooses, title};
use super::view::{Pick, Side};
use super::{list, rows, talk};
use crate::frame::App;

/// What the page says of its agent.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Seen {
    pub sign: String,
    pub number: u32,
    pub name: String,
    /// Whose program it is ("Claude").
    pub program: String,
    pub folder: String,
    pub since: String,
}

impl Seen {
    pub(super) fn of(row: &AgentRow) -> Seen {
        let number = format!(" {}", row.number);
        let program = row.name.strip_suffix(&number).unwrap_or(&row.name);
        Seen {
            sign: row.sign.clone(),
            number: row.number,
            name: row.name.clone(),
            program: program.to_owned(),
            folder: row.folder.clone(),
            since: rows::clock(row.since),
        }
    }
}

/// The tag of the button of the page in window OS.
fn new_here_tag(os: u64) -> String {
    format!("agents-outside-new:{os}")
}

/// The page of window OS, with the panel's page P.
pub(super) fn page(ui: &mut Ui, p: Obj<list::Page>, os: u64) {
    talk::away(ui, move |r| p.away(r));
    ui.switch(
        move |r| p.outside(r).0,
        move |ui, seen| {
            let Some(seen) = seen.clone() else {
                return;
            };
            let head = seen.clone();
            ui.pane_head(move |ui| {
                ui.icon_button(Icon("arrow-left"), "Back to the agents", "agent.back");
                let mark = super::mark(&head.sign, head.number);
                ui.disc(&mark, super::identity(&head.sign, head.number));
                ui.label(&head.name)
                    .style(Style::Strong)
                    .role(Role::Heading)
                    .width(Size::Fill(1.0))
                    .cut();
                super::list::hide_button(ui);
            })
            .width(Size::Fill(1.0));
            ui.column(move |ui| {
                title(ui, "Program", 0.0);
                ui.label(&seen.program).width(Size::Fill(1.0)).cut();
                title(ui, "Folder", size::S2);
                ui.label(&seen.folder).width(Size::Fill(1.0)).wrap();
                title(ui, "Connected since", size::S2);
                ui.label(&seen.since);
                let says = "It runs in its own program, for example in a terminal. drgnx cannot show its conversation or write to it.";
                ui.label(says)
                    .style(Style::Label)
                    .colour(T::Muted)
                    .width(Size::Fill(1.0))
                    .wrap();
                ui.row(move |ui| {
                    let mut b = ui.command_button("agent.new-here");
                    b.words("New agent in this folder")
                        .primary()
                        .autofocus()
                        .tag(&new_here_tag(os));
                })
                .pad(Pad {
                    top: size::S2,
                    ..Pad::default()
                })
                .flow();
            })
            .gap(Lp(size::S1))
            .pad(Pad {
                left: size::CHEVRON,
                top: size::S1,
                right: size::CHEVRON,
                bottom: size::CHEVRON,
            })
            .width(Size::Fill(1.0));
        },
    );
}

impl App {
    /// The page of the agent that ARG is, else of the selected one, opens in window OS, when it runs in a program of its
    /// own; whether it does.
    pub(super) fn open_outside(&mut self, os: u64, arg: Option<tafl::AnyObj>) -> bool {
        let Some(v) = self.team.views.get(&os) else {
            return false;
        };
        let pick = arg.and_then(|a| v.item_of(a)).or_else(|| v.pick().cloned());
        let Some(Pick::Agent(id)) = pick else {
            return false;
        };
        let row = self.feed_at(os).and_then(|f| f.row(&id));
        if !row.is_some_and(|r| r.is_outside()) {
            return false;
        }
        if let Some(v) = self.team.views.get_mut(&os) {
            v.choose(Pick::Agent(id));
            v.turn_to(Side::Outside);
        }
        self.agents_home_of(os, Side::Outside);
        self.sync_agents();
        true
    }

    /// The form that starts an agent opens in window OS, with the folder of the agent whose page shows.
    pub(super) fn new_here(&mut self, os: u64) -> villa::Result<()> {
        let pick = self.team.views.get(&os).and_then(|v| v.pick().cloned());
        let folder = match pick {
            Some(Pick::Agent(id)) => self.feed_at(os).and_then(|f| f.row(&id)),
            _ => None,
        };
        let folder = folder.map(|r| r.folder.clone());
        self.open_start(os)?;
        // the form is made for the window at its next frame when it has none yet
        self.sync_agents();
        if let Some(folder) = folder {
            self.choose_start(os, Chooses::Folder, &folder);
        }
        Ok(())
    }
}
