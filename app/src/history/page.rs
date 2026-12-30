//! What a History view draws: its models and its layout. [`super::view`] is the one writer of the models. With room the
//! list stands at the right of the text; in a narrow pane a strip of one row above the text has the same.

use std::cell::Cell;
use std::rc::Rc;

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::view::ViewModel;
use mynd::{Obj, Pad, Role, Size, Style, Ui};
use tafl::{List, State};

use super::words::Mode;
use crate::parts::{ENTER, SIDE, Says, foot_row, foot_says, heading, out, rule};

/// From this width on the list stands beside the text (`history.css`, `.hl`).
const WIDE: f32 = 720.0;
const LIST: f32 = 320.0;
/// The time of a row, and the block that puts a row one step to the right (16 px with the gap after it): it is undone or a
/// part of the one above.
const TIME: f32 = 34.0;
const STEP: f32 = 8.0;
/// The most of a narrow row that the words have before the name of a file.
const NAMED: f32 = 0.6;
/// The strip of a narrow pane, the breadcrumb, and the question under a place that waits.
const STRIP: f32 = 34.0;
const CRUMBS: f32 = 26.0;
const QUESTION: f32 = 38.0;
/// Where the text of the picture starts, after its numbers and its signs.
const TEXT_AT: f32 = 53.0;
/// The room above the first line of a text (`.code`).
const ABOVE: f32 = 4.0;

/// The colours of the agents of a file, in the order that they came.
const AGENTS: [T; 6] = [T::A2, T::A3, T::A4, T::A5, T::A6, T::A1];

tafl::model! {
    /// A row, as it is drawn.
    pub struct HistoryRow {
        /// The day over it, when it is the first one of an older day.
        pub heading: String,
        pub time: String,
        /// The sign: an icon, or an agent with its number (empty: none).
        pub icon: &'static str,
        pub agent: String,
        pub colour: u64,
        pub words: String,
        pub more: String,
        /// It is one step to the right, and drawn quieter.
        pub inner: bool,
        pub quiet: bool,
        /// What stands under the last row (empty: nothing).
        pub note: String,
        pub says: String,
    }
}

tafl::model! {
    /// What the view shows beside the rows.
    pub struct Page {
        /// The file of the text, and what the text is: `as it was before 14:31`.
        pub path: String,
        pub name: String,
        pub was: String,
        /// The number of the text that shows (0: none).
        pub text_no: u64,
        /// The scope that is on, and whether the user can choose one.
        pub span: u64,
        pub spans: bool,
        pub mode: u64,
        /// The view changes no text: it has no choice of a mode.
        pub modes: bool,
        /// Why there is no row (empty: there are rows).
        pub none: String,
        pub none_more: String,
        /// What the user has to know of the picture and of the list, and whether it stands under the list: the last row of a
        /// short one has it.
        pub info: String,
        pub info_here: bool,
        pub count: String,
        pub count_rest: String,
        /// The key of the next place (empty: there is one place).
        pub next_key: String,
        /// Why the button does nothing, or what changed.
        pub why: String,
        pub act: String,
        /// The button in the strip of a narrow pane.
        pub act_short: String,
        pub act_off: bool,
        pub back_key: String,
        /// The question before a history is deleted (nothing: none).
        pub question: Says,
        /// Why a place waits for a choice (empty: none waits).
        pub ask: String,
        /// The selected row in the strip.
        pub time: String,
        pub words: String,
        /// The user asked for the rows of the strip that show only then.
        pub more_open: bool,
        /// What a screen reader says now.
        pub said: String,
    }
}

impl mynd::Present for HistoryRow {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        change_row(ui, it);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        // no agent and no extension reads what the user did
        c.user_only();
    }
}

/// The models of one view. They stay when the view closes, for the next one.
#[derive(Clone)]
pub(super) struct Core {
    pub page: Obj<Page>,
    pub rows: List<HistoryRow>,
    /// The words of the search.
    pub words: State<String>,
    /// The view of the picture.
    pub text: Rc<Cell<Option<Obj<ViewModel>>>>,
    /// Where the question of the place that waits stands in it: how far from its top, and how wide (0: it is out of
    /// sight), in tenths of a logical px.
    pub ask_at: State<(u64, u64)>,
}

