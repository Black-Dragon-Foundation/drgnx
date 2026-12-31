//! What the page `Allowed in NAME` draws: its models and its layout. [`super`] is the one writer of the models.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Obj, Pad, Role, Size, Style, Ui};
use tafl::{List, State};

use super::{KIND, PART, SEP};
use crate::parts::{SIDE, heading, rule};

/// The room at the sides of the page, and the width of the page: its content is no wider than the design's.
const EDGE: f32 = size::S6;
const WIDE: f32 = 900.0 + 2.0 * EDGE;
/// The words at the left of the lines of an open rule.
const NAME: f32 = 76.0;

tafl::model! {
    /// A rule, as it is drawn.
    pub struct RuleRow {
        /// The words over it, when it is the first of its group; the second group has room above.
        pub heading: String,
        pub below: bool,
        pub id: String,
        /// The fixed words and what can change, each parted by [`SEP`].
        pub chips: String,
        pub holes: String,
        /// Why it asks again (empty: it answers).
        pub warn: String,
        pub when: String,
        pub open: bool,
        pub made: String,
        pub also: String,
        pub still: String,
        pub can: String,
        pub has_change: bool,
        /// The choices of "Change..." are open.
        pub changing: bool,
        pub choices: String,
        pub chosen: u32,
        pub covers: String,
        pub says: String,
        /// The counts of a command that the user says yes to again and again (empty: a rule's row).
        pub again: String,
    }
}

tafl::model! {
    /// What the page shows beside the rows.
    pub struct RulesPage {
        pub sub: String,
        /// Why there is no row (empty: there are rows).
        pub none: String,
        pub foot: String,
        /// The words about the kept answers, or the question before they go (empty: none are kept).
        pub forget: String,
        pub asks: bool,
        /// The box under the field stands in place of the list.
        pub answers: bool,
        pub icon: &'static str,
        pub head: String,
        pub why: String,
        /// The parts of the command and what answers each.
        pub lines: String,
        /// The kinds of a program that is too wide.
        pub kinds: String,
        pub note: String,
    }
}

impl mynd::Present for RuleRow {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        rule_row(ui, it, "");
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        // only the user reads and changes the rules
        c.user_only();
    }
}

/// The models of one page. They stay when the page closes, for the next one.
#[derive(Clone, Copy)]
pub(super) struct Core {
    pub page: Obj<RulesPage>,
    pub rows: List<RuleRow>,
    /// The text of the field.
    pub words: State<String>,
}

pub(super) fn blank_row() -> RuleRow {
    RuleRow {
        heading: String::new(),
        below: false,
        id: String::new(),
        chips: String::new(),
        holes: String::new(),
        warn: String::new(),
        when: String::new(),
        open: false,
        made: String::new(),
        also: String::new(),
        still: String::new(),
        can: String::new(),
        has_change: false,
        changing: false,
        choices: String::new(),
        chosen: 0,
        covers: String::new(),
        says: String::new(),
        again: String::new(),
    }
}

pub(super) fn blank_page() -> RulesPage {
    RulesPage {
        sub: String::new(),
        none: String::new(),
        foot: String::new(),
        forget: String::new(),
        asks: false,
        answers: false,
        icon: "circle-check",
        head: String::new(),
        why: String::new(),
        lines: String::new(),
        kinds: String::new(),
        note: String::new(),
    }
}

/// The group of the list and the field of tab TAB, and the tag of the field.
pub(super) fn group(tab: u64) -> String {
    format!("rules:{tab}")
}

/// The tag of the list.
pub(super) fn list(tab: u64) -> String {
    format!("rules:{tab}:list")
}

/// The tag of the buttons of the rows and of the box.
pub(super) fn button(tab: u64) -> String {
    format!("rules:{tab}:button")
}

