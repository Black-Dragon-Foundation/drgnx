//! The kit: the parts a view is made of, and the one table of their sizes. A view puts parts together; it sets no row
//! height, padding or indent of its own.

mod talk;

use kvardi::Lp;
use mot::Token;
use tafl::Rd;

use crate::block::{Ink, Pad, Size, Style};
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
    /// The dot of a state, and the halo around the one of a thing that runs.
    pub const STATE_DOT: f32 = 8.0;
    pub const HALO: f32 = 3.0;
    /// A disc with a letter; as wide as it is with two, and how much wider with each letter more.
    pub const DISC: f32 = 16.0;
    pub const DISC_WIDE: f32 = 22.0;
    pub const DISC_MORE: f32 = 6.0;
    /// The caret of a large field: how wide and how high it is.
    pub const LARGE_CARET: (f32, f32) = (2.0, 18.0);

    /// The width of a disc with the letters SIGN.
    pub fn disc(sign: &str) -> f32 {
        match sign.chars().count() {
            0 | 1 => DISC,
            n => DISC_WIDE + DISC_MORE * (n - 2) as f32,
        }
    }
    /// The disc in the head of a page.
    pub const BIG_DISC: f32 = 20.0;
    pub const BIG_DISC_WIDE: f32 = 28.0;

    /// The width of a disc in the head of a page with the letters SIGN.
    pub fn big_disc(sign: &str) -> f32 {
        match sign.chars().count() {
            0 | 1 => BIG_DISC,
            n => BIG_DISC_WIDE + DISC_MORE * (n - 2) as f32,
        }
    }
    /// The bar of a box that is on in part, and the line that says how far something is.
    pub const MARK_BAR: (f32, f32) = (8.0, 2.0);
    pub const PROGRESS: f32 = 4.0;
    /// The number on an icon button: its height, how far it stands out of the corner, and the room at its sides.
    pub const BADGE: f32 = 14.0;
    pub const BADGE_OUT: f32 = 1.0;
    pub const BADGE_PAD: f32 = 3.0;
    /// A narrow strip in a dock's place, and the side of its buttons.
    pub const NARROW: f32 = 44.0;
    pub const NARROW_BUTTON: f32 = 32.0;
    /// A line of small code, and the most of a long command that is seen at once.
    pub const CODE_LINE: f32 = 18.0;
    pub const CODE_MOST: f32 = 180.0;
    /// A question over a pane: its width, and how far it stands under the top.
    pub const DIALOG: f32 = 400.0;
    pub const DIALOG_TOP: f32 = 96.0;
    /// The same over a list of two rows or more: under the second one, so that no row is cut.
    pub const DIALOG_LOW: f32 = 108.0;
    /// A menu at the pointer: the least and the most of its width, the line between two of its parts with its room, and the
    /// line that says why a row cannot run.
    pub const MENU_LEAST: f32 = 220.0;
    pub const MENU_MOST: f32 = 320.0;
    pub const MENU_RULE: f32 = 9.0;
    pub const MENU_WHY: f32 = 16.0;
    /// A box that asks the user, and the line after it.
    pub const ASK_PAD: f32 = 10.0;
    /// The start of what stands under the words of a notice.
    pub const NOTICE_LEAD: f32 = 24.0;
    /// A line of what a thing said last, and one at the foot of a pane.
    pub const STEP: f32 = 24.0;
    pub const FOOT: f32 = 34.0;
    /// The lines of what an agent said, and of what the user said.
    pub const READ_LINE: f32 = 20.0;
    pub const SAID_LINE: f32 = 19.0;
    /// The most width of what the user said, and the most rows of the field of a talk: it scrolls then.
    pub const SAID: f32 = 300.0;
    pub const COMPOSER_ROWS: usize = 8;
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
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum State {
    Hover,
    Selected,
    SelectedQuiet,
    /// A button's focus.
    Focus,
    /// The row of a menu that the pointer marks, and the one that the keys mark.
    MenuHover,
    MenuOn,
}

