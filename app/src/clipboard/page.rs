//! What the Clipboard view draws: its models and its layout (docs/guide/clipboard.md). [`super::view`] is the one writer of
//! the models; nothing here decides anything but where a part stands.
//!
//! The parts change with the room of the tile: from [`COLUMNS`] wide and [`INLINE`] high the text of the piece stands below
//! the list; else it takes the place of the list when the user asks for it. The filters and the projects are in one row,
//! in two, or behind one button.

use std::cell::Cell;
use std::rc::Rc;

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::view::{Deco, Ranged, TextPos, ViewModel};
use mynd::{BlockRef, Obj, Pad, Role, Size, Style, Ui};
use tafl::{List, Rd, State};

use super::rows::Filter;
use crate::models::Keep;
use crate::parts::{ENTER, SIDE, Says, error_sign, foot_row, foot_says, heading, out, rule};

/// From here on the filters are not behind a button.
const CHOICES: f32 = 420.0;
/// From here on the filters and the projects are in one row.
const ONE_ROW: f32 = 480.0;
/// From here on the rows have columns, and there is room for the text of the piece below the list.
const COLUMNS: f32 = 720.0;
/// The height that the text of the piece needs beside a list that is of use.
const INLINE: f32 = 420.0;

/// The width of the column of the lines, of the origin, of an origin where there are no columns, and of the time.
const LINES: f32 = 52.0;
const ORIGIN: f32 = 176.0;
const ORIGIN_MOST: f32 = 118.0;
const TIME: f32 = 34.0;
/// The width of the switch's words.
const SWITCH: f32 = 530.0;
/// The room of a blank in a small text.
const WORD_GAP: f32 = 3.0;

tafl::model! {
    /// A row as it is drawn.
    pub struct PieceRow {
        /// The words over it, when it is the first of a group.
        pub heading: String,
        pub icon: &'static str,
        /// Its text is a name or a word of the editor, not a code.
        pub named: bool,
        /// The user deleted it, and it can come back.
        pub gone: bool,
        pub text: String,
        /// What the search found in the text, as bytes from and to.
        pub marks: Keep<Vec<(usize, usize)>>,
        pub lines: String,
        pub origin: String,
        /// The origin is cut where there are no columns.
        pub long: bool,
        pub time: String,
        /// What a screen reader says for it.
        pub says: String,
        /// The box of its mark: 0 is an empty one, else its number; or one of the two constants below.
        pub mark: u64,
    }
}

tafl::model! {
    /// What the view shows beside the rows.
    pub struct Page {
        /// There is no piece at all.
        pub empty: bool,
        /// Why the list has no row (empty: it has rows), and what the user can know about that.
        pub none: String,
        pub none_more: String,
        /// The History may have what the search does not find.
        pub look_in: bool,
        /// The place of the filter in [`Filter::ALL`], and whether only this project shows.
        pub filter: u64,
        pub here: bool,
        /// What is not kept now and why (empty: nothing is wrong), and whether the user can end that.
        pub strip: String,
        pub paused: bool,
        /// The text of the piece: another number is another text, 0 is none; its lines that show; the number of its first
        /// line in its file.
        pub text_no: u64,
        pub text_rows: u64,
        /// The height of one line, in hundredths of a logical px.
        pub line_high: u64,
        pub first_line: u64,
        /// Where the piece is from and when, and whether that place can be shown.
        pub from: String,
        pub when: String,
        pub place: bool,
        /// What the user has to know about the piece before a paste, and whether it says that something failed.
        pub note: String,
        pub note_failed: bool,
        /// The note says that a history has the text: it can be deleted there too.
        pub everywhere: bool,
        /// The button that does the first thing: its words, its command, and whether it does nothing now.
        pub act: String,
        pub act_cmd: &'static str,
        pub act_off: bool,
        /// No piece is selected, or its text is not kept.
        pub no_text: bool,
        /// The question before a pinned piece, all pieces or an edit go (nothing: there is none), and the words of its two
        /// answers: the one that changes nothing first.
        pub asks: Says,
        pub asks_no: &'static str,
        pub asks_yes: &'static str,
        /// The newest copy of other programs is taken when the user comes back.
        pub outside: bool,
        /// What the desktop lets drgnx see.
        pub desktop: String,
        /// The filters show, though the tile is narrow; the text shows in the place of the list; the other acts show.
        pub filters_open: bool,
        pub text_open: bool,
        pub more_open: bool,
        /// What a screen reader says now; it is on no picture.
        pub said: String,
        /// The keys that the buttons show.
        pub place_key: String,
        pub delete_key: String,
        pub back_key: String,
        /// The foot of the small list: the last paste can be replaced, the lines get the indent of the place, the list only
        /// shows where the user is, and the keys.
        pub replace: bool,
        pub indent: bool,
        pub passive: bool,
        pub older_key: String,
        pub indent_key: String,
        pub replace_key: String,
        /// The key of the first button, and the keys of the edit and the pin.
        pub act_key: String,
        pub edit_key: String,
        pub pin_key: String,
        /// The selected piece is pinned; some piece has a mark; the user edits the text; the user gives a name.
        pub pinned: bool,
        pub has_marks: bool,
        pub editing: bool,
        pub naming: bool,
    }
}