/// The page of tab TAB, as the document NAME.
pub(super) fn install(docs: &mut mynd::Documents, name: &str, tab: u64, core: Core) {
    docs.register(name, move |ui, _| {
        ui.room(&[WIDE], &[], move |ui, now| {
            ui.switch(
                move |r| now.get(r).0 > 0,
                move |ui, wide| {
                    let width = if *wide {
                        Size::Fixed(Lp(WIDE))
                    } else {
                        Size::Fill(1.0)
                    };
                    body(ui, core, tab, width);
                },
            );
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0))
        .user_only();
        Ok(())
    });
}

/// The head, the list or the answer of the field, and the line under them, in the width WIDTH.
fn body(ui: &mut Ui, core: Core, tab: u64, width: Size) {
    let p = core.page;
    ui.column(move |ui| {
        head(ui, p, core.words, &group(tab));
        ui.switch(
            move |r| (p.answers(r), !p.none(r).is_empty()),
            move |ui, (answers, none)| {
                if *answers {
                    answer(ui, p, &button(tab));
                    ui.spacer();
                } else if *none {
                    ui.row(move |ui| {
                        ui.text(move |r| p.none(r))
                            .style(Style::Label)
                            .colour(T::Muted)
                            .role(Role::Status)
                            .width(Size::Fill(1.0))
                            .wrap();
                    })
                    .pad(Pad::all(EDGE))
                    .width(Size::Fill(1.0));
                    ui.spacer();
                } else {
                    let tag = button(tab);
                    ui.list(core.rows, move |ui, it| rule_row(ui, it, &tag))
                        .label("Rules of the project")
                        .group(&group(tab))
                        .tag(&list(tab))
                        .width(Size::Fill(1.0))
                        .height(Size::Fill(1.0));
                }
            },
        );
        ui.switch(move |r| (p.forget(r), p.asks(r), p.answers(r)), {
            let tag = button(tab);
            move |ui, (words, asks, answers): &(String, bool, bool)| {
                if words.is_empty() || *answers {
                    return;
                }
                let (words, asks, tag) = (words.clone(), *asks, tag.clone());
                ui.row(move |ui| {
                    ui.label(&words)
                        .style(Style::Small)
                        .colour(T::Muted)
                        .width(Size::Fill(1.0))
                        .wrap();
                    if asks {
                        ui.command_button("rules.forget-yes")
                            .words("Forget")
                            .tag(&tag);
                        ui.command_button("rules.forget-no")
                            .words("Keep them")
                            .tag(&tag);
                    } else {
                        ui.command_button("rules.forget")
                            .words("Forget them\u{2026}")
                            .tag(&tag);
                    }
                })
                .gap(Lp(size::S2))
                .centre()
                .pad(Pad::xy(EDGE, size::S2))
                .width(Size::Fill(1.0));
            }
        });
        // the line is over the column, as the words under it are
        ui.row(rule).pad(Pad::xy(EDGE, 0.0)).width(Size::Fill(1.0));
        ui.row(move |ui| {
            ui.text(move |r| p.foot(r))
                .style(Style::Small)
                .width(Size::Fill(1.0))
                .wrap();
        })
        .pad(Pad::xy(EDGE, size::S3))
        .width(Size::Fill(1.0));
    })
    .width(width)
    .height(Size::Fill(1.0));
}

/// The title, what the list is of, and the field.
fn head(ui: &mut Ui, p: Obj<RulesPage>, words: State<String>, tag: &str) {
    let tag = tag.to_owned();
    ui.column(move |ui| {
        ui.column(move |ui| {
            ui.label("What agents may do without a question")
                .style(Style::Display)
                .width(Size::Fill(1.0))
                .wrap();
            ui.text(move |r| p.sub(r))
                .style(Style::Label)
                .colour(T::Muted)
                .width(Size::Fill(1.0))
                .wrap();
        })
        .gap(Lp(size::S1))
        .width(Size::Fill(1.0));
        ui.field_box(move |ui| {
            ui.icon(|_| mynd::Icon("search"))
                .width(Lp(size::CHEVRON))
                .colour(T::Subtle);
            ui.input(words)
                .label("A command to try")
                .hint("Write a command, to see if it asks")
                .group(&tag)
                .tag(&tag)
                .plain()
                .width(Size::Fill(1.0));
        })
        .width(Size::Fill(1.0));
    })
    .pad(Pad::xy(EDGE, size::S4))
    .gap(Lp(size::S3))
    .width(Size::Fill(1.0));
}

