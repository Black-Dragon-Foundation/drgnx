//! The document of the card: the field, the groups and the rows, or the rows alone, and what the keys do. The app marks
//! the rows: the field has the keys as long as the card is open.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::{State as Look, size};
use mynd::{Icon, Level, Pad, Role, Size, Style, Ui};
use tafl::{List, Obj, State};

use super::NAME;
use crate::models::Keep;

/// The height of the field's row, of the two lists, of the one list of a narrow window, of a heading and of the foot (the
/// approved card's).
const HEAD: f32 = 44.0;
pub(super) const TWO: f32 = 372.0;
pub(super) const ONE: f32 = 460.0;
const TITLE: f32 = 26.0;
const FOOT: f32 = 30.0;
/// The width of the groups, without the line at their right.
const GROUPS: f32 = 119.0;
/// The room around the line between two parts of the rows, and of the groups.
const PART: f32 = 5.0;

/// What stands above a row.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub(crate) enum Over {
    #[default]
    Nothing,
    /// A line: the row begins another part.
    Line,
    /// A heading, and what is said after it.
    Title(String, String),
}

/// A row of the card as it is drawn.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub(crate) struct Row {
    pub over: Over,
    /// Empty: it has none.
    pub icon: &'static str,
    pub words: String,
    /// The bytes of the words that were typed.
    pub marks: Vec<(usize, usize)>,
    /// What is said after its words: a folder, a group, or why it cannot run.
    pub detail: String,
    /// What stands at its end: a time.
    pub end: String,
    /// The caps of its key.
    pub keys: Vec<String>,
    pub off: bool,
    /// It opens more rows.
    pub more: bool,
    /// It is no row, but a sentence about them.
    pub note: bool,
}

/// A group as it is drawn.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub(crate) struct Group {
    pub words: String,
    /// A line stands above it.
    pub part: bool,
    /// Its rows show, and the mark is in the groups.
    pub on: bool,
    pub marked: bool,
}

/// What the card has below its field.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub(crate) enum Shape {
    /// The groups, and the rows of one.
    #[default]
    Two,
    /// One list, as high as the window lets it.
    One,
    /// What a text finds: as high as its rows.
    Found,
}

tafl::model! {
    /// A row, and whether it has the mark.
    pub struct Line {
        pub row: Keep<Row>,
        pub lit: bool,
    }
}

tafl::model! {
    /// A group of the commands.
    pub struct GroupLine {
        pub group: Keep<Group>,
    }
}

tafl::model! {
    /// The card beside its rows.
    pub struct Card {
        /// `>` stands before the field: it finds commands only.
        pub only: bool,
        /// What the empty field says.
        pub hint: String,
        pub shape: Keep<Shape>,
        /// Keys, and what they do.
        pub foot: Keep<Vec<(String, String)>>,
    }
}

/// The caps of the key KEY, as [`lykill::shown_chord`] says it.
pub(super) fn caps(key: &str) -> Vec<String> {
    let whole = key.replace("Page ", "Page\u{a0}");
    whole
        .split(' ')
        .filter(|k| !k.is_empty())
        .map(|k| match k {
            "Up" => "\u{2191}",
            "Down" => "\u{2193}",
            "Left" => "\u{2190}",
            "Right" => "\u{2192}",
            k => k,
        })
        .map(str::to_owned)
        .collect()
}

/// The document of CARD with its ROWS and its GROUPS, in DOCS.
pub(super) fn install(
    docs: &mut mynd::Documents,
    card: Obj<Card>,
    rows: List<Line>,
    groups: List<GroupLine>,
) {
    docs.register(NAME, move |ui, _| {
        let query = ui.state("query", String::new());
        ui.card(Level::Modal, move |ui| {
            ui.switch(
                move |r| (card.only(r), card.hint(r)),
                move |ui, (only, hint)| field(ui, query, *only, hint),
            );
            rule(ui, T::Border);
            ui.switch(
                move |r| card.shape(r).0,
                move |ui, shape| match shape {
                    Shape::Two => two(ui, rows, groups),
                    Shape::One => {
                        list(ui, rows).height(Lp(ONE));
                    }
                    Shape::Found => {
                        list(ui, rows).max_height(TWO);
                    }
                },
            );
            rule(ui, T::Border);
            ui.switch(move |r| card.foot(r).0, |ui, keys| foot(ui, keys));
        })
        .pad(Pad::default())
        .gap(Lp(0.0))
        .width(Size::Fill(1.0))
        .shrink()
        .label("Palette");
        Ok(())
    });
}