impl PieceRow {
    /// The `mark` while no row has a mark.
    pub(super) const NO_BOXES: u64 = u64::MAX;
    /// The `mark` of a row that cannot have one, beside rows that have a box.
    pub(super) const NO_BOX: u64 = u64::MAX - 1;
}

tafl::model! {
    /// A place in the text of the piece that the search found.
    pub struct Mark {
        pub from: TextPos,
        pub to: TextPos,
    }
}

impl Ranged for Mark {
    fn range(it: Obj<Self>, r: &Rd) -> (TextPos, TextPos) {
        (it.from(r), it.to(r))
    }
}

impl mynd::Present for PieceRow {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        piece_row(ui, it, Ends::Short);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        // no agent and no extension reads a piece
        c.user_only();
    }
}

/// The models of one view. They stay when the view closes, for the next one.
#[derive(Clone)]
pub(super) struct Core {
    pub page: Obj<Page>,
    pub rows: List<PieceRow>,
    pub marks: List<Mark>,
    /// The text of the search field.
    pub words: State<String>,
    /// The text of the field for a name.
    pub name: State<String>,
    /// The view of the text of the piece.
    pub text: Rc<Cell<Option<Obj<ViewModel>>>>,
}

/// What the search and the filters of the view of tab TAB are called, and the group of its field and its list.
pub(super) fn tag(tab: u64) -> String {
    format!("clipboard:{tab}")
}

/// The tag of the list.
pub(super) fn list(tab: u64) -> String {
    format!("clipboard:{tab}:list")
}

/// The tag of the list when the text of the piece is not below it.
pub(super) fn alone(tab: u64) -> String {
    format!("clipboard:{tab}:alone")
}

/// The tag of the buttons of the foot.
pub(super) fn button(tab: u64) -> String {
    format!("clipboard:{tab}:button")
}

/// The tag and the group of the field for a name.
pub(super) fn name(tab: u64) -> String {
    format!("clipboard:{tab}:name")
}

/// The view of tab TAB, as the document NAME.
pub(super) fn install(docs: &mut mynd::Documents, name: &str, tab: u64, core: &Core) {
    let core = core.clone();
    docs.register(name, move |ui, _| {
        let core = core.clone();
        ui.room(&[CHOICES, ONE_ROW, COLUMNS], &[INLINE], move |ui, now| {
            let p = core.page;
            let (words, group) = (core.words, tag(tab));
            ui.switch(
                move |r| (now.get(r).0, p.filters_open(r)),
                move |ui, (wide, open)| head(ui, p, words, &group, (*wide, *open)),
            );
            strip(ui, p, tag(tab));
            middle(ui, &core, tab, now);
            ui.switch(
                move |r| (!p.note(r).is_empty(), p.note_failed(r)),
                move |ui, (shows, failed)| {
                    if !shows {
                        return;
                    }
                    let failed = *failed;
                    ui.row(move |ui| {
                        note(ui, p, failed).wrap();
                        ui.when(
                            move |r| p.everywhere(r),
                            move |ui| {
                                ui.label("Delete it everywhere\u{2026}")
                                    .style(Style::LinkSmall)
                                    .press("clipboard.delete-everywhere", None);
                            },
                        );
                    })
                    .pad(Pad::xy(SIDE, size::S1))
                    .gap(Lp(if failed { size::S2 } else { size::S3 }))
                    .centre()
                    .width(Size::Fill(1.0));
                },
            );
            let core = core.clone();
            ui.when(
                move |r| !p.empty(r),
                move |ui| {
                    rule(ui);
                    let core = core.clone();
                    ui.switch(
                        move |r| (Foot::of(p, r, now.get(r).0 == 0), p.back_key(r)),
                        move |ui, (what, back)| foot(ui, &core, tab, what, back),
                    );
                },
            );
            ui.text(move |r| p.said(r))
                .role(Role::Status)
                .width(Lp(0.0))
                .height(Lp(0.0));
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0))
        .user_only();
        Ok(())
    });
}

