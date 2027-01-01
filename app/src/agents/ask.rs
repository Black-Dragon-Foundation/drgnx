//! What the panel asks the user: the card of an agent's question, and the two questions over the panel
//! (docs/guide/agents-panel.md). Only the layout is here; [`super::view`] makes the words and [`super::act`] does the
//! answers.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Obj, Pad, Role, Size, Style, Ui};

use super::list::{self, Choice, Core};

/// The buttons and the keys of a card stand 8 under what is above them: the card's own gap and this.
const ABOVE: Pad = Pad {
    left: 0.0,
    top: size::S2 - size::TREE_GAP,
    right: 0.0,
    bottom: 0.0,
};

/// What stands below a line with an icon starts where the words of that line start.
const UNDER_ICON: Pad = Pad {
    left: size::CHEVRON + size::TREE_GAP,
    top: 0.0,
    right: 0.0,
    bottom: 0.0,
};

/// The card of the question that is asked now. It is drawn again when a word of it changes, and never for another
/// reason: the keys stay in it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Card {
    /// The session and the request: which question this is.
    pub key: (String, String),
    pub title: String,
    /// "1 of 2", when more than one waits.
    pub place: String,
    pub reason: String,
    /// The line about the values that the card does not show; empty when it shows all.
    pub more: String,
    /// Those values show below that line.
    pub all: bool,
    /// The request asks to run outside its sandbox: what it says of that (none: it does not ask).
    pub outside_sandbox: Option<Vec<(String, String)>>,
    /// The question after it.
    pub then: String,
    /// The keys of the card, each with what it does.
    pub keys: Vec<(String, String)>,
    /// "Allow again…" is open.
    pub open: Option<Choosing>,
}

/// The choice of "Allow again…": in this chat, or in this project.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Choosing {
    /// The row of the project is chosen.
    pub project: bool,
    /// What a yes in this chat gives.
    pub chat: String,
    /// Why a rule of the project is not possible, or not yet; empty when it is.
    pub off: String,
    /// Whom a rule of the project is for.
    pub whom: String,
    /// The rules that a yes would give, each in one line.
    pub rules: Vec<String>,
    /// What the chosen rule covers, one sentence a line.
    pub covers: Vec<String>,
    /// Only this command is chosen; none when there is no narrower rule.
    pub exact: Option<bool>,
    /// A command that the rules run too, and one that still asks; each empty when there is none.
    pub also: String,
    pub still: String,
    /// How many of the user's answers of the last 7 days the rules would have given; empty when there is none.
    pub history: String,
    /// Those commands, once the user asked to see them.
    pub shown: Vec<String>,
    /// The words of the places of a change, and the one that is chosen.
    pub places: Vec<String>,
    pub place: usize,
    /// The sandbox of the session, and what else the user has to know.
    pub notes: Vec<String>,
}

/// A thing that runs and stops with its chat.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Item {
    pub icon: &'static str,
    pub words: String,
    pub time: String,
}

/// A question over the panel. Its button that changes nothing has the keys.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Dialog {
    /// The chat of the agent NAME ends, and these things with it. The question can lie over its row, so it names it.
    End { name: String, items: Vec<Item> },
    /// The budget: what is so, and the words of the button that raises it.
    Raise { says: String, yes: String },
    /// A saved conversation is deleted: which one.
    Forget { says: String },
    /// All of them are, or those of the open project: the words of the two buttons, and none for a project with none.
    ForgetAll {
        says: String,
        here: Option<String>,
        all: String,
    },
    /// Another service would read a conversation that is to go on: who wrote it, and who reads.
    OtherService { says: String, yes: String },
}

