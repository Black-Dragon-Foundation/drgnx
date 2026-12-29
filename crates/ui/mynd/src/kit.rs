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
    pub const BUTTON: f32 = 26.0;
    /// The button of a notice or a strip.
    pub const BUTTON_SMALL: f32 = 22.0;
    /// The cap of a key in a small button: a focus ring of 2 px, its line and a px more stay free above and below it.
    pub const KEY_SMALL: f32 = 14.0;
    /// A strip's room above and below its two lines.
    pub const STRIP_PAD: f32 = 6.0;
    /// The dot of a file that is not saved, and the ring of a closed folder that holds one.
    pub const DOT: f32 = 7.0;
    /// A tree row's room at its ends, the room between its parts, one level's indent and its chevron column.
    pub const TREE_PAD: f32 = 6.0;
    pub const TREE_GAP: f32 = 6.0;
    pub const INDENT: f32 = 16.0;
    pub const CHEVRON: f32 = 14.0;
    /// The room a key cap has at its ends (the look's 5, and its line of 1), a menu row's and a tree list's gap, a notice's
    /// room above and below, and an empty state's icon.
    pub const KEY_PAD: f32 = 6.0;
    pub const MENU_GAP: f32 = 10.0;
    pub const NOTICE_PAD: f32 = 7.0;
    pub const NOTICE_SIDE: f32 = 9.0;
    pub const BIG_ICON: f32 = 28.0;
    /// The icon of a state in the middle of the editor.
    pub const STATE_ICON: f32 = 24.0;
    pub const GIT_MARK: f32 = 12.0;
    /// The dot of a folder that holds changes.
    pub const GIT_DOT: f32 = 5.0;
    /// A chip, and the room between its icon and its word; a field inside a card, and an empty state's room at its sides
    /// and above.
    pub const CHIP: f32 = 20.0;
    pub const CHIP_GAP: f32 = 5.0;
    pub const FIELD: f32 = 28.0;
    pub const EMPTY_SIDE: f32 = 18.0;
    pub const EMPTY_TOP: f32 = 40.0;
    /// A choice of several: the room around its parts and between them, a part's height and the room at its sides.
    pub const CHOICE_GAP: f32 = 2.0;
    pub const CHOICE_PART: f32 = 24.0;
    pub const CHOICE_PAD: f32 = 10.0;
    /// The same for the parts of a small choice.
    pub const CHOICE_SMALL_PART: f32 = 20.0;
    pub const CHOICE_SMALL_PAD: f32 = 8.0;
    /// The corners of a choice and of its parts (logical px).
    pub const CHOICE_ROUND: f32 = 7.0;
    pub const CHOICE_PART_ROUND: f32 = 5.0;
    /// A switch, as wide and as high; its knob, with its room to the edge; its ring.
    pub const SWITCH: (f32, f32) = (30.0, 18.0);
    pub const KNOB: f32 = 10.0;
    pub const KNOB_ROOM: f32 = 4.0;
    pub const SWITCH_RING: f32 = 1.5;
    /// The box of a row that can be marked, how much a marked one is larger at each side, and its corner.
    pub const MARK: f32 = 14.0;
    pub const MARK_MORE: f32 = 1.0;
    pub const MARK_ROUND: f32 = 4.0;
    /// The sign in the box of a chosen row.
    pub const MARK_CHECK: f32 = 10.0;
    /// The round sign of a writer.
    pub const INITIAL: f32 = 16.0;
    /// The room between the words of a button and its key.
    pub const BUTTON_KEY_GAP: f32 = 10.0;
}

/// The text of a button and its room at each side: less for the small one of a notice or a strip, and for a flat one
/// with its key (the foot of a view).
pub(crate) fn button_text(mods: &crate::block::Mods) -> (stafr::Role, f32) {
    if mods.small {
        (stafr::Role::ButtonSmall, size::S2)
    } else if mods.flat && mods.keycap.is_some() {
        (stafr::Role::Button, size::TREE_PAD)
    } else {
        (stafr::Role::Button, size::S3)
    }
}

