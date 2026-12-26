//! The kit: the parts a view is made of, and the one table of their sizes. A view puts parts together; it sets no row
//! height, padding or indent of its own.

use kvardi::Lp;
use mot::Token;
use tafl::Rd;

use crate::block::{Pad, Size, Style};
use crate::ui::{BlockRef, Ui};
use crate::value::Icon;

/// The sizes of the approved look, logical px.
pub mod size {
    /// The spacing steps.
    pub const S1: f32 = 4.0;
    pub const S2: f32 = 8.0;
    pub const S3: f32 = 12.0;
    pub const S4: f32 = 16.0;
    pub const S6: f32 = 24.0;
    /// A tree's row, a list's row, a menu's row, a pane's head, a section's title and a key's cap.
    pub const TREE_ROW: f32 = 26.0;
    pub const LIST_ROW: f32 = 30.0;
    pub const MENU_ROW: f32 = 32.0;
    pub const HEAD: f32 = 34.0;
    pub const SECTION: f32 = 24.0;
    pub const KEY: f32 = 18.0;
    /// A tree row's room at its ends, the room between its parts, one level's indent and its chevron column.
    pub const TREE_PAD: f32 = 6.0;
    pub const TREE_GAP: f32 = 6.0;
    pub const INDENT: f32 = 12.0;
    pub const CHEVRON: f32 = 14.0;
}

/// A state a part is drawn in whatever the pointer and the focus say: a picture of the kit shows each.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Hover,
    Selected,
    SelectedQuiet,
}

/// The tone of a notice.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Info,
    Ok,
    Warn,
    Error,
}

impl Tone {
    /// The tone's colour and its tint.
    pub fn colours(self) -> (Token, Token) {
        match self {
            Tone::Info => (Token::Info, Token::InfoTint),
            Tone::Ok => (Token::Ok, Token::OkTint),
            Tone::Warn => (Token::Warn, Token::WarnTint),
            Tone::Error => (Token::Error, Token::ErrorTint),
        }
    }
}

impl Ui<'_> {
    /// A button that runs CMD, with the command's title.
    pub fn command_button(&mut self, cmd: &str) -> BlockRef<'_> {
        self.button_any(cmd, None)
    }
    /// A tree's row: indent, chevron column, icon, name, then the end column after a spacer.
    pub fn tree_row(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.pad(Pad::xy(size::TREE_PAD, 0.0))
            .gap(Lp(size::TREE_GAP))
            .height(Lp(size::TREE_ROW))
            .centre()
            .round(Token::RBtn);
        b
    }

    /// The room before a tree row of the depth that DEPTH computes.
    pub fn tree_indent(&mut self, depth: impl Fn(&Rd) -> u32 + 'static) {
        self.switch(depth, |ui, d| {
            if *d > 0 {
                // the row's gap follows this block
                ui.row(|_| {})
                    .width(Lp(size::INDENT * *d as f32 - size::TREE_GAP));
            }
        });
    }

    /// A tree row's chevron column: OPEN computes 0 (no chevron, the room stays), 1 (closed) or 2 (open).
    pub fn tree_chevron(&mut self, open: impl Fn(&Rd) -> u32 + 'static) {
        self.switch(open, |ui, k| match *k {
            0 => {
                ui.row(|_| {}).width(Lp(size::CHEVRON));
            }
            k => {
                let name = if k == 1 {
                    "chevron-right"
                } else {
                    "chevron-down"
                };
                ui.icon(move |_| Icon(name))
                    .width(Lp(size::CHEVRON))
                    .colour(Token::Subtle);
            }
        });
    }

    /// A list's row (an icon, a name, what it is, a key at the end).
    pub fn list_row(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.pad(Pad::xy(size::S2, 0.0))
            .gap(Lp(size::S2))
            .height(Lp(size::LIST_ROW))
            .centre()
            .round(Token::RBtn);
        b
    }

    /// A row of a menu or a palette.
    pub fn menu_row(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.pad(Pad::xy(size::S2, 0.0))
            .gap(Lp(10.0))
            .height(Lp(size::MENU_ROW))
            .centre()
            .round(Token::RBtn);
        b
    }

    /// A pane's head: its title and its buttons.
    pub fn pane_head(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.pad(Pad {
            left: size::S3,
            top: 0.0,
            right: size::S2,
            bottom: 0.0,
        })
        .gap(Lp(6.0))
        .height(Lp(size::HEAD))
        .centre();
        b
    }

    /// The title over a section of rows.
    pub fn section_title(&mut self, title: &str) -> BlockRef<'_> {
        let title = title.to_owned();
        let mut b = self.row(move |ui| {
            ui.label(&title).style(Style::Subtle).colour(Token::Subtle);
        });
        b.pad(Pad::xy(size::S2, size::S1))
            .height(Lp(size::SECTION))
            .centre();
        b
    }

    /// A line in a tinted box: what is so and why, in TONE's colour.
    pub fn notice(
        &mut self,
        icon: &'static str,
        tone: Tone,
        text: impl Fn(&Rd) -> String + 'static,
    ) -> BlockRef<'_> {
        let (colour, tint) = tone.colours();
        let mut b = self.row(move |ui| {
            ui.icon(move |_| Icon(icon)).colour(colour);
            ui.text(text)
                .style(Style::Subtle)
                .colour(Token::Fg)
                .width(Size::Fill(1.0))
                .wrap();
        });
        b.pad(Pad::xy(9.0, 7.0))
            .gap(Lp(size::S2))
            .centre()
            .fill(tint)
            .ring_current()
            .round(Token::RBtn);
        b
    }

    /// Nothing to show: an icon, a title, a sentence and what to do (ACTIONS).
    pub fn empty_state(
        &mut self,
        icon: &'static str,
        title: &str,
        sentence: impl Fn(&Rd) -> String + 'static,
        actions: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let title = title.to_owned();
        let mut b = self.column(move |ui| {
            ui.icon(move |_| Icon(icon)).colour(Token::Subtle);
            if !title.is_empty() {
                ui.label(&title).style(Style::Strong);
            }
            ui.text(sentence).style(Style::Muted).wrap();
            ui.row(actions).gap(Lp(6.0));
        });
        b.pad(Pad {
            left: size::S4,
            top: size::S6,
            right: size::S4,
            bottom: size::S4,
        })
        .gap(Lp(size::S2));
        b
    }
}