/// The search, the filters and the projects. WIDE is how many steps of width the tile has; OPEN: the user opened the
/// filters of a narrow one.
fn head(ui: &mut Ui, p: Obj<Page>, words: State<String>, group: &str, (wide, open): (usize, bool)) {
    let group = group.to_owned();
    ui.column(move |ui| {
        let tag = group.clone();
        ui.row(move |ui| {
            let of = tag.clone();
            ui.field_box(move |ui| {
                ui.icon(|_| mynd::Icon("search"))
                    .width(Lp(size::CHEVRON))
                    .colour(T::Subtle);
                let hint = if wide == 0 {
                    "Search"
                } else {
                    "Search text, name, file or project"
                };
                ui.input(words)
                    .label("Search the clipboard")
                    .hint(hint)
                    .group(&of)
                    .tag(&of)
                    .plain()
                    .width(Size::Fill(1.0));
            })
            .width(Size::Fill(1.0));
            if wide == 0 {
                filter_button(ui, p, &tag);
            }
        })
        .gap(Lp(size::S2))
        .centre();
        let tag = group.as_str();
        match wide {
            0 if !open => {}
            0 | 1 => {
                ui.row(|ui| filters(ui, p, tag));
                ui.row(|ui| projects(ui, p, tag));
            }
            _ => {
                ui.row(|ui| {
                    filters(ui, p, tag);
                    ui.spacer();
                    projects(ui, p, tag);
                });
            }
        }
    })
    .pad(Pad {
        left: size::S2,
        top: size::S2,
        right: size::S2,
        bottom: 6.0,
    })
    .gap(Lp(size::S2))
    .width(Size::Fill(1.0));
}

/// The word of FILTER on its part, and the command that chooses it.
pub(super) fn part(filter: Filter) -> (&'static str, &'static str) {
    match filter {
        Filter::All => ("clipboard.filter-all", "All"),
        Filter::Copied => ("clipboard.filter-copied", "Copied"),
        Filter::Deleted => ("clipboard.filter-deleted", "Deleted"),
        Filter::Outside => ("clipboard.filter-outside", "From outside"),
        Filter::Pinned => ("clipboard.filter-pinned", "Pinned"),
    }
}

fn filters(ui: &mut Ui, p: Obj<Page>, tag: &str) {
    let parts = Filter::ALL.map(part);
    ui.choice("Filter", &parts, move |r| p.filter(r) as usize)
        .tag(tag);
}

fn projects(ui: &mut Ui, p: Obj<Page>, tag: &str) {
    let parts = [
        ("clipboard.all-projects", "All projects"),
        ("clipboard.this-project", "This project"),
    ];
    ui.choice("Projects", &parts, move |r| usize::from(p.here(r)))
        .tag(tag);
}

/// The filters of a narrow tile: the words of what is on. It looks pressed while they show.
fn filter_button(ui: &mut Ui, p: Obj<Page>, tag: &str) {
    let tag = tag.to_owned();
    ui.switch(
        move |r| (p.filter(r), p.here(r), p.filters_open(r)),
        move |ui, (at, here, open)| {
            let on = part(Filter::ALL[*at as usize % Filter::ALL.len()]).1;
            let on = if *here {
                format!("{on}, this project")
            } else {
                on.to_owned()
            };
            let (surface, ring) = if *open {
                (T::Sel, T::Focus)
            } else {
                (T::Control, T::Border)
            };
            ui.row(move |ui| {
                ui.label(&on).style(Style::Control);
                ui.icon(|_| mynd::Icon("chevron-down"))
                    .width(Lp(size::CHEVRON))
                    .colour(T::Muted);
            })
            .pad(Pad {
                left: 10.0,
                top: 0.0,
                right: size::S2,
                bottom: 0.0,
            })
            .gap(Lp(size::S2))
            .height(Lp(size::FIELD))
            .centre()
            .fill(surface)
            .ring(ring)
            .round(T::RBtn)
            .label("Filters")
            .tag(&tag)
            .press("clipboard.filters", None);
        },
    );
}