/// The question CARD of the agent that is selected in window OS.
pub(super) fn draw(ui: &mut Ui, core: Core, card: &Card, os: u64) {
    let p = core.page;
    let card = card.clone();
    ui.column(move |ui| {
        let c = card.clone();
        ui.ask_box(move |ui| {
            ui.row(|ui| {
                ui.label(&c.title)
                    .style(Style::LabelStrong)
                    .role(Role::Heading)
                    .width(Size::Fill(1.0))
                    .cut();
                if !c.place.is_empty() {
                    ui.label(&c.place).style(Style::Label).colour(T::Muted);
                }
            })
            .gap(Lp(size::S2));
            let card = list::card(os);
            let long = ui.code_reader(
                core.code,
                size::CODE_MOST,
                ("What the agent asks for", &card),
                ("agent.show-more", "Page Down"),
                move |r| p.ask_keys(r),
                list::code_line,
            );
            if let Some(said) = &c.outside_sandbox {
                ui.row(|ui| {
                    ui.icon(|_| mynd::Icon("shield"))
                        .width(Lp(size::CHEVRON))
                        .height(Lp(size::KEY))
                        .colour(T::Attention);
                    ui.label("It asks to run outside its sandbox")
                        .style(Style::LabelStrong)
                        .width(Size::Fill(1.0))
                        .wrap();
                })
                .gap(Lp(size::TREE_GAP));
                if !said.is_empty() {
                    ui.column(|ui| {
                        for (name, text) in said {
                            list::value_row(ui, name, text);
                        }
                    })
                    .pad(UNDER_ICON)
                    .width(Size::Fill(1.0));
                }
            }
            if !c.more.is_empty() {
                let state = if c.all { "open" } else { "closed" };
                let icon = if c.all {
                    "chevron-down"
                } else {
                    "chevron-right"
                };
                ui.row(|ui| {
                    ui.icon(move |_| mynd::Icon(icon))
                        .width(Lp(size::CHEVRON))
                        .height(Lp(size::KEY))
                        .colour(T::Muted);
                    ui.label(&c.more)
                        .style(Style::Label)
                        .colour(T::Muted)
                        .width(Size::Fill(1.0))
                        .wrap();
                })
                .gap(Lp(size::TREE_GAP))
                .width(Size::Fill(1.0))
                .label(&format!("{}, {state}", c.more))
                .press("agent.ask-values", None);
                if c.all {
                    let values = list::card_values(os);
                    ui.column(|ui| {
                        ui.code_reader(
                            core.values,
                            size::CODE_MOST / 2.0,
                            ("The other values of the request", &values),
                            ("agent.values-more", ""),
                            |_| false,
                            list::value_line,
                        );
                    })
                    .pad(UNDER_ICON)
                    .width(Size::Fill(1.0));
                }
            }
            if !c.reason.is_empty() {
                ui.row(|ui| {
                    ui.icon(|_| mynd::Icon("shield"))
                        .width(Lp(size::CHEVRON))
                        .height(Lp(size::KEY))
                        .colour(T::Muted);
                    ui.label(&c.reason)
                        .style(Style::Label)
                        .colour(T::Muted)
                        .width(Size::Fill(1.0))
                        .wrap();
                })
                .gap(Lp(size::TREE_GAP));
            }
            if let Some(open) = &c.open {
                choosing(ui, open);
            }
            ui.row(move |ui| {
                ui.each(core.choices, choice);
            })
            .gap(Lp(size::TREE_GAP))
            .pad(ABOVE)
            .flow();
            let keys = c.keys.clone();
            if !keys.is_empty() {
                ui.when(
                    move |r| p.ask_keys(r),
                    move |ui| {
                        let keys = keys.clone();
                        ui.row(move |ui| {
                            for (key, words) in keys {
                                ui.key_words(&key, &words);
                            }
                        })
                        .gap(Lp(size::CHOICE_PAD))
                        .pad(ABOVE)
                        .centre()
                        .flow();
                    },
                );
                // the first "Show more" gives the card the keys: the buttons of a long question do not move for it
                ui.when(
                    move |r| long.get(r).1 && !p.ask_keys(r),
                    |ui| {
                        ui.row(|_| {}).height(Lp(ABOVE.top + size::KEY));
                    },
                );
            }
        })
        .gap(Lp(size::TREE_GAP))
        .width(Size::Fill(1.0));
        if !card.then.is_empty() {
            let then = card.then.clone();
            ui.row(move |ui| {
                ui.label("Then").style(Style::Label).colour(T::Muted);
                ui.label(&then)
                    .style(Style::Label)
                    .width(Size::Fill(1.0))
                    .cut();
            })
            .pad(Pad::xy(size::CHOICE_PAD, size::S1))
            .gap(Lp(size::S2))
            .centre()
            .fill(T::Control)
            .colour(T::Border)
            .ring_current()
            .round(T::RBtn)
            .width(Size::Fill(1.0));
        }
    })
    .gap(Lp(size::TREE_GAP))
    .pad(Pad {
        left: size::S2,
        top: 0.0,
        right: size::S2,
        bottom: size::S2,
    })
    .width(Size::Fill(1.0));
}