/// A rule's fixed word on the ground of a code chip.
fn code(ui: &mut Ui, words: &str) {
    ui.row(|ui| {
        ui.label(words).style(Style::SmallCode).cut();
    })
    .fill(T::Control)
    .round(T::RBtn)
    .pad(Pad::xy(size::S1, 0.0));
}

/// The fixed words CHIPS and what can change, HOLES.
fn chips(ui: &mut Ui, chips: &str, holes: &str) {
    for chip in chips.split(SEP).filter(|c| !c.is_empty()) {
        code(ui, chip);
    }
    for hole in holes.split(SEP).filter(|h| !h.is_empty()) {
        ui.chip(None, None, hole);
    }
}

/// The fixed words and what can change, side by side.
fn chip_row(ui: &mut Ui, fixed: &str, holes: &str) {
    ui.row(|ui| chips(ui, fixed, holes))
        .gap(Lp(size::CHIP_GAP))
        .width(Size::Fill(1.0))
        .flow();
}

/// The rule IT, with the heading of its group over it when it is the first of one; its buttons have the tag TAG.
fn rule_row(ui: &mut Ui, it: Obj<RuleRow>, tag: &str) {
    let tag = tag.to_owned();
    ui.column(move |ui| {
        ui.switch(
            move |r| (it.heading(r), it.below(r)),
            move |ui, (words, below)| {
                if *below {
                    ui.row(|_| {}).height(Lp(size::S2));
                }
                if !words.is_empty() {
                    let words = words.clone();
                    ui.row(move |ui| heading(ui, move |_| words.clone()))
                        .pad(Pad::xy(EDGE - SIDE, 0.0));
                }
            },
        );
        ui.switch(
            move |r| {
                (
                    (it.chips(r), it.holes(r), it.warn(r), it.when(r)),
                    (it.open(r), it.says(r), it.again(r)),
                )
            },
            move |ui, ((fixed, holes, warn, when), (open, says, again))| {
                if !again.is_empty() {
                    again_row(ui, it, (fixed, holes), (again, says), *open, &tag);
                    return;
                }
                let (fixed, holes, warn, when) =
                    (fixed.clone(), holes.clone(), warn.clone(), when.clone());
                let (open, says, tag) = (*open, says.clone(), tag.clone());
                ui.row(move |ui| {
                    // the list draws its selection on this row, not on the heading over it
                    let mut b = ui.item_row(
                        move |_| says.clone(),
                        move |ui| {
                            ui.column(move |ui| {
                                ui.row(move |ui| {
                                    chip_row(ui, &fixed, &holes);
                                    if !warn.is_empty() {
                                        ui.chip(Some(mynd::kit::Tone::Warn), None, &warn).cut();
                                    }
                                    ui.label(&when).style(Style::Time);
                                })
                                .gap(Lp(size::S2))
                                .width(Size::Fill(1.0));
                                if open {
                                    details(ui, it, &tag);
                                }
                            })
                            .gap(Lp(size::S2))
                            .width(Size::Fill(1.0));
                        },
                    );
                    b.pad(Pad::all(size::S2))
                        .width(Size::Fill(1.0))
                        .height(Size::Fit)
                        .press("rules.choose", Some(it.erase()));
                    if open {
                        b.fill(T::Panel).ring(T::Accent);
                    }
                })
                .pad(Pad::xy(EDGE - size::S2, 0.0))
                .width(Size::Fill(1.0));
            },
        );
    })
    .width(Size::Fill(1.0));
}