/// What is not kept now, and why.
fn strip(ui: &mut Ui, p: Obj<Page>, tag: String) {
    ui.switch(
        move |r| (!p.strip(r).is_empty(), p.paused(r)),
        move |ui, (shows, paused)| {
            if !shows {
                return;
            }
            let (paused, tag) = (*paused, tag.clone());
            ui.row(move |ui| {
                ui.icon(|_| mynd::Icon("info"))
                    .width(Lp(size::CHEVRON))
                    .colour(T::Info);
                ui.text(move |r| p.strip(r))
                    .style(Style::LabelStrong)
                    .role(Role::Status)
                    .width(Size::Fill(1.0))
                    .wrap();
                if paused {
                    ui.command_button("history.pause")
                        .words("Keep again")
                        .small()
                        .tag(&tag);
                }
            })
            .pad(Pad::xy(size::S3, if paused { 6.0 } else { size::S2 }))
            .gap(Lp(size::S2))
            .centre()
            .width(Size::Fill(1.0))
            .rule_below(T::BorderSubtle);
        },
    );
}

/// The way back from the text of the piece in the place of the list.
fn back_to_list(ui: &mut Ui, p: Obj<Page>) {
    ui.row(move |ui| {
        ui.row(move |ui| {
            ui.icon(|_| mynd::Icon("chevron-left"))
                .width(Lp(size::CHEVRON))
                .colour(T::Muted);
            ui.label("Back to the list").style(Style::Control);
            ui.when(
                move |r| !p.back_key(r).is_empty(),
                move |ui| {
                    ui.keycap_of(move |r| p.back_key(r));
                },
            );
        })
        .pad(Pad::xy(size::S1, 0.0))
        .gap(Lp(size::S2))
        .height(Lp(size::FIELD))
        .centre()
        .round(T::RBtn)
        .press("clipboard.text-back", None);
    })
    .pad(Pad::xy(size::S2, 0.0));
}

/// What the user has to know about the piece, at the end of a row: with the sign of an error when it says that something
/// FAILED, else as a remark.
pub(super) fn note<'a>(ui: &'a mut Ui, p: Obj<Page>, failed: bool) -> BlockRef<'a> {
    if failed {
        error_sign(ui);
    }
    let (style, role) = if failed {
        (Style::LabelStrong, Role::Alert)
    } else {
        (Style::Small, Role::Status)
    };
    let mut words = ui.text(move |r| p.note(r));
    words.style(style).role(role).width(Size::Fill(1.0));
    if failed {
        words.wrap();
    }
    words
}

/// The list with the text of the piece, or what stands there when there is none.
fn middle(ui: &mut Ui, core: &Core, tab: u64, now: State<(usize, usize)>) {
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    enum Shows {
        Empty,
        None,
        /// The text of the piece in the place of the list.
        Text,
        /// The list, with columns, and with the text below it.
        List(bool, bool),
    }
    let (p, core) = (core.page, core.clone());
    ui.switch(
        move |r| {
            let (wide, high) = now.get(r);
            let columns = wide == 3;
            let below = columns && high == 1;
            if p.empty(r) {
                Shows::Empty
            } else if !p.none(r).is_empty() {
                Shows::None
            } else if !below && p.text_open(r) {
                Shows::Text
            } else {
                Shows::List(columns, below)
            }
        },
        move |ui, shows| match *shows {
            Shows::Empty => empty(ui, p, now),
            Shows::None => none(ui, p),
            Shows::Text => {
                // an edit has its own way out, in the foot
                ui.when(move |r| !p.editing(r), move |ui| back_to_list(ui, p));
                text(ui, &core, false);
            }
            Shows::List(columns, below) => {
                let (group, tag) = (tag(tab), if below { list(tab) } else { alone(tab) });
                let rows = core.rows;
                ui.column(move |ui| {
                    let shows = if columns { Ends::Columns } else { Ends::Short };
                    ui.list(rows, move |ui, it| piece_row(ui, it, shows))
                        .label("Pieces")
                        .group(&group)
                        .tag(&tag)
                        .letters_to_field()
                        .width(Size::Fill(1.0))
                        .height(Size::Fill(1.0));
                })
                .pad(Pad {
                    left: 0.0,
                    top: if columns { 2.0 } else { 6.0 },
                    right: 0.0,
                    bottom: 6.0,
                })
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
                if below {
                    text(ui, &core, true);
                }
            }
        },
    );
}