/// The two rows of "Allow again…": what each gives, before the user says yes.
fn choosing(ui: &mut Ui, open: &Choosing) {
    let muted = |ui: &mut Ui, words: &str| {
        ui.label(words)
            .style(Style::Label)
            .colour(T::Muted)
            .width(Size::Fill(1.0))
            .wrap();
    };
    ui.label("Do not ask again for this")
        .style(Style::LabelStrong)
        .width(Size::Fill(1.0))
        .wrap();
    let chat = open.chat.clone();
    ui.radio_row(
        !open.project,
        false,
        "In this chat",
        "agent.again-chat",
        |ui| {
            muted(ui, &chat);
        },
    );
    let off = !open.off.is_empty();
    let title = match off {
        true => "In this project: not possible",
        false => "In this project",
    };
    let open = open.clone();
    ui.radio_row(open.project, off, title, "agent.again-project", move |ui| {
        if off {
            muted(ui, &open.off);
            return;
        }
        muted(ui, &open.whom);
        if !open.rules.is_empty() {
            ui.row(|ui| {
                for rule in &open.rules {
                    ui.row(|ui| {
                        ui.label(rule).style(Style::SmallCode).cut();
                    })
                    .fill(T::Control)
                    .round(T::RBtn)
                    .pad(Pad::xy(size::S1, 0.0));
                }
            })
            .gap(Lp(size::S1))
            .width(Size::Fill(1.0))
            .flow();
        }
        if !open.project {
            return;
        }
        if !open.places.is_empty() {
            let commands = [
                "agent.rule-place-0",
                "agent.rule-place-1",
                "agent.rule-place-2",
            ];
            let parts: Vec<(&str, &str)> = commands
                .into_iter()
                .zip(open.places.iter().map(String::as_str))
                .collect();
            let place = open.place;
            ui.small_choice("Which files the rule covers", &parts, move |_| place);
        }
        for line in &open.covers {
            muted(ui, line);
        }
        for (what, command) in [("Also runs", &open.also), ("Still asks", &open.still)] {
            if !command.is_empty() {
                muted(ui, &format!("{what}: {command}"));
            }
        }
        if !open.history.is_empty() {
            muted(ui, &format!("7 days: {}", open.history));
            let words = match open.shown.is_empty() {
                true => "Show",
                false => "Hide",
            };
            ui.row(|ui| {
                ui.command_button("agent.rule-history").words(words);
            });
            for command in &open.shown {
                ui.label(command)
                    .style(Style::SmallCode)
                    .width(Size::Fill(1.0))
                    .wrap();
            }
        }
        if let Some(exact) = open.exact {
            let parts = [
                ("agent.rule-wide", "All of these"),
                ("agent.rule-exact", "Only this command"),
            ];
            ui.small_choice("How much the rule covers", &parts, move |_| {
                usize::from(exact)
            });
        }
        for note in &open.notes {
            muted(ui, note);
        }
    });
}