/// A state a part is drawn in whatever the pointer and the focus say: a picture of the kit shows each.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Hover,
    Selected,
    SelectedQuiet,
    /// A button's focus.
    Focus,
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

    /// What every tree row has before its icon: the room of the depth that DEPTH computes and the chevron's column,
    /// where OPEN computes 0 (no chevron, the room stays), 1 (closed) or 2 (open). So the icons of one depth are in one
    /// column, a file's under a folder's, and each level moves them one step to the right.
    pub fn tree_lead(
        &mut self,
        depth: impl Fn(&Rd) -> u32 + 'static,
        open: impl Fn(&Rd) -> u32 + 'static,
    ) {
        self.tree_indent(depth);
        self.tree_chevron(open);
    }

    fn tree_indent(&mut self, depth: impl Fn(&Rd) -> u32 + 'static) {
        self.switch(depth, |ui, d| {
            if *d > 0 {
                // the row's gap follows this block
                ui.row(|_| {})
                    .width(Lp(size::INDENT * *d as f32 - size::TREE_GAP));
            }
        });
    }

    fn tree_chevron(&mut self, open: impl Fn(&Rd) -> u32 + 'static) {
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
            .gap(Lp(size::MENU_GAP))
            .height(Lp(size::MENU_ROW))
            .centre()
            .round(Token::RBtn);
        b
    }

    /// A pane's head: its title and its buttons. F puts the title first, as a text: in too little room the title is cut
    /// before anything after it leaves the head.
    pub fn pane_head(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.pad(Pad {
            left: size::S3,
            top: 0.0,
            right: size::S2,
            bottom: 0.0,
        })
        .gap(Lp(size::TREE_GAP))
        .height(Lp(size::HEAD))
        .centre()
        .cut_first_text();
        b
    }

    /// A strip over a text: what happened and what the user can do about it. F puts an icon, one block of words and then
    /// the buttons. A text between the words and the buttons is one that must be read: when it does not fit beside the
    /// words it gets a line of its own under them, and it never goes.
    pub fn strip(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.pad(Pad::xy(size::S3, 0.0))
            .gap(Lp(size::S2))
            .rule_below(Token::BorderSubtle)
            .as_strip();
        b
    }

    /// The title over a section of rows.
    pub fn section_title(&mut self, title: &str) -> BlockRef<'_> {
        let title = title.to_owned();
        let mut b = self.row(move |ui| {
            ui.label(&title).style(Style::Section);
        });
        b.pad(Pad::xy(size::S2, size::S1))
            .height(Lp(size::SECTION))
            .centre();
        b
    }

    /// A line in a tinted box: what is so and why, in TONE's colour; the icon stands at the first line.
    pub fn notice(
        &mut self,
        icon: &'static str,
        tone: Tone,
        text: impl Fn(&Rd) -> String + 'static,
    ) -> BlockRef<'_> {
        self.notice_box(icon, tone, move |ui| {
            ui.text(text)
                .style(Style::Label)
                .width(Size::Fill(1.0))
                .wrap();
        })
    }

    /// A notice with what the user can do about it: ACTIONS stand under the text.
    pub fn notice_with(
        &mut self,
        icon: &'static str,
        tone: Tone,
        text: impl Fn(&Rd) -> String + 'static,
        actions: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        self.notice_box(icon, tone, move |ui| {
            ui.column(move |ui| {
                ui.text(text)
                    .style(Style::Label)
                    .width(Size::Fill(1.0))
                    .wrap();
                ui.row(actions);
            })
            .width(Size::Fill(1.0))
            .gap(Lp(size::S1));
        })
    }

    fn notice_box(
        &mut self,
        icon: &'static str,
        tone: Tone,
        body: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let (colour, tint) = tone.colours();
        let mut b = self.row(move |ui| {
            ui.icon(move |_| Icon(icon))
                .width(Lp(size::CHEVRON))
                .height(Lp(size::KEY))
                .colour(colour);
            body(ui);
        });
        b.pad(Pad::xy(size::NOTICE_SIDE, size::NOTICE_PAD))
            .gap(Lp(size::S2))
            .fill(tint)
            .ring_current()
            .round(Token::RBtn);
        b
    }

    /// A chip: a short word on a tint (the look's `.chip`); TONE `None` is the quiet one. With `cut` a row that is too narrow
    /// may cut its word.
    pub fn chip(
        &mut self,
        tone: Option<Tone>,
        icon: Option<&'static str>,
        text: &str,
    ) -> BlockRef<'_> {
        let (colour, tint) = tone.map_or((Token::Muted, Token::Control), Tone::colours);
        let text = text.to_owned();
        let mut b = self.row(move |ui| {
            if let Some(icon) = icon {
                ui.icon(move |_| Icon(icon))
                    .width(Lp(size::CHEVRON))
                    .colour(colour);
            }
            ui.label(&text).style(Style::Small).colour(colour).cut();
        });
        b.pad(Pad::xy(size::NOTICE_PAD, 0.0))
            .gap(Lp(size::CHIP_GAP))
            .height(Lp(size::CHIP))
            .centre()
            .fill(tint)
            .ring_current()
            .colour(colour)
            .round(Token::RCard);
        b
    }

    /// A field's box inside a card (a filter, a query): F puts what is in it.
    pub fn field_box(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.pad(Pad {
            left: size::S2,
            top: 0.0,
            right: size::S2,
            bottom: 0.0,
        })
        .gap(Lp(size::TREE_GAP))
        .height(Lp(size::FIELD))
        .centre()
        .fill(Token::Editor)
        .ring(Token::BorderStrong)
        .round(Token::RBtn)
        .focus_within();
        b
    }

    /// A state in the middle of its room: an icon over one sentence (the look's `empty-states.html`, "Editor page").
    pub fn centred_state(
        &mut self,
        icon: &'static str,
        sentence: impl Fn(&Rd) -> String + 'static,
    ) -> BlockRef<'_> {
        let mut b = self.column(move |ui| {
            ui.spacer();
            ui.row(move |ui| {
                ui.spacer();
                ui.icon(move |_| Icon(icon))
                    .width(Lp(size::STATE_ICON))
                    .height(Lp(size::STATE_ICON))
                    .colour(Token::Subtle);
                ui.spacer();
            });
            ui.row(move |ui| {
                ui.spacer();
                ui.text(sentence)
                    .style(Style::Label)
                    .colour(Token::Muted)
                    .cut();
                ui.spacer();
            });
            ui.spacer();
        });
        b.gap(Lp(size::S2));
        b
    }

    /// Nothing to show: an icon, a title, a sentence and what to do (ACTIONS), at the start edge.
    pub fn empty_state(
        &mut self,
        icon: &'static str,
        title: &str,
        sentence: impl Fn(&Rd) -> String + 'static,
        actions: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let title = title.to_owned();
        let mut b = self.column(move |ui| {
            ui.row(move |ui| {
                ui.icon(move |_| Icon(icon))
                    .width(Lp(size::BIG_ICON))
                    .height(Lp(size::BIG_ICON))
                    .colour(Token::Subtle);
            });
            if !title.is_empty() {
                ui.label(&title).style(Style::Strong);
            }
            ui.text(sentence)
                .style(Style::Label)
                .colour(Token::Muted)
                .wrap();
            ui.row(actions).gap(Lp(size::TREE_GAP)).pad(Pad {
                left: 0.0,
                top: size::S1,
                right: 0.0,
                bottom: 0.0,
            });
        });
        b.pad(Pad {
            left: size::EMPTY_SIDE,
            top: size::EMPTY_TOP,
            right: size::EMPTY_SIDE,
            bottom: 0.0,
        })
        .gap(Lp(size::S2));
        b
    }
}