/// The row IT, with the heading of its group over it when it is the first of one.
pub(super) fn piece_row(ui: &mut Ui, it: Obj<PieceRow>, shows: Ends) {
    ui.column(move |ui| {
        ui.when(
            move |r| !it.heading(r).is_empty(),
            move |ui| heading(ui, move |r| it.heading(r)),
        );
        ui.row(move |ui| {
            ui.item_row(
                move |r| it.says(r),
                move |ui| {
                    ui.switch(
                        move |r| {
                            (
                                it.icon(r),
                                it.named(r),
                                it.gone(r),
                                it.marks(r).0,
                                it.mark(r),
                            )
                        },
                        move |ui, (icon, named, gone, marks, mark)| {
                            match *mark {
                                PieceRow::NO_BOXES => {}
                                PieceRow::NO_BOX => {
                                    ui.row(|_| {}).width(Lp(size::MARK));
                                }
                                n => {
                                    let n = (n > 0).then_some(n as usize);
                                    ui.mark_box(n, "clipboard.mark", Some(it.erase()));
                                }
                            }
                            let icon = *icon;
                            ui.icon(move |_| mynd::Icon(icon))
                                .width(Lp(size::CHEVRON))
                                .colour(T::Subtle)
                                .strong_selected();
                            let mut text = ui.text(move |r| it.text(r));
                            text.width(Size::Fill(1.0)).cut().marks(marks);
                            if !named {
                                text.style(Style::ListCode);
                            }
                            if *gone {
                                text.colour(T::Muted).strong_selected();
                                ui.label("Bring back")
                                    .style(Style::Link)
                                    .press("clipboard.bring-back", Some(it.erase()));
                            }
                        },
                    );
                    ui.when(move |r| !it.gone(r), move |ui| ends(ui, it, shows));
                },
            )
            .width(Size::Fill(1.0))
            .height(Lp(size::TREE_ROW))
            .press("clipboard.choose", Some(it.erase()));
        })
        .pad(Pad::xy(6.0, 0.0))
        .width(Size::Fill(1.0));
    })
    .width(Size::Fill(1.0));
}

/// What stands at the right end of a row.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Ends {
    /// How many lines, from where and when, each in its column.
    Columns,
    /// The same with no columns: what is empty takes no room.
    Lines,
    /// From where and when.
    Short,
}

fn ends(ui: &mut Ui, it: Obj<PieceRow>, shows: Ends) {
    let origin = move |ui: &mut Ui, width: Option<f32>| {
        let mut b = ui.text(move |r| it.origin(r));
        b.style(Style::Small).strong_selected().cut();
        if let Some(w) = width {
            b.width(Lp(w));
        }
    };
    let time = move |ui: &mut Ui| {
        ui.row(move |ui| {
            ui.spacer();
            // five digits need a part of a px more, which is blank
            ui.text(move |r| it.time(r))
                .style(Style::Digits)
                .colour(T::Subtle)
                .strong_selected()
                .at_most(Lp(TIME));
        })
        .width(Lp(TIME));
    };
    if shows == Ends::Columns {
        ui.text(move |r| it.lines(r))
            .style(Style::Small)
            .strong_selected()
            .width(Lp(LINES));
        origin(ui, Some(ORIGIN));
        time(ui);
    } else {
        ui.when(
            move |r| shows == Ends::Lines && !it.lines(r).is_empty(),
            move |ui| {
                ui.text(move |r| it.lines(r))
                    .style(Style::Small)
                    .strong_selected();
            },
        );
        ui.switch(
            move |r| (!it.origin(r).is_empty(), it.long(r)),
            move |ui, (shows, long)| {
                if *shows {
                    origin(ui, long.then_some(ORIGIN_MOST));
                }
            },
        );
        ui.when(move |r| !it.time(r).is_empty(), time);
    }
}

