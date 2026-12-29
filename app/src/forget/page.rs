//! What the page `Delete a text` draws: its models and its layout. [`super`] is the one writer of the models. Of the text it
//! shows the first characters only.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Obj, Pad, Role, Size, Style, Ui};
use tafl::{List, State};

use crate::parts::{ENTER, SIDE, foot_row, heading, out, rule};

/// The list is no wider than this, so that the words at the right stay near the names.
const LIST: f32 = 640.0;
/// The sign of a row that has no box.
const DASH: (f32, f32) = (8.0, 1.5);

tafl::model! {
    /// A place, as it is drawn.
    pub struct ForgetRow {
        /// The words over it, when it is the first of its group; the second group has room above.
        pub heading: String,
        pub below: bool,
        pub icon: &'static str,
        pub name: String,
        pub words: String,
        /// What the row offers beside its words (empty: nothing).
        pub link: String,
        /// It has a box, and the box is on.
        pub can: bool,
        pub on: bool,
        /// It is the last one: what drgnx cannot see stands below it.
        pub last: bool,
        pub says: String,
    }
}

tafl::model! {
    /// What the page shows beside the rows.
    pub struct Page {
        /// The user types the text here.
        pub asks: bool,
        /// The first characters of the text, and how long it is and at how many places.
        pub title: String,
        pub count: String,
        /// Why there is no row (empty: there are rows).
        pub none: String,
        /// The words at the left of the foot, and the question that takes their place (empty: none).
        pub foot: String,
        pub question: String,
        /// The button that deletes (empty: there is none), and whether it does nothing now.
        pub act: String,
        pub act_off: bool,
        pub act_key: String,
        /// The button that goes back to the text.
        pub back: String,
        pub back_key: String,
        /// What a screen reader says now.
        pub said: String,
    }
}

impl mynd::Present for ForgetRow {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        place_row(ui, it);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        // no agent and no extension reads where a text is
        c.user_only();
    }
}

/// The models of one page. They stay when the page closes, for the next one.
#[derive(Clone, Copy)]
pub(super) struct Core {
    pub page: Obj<Page>,
    pub rows: List<ForgetRow>,
    /// The text of the field.
    pub words: State<String>,
}

pub(super) fn blank_row() -> ForgetRow {
    ForgetRow {
        heading: String::new(),
        below: false,
        icon: "file",
        name: String::new(),
        words: String::new(),
        link: String::new(),
        can: false,
        on: false,
        last: false,
        says: String::new(),
    }
}

pub(super) fn blank_page() -> Page {
    Page {
        asks: true,
        title: String::new(),
        count: String::new(),
        none: String::new(),
        foot: String::new(),
        question: String::new(),
        act: String::new(),
        act_off: true,
        act_key: String::new(),
        back: String::new(),
        back_key: String::new(),
        said: String::new(),
    }
}

/// The group of the list and the field of tab TAB, and the tag of the field.
pub(super) fn group(tab: u64) -> String {
    format!("forget:{tab}")
}

/// The tag of the list.
pub(super) fn list(tab: u64) -> String {
    format!("forget:{tab}:list")
}

/// The tag of the buttons of the foot.
pub(super) fn button(tab: u64) -> String {
    format!("forget:{tab}:button")
}

