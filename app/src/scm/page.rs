//! How Source Control is drawn: the branch, the message and the commit button over one list of rows.

use kvardi::Lp;
use mot::Token as T;
use mynd::Pad;
use mynd::kit::{Tone, size};
use tafl::{List, Obj, State};

use super::{DOC, Head, rows::ScmRow};

/// The side of an action of a row (the look's `.fr .hb .ib`).
const ACTION: f32 = 22.0;

/// An action of a row: an icon that runs CMD on ROW; LABEL says it.
fn action(ui: &mut mynd::Ui, icon: &'static str, label: &'static str, cmd: &str, row: Obj<ScmRow>) {
    ui.row(move |ui| {
        ui.icon(move |_| mynd::Icon(icon))
            .width(Lp(size::CHEVRON))
            .colour(T::Muted);
    })
    .width(Lp(ACTION))
    .height(Lp(ACTION))
    .centre()
    .round(T::RBtn)
    .label(label)
    .press(cmd, Some(row.erase()));
}

/// A question, in the place of its row: the words on lines of their own, which wrap, and the two answers under them.
fn asking(
    ui: &mut mynd::Ui,
    row: Obj<ScmRow>,
    words: impl Fn(&tafl::Rd) -> String + 'static,
    (yes, no): (&'static str, &'static str),
) {
    ui.note("circle-alert", Some(Tone::Warn), words, move |ui| {
        ui.button(yes, row).small();
        ui.button(no, row).small().quiet();
    });
}

/// The answers of a discard, and of a stage of text that still has git's conflict marks.
const DISCARD: (&str, &str) = ("scm.discard-yes", "scm.discard-no");
const STAGE: (&str, &str) = ("scm.stage-yes", "scm.stage-no");

fn letter_colour(letter: &str) -> T {
    match letter {
        "A" | "U" => T::Ok,
        "D" | "C" => T::Error,
        "R" => T::Info,
        _ => T::Warn,
    }
}

fn section(ui: &mut mynd::Ui, row: Obj<ScmRow>) {
    ui.switch(
        move |r| {
            let row = row.get(r);
            (row.side.clone(), row.open, row.asking, row.marks.clone())
        },
        move |ui, (side, open, ask, marks)| {
            if !marks.is_empty() {
                return asking(ui, row, move |r| row.get(r).marks, STAGE);
            }
            if *ask {
                let words = |_: &tafl::Rd| "Discard all changes?".to_owned();
                return asking(ui, row, words, DISCARD);
            }
            let chevron = if *open {
                "chevron-down"
            } else {
                "chevron-right"
            };
            let side = side.clone();
            ui.tree_row(move |ui| {
                ui.icon(move |_| mynd::Icon(chevron))
                    .width(Lp(size::CHEVRON))
                    .colour(T::Muted);
                ui.text(move |r| row.get(r).name)
                    .style(mynd::Style::Section)
                    .cut();
                ui.text(move |r| row.get(r).end).style(mynd::Style::Small);
                ui.spacer();
                match side.as_str() {
                    "staged" => action(ui, "minus", "Unstage all", "scm.unstage-all", row),
                    "changes" => {
                        action(ui, "rotate-ccw", "Discard all", "scm.discard", row);
                        action(ui, "plus", "Stage all", "scm.stage-all", row);
                    }
                    "branches" => action(ui, "x", "Close", "scm.branches", row),
                    _ => {}
                }
            })
            .press("scm.fold", Some(row.erase()));
        },
    );
}

fn file(ui: &mut mynd::Ui, row: Obj<ScmRow>) {
    ui.switch(
        move |r| {
            let row = row.get(r);
            (
                row.side.clone(),
                row.letter.clone(),
                row.asking,
                row.marks.clone(),
            )
        },
        move |ui, (side, letter, ask, marks)| {
            if !marks.is_empty() {
                return asking(ui, row, move |r| row.get(r).marks, STAGE);
            }
            if *ask {
                let words =
                    move |r: &tafl::Rd| format!("Discard the changes to {}?", row.get(r).name);
                return asking(ui, row, words, DISCARD);
            }
            let tone = letter_colour(letter);
            let (side, held) = (side.clone(), letter != "U");
            ui.tree_row(move |ui| {
                ui.tree_lead(|_| 1, |_| 0);
                ui.icon(move |r| mynd::Icon(crate::explorer::file_icon(&row.get(r).name)))
                    .colour(T::Subtle);
                let mut name = ui.text(move |r| row.get(r).name);
                name.cut();
                ui.text(move |r| row.get(r).dir)
                    .style(mynd::Style::Small)
                    .colour(T::Subtle)
                    .cut();
                ui.spacer();
                match side.as_str() {
                    "staged" => action(ui, "minus", "Unstage", "scm.unstage", row),
                    "merge" => action(ui, "check", "Mark as resolved", "scm.stage", row),
                    _ => {
                        // a file git does not hold has no text to go back to
                        if held {
                            action(ui, "rotate-ccw", "Discard changes", "scm.discard", row);
                        }
                        action(ui, "plus", "Stage", "scm.stage", row);
                    }
                }
                ui.text(move |r| row.get(r).letter).colour(tone);
            })
            .press("scm.open", Some(row.erase()));
        },
    );
}