/// The text of the piece and where it is from. BELOW the list it is as high as its lines, else it takes what there is. When
/// the user edits it, a ring shows that it takes keys.
fn text(ui: &mut Ui, core: &Core, below: bool) {
    let (p, marks, view) = (core.page, core.marks, core.text.clone());
    ui.switch(
        move |r| {
            (
                p.text_no(r),
                p.text_rows(r),
                p.line_high(r),
                p.first_line(r),
                p.editing(r),
            )
        },
        move |ui, (no, rows, line, first, editing)| {
            let view = view.get().filter(|_| *no != 0);
            if below && view.is_some() {
                rule(ui);
            }
            let high = if below {
                Size::Fixed(Lp((*rows * *line) as f32 / 100.0))
            } else {
                Size::Fill(1.0)
            };
            let (first, editing) = (*first as usize, *editing);
            let ring = !below || editing;
            if let Some(v) = view {
                let text = move |ui: &mut Ui| {
                    let mut b = ui.view(v).line_numbers_from(first);
                    if !editing {
                        b = b.read_only();
                    }
                    b.decorate(marks, Deco::Match)
                        .label("Text of the piece")
                        .width(Size::Fill(1.0))
                        .height(high);
                };
                let mut b = ui.column(move |ui| {
                    if !ring {
                        text(ui);
                        return;
                    }
                    // the text shows by its ring that it has the keys
                    ui.column(text)
                        .pad(Pad::xy(2.0, 2.0))
                        .ring(T::BorderSubtle)
                        .round(T::RBtn)
                        .focus_within()
                        .width(Size::Fill(1.0))
                        .height(if below { Size::Fit } else { Size::Fill(1.0) });
                });
                let side = if ring { size::S2 } else { 0.0 };
                b.pad(Pad {
                    left: side,
                    top: size::S2,
                    right: side,
                    bottom: size::S1,
                })
                .width(Size::Fill(1.0))
                .height(if below { Size::Fit } else { high });
            } else if !below {
                ui.row(|_| {}).height(high);
            }
        },
    );
    ui.when(
        move |r| !p.from(r).is_empty(),
        move |ui| {
            ui.row(move |ui| {
                ui.text(move |r| p.from(r)).style(Style::Small).cut();
                ui.text(move |r| p.when(r)).style(Style::Small);
                ui.when(
                    move |r| p.place(r),
                    move |ui| {
                        ui.row(move |ui| {
                            ui.label("Show the place")
                                .style(Style::LinkSmall)
                                .press("clipboard.show-place", None);
                            ui.when(
                                move |r| !p.place_key(r).is_empty(),
                                move |ui| {
                                    ui.keycap_of(move |r| p.place_key(r));
                                },
                            );
                        })
                        .pad(Pad {
                            left: size::S3 - WORD_GAP,
                            top: 0.0,
                            right: 0.0,
                            bottom: 0.0,
                        })
                        .gap(Lp(size::S3))
                        .centre();
                    },
                );
            })
            .pad(Pad {
                left: SIDE,
                top: size::S1,
                right: SIDE,
                bottom: 10.0,
            })
            .gap(Lp(WORD_GAP))
            .centre()
            .width(Size::Fill(1.0));
        },
    );
}

/// The list has no row for what the user asked.
pub(super) fn none(ui: &mut Ui, p: Obj<Page>) {
    ui.column(move |ui| {
        ui.spacer();
        for more in [false, true] {
            ui.row(move |ui| {
                ui.spacer();
                ui.text(move |r| if more { p.none_more(r) } else { p.none(r) })
                    .style(Style::Label)
                    .colour(if more { T::Subtle } else { T::Muted })
                    .role(Role::Status)
                    .wrap();
                ui.spacer();
            })
            .pad(Pad::xy(SIDE, 0.0))
            .width(Size::Fill(1.0));
        }
        ui.when(
            move |r| p.look_in(r),
            |ui| {
                ui.row(|ui| {
                    ui.spacer();
                    ui.command_button("clipboard.look-in-history")
                        .words("Look in History")
                        .flat()
                        .key_hint(ENTER);
                    ui.spacer();
                })
                .width(Size::Fill(1.0));
            },
        );
        ui.spacer();
    })
    .gap(Lp(size::S1))
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}