/// The button of an answer.
fn choice(ui: &mut Ui, it: Obj<Choice>) {
    ui.switch(
        move |r| (it.command(r), it.words(r)),
        move |ui, (command, words)| {
            // the button of an object that is not in use now
            if command.is_empty() {
                return;
            }
            let mut b = ui.button_any(command, Some(it.erase()));
            b.words(words);
            if command == "agent.allow-once" || command == "agent.again-yes" {
                b.primary();
            }
        },
    );
}

/// The question DIALOG over the panel; TAG is on it and on its buttons. LOW: the list has two rows or more.
pub(super) fn dialog(ui: &mut Ui, dialog: &Dialog, tag: &str, low: bool) {
    let (title, no, yes, command) = match dialog {
        Dialog::End { name, items } => (
            format!("End the chat of {name}?"),
            "Keep it running",
            match items.len() {
                1 => "Stop it and end".to_owned(),
                _ => "Stop them and end".to_owned(),
            },
            "agent.end-yes",
        ),
        Dialog::Raise { yes, .. } => (
            "Raise the budget?".to_owned(),
            "Do not raise it",
            yes.clone(),
            "agent.raise-yes",
        ),
        Dialog::Forget { .. } => (
            "Delete this conversation?".to_owned(),
            "Cancel",
            "Delete".to_owned(),
            "agent.delete-yes",
        ),
        Dialog::ForgetAll { all, .. } => (
            "Delete all conversations?".to_owned(),
            "Cancel",
            all.clone(),
            "agent.delete-all",
        ),
        Dialog::OtherService { yes, .. } => (
            "Go on here?".to_owned(),
            "Cancel",
            yes.clone(),
            "agent.go-on-yes",
        ),
    };
    let here = match dialog {
        Dialog::ForgetAll { here, .. } => here.clone(),
        _ => None,
    };
    let (body, on) = (dialog.clone(), tag.to_owned());
    let ends = !matches!(dialog, Dialog::Raise { .. } | Dialog::OtherService { .. });
    ui.dialog(
        tag,
        &title,
        if low {
            size::DIALOG_LOW
        } else {
            size::DIALOG_TOP
        },
        move |ui| match &body {
            Dialog::End { items, .. } => {
                says(
                    ui,
                    match items.len() {
                        1 => "This is still running and will stop when the chat ends:",
                        _ => "These are still running and will stop when the chat ends:",
                    },
                );
                for item in items {
                    runs(ui, item.clone());
                }
            }
            Dialog::Raise { says: words, .. }
            | Dialog::Forget { says: words }
            | Dialog::ForgetAll { says: words, .. }
            | Dialog::OtherService { says: words, .. } => says(ui, words),
        },
        move |ui| {
            ui.command_button("agent.dialog-no")
                .words(no)
                .tag(&on)
                .autofocus();
            if let Some(here) = &here {
                ui.command_button("agent.delete-here")
                    .words(here)
                    .tag(&on)
                    .danger();
            }
            let mut b = ui.command_button(command);
            b.words(&yes).tag(&on);
            if ends {
                b.danger();
            }
        },
    );
}

fn says(ui: &mut Ui, words: &str) {
    let words = words.to_owned();
    ui.row(move |ui| {
        ui.label(&words)
            .colour(T::Muted)
            .width(Size::Fill(1.0))
            .wrap();
    })
    .pad(Pad {
        top: size::TREE_GAP,
        ..Pad::default()
    })
    .width(Size::Fill(1.0));
}

fn runs(ui: &mut Ui, item: Item) {
    ui.row(move |ui| {
        ui.icon(move |_| mynd::Icon(item.icon))
            .width(Lp(size::CHEVRON))
            .colour(T::Muted);
        ui.label(&item.words)
            .style(Style::Label)
            .width(Size::Fill(1.0))
            .cut();
        ui.label(&item.time).style(Style::Time).colour(T::Muted);
    })
    .gap(Lp(size::S2))
    // a line is 24 high, and 4 under the one before it
    .pad(Pad {
        top: size::S1,
        ..Pad::default()
    })
    .height(Lp(size::STEP + size::S1))
    .centre()
    .width(Size::Fill(1.0));
}