pub(super) fn blank_row() -> HistoryRow {
    HistoryRow {
        heading: String::new(),
        time: String::new(),
        icon: "",
        agent: String::new(),
        colour: 0,
        words: String::new(),
        more: String::new(),
        inner: false,
        quiet: false,
        note: String::new(),
        says: String::new(),
    }
}

pub(super) fn blank_page() -> Page {
    Page {
        path: String::new(),
        name: String::new(),
        was: String::new(),
        text_no: 0,
        span: 1,
        spans: true,
        mode: 0,
        modes: true,
        none: String::new(),
        none_more: String::new(),
        info: String::new(),
        info_here: false,
        count: String::new(),
        count_rest: String::new(),
        next_key: String::new(),
        why: String::new(),
        act: String::new(),
        act_short: String::new(),
        act_off: true,
        back_key: String::new(),
        question: Says::default(),
        ask: String::new(),
        time: String::new(),
        words: String::new(),
        more_open: false,
        said: String::new(),
    }
}

/// The document of the History view of tab TAB, in the place of a file's text.
pub(crate) fn name_of(tab: u64) -> String {
    format!("history:{tab}")
}

/// The group of the list and the field of tab TAB, and the tag of the field.
pub(super) fn group(tab: u64) -> String {
    format!("history:{tab}")
}

/// The tag of the row that names the file over its text, in tab TAB.
pub(crate) fn head(tab: u64) -> String {
    format!("history:{tab}:head")
}

/// The tag of the list.
pub(super) fn list(tab: u64) -> String {
    format!("history:{tab}:list")
}

/// The tag of the buttons and the choices.
pub(super) fn button(tab: u64) -> String {
    format!("history:{tab}:button")
}