fn rule(ui: &mut Ui, colour: T) {
    ui.row(|_| {})
        .width(Size::Fill(1.0))
        .height(Lp(1.0))
        .fill(colour);
}

fn field(ui: &mut Ui, query: State<String>, only: bool, hint: &str) {
    let hint = hint.to_owned();
    ui.row(move |ui| {
        ui.icon(|_| Icon("search")).colour(T::Fg);
        if only {
            ui.label(">");
        }
        ui.input(query)
            .label("Type to filter")
            .hint(&hint)
            .group(NAME)
            .autofocus()
            .plain()
            .head()
            .large()
            .width(Size::Fill(1.0));
    })
    .pad(Pad::xy(size::CHEVRON, 0.0))
    .gap(Lp(size::MENU_GAP))
    .height(Lp(HEAD - 1.0))
    .width(Size::Fill(1.0))
    .centre();
}

fn two(ui: &mut Ui, rows: List<Line>, groups: List<GroupLine>) {
    ui.row(move |ui| {
        ui.column(move |ui| {
            ui.list(groups, group)
                .label("Groups")
                .group("palette-groups")
                .reader()
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
        })
        .pad(Pad::all(size::TREE_PAD))
        .width(Lp(GROUPS))
        .height(Size::Fill(1.0));
        ui.column(|_| {})
            .width(Lp(1.0))
            .height(Size::Fill(1.0))
            .fill(T::Border);
        list(ui, rows).height(Size::Fill(1.0));
    })
    .gap(Lp(0.0))
    .width(Size::Fill(1.0))
    .height(Lp(TWO))
    .shrink();
}

fn list<'a>(ui: &'a mut Ui, rows: List<Line>) -> mynd::ListBlock<'a> {
    let mut list = ui.list(rows, line);
    list.label("Files and commands")
        .role(Role::Menu)
        .group(NAME)
        .reader()
        .thumb()
        .shrink()
        .width(Size::Fill(1.0));
    list
}

fn group(ui: &mut Ui, it: Obj<GroupLine>) {
    ui.item_row(
        move |r| it.group(r).0.words,
        move |ui| {
            ui.switch(move |r| it.group(r).0, move |ui, g| group_blocks(ui, g, it));
        },
    )
    .pad(Pad::default())
    .gap(Lp(0.0))
    .height(Size::Fit)
    .width(Size::Fill(1.0));
}

fn group_blocks(ui: &mut Ui, g: &Group, it: Obj<GroupLine>) {
    ui.column(|ui| {
        if g.part {
            ui.row(|ui| rule(ui, T::Border))
                .pad(Pad::xy(size::CHOICE_GAP, size::TREE_PAD))
                .width(Size::Fill(1.0));
        }
        let mut row = ui.row(|ui| {
            let mut words = ui.label(&g.words);
            words.width(Size::Fill(1.0)).cut();
            if g.on {
                words.style(Style::Strong);
            } else {
                words.colour(T::Muted);
            }
        });
        row.pad(Pad::xy(size::S2, 0.0))
            .height(Lp(size::TREE_ROW))
            .width(Size::Fill(1.0))
            .centre()
            .press("palette.group", Some(it.erase()));
        if g.on {
            row.mark_left(T::Accent).shows(match g.marked {
                true => Look::Selected,
                false => Look::SelectedQuiet,
            });
        }
    })
    .gap(Lp(0.0))
    .width(Size::Fill(1.0));
}