impl mynd::Present for ScmRow {
    fn present(ui: &mut mynd::Ui, row: Obj<Self>) {
        ui.switch(
            move |r| row.get(r).kind,
            move |ui, kind| match kind.as_str() {
                "section" => section(ui, row),
                "file" => file(ui, row),
                "commit" => {
                    ui.tree_row(move |ui| {
                        ui.icon(|_| mynd::Icon("git-commit-horizontal"))
                            .colour(T::Accent);
                        ui.text(move |r| row.get(r).name).cut();
                        ui.text(move |r| row.get(r).dir)
                            .style(mynd::Style::Small)
                            .colour(T::Accent)
                            .cut();
                        ui.spacer();
                        ui.text(move |r| row.get(r).end).style(mynd::Style::Small);
                    });
                }
                "branch" => {
                    ui.tree_row(move |ui| {
                        ui.tree_lead(|_| 1, |_| 0);
                        ui.icon(move |r| {
                            mynd::Icon(if row.get(r).current {
                                "check"
                            } else {
                                "git-branch"
                            })
                        })
                        .colour(T::Subtle);
                        ui.text(move |r| row.get(r).name).cut();
                    })
                    .press("scm.checkout", Some(row.erase()));
                }
                "more" => {
                    ui.tree_row(move |ui| {
                        ui.tree_lead(|_| 1, |_| 0);
                        ui.text(move |r| row.get(r).name).colour(T::Accent).cut();
                    })
                    .press("scm.more", Some(row.erase()));
                }
                _ => {
                    ui.tree_row(move |ui| {
                        ui.tree_lead(|_| 1, |_| 0);
                        ui.text(move |r| row.get(r).name)
                            .style(mynd::Style::Muted)
                            .cut();
                    });
                }
            },
        );
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("scm.open")
            .add("scm.stage")
            .add("scm.unstage")
            .add("scm.discard");
    }
}

/// The field of the commit message.
fn message_field(ui: &mut mynd::Ui, message: State<String>) {
    ui.field_box(move |ui| {
        ui.input(message)
            .label("Commit message")
            .hint("Message (needed to commit)")
            .tag("scm-message")
            .plain()
            .width(mynd::Size::Fill(1.0));
    });
}

/// The branch row, the message and the commit button. While there is nothing to show of the repository (the hub is
/// away, say), words that were typed stay in sight.
fn head(ui: &mut mynd::Ui, h: Obj<Head>, message: State<String>) {
    ui.view_head(move |ui| {
        ui.view_title(|_| "Source Control".to_owned());
        ui.spacer();
        ui.icon_button(mynd::Icon("refresh-cw"), "Refresh", "scm.refresh");
    });
    ui.when(
        move |r| h.get(r).none.is_empty(),
        move |ui| {
            ui.column(move |ui| {
                ui.row(move |ui| {
                    ui.icon(|_| mynd::Icon("git-branch"))
                        .width(Lp(size::CHEVRON))
                        .colour(T::Subtle);
                    ui.text(move |r| h.get(r).branch)
                        .style(mynd::Style::Medium)
                        .cut();
                    ui.spacer();
                    ui.switch(
                        move |r| (h.get(r).sync, h.get(r).running),
                        |ui, (sync, running)| {
                            if !running.is_empty() {
                                let words = running.clone();
                                ui.text(move |_| words.clone()).style(mynd::Style::Small);
                                ui.command_button("scm.remote-stop").small().quiet();
                            } else if !sync.is_empty() {
                                ui.command_button("scm.sync").words(sync).small();
                            }
                        },
                    );
                })
                .height(Lp(size::TREE_ROW))
                .gap(Lp(size::TREE_GAP))
                .centre()
                .label("Switch branch")
                .press("scm.branches", None);
                message_field(ui, message);
                ui.switch(
                    move |r| {
                        let h = h.get(r);
                        let typed = !message.get(r).trim().is_empty();
                        (h.commit, h.can_commit && typed)
                    },
                    |ui, (words, can)| {
                        let mut b = ui.command_button("scm.commit");
                        b.words(words).primary();
                        if !can {
                            b.disabled();
                        }
                    },
                );
            })
            .gap(Lp(size::S1))
            .pad(Pad::xy(size::S2, 0.0));
        },
    );
    ui.when(
        move |r| !h.get(r).none.is_empty() && !message.get(r).is_empty(),
        move |ui| {
            ui.column(move |ui| message_field(ui, message))
                .pad(Pad::xy(size::S2, 0.0));
        },
    );
    ui.when(
        move |r| !h.get(r).error.is_empty(),
        move |ui| {
            ui.column(move |ui| {
                ui.notice("circle-alert", Tone::Error, move |r| h.get(r).error);
            })
            .pad(Pad::xy(size::TREE_PAD, size::S1));
        },
    );
}

pub(super) fn install(
    docs: &mut mynd::Documents,
    name: &str,
    h: Obj<Head>,
    list: List<ScmRow>,
    message: State<String>,
) {
    docs.present::<ScmRow>();
    docs.register(name, move |ui, _| {
        ui.column(move |ui| {
            head(ui, h, message);
            ui.when(
                move |r| !h.get(r).none.is_empty(),
                move |ui| {
                    ui.centred_state("git-branch", move |r| h.get(r).none);
                },
            );
            ui.column(move |ui| {
                ui.list(list, |ui, row| {
                    ui.show(row);
                })
                .group(DOC)
                .tag(super::LIST)
                .height(mynd::Size::Fill(1.0));
            })
            .height(mynd::Size::Fill(1.0))
            .pad(Pad {
                left: size::TREE_PAD,
                top: 2.0,
                right: size::TREE_PAD,
                bottom: size::S2,
            });
        })
        .tag(DOC)
        .height(mynd::Size::Fill(1.0));
        Ok(())
    });
}