/// The view of tab TAB, as the document NAME.
pub(super) fn install(docs: &mut mynd::Documents, name: &str, tab: u64, core: &Core) {
    let core = core.clone();
    docs.register(name, move |ui, _| {
        let (p, core) = (core.page, core.clone());
        ui.room(&[WIDE], &[], move |ui, now| {
            ui.switch(
                move |r| now.get(r).0 > 0,
                move |ui, wide| {
                    if *wide {
                        beside(ui, &core, tab);
                    } else {
                        above(ui, &core, tab);
                    }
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

/// The text, with the list at its right and the foot under both.
fn beside(ui: &mut Ui, core: &Core, tab: u64) {
    let (p, text, side_of) = (core.page, core.clone(), core.clone());
    ui.row(move |ui| {
        ui.column(move |ui| {
            crumbs(ui, p, true, tab);
            picture(ui, &text, tab);
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0));
        ui.column(|_| {})
            .width(Lp(1.0))
            .height(Size::Fill(1.0))
            .fill(T::BorderSubtle);
        ui.column(move |ui| side(ui, &side_of, tab))
            .width(Lp(LIST))
            .height(Size::Fill(1.0));
    })
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
    rule(ui);
    foot(ui, p, button(tab));
}

/// The strip, and the text under it.
fn above(ui: &mut Ui, core: &Core, tab: u64) {
    let (p, words) = (core.page, core.words);
    strip(ui, p, button(tab));
    ui.when(move |r| p.more_open(r), move |ui| more(ui, p, words, tab));
    ui.when(
        move |r| !(p.why(r).is_empty() && p.info(r).is_empty()),
        move |ui| {
            ui.row(move |ui| {
                ui.icon(|_| mynd::Icon("info"))
                    .width(Lp(size::CHEVRON))
                    .colour(T::Info);
                ui.text(move |r| {
                    if p.why(r).is_empty() {
                        p.info(r)
                    } else {
                        p.why(r)
                    }
                })
                .style(Style::Label)
                .width(Size::Fill(1.0))
                .wrap();
            })
            .pad(Pad::xy(size::S3, size::S1))
            .gap(Lp(size::S2))
            .centre()
            .width(Size::Fill(1.0))
            .rule_below(T::BorderSubtle);
        },
    );
    crumbs(ui, p, false, tab);
    picture(ui, core, tab);
    let tag = button(tab);
    ui.when(
        move |r| !p.question(r).is_nothing(),
        move |ui| {
            rule(ui);
            question(ui, p, &tag, true);
        },
    );
}

/// The path of the file, and with WAS what the text is.
fn crumbs(ui: &mut Ui, p: Obj<Page>, was: bool, tab: u64) {
    ui.switch(
        move |r| {
            (
                p.path(r).is_empty(),
                p.name(r).is_empty(),
                was && !p.was(r).is_empty(),
            )
        },
        move |ui, (root, none, was)| {
            let (root, none, was) = (*root, *none, *was);
            ui.row(move |ui| {
                if none {
                    return;
                }
                if !root {
                    ui.text(move |r| p.path(r))
                        .style(Style::Small)
                        .colour(T::Subtle)
                        .cut();
                    ui.label("\u{203a}").style(Style::Small).colour(T::Subtle);
                }
                ui.text(move |r| p.name(r)).style(Style::Small);
                if was {
                    ui.text(move |r| format!("\u{b7} {}", p.was(r)))
                        .style(Style::Small)
                        .colour(T::Fg)
                        .cut();
                }
            })
            .pad(Pad::xy(SIDE, 0.0))
            .gap(Lp(6.0))
            .height(Lp(CRUMBS))
            .centre()
            .width(Size::Fill(1.0))
            .tag(&head(tab))
            .label("Breadcrumb");
        },
    );
}

/// The two texts as one, with the question of the place that waits in the empty lines under it.
fn picture(ui: &mut Ui, core: &Core, tab: u64) {
    let (p, view, at) = (core.page, core.text.clone(), core.ask_at);
    ui.switch(
        move |r| p.text_no(r),
        move |ui, no| {
            let view = view.get().filter(|_| *no != 0);
            ui.column(move |ui| {
                let Some(v) = view else { return };
                ui.stack(move |ui| {
                    ui.view(v)
                        .line_numbers()
                        .steady()
                        .read_only()
                        .label("The older text")
                        .width(Size::Fill(1.0))
                        .height(Size::Fill(1.0));
                    ui.place(
                        move |r| (Lp(0.0), Lp(at.get(r).0 as f32 / 10.0)),
                        move |ui| waits(ui, p, at, button(tab)),
                    );
                })
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
            })
            .pad(Pad {
                left: 0.0,
                top: ABOVE,
                right: 0.0,
                bottom: 0.0,
            })
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
        },
    );
}

/// Why a place waits, and the two answers. The one that changes nothing takes the keys.
fn waits(ui: &mut Ui, p: Obj<Page>, at: State<(u64, u64)>, tag: String) {
    ui.switch(
        move |r| (at.get(r).1, p.ask(r)),
        move |ui, (wide, words)| {
            if *wide == 0 || words.is_empty() {
                return;
            }
            let (words, tag) = (words.clone(), tag.clone());
            ui.row(move |ui| {
                ui.icon(|_| mynd::Icon("triangle-alert"))
                    .width(Lp(size::CHEVRON))
                    .colour(T::Warn);
                ui.label(&words)
                    .style(Style::Label)
                    .role(Role::Alert)
                    .width(Size::Fill(1.0))
                    .cut();
                ui.command_button("history.leave-place")
                    .words("Leave this place")
                    .key_hint(ENTER)
                    .tag(&tag)
                    .small()
                    .autofocus();
                ui.command_button("history.take-old")
                    .words("Take the old text")
                    .tag(&tag)
                    .small();
            })
            .pad(Pad {
                left: TEXT_AT,
                top: 0.0,
                right: size::S3,
                bottom: 0.0,
            })
            .gap(Lp(size::S2))
            .height(Lp(QUESTION))
            .centre()
            .width(Lp(*wide as f32 / 10.0));
        },
    );
}

fn spans(ui: &mut Ui, p: Obj<Page>, tag: &str) {
    let parts = [
        ("history.scope-selection", "Selection"),
        ("history.scope-file", "File"),
        ("history.scope-project", "Project"),
    ];
    ui.wide_choice("Scope", &parts, move |r| p.span(r) as usize)
        .tag(tag);
}

fn modes(ui: &mut Ui, p: Obj<Page>, tag: &str, wide: bool) {
    let parts = [
        ("history.mode-go-back", Mode::GoBack.word()),
        ("history.mode-take-out", Mode::TakeOut.word()),
        ("history.mode-compare", Mode::Compare.word()),
    ];
    let on = move |r: &tafl::Rd| p.mode(r) as usize;
    if wide {
        ui.wide_choice("What to do", &parts, on).tag(tag);
    } else {
        ui.choice("What to do", &parts, on).tag(tag);
    }
}

fn search(ui: &mut Ui, words: State<String>, tab: u64) {
    let group = group(tab);
    ui.field_box(move |ui| {
        ui.icon(|_| mynd::Icon("search"))
            .width(Lp(size::CHEVRON))
            .colour(T::Subtle);
        ui.input(words)
            .label("Search in the changes")
            .hint("Search a text, or a time: @14:30")
            .group(&group)
            .tag(&group)
            .plain()
            .width(Size::Fill(1.0));
    })
    .width(Size::Fill(1.0));
}

/// The scope, the search and the list.
fn side(ui: &mut Ui, core: &Core, tab: u64) {
    let (p, words, rows) = (core.page, core.words, core.rows);
    ui.column(move |ui| {
        ui.when(move |r| p.spans(r), move |ui| spans(ui, p, &button(tab)));
        search(ui, words, tab);
    })
    .pad(Pad {
        left: size::S2,
        top: size::S2,
        right: size::S2,
        bottom: 6.0,
    })
    .gap(Lp(size::S2))
    .width(Size::Fill(1.0));
    ui.switch(
        move |r| p.none(r).is_empty(),
        move |ui, some| {
            if !some {
                nothing(ui, p);
                return;
            }
            ui.column(move |ui| {
                ui.list(rows, change_row)
                    .label("Changes")
                    .group(&group(tab))
                    .tag(&list(tab))
                    .letters_to_field()
                    .width(Size::Fill(1.0))
                    .height(Size::Fill(1.0));
            })
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
        },
    );
    ui.when(
        move |r| p.info_here(r) && !p.info(r).is_empty(),
        move |ui| note(ui, move |r| p.info(r)),
    );
}

/// There is no row to show, and why.
fn nothing(ui: &mut Ui, p: Obj<Page>) {
    ui.column(move |ui| {
        ui.spacer();
        for more in [false, true] {
            ui.text(move |r| if more { p.none_more(r) } else { p.none(r) })
                .style(Style::Label)
                .colour(if more { T::Subtle } else { T::Muted })
                .role(Role::Status)
                .width(Size::Fill(1.0))
                .wrap();
        }
        ui.spacer();
    })
    .pad(Pad::xy(SIDE, 0.0))
    .gap(Lp(size::S1))
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}

/// A sentence under the rows, with a line above it.
fn note(ui: &mut Ui, words: impl Fn(&tafl::Rd) -> String + 'static) {
    ui.column(move |ui| {
        rule(ui);
        ui.row(move |ui| {
            ui.icon(|_| mynd::Icon("info"))
                .width(Lp(size::CHEVRON))
                .height(Lp(17.0))
                .colour(T::Info);
            ui.text(words)
                .style(Style::Small)
                .role(Role::Status)
                .width(Size::Fill(1.0))
                .wrap();
        })
        .pad(Pad {
            left: 0.0,
            top: 10.0,
            right: 0.0,
            bottom: size::S1,
        })
        .gap(Lp(size::S2))
        .width(Size::Fill(1.0));
    })
    .pad(Pad::xy(SIDE, 6.0))
    .width(Size::Fill(1.0));
}

/// What stands after the words of a row.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum More {
    Nothing,
    /// The line: what was done stays whole, and the line gives up its room.
    Line,
    /// The name of a file: it always has room.
    Name,
}

impl More {
    fn of(more: &str) -> More {
        match more {
            "" => More::Nothing,
            m if m.starts_with("line ") => More::Line,
            _ => More::Name,
        }
    }
}

/// The row IT, with its day over it when it is the first one of an older day.
fn change_row(ui: &mut Ui, it: Obj<HistoryRow>) {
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
                                it.inner(r),
                                it.quiet(r),
                                (it.icon(r), it.agent(r), it.colour(r)),
                                More::of(&it.more(r)),
                            )
                        },
                        move |ui, (inner, quiet, (icon, agent, colour), more)| {
                            if *inner {
                                ui.row(|_| {}).width(Lp(STEP));
                            }
                            ui.text(move |r| it.time(r))
                                .style(Style::Digits)
                                .colour(T::Subtle)
                                .strong_selected()
                                .width(Lp(TIME));
                            sign(ui, icon, agent, *colour as usize);
                            let quiet = *quiet;
                            let share = if *more == More::Name { NAMED } else { 1.0 };
                            let words = move |ui: &mut Ui| {
                                let mut words = ui.text(move |r| it.words(r));
                                words.share(share);
                                if quiet {
                                    words.colour(T::Muted).strong_selected();
                                }
                            };
                            if *more == More::Nothing {
                                words(ui);
                                ui.spacer();
                                return;
                            }
                            ui.row(move |ui| {
                                words(ui);
                                ui.text(move |r| format!("\u{b7} {}", it.more(r)))
                                    .style(Style::Small)
                                    .strong_selected()
                                    .cut();
                            })
                            .gap(Lp(size::S1))
                            .centre()
                            .width(Size::Fill(1.0));
                        },
                    );
                },
            )
            .width(Size::Fill(1.0))
            .height(Lp(size::TREE_ROW))
            .press("history.choose", Some(it.erase()));
        })
        .pad(Pad::xy(6.0, 0.0))
        .width(Size::Fill(1.0));
        ui.when(
            move |r| !it.note(r).is_empty(),
            move |ui| note(ui, move |r| it.note(r)),
        );
    })
    .width(Size::Fill(1.0));
}