/// A command that the user says yes to again and again: its words, the counts and the button that opens what a rule
/// would give.
fn again_row(
    ui: &mut Ui,
    it: Obj<RuleRow>,
    (fixed, holes): (&str, &str),
    (counts, says): (&str, &str),
    open: bool,
    tag: &str,
) {
    let (fixed, holes, counts, says, tag) = (
        fixed.to_owned(),
        holes.to_owned(),
        counts.to_owned(),
        says.to_owned(),
        tag.to_owned(),
    );
    ui.row(move |ui| {
        let mut b = ui.item_row(
            move |_| says.clone(),
            move |ui| {
                ui.column(move |ui| {
                    ui.row(|ui| {
                        chip_row(ui, &fixed, &holes);
                        ui.label(&counts).style(Style::Label).colour(T::Muted);
                        if !open {
                            ui.button_any("rules.again", Some(it.erase()))
                                .words("Allow in this project\u{2026}")
                                .tag(&tag);
                        }
                    })
                    .gap(Lp(size::S2))
                    .centre()
                    .width(Size::Fill(1.0));
                    if open {
                        ui.label("An agent with its own copy of the project can also change files there.")
                            .style(Style::Label)
                            .colour(T::Muted)
                            .width(Size::Fill(1.0))
                            .wrap();
                        ui.row(|ui| {
                            ui.command_button("rules.again-allow")
                                .words("Allow in this project")
                                .primary()
                                .tag(&tag);
                            ui.command_button("rules.again-close")
                                .words("Not now")
                                .tag(&tag);
                        })
                        .gap(Lp(size::S2));
                    }
                })
                .gap(Lp(size::S2))
                .width(Size::Fill(1.0));
            },
        );
        b.pad(Pad::all(size::S2))
            .width(Size::Fill(1.0))
            .height(Size::Fit)
            .press("rules.again", Some(it.erase()));
        if open {
            b.fill(T::Panel).ring(T::Accent);
        }
    })
    .pad(Pad::xy(EDGE - size::S2, 0.0))
    .width(Size::Fill(1.0));
}

/// A line of an open rule: WHAT at the left, then WORDS, as code when CODE.
fn line(ui: &mut Ui, what: &str, words: &str, code: bool) {
    ui.row(|ui| {
        ui.label(what)
            .style(Style::Label)
            .colour(T::Muted)
            .width(Lp(NAME));
        ui.label(words)
            .style(if code { Style::SmallCode } else { Style::Label })
            .width(Size::Fill(1.0))
            .wrap();
    })
    .gap(Lp(size::S2))
    .width(Size::Fill(1.0));
}