/// The page of tab TAB, as the document NAME.
pub(super) fn install(docs: &mut mynd::Documents, name: &str, tab: u64, core: Core) {
    docs.register(name, move |ui, _| {
        let p = core.page;
        ui.room(&[LIST], &[], move |ui, now| {
            ui.switch(
                move |r| p.asks(r),
                move |ui, asks| {
                    if *asks {
                        field(ui, core.words, &group(tab));
                    } else {
                        title(ui, p);
                    }
                },
            );
            rule(ui);
            ui.switch(
                move |r| (!p.none(r).is_empty(), now.get(r).0 > 0),
                move |ui, (none, wide)| {
                    if *none {
                        nothing(ui, p);
                        return;
                    }
                    let width = if *wide {
                        Size::Fixed(Lp(LIST))
                    } else {
                        Size::Fill(1.0)
                    };
                    ui.column(move |ui| {
                        ui.list(core.rows, place_row)
                            .label("Places of the text")
                            .group(&group(tab))
                            .tag(&list(tab))
                            .width(width)
                            .height(Size::Fill(1.0));
                    })
                    .pad(Pad::xy(0.0, 6.0))
                    .width(Size::Fill(1.0))
                    .height(Size::Fill(1.0));
                },
            );
            rule(ui);
            foot(ui, p, button(tab));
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

/// The field for the text, when none was selected.
fn field(ui: &mut Ui, words: State<String>, tag: &str) {
    let tag = tag.to_owned();
    ui.row(move |ui| {
        ui.field_box(move |ui| {
            ui.input(words)
                .label("The text to delete")
                .hint("The text that drgnx deletes everywhere")
                .group(&tag)
                .tag(&tag)
                .plain()
                .width(Size::Fill(1.0));
        })
        .width(Size::Fill(1.0));
    })
    .pad(Pad::xy(size::S2, size::S2))
    .width(Size::Fill(1.0));
}

/// The first characters of the text, and where it is.
fn title(ui: &mut Ui, p: Obj<Page>) {
    ui.column(move |ui| {
        ui.spacer();
        ui.row(move |ui| {
            ui.text(move |r| p.title(r)).style(Style::CodeStrong).cut();
        })
        .height(Lp(18.0))
        .centre();
        ui.row(move |ui| {
            ui.text(move |r| p.count(r)).style(Style::Small).cut();
        })
        .height(Lp(17.0))
        .centre();
        ui.spacer();
    })
    .pad(Pad::xy(SIDE, 0.0))
    .height(Lp(50.0))
    .width(Size::Fill(1.0));
}

/// There is no place to show: the user has not said the text, drgnx looks, or it found none.
fn nothing(ui: &mut Ui, p: Obj<Page>) {
    ui.column(move |ui| {
        ui.spacer();
        ui.row(move |ui| {
            ui.spacer();
            ui.text(move |r| p.none(r))
                .style(Style::Label)
                .colour(T::Muted)
                .role(Role::Status)
                .cut();
            ui.spacer();
        })
        .pad(Pad::xy(SIDE, 0.0))
        .width(Size::Fill(1.0));
        ui.spacer();
    })
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}

/// The place IT, with the heading of its group over it when it is the first of one.
fn place_row(ui: &mut Ui, it: Obj<ForgetRow>) {
    ui.column(move |ui| {
        ui.switch(
            move |r| (!it.heading(r).is_empty(), it.below(r)),
            move |ui, (shows, below)| {
                if *below {
                    ui.row(|_| {}).height(Lp(size::S2));
                }
                if *shows {
                    heading(ui, move |r| it.heading(r));
                }
            },
        );
        ui.row(move |ui| {
            ui.item_row(
                move |r| it.says(r),
                move |ui| {
                    ui.switch(
                        move |r| (it.icon(r), it.can(r), it.on(r)),
                        move |ui, (icon, can, on)| {
                            sign(ui, it, *can, *on);
                            let icon = *icon;
                            ui.icon(move |_| mynd::Icon(icon))
                                .width(Lp(size::CHEVRON))
                                .colour(T::Subtle)
                                .strong_selected();
                        },
                    );
                    ui.text(move |r| it.name(r)).width(Size::Fill(1.0)).cut();
                    ui.text(move |r| it.words(r))
                        .style(Style::Small)
                        .strong_selected()
                        .cut();
                    ui.when(
                        move |r| !it.link(r).is_empty(),
                        move |ui| {
                            ui.row(move |ui| {
                                ui.text(move |r| it.link(r))
                                    .style(Style::Link)
                                    .press("forget.set", Some(it.erase()));
                            })
                            .pad(Pad {
                                left: 2.0,
                                top: 0.0,
                                right: 0.0,
                                bottom: 0.0,
                            });
                        },
                    );
                },
            )
            .width(Size::Fill(1.0))
            .height(Lp(size::TREE_ROW))
            .press("forget.choose", Some(it.erase()));
        })
        .pad(Pad::xy(6.0, 0.0))
        .width(Size::Fill(1.0));
        ui.when(move |r| it.last(r), warning);
    })
    .width(Size::Fill(1.0));
}

/// The box of a place that drgnx can clean, or the dash of one where the text stays.
fn sign(ui: &mut Ui, it: Obj<ForgetRow>, can: bool, on: bool) {
    if can {
        let name = if on { "Selected" } else { "Not selected" };
        ui.check_box(on, name, "forget.toggle", Some(it.erase()));
        return;
    }
    ui.row(|ui| {
        ui.spacer();
        ui.row(|_| {})
            .width(Lp(DASH.0))
            .height(Lp(DASH.1))
            .fill(T::Subtle);
        ui.spacer();
    })
    .width(Lp(size::MARK))
    .height(Lp(size::MARK))
    .centre();
}

/// What drgnx cannot clean and cannot see.
fn warning(ui: &mut Ui) {
    ui.row(|ui| {
        ui.icon(|_| mynd::Icon("triangle-alert"))
            .width(Lp(size::CHEVRON))
            .height(Lp(18.0))
            .colour(T::Warn);
        ui.column(|ui| {
            ui.label("Other programs and the backups of this computer can also have it.")
                .colour(T::Muted)
                .width(Size::Fill(1.0))
                .wrap();
            ui.label("If it is a key or a password, change it.")
                .style(Style::LabelStrong)
                .width(Size::Fill(1.0))
                .wrap();
        })
        .width(Size::Fill(1.0));
    })
    .pad(Pad {
        left: SIDE,
        top: SIDE,
        right: SIDE,
        bottom: size::S2,
    })
    .gap(Lp(size::S2))
    .width(Size::Fill(1.0));
}

/// The foot: that there is no way back, or the question before a whole set goes, and the buttons.
fn foot(ui: &mut Ui, p: Obj<Page>, tag: String) {
    ui.switch(
        move |r| {
            (
                p.question(r),
                (p.back(r), p.back_key(r)),
                (p.act(r), p.act_off(r), p.act_key(r)),
            )
        },
        move |ui, (question, (back, back_key), (act, off, act_key))| {
            let (question, tag) = (question.clone(), tag.clone());
            let (back, back_key) = (back.clone(), back_key.clone());
            let (act, off, act_key) = (act.clone(), *off, act_key.clone());
            foot_row(ui, SIDE, move |ui| {
                if !question.is_empty() {
                    ui.label(&question)
                        .role(Role::Alert)
                        .width(Size::Fill(1.0))
                        .cut();
                    out(ui, "forget.back", "Keep them", &back_key, &tag).autofocus();
                    ui.command_button("forget.set-yes")
                        .words("Delete")
                        .tag(&tag);
                    return;
                }
                ui.text(move |r| p.foot(r))
                    .style(Style::LabelStrong)
                    .role(Role::Status)
                    .width(Size::Fill(1.0))
                    .cut();
                out(ui, "forget.back", &back, &back_key, &tag).flat();
                if !act.is_empty() {
                    let key = if act_key.is_empty() { ENTER } else { &act_key };
                    let mut b = ui.command_button("forget.yes");
                    b.words(&act).primary().cut().key_hint(key).tag(&tag);
                    if off {
                        b.disabled();
                    }
                }
            });
        },
    );
}