/// The column of the signs. It has its room in a row with none.
fn sign(ui: &mut Ui, icon: &'static str, agent: &str, colour: usize) {
    if !agent.is_empty() {
        ui.initial(agent, AGENTS[colour % AGENTS.len()]);
        return;
    }
    ui.row(move |ui| {
        if !icon.is_empty() {
            ui.spacer();
            ui.icon(move |_| mynd::Icon(icon))
                .width(Lp(size::CHEVRON))
                .colour(T::Subtle)
                .strong_selected();
            ui.spacer();
        }
    })
    .width(Lp(size::INITIAL))
    .centre();
}

/// What to do, how much it changes, and the buttons; or the question before a history is deleted.
fn foot(ui: &mut Ui, p: Obj<Page>, tag: String) {
    ui.switch(
        move |r| (!p.question(r).is_nothing(), p.modes(r)),
        move |ui, (asks, choice)| {
            let (tag, choice) = (tag.clone(), *choice);
            if *asks {
                question(ui, p, &tag, false);
                return;
            }
            foot_row(ui, SIDE, move |ui| {
                if choice {
                    modes(ui, p, &tag, false);
                }
                amount(ui, p, choice);
                let of = tag.clone();
                ui.switch(
                    move |r| p.back_key(r),
                    move |ui, key| {
                        out(ui, "history.back", "Cancel", key, &of).flat();
                    },
                );
                main(ui, p, tag, false);
            });
        },
    );
}