/// There is no piece yet.
fn empty(ui: &mut Ui, p: Obj<Page>, now: State<(usize, usize)>) {
    ui.column(move |ui| {
        ui.spacer();
        ui.row(|ui| {
            ui.spacer();
            ui.icon(|_| mynd::Icon("clipboard"))
                .width(Lp(size::STATE_ICON))
                .height(Lp(size::STATE_ICON))
                .colour(T::Subtle);
            ui.spacer();
        })
        .pad(Pad {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 6.0,
        });
        ui.row(|ui| {
            ui.spacer();
            ui.label("Nothing here yet").style(Style::State);
            ui.spacer();
        });
        ui.row(|ui| {
            ui.spacer();
            ui.label("What you copy, cut or delete comes here.")
                .style(Style::Label)
                .colour(T::Muted)
                .cut();
            ui.spacer();
        });
        ui.switch(
            move |r| now.get(r).0 == 3,
            move |ui, wide| {
                let wide = *wide;
                ui.row(move |ui| {
                    ui.spacer();
                    let mut b = ui.column(|ui| outside(ui, p));
                    if wide {
                        b.width(Lp(SWITCH));
                    } else {
                        b.width(Size::Fill(1.0));
                    }
                    ui.spacer();
                })
                .pad(Pad {
                    left: SIDE,
                    top: 26.0,
                    right: SIDE,
                    bottom: 0.0,
                })
                .width(Size::Fill(1.0));
            },
        );
        ui.spacer();
    })
    .gap(Lp(size::S1))
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}

/// The switch for the copies of other programs.
fn outside(ui: &mut Ui, p: Obj<Page>) {
    const WORDS: &str = "Also keep the newest copy of other programs when you come back to drgnx";
    rule(ui);
    ui.row(move |ui| {
        ui.toggle(WORDS, "clipboard.outside-switch", move |r| p.outside(r));
        ui.column(move |ui| {
            ui.label(WORDS)
                .style(Style::Medium)
                .width(Size::Fill(1.0))
                .wrap();
            ui.text(move |r| p.desktop(r))
                .style(Style::Label)
                .colour(T::Muted)
                .width(Size::Fill(1.0))
                .wrap();
        })
        .width(Size::Fill(1.0));
    })
    .pad(Pad {
        left: 0.0,
        top: 18.0,
        right: 0.0,
        bottom: 0.0,
    })
    .gap(Lp(SIDE));
}

/// What the foot has now.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Foot {
    /// The question before a pinned piece, all pieces or an edit go, with the words of its two answers; in a narrow tile.
    Question(Says, (&'static str, &'static str), bool),
    /// The field for a name.
    Name,
    /// The text of the piece is edited.
    Edit,
    /// The acts on the piece: in a narrow tile, and with those that show only when the user asks.
    Acts(bool, bool),
}

impl Foot {
    fn of(p: Obj<Page>, r: &Rd, narrow: bool) -> Foot {
        if !p.asks(r).is_nothing() {
            Foot::Question(p.asks(r), (p.asks_no(r), p.asks_yes(r)), narrow)
        } else if p.naming(r) {
            Foot::Name
        } else if p.editing(r) {
            Foot::Edit
        } else {
            Foot::Acts(narrow, p.more_open(r))
        }
    }
}

/// The buttons with the TAG, or a question or a field; BACK is the key that goes out of these.
fn foot(ui: &mut Ui, core: &Core, tab: u64, what: &Foot, back: &str) {
    let (p, tag) = (core.page, button(tab));
    match what {
        Foot::Question(asks, (no, yes), narrow) => {
            let (no, yes, back) = (*no, *yes, back.to_owned());
            foot_says(ui, *narrow, asks, move |ui| {
                out(ui, "clipboard.delete-no", no, &back, &tag).autofocus();
                ui.command_button("clipboard.delete-yes")
                    .words(yes)
                    .tag(&tag);
            });
        }
        Foot::Name => {
            let (words, group, back) = (core.name, name(tab), back.to_owned());
            foot_row(ui, size::S2, move |ui| {
                ui.field_box(move |ui| name_field(ui, words, &group))
                    .width(Size::Fill(1.0));
                out(ui, "clipboard.back", "Cancel", &back, &tag);
                ui.command_button("clipboard.name-yes")
                    .words("Save the name")
                    .primary()
                    .key_hint(ENTER)
                    .tag(&tag);
            });
        }
        Foot::Edit => {
            let back = back.to_owned();
            foot_row(ui, size::S2, move |ui| {
                ui.spacer();
                out(ui, "clipboard.back", "Cancel", &back, &tag);
                main(ui, p, &tag);
            });
        }
        Foot::Acts(narrow, more) => acts(ui, p, &tag, (*narrow, *more)),
    }
}

/// The field with the name of the piece, WORDS.
pub(super) fn name_field(ui: &mut Ui, words: State<String>, group: &str) {
    ui.input(words)
        .label("Name of the piece")
        .hint("Name")
        .group(group)
        .tag(group)
        .plain()
        .width(Size::Fill(1.0));
}