/// What an open rule shows under its words: when it was made and what it does, or the choices of "Change...".
fn details(ui: &mut Ui, it: Obj<RuleRow>, tag: &str) {
    let tag = tag.to_owned();
    ui.switch(
        move |r| {
            (
                (it.changing(r), it.choices(r), it.chosen(r), it.covers(r)),
                (it.made(r), it.also(r), it.still(r), it.can(r)),
                it.has_change(r),
            )
        },
        move |ui, ((changing, choices, chosen, covers), (made, also, still, can), has_change)| {
            let tag = tag.clone();
            if *changing {
                ui.column(|ui| {
                    const CHOICES: [&str; 4] = [
                        "rules.choice-0",
                        "rules.choice-1",
                        "rules.choice-2",
                        "rules.choice-3",
                    ];
                    for (i, (label, cmd)) in choices.split(SEP).zip(CHOICES).enumerate() {
                        let on = u32::try_from(i).is_ok_and(|i| i == *chosen);
                        ui.radio_row(on, false, label, cmd, |ui| {
                            if !on {
                                return;
                            }
                            for sentence in covers.lines() {
                                ui.label(sentence)
                                    .style(Style::Label)
                                    .colour(T::Muted)
                                    .width(Size::Fill(1.0))
                                    .wrap();
                            }
                        });
                    }
                    ui.row(|ui| {
                        ui.command_button("rules.save")
                            .words("Save")
                            .primary()
                            .tag(&tag);
                        ui.command_button("rules.keep").words("Keep it").tag(&tag);
                    })
                    .gap(Lp(size::S2));
                })
                .gap(Lp(size::S1))
                .width(Size::Fill(1.0));
                return;
            }
            ui.column(|ui| {
                line(ui, "Made", made, false);
                if !also.is_empty() {
                    line(ui, "Also runs", also, true);
                }
                if !still.is_empty() {
                    line(ui, "Still asks", still, true);
                }
                for (i, sentence) in can.lines().enumerate() {
                    line(ui, if i == 0 { "It can" } else { "" }, sentence, false);
                }
                ui.row(|ui| {
                    if *has_change {
                        ui.command_button("rules.change")
                            .words("Change\u{2026}")
                            .tag(&tag);
                    }
                    ui.command_button("rules.remove").words("Remove").tag(&tag);
                })
                .gap(Lp(size::S2));
            })
            .gap(Lp(size::S1))
            .width(Size::Fill(1.0));
        },
    );
}

/// The box under the field: what the command would do, or why it is too wide.
fn answer(ui: &mut Ui, p: Obj<RulesPage>, tag: &str) {
    let tag = tag.to_owned();
    ui.switch(
        move |r| {
            (
                (p.icon(r), p.head(r), p.why(r)),
                (p.lines(r), p.kinds(r), p.note(r)),
            )
        },
        move |ui, ((icon, head, why), (lines, kinds, note))| {
            let tag = tag.clone();
            let icon = *icon;
            let colour = match icon {
                "circle-check" => T::Ok,
                _ => T::Warn,
            };
            ui.row(|ui| {
                ui.column(|ui| {
                    ui.row(|ui| {
                        ui.icon(move |_| mynd::Icon(icon))
                            .width(Lp(size::CHEVRON))
                            .colour(colour);
                        ui.label(head)
                            .style(Style::LabelStrong)
                            .role(Role::Status)
                            .width(Size::Fill(1.0))
                            .wrap();
                    })
                    .gap(Lp(size::S2))
                    .width(Size::Fill(1.0));
                    if !why.is_empty() {
                        ui.label(why)
                            .style(Style::Label)
                            .colour(T::Muted)
                            .width(Size::Fill(1.0))
                            .wrap();
                    }
                    for entry in lines.split(SEP).filter(|e| !e.is_empty()) {
                        let (words, why) = entry.split_once(PART).unwrap_or((entry, ""));
                        line(ui, words, why, false);
                    }
                    const ALLOW: [&str; 4] = [
                        "rules.allow-0",
                        "rules.allow-1",
                        "rules.allow-2",
                        "rules.allow-3",
                    ];
                    let kinds = kinds.split(KIND).filter(|k| !k.is_empty());
                    for (kind, cmd) in kinds.zip(ALLOW) {
                        let (fixed, holes) = kind.split_once(PART).unwrap_or((kind, ""));
                        ui.row(|ui| {
                            chip_row(ui, fixed, holes);
                            ui.command_button(cmd)
                                .words("Allow in this project")
                                .tag(&tag);
                        })
                        .gap(Lp(size::S2))
                        .width(Size::Fill(1.0));
                    }
                    if !note.is_empty() {
                        ui.label(note)
                            .style(Style::Small)
                            .width(Size::Fill(1.0))
                            .wrap();
                    }
                })
                .pad(Pad::all(size::S3))
                .gap(Lp(size::S2))
                .width(Size::Fill(1.0))
                .ring(T::BorderSubtle)
                .round(T::RBtn);
            })
            .pad(Pad::xy(EDGE, 0.0))
            .width(Size::Fill(1.0));
        },
    );
}