/// `11 lines in 2 places`, with the key of the next place; or why the button does nothing. AFTER: it stands after the
/// choice.
fn amount(ui: &mut Ui, p: Obj<Page>, after: bool) {
    ui.switch(
        move |r| (p.why(r).is_empty(), p.next_key(r)),
        move |ui, (shows, key)| {
            let (shows, key) = (*shows, key.clone());
            ui.row(move |ui| {
                if !shows {
                    ui.text(move |r| p.why(r))
                        .style(Style::Label)
                        .role(Role::Status)
                        .width(Size::Fill(1.0))
                        .cut();
                    return;
                }
                ui.row(move |ui| {
                    ui.text(move |r| p.count(r)).style(Style::LabelStrong);
                    ui.text(move |r| p.count_rest(r)).style(Style::Label).cut();
                })
                .gap(Lp(0.0));
                if !key.is_empty() {
                    ui.keycap(&key);
                }
                ui.spacer();
            })
            .pad(Pad {
                left: if after { 10.0 } else { 0.0 },
                top: 0.0,
                right: 10.0,
                bottom: 0.0,
            })
            .gap(Lp(size::S2))
            .centre()
            .width(Size::Fill(1.0));
        },
    );
}

/// The button that does it. While it can do nothing it has no key: Enter is another button's then. SHORT: in the strip of a
/// narrow pane, where it is a plain button that takes the keys.
fn main(ui: &mut Ui, p: Obj<Page>, tag: String, short: bool) {
    ui.switch(
        move |r| {
            let words = if short { p.act_short(r) } else { p.act(r) };
            (words, p.act_off(r))
        },
        move |ui, (words, off)| {
            if words.is_empty() {
                return;
            }
            let mut b = ui.command_button("history.act");
            b.words(words).cut().tag(&tag);
            if short {
                b.small().autofocus();
            } else {
                b.primary();
            }
            if *off {
                b.disabled();
            } else {
                b.key_hint(ENTER);
            }
        },
    );
}