/// The acts on the selected piece.
fn acts(ui: &mut Ui, p: Obj<Page>, tag: &str, (narrow, more): (bool, bool)) {
    if narrow && more {
        let tag = tag.to_owned();
        foot_row(ui, size::S2, move |ui| {
            ui.command_button("clipboard.copy")
                .words("Copy")
                .flat()
                .tag(&tag);
            let of = tag.clone();
            ui.when(
                move |r| p.place(r),
                move |ui| {
                    ui.command_button("clipboard.show-place")
                        .words("Show the place")
                        .flat()
                        .tag(&of)
                        .drop_order(2);
                },
            );
            edit(ui, p, &tag, false);
            pin(ui, p, &tag, false);
            delete(ui, p, &tag, false);
            ui.spacer();
        });
    }
    let tag = tag.to_owned();
    foot_row(ui, size::S2, move |ui| {
        if narrow {
            ui.spacer();
            let mut b = ui.icon_button(mynd::Icon("ellipsis"), "More", "clipboard.more");
            b.tag(&tag);
            if more {
                b.fill(T::Sel).ring(T::Focus).round(T::RBtn).colour(T::Fg);
            }
        } else {
            let of = tag.clone();
            ui.switch(
                move |r| (p.has_marks(r), p.no_text(r)),
                move |ui, (marks, off)| {
                    // with a mark, each row has its box
                    if !marks {
                        let mut b = ui.command_button("clipboard.mark");
                        b.words("Mark").flat().key_hint("Space").tag(&of);
                        b.drop_order(0);
                        if *off {
                            b.disabled();
                        }
                    }
                },
            );
            edit(ui, p, &tag, true);
            pin(ui, p, &tag, true);
            delete(ui, p, &tag, true);
            ui.spacer();
        }
        main(ui, p, &tag);
    });
}

/// The button that does the first thing.
fn main(ui: &mut Ui, p: Obj<Page>, tag: &str) {
    let tag = tag.to_owned();
    ui.switch(
        move |r| (p.act(r), p.act_cmd(r), p.act_off(r), p.act_key(r)),
        move |ui, (words, cmd, off, key)| {
            let mut b = ui.command_button(cmd);
            b.words(words).primary().cut().tag(&tag);
            if *off {
                // Enter is another button's then, or nobody's
                b.disabled();
            } else {
                b.key_hint(key);
            }
        },
    );
}

/// The flat button CMD with the WORDS and its KEY, which goes at ORDER when there is no room.
fn flat(
    ui: &mut Ui,
    (cmd, words): (&str, &str),
    key: &str,
    off: bool,
    order: Option<u32>,
    tag: &str,
) {
    let mut b = ui.command_button(cmd);
    b.words(words).flat().tag(tag);
    if !key.is_empty() {
        b.key_hint(key);
    }
    if let Some(order) = order {
        b.drop_order(order);
    }
    if off {
        b.disabled();
    }
}

fn edit(ui: &mut Ui, p: Obj<Page>, tag: &str, key: bool) {
    let tag = tag.to_owned();
    ui.switch(
        move |r| {
            (
                p.no_text(r),
                if key { p.edit_key(r) } else { String::new() },
            )
        },
        move |ui, (off, key)| {
            flat(ui, ("clipboard.edit", "Edit"), key, *off, Some(1), &tag);
        },
    );
}

fn pin(ui: &mut Ui, p: Obj<Page>, tag: &str, key: bool) {
    let tag = tag.to_owned();
    ui.switch(
        move |r| {
            let key = if key { p.pin_key(r) } else { String::new() };
            (p.no_text(r), key, p.pinned(r))
        },
        move |ui, (off, key, pinned)| {
            let words = if *pinned { "Unpin" } else { "Pin" };
            flat(ui, ("clipboard.pin", words), key, *off, Some(2), &tag);
        },
    );
}

fn delete(ui: &mut Ui, p: Obj<Page>, tag: &str, key: bool) {
    let tag = tag.to_owned();
    ui.switch(
        move |r| {
            (
                p.no_text(r),
                if key { p.delete_key(r) } else { String::new() },
            )
        },
        move |ui, (off, key)| {
            flat(ui, ("clipboard.delete", "Delete"), key, *off, None, &tag);
        },
    );
}