/// A row of a menu as it is drawn.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct MenuRow {
    pub words: String,
    /// The name of its key, when it has one.
    pub key: String,
    /// It begins a new part: a line stands above it.
    pub part: bool,
    /// It cannot run now.
    pub off: bool,
    /// Why it cannot; it stands under the last one of the rows that cannot run for that reason.
    pub why: String,
    /// It deletes something for good.
    pub danger: bool,
    /// Its words are there to be read: a row that is off and has this is drawn as text, not as unavailable.
    pub read: bool,
    /// It is a switch that is on.
    pub on: bool,
    /// The letters of an agent and its colour, before the words of a row that is about one.
    pub sign: Option<(String, Token)>,
    /// The icon before the words (empty: none). Only the list of the views has them; its check stands before the icon.
    pub icon: String,
}

impl MenuRow {
    /// How high it is with its line and its reason.
    pub fn height(&self) -> f32 {
        let line = if self.part { size::MENU_RULE } else { 0.0 };
        let why = if self.why.is_empty() {
            0.0
        } else {
            size::MENU_WHY
        };
        line + size::TREE_ROW + why
    }

    /// How wide a menu has to be for it, when its words, its key and its reason are so wide (logical px).
    pub fn width(&self, words: f32, key: f32, why: f32) -> f32 {
        let check = if self.on {
            size::S6 + size::CHEVRON
        } else {
            0.0
        };
        let key = if self.key.is_empty() {
            0.0
        } else {
            size::S6 + key
        };
        let sign = match &self.sign {
            None => 0.0,
            Some((sign, _)) => size::S2 + size::disc(sign),
        };
        // the check's column and the icon stand before the words
        let before = if self.icon.is_empty() {
            0.0
        } else {
            2.0 * (size::CHEVRON + size::S2)
        };
        (before + sign + words + key + check).max(why) + 2.0 * (size::S1 + size::S2)
    }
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

/// The icon that a row of the list of views names, from the set that the list can show (a new view adds its own).
fn lucide(name: &str) -> &'static str {
    const SET: [&str; 6] = [
        "files",
        "search",
        "git-branch",
        "play",
        "panel-left",
        "list-todo",
    ];
    SET.into_iter().find(|n| *n == name).unwrap_or("square")
}

/// The tag of the part of a [`Ui::menu_item`] that a click acts on.
pub const MENU_ROW: &str = "menu-row";