/// The question before a history is deleted. The answer that changes nothing takes the keys.
fn question(ui: &mut Ui, p: Obj<Page>, tag: &str, narrow: bool) {
    let tag = tag.to_owned();
    ui.switch(
        move |r| (p.question(r), p.back_key(r)),
        move |ui, (says, key)| {
            let (key, tag) = (key.clone(), tag.clone());
            foot_says(ui, narrow, says, move |ui| {
                out(ui, "history.back", "Keep it", &key, &tag).autofocus();
                ui.command_button("history.forget-yes")
                    .words("Delete the history")
                    .tag(&tag);
            });
        },
    );
}

/// The selected change in one row.
fn strip(ui: &mut Ui, p: Obj<Page>, tag: String) {
    ui.row(move |ui| {
        ui.icon_button(mynd::Icon("chevron-left"), "Older change", "history.older")
            .tag(&tag);
        ui.icon_button(mynd::Icon("chevron-right"), "Newer change", "history.newer")
            .tag(&tag);
        ui.text(move |r| p.time(r))
            .style(Style::Digits)
            .colour(T::Muted);
        ui.text(move |r| {
            if p.none(r).is_empty() {
                p.words(r)
            } else {
                p.none(r)
            }
        })
        .style(Style::Label)
        .role(Role::Status)
        .width(Size::Fill(1.0))
        .cut();
        main(ui, p, tag.clone(), true);
        ui.switch(
            move |r| p.more_open(r),
            move |ui, open| {
                let mut b = ui.icon_button(mynd::Icon("ellipsis"), "More", "history.more");
                b.tag(&tag);
                if *open {
                    b.fill(T::Sel).ring(T::Focus).round(T::RBtn).colour(T::Fg);
                }
            },
        );
    })
    .pad(Pad::xy(size::S2, 0.0))
    .gap(Lp(6.0))
    .height(Lp(STRIP))
    .centre()
    .width(Size::Fill(1.0))
    .rule_below(T::BorderSubtle);
}

/// What the strip has no room for: the scope, what to do, and the search.
fn more(ui: &mut Ui, p: Obj<Page>, words: State<String>, tab: u64) {
    ui.column(move |ui| {
        ui.when(move |r| p.spans(r), move |ui| spans(ui, p, &button(tab)));
        ui.when(
            move |r| p.modes(r),
            move |ui| modes(ui, p, &button(tab), true),
        );
        search(ui, words, tab);
    })
    .pad(Pad::xy(size::S2, size::S2))
    .gap(Lp(size::S2))
    .width(Size::Fill(1.0))
    .rule_below(T::BorderSubtle);
}