fn line(ui: &mut Ui, it: Obj<Line>) {
    ui.item_row(
        move |r| {
            let row = it.row(r).0;
            let keys = row.keys.join(" ");
            let parts = [row.words, row.detail, row.end, keys];
            let parts = parts.into_iter().filter(|p| !p.is_empty());
            parts.collect::<Vec<_>>().join(", ")
        },
        move |ui| {
            ui.switch(
                move |r| (it.row(r).0, it.lit(r)),
                move |ui, (row, lit)| line_blocks(ui, row, *lit, it),
            );
        },
    )
    .pad(Pad::default())
    .gap(Lp(0.0))
    .height(Size::Fit)
    .width(Size::Fill(1.0));
}

fn line_blocks(ui: &mut Ui, row: &Row, lit: bool, it: Obj<Line>) {
    ui.column(|ui| {
        match &row.over {
            Over::Nothing => {}
            Over::Line => {
                ui.row(|ui| rule(ui, T::BorderSubtle))
                    .pad(Pad::xy(size::CHEVRON, PART))
                    .width(Size::Fill(1.0));
            }
            Over::Title(title, more) => title_line(ui, title, more),
        }
        let mut around = ui.row(|ui| words_line(ui, row, lit, it));
        around
            .pad(Pad::xy(size::TREE_PAD, 0.0))
            .width(Size::Fill(1.0));
    })
    .gap(Lp(0.0))
    .width(Size::Fill(1.0));
}

fn title_line(ui: &mut Ui, title: &str, more: &str) {
    ui.row(|ui| {
        let mut words = ui.label(title);
        words.style(Style::Section).cut();
        if !more.is_empty() {
            words.colour(T::Fg);
            ui.label(more).style(Style::Time).colour(T::Subtle);
        }
    })
    .pad(Pad {
        left: size::CHEVRON,
        top: size::S2,
        right: size::CHEVRON,
        bottom: size::CHOICE_GAP,
    })
    .gap(Lp(size::TREE_GAP))
    .height(Lp(TITLE))
    .width(Size::Fill(1.0));
}

fn words_line(ui: &mut Ui, row: &Row, lit: bool, it: Obj<Line>) {
    let mut b = ui.row(|ui| {
        if row.note {
            ui.label(&row.words)
                .colour(T::Muted)
                .role(Role::Status)
                .width(Size::Fill(1.0))
                .cut();
            return;
        }
        if !row.icon.is_empty() {
            let icon = Icon(row.icon);
            ui.icon(move |_| icon).colour(T::Subtle);
        }
        ui.label(&row.words).marks(&row.marks).marks_ink().cut();
        if !row.detail.is_empty() {
            let mut detail = ui.label(&row.detail);
            detail
                .style(Style::Small)
                .colour(T::Subtle)
                .strong_selected()
                .cut();
            if row.off {
                detail.why();
            }
        }
        ui.spacer();
        if !row.end.is_empty() {
            ui.label(&row.end)
                .style(Style::Small)
                .colour(T::Subtle)
                .strong_selected();
        }
        if !row.keys.is_empty() {
            ui.row(|ui| {
                for key in &row.keys {
                    ui.keycap(key);
                }
            })
            .gap(Lp(size::S1));
        }
        if row.more {
            ui.icon(|_| Icon("chevron-right")).colour(T::Subtle);
        }
    });
    b.pad(Pad::xy(size::S2, 0.0))
        .gap(Lp(size::MENU_GAP))
        .height(Lp(size::LIST_ROW))
        .width(Size::Fill(1.0))
        .centre()
        .round(T::RBtn);
    if row.note {
        return;
    }
    b.press("palette.run", Some(it.erase()));
    if row.off {
        b.disabled();
    }
    if lit {
        b.shows(Look::Selected);
    }
}

fn foot(ui: &mut Ui, keys: &[(String, String)]) {
    ui.row(|ui| {
        for (key, words) in keys {
            ui.row(|ui| {
                for cap in caps(key) {
                    ui.keycap(&cap);
                }
                ui.label(words).style(Style::Time).colour(T::Subtle);
            })
            .gap(Lp(size::S1))
            .centre();
        }
    })
    .pad(Pad::xy(size::CHEVRON, 0.0))
    .gap(Lp(size::CHEVRON))
    .height(Lp(FOOT - 1.0))
    .width(Size::Fill(1.0))
    .centre();
}