/// The blocks of ROW: its line, what a click acts on, and its reason.
fn menu_row_of(
    ui: &mut Ui,
    row: &MenuRow,
    lit: Option<State>,
    (cmd, arg): (&'static str, tafl::AnyObj),
) {
    if row.part {
        ui.row(|ui| {
            ui.row(|_| {})
                .width(Size::Fill(1.0))
                .height(Lp(1.0))
                .fill(Token::Border);
        })
        .pad(Pad::xy(0.0, size::S1))
        .height(Lp(size::MENU_RULE))
        .width(Size::Fill(1.0));
    }
    ui.row(|ui| {
        let mut b = ui.row(|ui| {
            let words = |ui: &mut Ui| {
                let mut words = ui.label(&row.words);
                words.width(Size::Fill(1.0)).cut();
                if row.danger {
                    words.colour(Token::Error);
                }
            };
            match &row.sign {
                None if row.icon.is_empty() => words(ui),
                None => {
                    let (icon, on) = (row.icon.clone(), row.on);
                    ui.row(|ui| {
                        ui.row(|ui| {
                            if on {
                                ui.icon(|_| Icon("check")).width(Lp(size::CHEVRON));
                            }
                        })
                        .width(Lp(size::CHEVRON));
                        ui.icon(move |_| Icon(lucide(&icon)))
                            .width(Lp(size::CHEVRON))
                            .colour(Token::Subtle);
                        words(ui);
                    })
                    .gap(Lp(size::S2))
                    .width(Size::Fill(1.0))
                    .centre();
                }
                Some((sign, colour)) => {
                    ui.row(|ui| {
                        ui.disc(sign, *colour);
                        words(ui);
                    })
                    .gap(Lp(size::S2))
                    .width(Size::Fill(1.0))
                    .centre();
                }
            }
            if row.on && row.icon.is_empty() {
                ui.icon(|_| Icon("check")).width(Lp(size::CHEVRON));
            }
            if !row.key.is_empty() {
                // the words of a row stay when what is after them is long
                ui.label(&row.key)
                    .style(Style::Small)
                    .colour(Token::Subtle)
                    .strong_selected()
                    .share(0.6);
            }
        });
        b.pad(Pad::xy(size::S2, 0.0))
            .gap(Lp(size::S6))
            .height(Lp(size::TREE_ROW))
            .width(Size::Fill(1.0))
            .centre()
            .round(Token::RChip)
            .tag(MENU_ROW)
            .press(cmd, Some(arg));
        if row.off && !row.read {
            b.disabled();
        }
        if let Some(state) = lit {
            b.shows(state);
        }
    })
    .pad(Pad::xy(size::S1, 0.0))
    .width(Size::Fill(1.0));
    if !row.why.is_empty() {
        ui.row(|ui| {
            ui.label(&row.why)
                .style(Style::Small)
                .colour(Token::Subtle)
                .width(Size::Fill(1.0))
                .cut();
        })
        .pad(Pad::xy(size::S3, 0.0))
        .height(Lp(size::MENU_WHY))
        .width(Size::Fill(1.0));
    }
}

impl Ui<'_> {
    /// A button that runs CMD, with the command's title.
    pub fn command_button(&mut self, cmd: &str) -> BlockRef<'_> {
        self.button_any(cmd, None)
    }
    /// A tree's row: indent, chevron column, icon, name, then the end column after a spacer. In too little room what
    /// stands beside the name (a folder, a value, a branch) is cut before the name.
    pub fn tree_row(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.first_kept()
            .pad(Pad::xy(size::TREE_PAD, 0.0))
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

    /// A list's row (an icon, a name, what it is, a key at the end). In too little room what it is goes before its name.
    pub fn list_row(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.first_kept()
            .pad(Pad::xy(size::S2, 0.0))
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

    /// The head of a view of the left panel: [`Ui::view_title`], then the view's chips and buttons. The title's own
    /// room at its left makes up the head's, so the words stand where a pane's title stands.
    pub fn view_head(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.pad(Pad {
            left: size::S1,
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

    /// The title of the view of the left panel: its name with a small arrow, a button that opens the list of the views
    /// (`panel.views`). Its tag says where the list stands.
    pub fn view_title(&mut self, words: impl Fn(&tafl::Rd) -> String + 'static) -> BlockRef<'_> {
        let mut b = self.row(move |ui| {
            ui.text(words).style(Style::Strong).cut();
            ui.icon(|_| Icon("chevron-down"))
                .width(Lp(size::CHEVRON))
                .colour(Token::Muted);
        });
        b.pad(Pad::xy(size::S2, 0.0))
            .gap(Lp(size::S1))
            .height(Lp(size::MENU_ROW))
            .centre()
            .round(Token::RBtn)
            .role(crate::Role::Button)
            .tag("panel-title")
            .press("panel.views", None);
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

    /// The line over a group of a list's rows that opens and closes: WORDS name the group, LINK says what a click does.
    pub fn group_line(
        &mut self,
        words: impl Fn(&Rd) -> String + 'static,
        link: impl Fn(&Rd) -> String + 'static,
    ) -> BlockRef<'_> {
        let mut b = self.row(move |ui| {
            ui.text(words)
                .style(Style::Section)
                .width(Size::Fill(1.0))
                .cut();
            ui.text(link).style(Style::Time).colour(Token::Accent);
        });
        b.pad(Pad {
            left: size::S2,
            top: 0.0,
            right: size::S2,
            bottom: size::CHOICE_GAP,
        })
        .gap(Lp(size::TREE_GAP))
        .height(Lp(size::TREE_ROW))
        .centre()
        .round(Token::RBtn);
        b
    }

    /// The one menu: ROWS over everything else in its window, as wide as its place and at most as high. Each row is a
    /// [`Ui::menu_item`]. NAME is what an assistive technology calls it; GROUP is its group and its tag.
    pub fn menu<T: tafl::Model>(
        &mut self,
        rows: tafl::List<T>,
        (name, group): (&str, &str),
        f: impl Fn(&mut Ui, tafl::Obj<T>) + 'static,
    ) -> BlockRef<'_> {
        let (name, group) = (name.to_owned(), group.to_owned());
        let mut b = self.card(crate::Level::Overlay, move |ui| {
            ui.list(rows, f)
                .label(&name)
                .role(crate::Role::Menu)
                .group(&group)
                .tag(&group)
                .width(Size::Fill(1.0))
                // the marked row is the app's, and it draws it
                .reader()
                .shrink()
                .autofocus();
        });
        b.pad(Pad::xy(0.0, size::S1))
            .width(Size::Fill(1.0))
            .round(Token::RPop);
        b
    }

    /// A row of a [`Ui::menu`]: ROW, in the state LIT when the pointer or the keys mark it. A click runs CMD with ARG; one
    /// that is off runs nothing. The part that a click acts on has the tag [`MENU_ROW`].
    pub fn menu_item(
        &mut self,
        row: impl Fn(&Rd) -> MenuRow + 'static,
        lit: impl Fn(&Rd) -> Option<State> + 'static,
        (cmd, arg): (&'static str, tafl::AnyObj),
    ) {
        let row = std::rc::Rc::new(row);
        let says = row.clone();
        self.item_row(
            move |r| {
                let row = says(r);
                let on = if row.on { "on" } else { "" };
                let parts = [row.words.as_str(), on, row.key.as_str(), row.why.as_str()];
                let parts = parts.into_iter().filter(|p| !p.is_empty());
                parts.collect::<Vec<_>>().join(", ")
            },
            move |ui| {
                ui.switch(
                    move |r| (row(r), lit(r)),
                    move |ui, (row, lit)| {
                        ui.column(|ui| menu_row_of(ui, row, *lit, (cmd, arg)))
                            .gap(Lp(0.0))
                            .width(Size::Fill(1.0));
                    },
                );
            },
        )
        .pad(Pad::default())
        .gap(Lp(0.0))
        .height(Size::Fit)
        .width(Size::Fill(1.0));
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

    /// A notice of one sentence, TEXT, that goes on in LINK: on its line, or under it when there is no room.
    pub fn notice_link(
        &mut self,
        icon: &'static str,
        tone: Tone,
        text: &str,
        link: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let text = text.to_owned();
        self.notice_box(icon, tone, move |ui| {
            ui.row(move |ui| {
                ui.label(&text).style(Style::Label).wrap();
                link(ui);
            })
            .gap(Lp(size::S1))
            .width(Size::Fill(1.0))
            .flow();
        })
    }

    fn notice_box(
        &mut self,
        icon: &'static str,
        tone: Tone,
        body: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        self.box_of(icon, Some(tone), body)
    }

    /// What is so with the thing that the pane shows, at its foot, and what the user can do about it: ACTIONS stand under
    /// the words, at their start. With no TONE nothing is wrong: the box has no tint.
    pub fn note(
        &mut self,
        icon: &'static str,
        tone: Option<Tone>,
        text: impl Fn(&Rd) -> String + 'static,
        actions: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        self.box_of(icon, tone, move |ui| {
            ui.column(move |ui| {
                ui.text(text)
                    .style(Style::Label)
                    .width(Size::Fill(1.0))
                    .wrap();
                ui.row(actions)
                    .gap(Lp(size::S2))
                    .pad(Pad {
                        // the icon's column and its gap are before the words
                        left: size::NOTICE_LEAD - size::CHEVRON - size::S2,
                        ..Pad::default()
                    })
                    .flow();
            })
            .width(Size::Fill(1.0))
            .gap(Lp(size::S2));
        })
    }

    fn box_of(
        &mut self,
        icon: &'static str,
        tone: Option<Tone>,
        body: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let colours = tone.map(Tone::colours);
        let colour = colours.map_or(Token::Muted, |c| c.0);
        let mut b = self.row(move |ui| {
            ui.icon(move |_| Icon(icon))
                .width(Lp(size::CHEVRON))
                .height(Lp(size::KEY))
                .colour(colour);
            body(ui);
        });
        b.pad(Pad::xy(size::NOTICE_SIDE, size::NOTICE_PAD))
            .gap(Lp(size::S2))
            .ring_current()
            .round(Token::RBtn);
        if let Some((_, tint)) = colours {
            b.fill(tint);
        }
        b
    }

    /// What a program said, line by line, in a box of small code.
    pub fn code_box(&mut self, lines: impl Fn(&Rd) -> Vec<String> + 'static) -> BlockRef<'_> {
        let mut b = self.column(move |ui| {
            ui.switch(lines, |ui, lines| {
                for line in lines {
                    ui.label(line)
                        .style(Style::SmallCode)
                        .width(Size::Fill(1.0))
                        .wrap();
                }
            });
        });
        b.pad(Pad::xy(size::S2, size::TREE_PAD))
            .fill(Token::Control)
            .round(Token::RBtn);
        b
    }

    /// The lines LINES of small code, which are only read: as high as they are, and at most MOST high. When there are more,
    /// a line under them says how many, with a button that runs MORE to go on, and its KEY while KEYS says that the list
    /// has them. NAME is what an assistive technology calls the list, and GROUP its group and its tag. The state says how
    /// many lines follow, and whether not all of them have room.
    pub fn code_reader<T: tafl::Model>(
        &mut self,
        lines: tafl::List<T>,
        most: f32,
        (name, group): (&str, &str),
        (more, key): (&'static str, &'static str),
        keys: impl Fn(&Rd) -> bool + 'static,
        f: impl Fn(&mut Ui, tafl::Obj<T>) + 'static,
    ) -> tafl::State<(usize, bool)> {
        let (mut list, rest) = self.list_with_rest(lines, size::CODE_LINE, f);
        list.label(name)
            .group(group)
            .tag(group)
            .width(Size::Fill(1.0))
            .max_height(most)
            .reader();
        let keys = std::rc::Rc::new(keys);
        self.when(
            move |r| rest.get(r).1,
            move |ui| {
                let keys = keys.clone();
                ui.row(move |ui| {
                    ui.text(move |r| match rest.get(r).0 {
                        0 => "All lines shown".to_owned(),
                        1 => "1 more line".to_owned(),
                        n => format!("{n} more lines"),
                    })
                    .style(Style::LabelMedium)
                    .role(crate::Role::Status)
                    .width(Size::Fill(1.0))
                    .cut();
                    ui.switch(
                        move |r| (rest.get(r).0 > 0, keys(r)),
                        move |ui, (on, keys)| {
                            if *on {
                                let mut b = ui.command_button(more);
                                b.words("Show more").small();
                                if *keys {
                                    b.key_hint(key);
                                }
                            }
                        },
                    );
                })
                .gap(Lp(size::S2))
                .height(Lp(size::BUTTON_SMALL))
                .width(Size::Fill(1.0))
                .centre();
            },
        );
        rest
    }

    /// A key as its cap with what it does after it, in a box with a tint of its own.
    pub fn key_words(&mut self, key: &str, words: &str) -> BlockRef<'_> {
        let (key, words) = (key.to_owned(), words.to_owned());
        let mut b = self.row(move |ui| {
            ui.keycap_in(Token::Muted, move |_| key.clone());
            ui.label(&words).style(Style::Label).colour(Token::Muted);
        });
        b.gap(Lp(size::S1)).centre();
        b
    }

    /// The box of a question that waits for the user's answer: the ring says that it has the keys.
    pub fn ask_box(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.column(f);
        b.pad(Pad::all(size::ASK_PAD))
            .fill(Token::AttentionTint)
            .ring_current()
            .colour(Token::Attention)
            .focus_within()
            .round(Token::RBtn);
        b
    }

    /// A row of buttons at the foot of a pane, that goes on in more lines when the pane is narrow.
    pub fn foot_buttons(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.row(f);
        b.gap(Lp(size::S2))
            .pad(Pad {
                left: size::S2,
                top: 0.0,
                right: size::S2,
                bottom: size::S2,
            })
            .flow();
        b
    }

    /// A line at the foot of a pane with a rule over it: what is so in another place, and a button that goes there.
    pub fn foot_line(&mut self, f: impl FnOnce(&mut Ui)) -> BlockRef<'_> {
        let mut b = self.column(move |ui| {
            ui.row(|_| {})
                .width(Size::Fill(1.0))
                .height(Lp(1.0))
                .fill(Token::BorderSubtle);
            ui.row(f)
                .pad(Pad::xy(size::CHEVRON, 0.0))
                .gap(Lp(size::S2))
                .height(Lp(size::FOOT - 1.0))
                .width(Size::Fill(1.0))
                .centre();
        });
        b.width(Size::Fill(1.0));
        b
    }

    /// A question over a pane, with the pane still there around it, TOP under its top: TITLE, what it is about, and its
    /// buttons at the end edge. It is in a [`Ui::stack`] over the pane's own column.
    pub fn dialog(
        &mut self,
        tag: &str,
        title: &str,
        top: f32,
        body: impl Fn(&mut Ui) + 'static,
        buttons: impl Fn(&mut Ui) + 'static,
    ) {
        self.dialog_over(tag, title, top, None, body, buttons);
    }

    /// [`Ui::dialog`] with an x at the end of its title, which runs CLOSE.
    pub fn dialog_with_x(
        &mut self,
        tag: &str,
        title: &str,
        top: f32,
        close: &'static str,
        body: impl Fn(&mut Ui) + 'static,
        buttons: impl Fn(&mut Ui) + 'static,
    ) {
        self.dialog_over(tag, title, top, Some(close), body, buttons);
    }

    fn dialog_over(
        &mut self,
        tag: &str,
        title: &str,
        top: f32,
        close: Option<&'static str>,
        body: impl Fn(&mut Ui) + 'static,
        buttons: impl Fn(&mut Ui) + 'static,
    ) {
        let (tag, title) = (tag.to_owned(), title.to_owned());
        let parts = std::rc::Rc::new((body, buttons));
        self.room(&[size::DIALOG + 2.0 * size::S4], &[], move |ui, now| {
            ui.switch(
                move |r| now.get(r).0,
                move |ui, wide| {
                    let width = if *wide > 0 {
                        Size::Fixed(Lp(size::DIALOG))
                    } else {
                        Size::Fill(1.0)
                    };
                    let (parts, title) = (parts.clone(), title.clone());
                    let tag = tag.clone();
                    ui.row(move |ui| {
                        if width != Size::Fill(1.0) {
                            ui.spacer();
                        }
                        ui.card(crate::Level::Modal, move |ui| {
                            let head = |ui: &mut Ui| {
                                ui.label(&title)
                                    .style(Style::State)
                                    .width(Size::Fill(1.0))
                                    .wrap();
                            };
                            match close {
                                None => head(ui),
                                Some(close) => {
                                    ui.row(|ui| {
                                        head(ui);
                                        ui.icon_button(Icon("x"), "Close", close);
                                    })
                                    .width(Size::Fill(1.0))
                                    .centre();
                                }
                            }
                            (parts.0)(ui);
                            ui.row(|ui| (parts.1)(ui))
                                .gap(Lp(size::S2))
                                .pad(Pad {
                                    top: size::S4,
                                    ..Pad::default()
                                })
                                .flow_end();
                        })
                        .pad(Pad::all(size::S4))
                        .width(width)
                        .role(crate::Role::Alert)
                        .label("Question")
                        .tag(&tag);
                        if width != Size::Fill(1.0) {
                            ui.spacer();
                        }
                    });
                },
            );
        })
        .pad(Pad {
            left: size::S4,
            top,
            right: size::S4,
            bottom: 0.0,
        });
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

    /// [`Ui::centred_state`] with a TITLE over the SENTENCE, and what to do (ACTIONS) under it.
    pub fn centred_end(
        &mut self,
        icon: &'static str,
        title: &str,
        sentence: &str,
        actions: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        let (title, sentence) = (title.to_owned(), sentence.to_owned());
        let mut b = self.column(move |ui| {
            ui.spacer();
            ui.row(move |ui| {
                ui.spacer();
                ui.icon(move |_| Icon(icon))
                    .width(Lp(size::STATE_ICON))
                    .height(Lp(size::STATE_ICON))
                    .colour(Token::Subtle);
                ui.spacer();
            })
            .pad(Pad {
                bottom: size::TREE_PAD,
                ..Pad::default()
            });
            for (words, style, colour) in [
                (title, Style::State, Token::Fg),
                (sentence, Style::Label, Token::Muted),
            ] {
                ui.row(move |ui| {
                    ui.spacer();
                    ui.label(&words)
                        .style(style)
                        .colour(colour)
                        .role(crate::Role::Status)
                        .cut();
                    ui.spacer();
                });
            }
            ui.row(move |ui| {
                ui.spacer();
                actions(ui);
                ui.spacer();
            })
            .pad(Pad {
                top: size::CHOICE_PAD,
                ..Pad::default()
            });
            ui.spacer();
        });
        b.gap(Lp(size::S1))
            .pad(Pad::xy(size::S4, 0.0))
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
        b
    }

    /// How far something is: DONE of OF, as a line.
    pub fn progress(&mut self, done: u32, of: u32) -> BlockRef<'_> {
        self.progress_in(done, of, Token::Accent)
    }

    /// [`Ui::progress`] of something that does not move now (a download that failed): the line is grey.
    pub fn progress_still(&mut self, done: u32, of: u32) -> BlockRef<'_> {
        self.progress_in(done, of, Token::Muted)
    }

    fn progress_in(&mut self, done: u32, of: u32, ink: Token) -> BlockRef<'_> {
        let done = done.min(of);
        let mut b = self.row(move |ui| {
            if done > 0 {
                ui.row(|_| {})
                    .width(Size::Fill(done as f32))
                    .height(Lp(size::PROGRESS))
                    .fill(ink)
                    .round(Token::RChip);
            }
            if of > done {
                ui.row(|_| {}).width(Size::Fill((of - done) as f32));
            }
        });
        b.height(Lp(size::PROGRESS))
            .width(Size::Fill(1.0))
            .fill(Token::Control)
            .ring_current()
            .round(Token::RChip)
            .label(&format!("{done} of {of}"));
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
        self.empty_state_of(icon, title, |ui| ui.text(sentence), actions)
    }

    /// [`Ui::empty_state`] with a sentence of several looks: a path in it is code.
    pub fn empty_state_rich(
        &mut self,
        icon: &'static str,
        title: &str,
        sentence: &[(Ink, String)],
        actions: impl FnOnce(&mut Ui),
    ) -> BlockRef<'_> {
        self.empty_state_of(icon, title, |ui| ui.rich(sentence), actions)
    }

    fn empty_state_of(
        &mut self,
        icon: &'static str,
        title: &str,
        sentence: impl for<'a, 'b> FnOnce(&'a mut Ui<'b>) -> BlockRef<'a>,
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
            sentence(ui).style(Style::Label).colour(Token::Muted).wrap();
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
