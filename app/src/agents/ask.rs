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
    pub open: bool,
    /// The request asks to run outside its sandbox: what it says of that (none: it does not ask).
    pub outside_sandbox: Option<Vec<(String, String)>>,
    /// The question after it.
    pub then: String,
    /// What Ctrl Enter and Esc do, with their keys; empty when the agent has no such option.
    pub yes: Option<(String, String)>,
    pub no: Option<(String, String)>,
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
                let state = if c.open { "open" } else { "closed" };
                let icon = if c.open {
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
                if c.open {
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
            ui.row(move |ui| {
                ui.each(core.choices, choice);
            })
            .gap(Lp(size::TREE_GAP))
            .pad(ABOVE)
            .flow();
            let (yes, no) = (c.yes.clone(), c.no.clone());
            if yes.is_some() || no.is_some() {
                ui.when(
                    move |r| p.ask_keys(r),
                    move |ui| {
                        let keys = [yes.clone(), no.clone()];
                        ui.row(move |ui| {
                            for (key, words) in keys.into_iter().flatten() {
                                ui.key_words(&key, &words);
                            }
                        })
                        .gap(Lp(size::CHOICE_PAD))
                        .pad(ABOVE)
                        .centre();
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
            if command == "agent.allow-once" {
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
    };
    let here = match dialog {
        Dialog::ForgetAll { here, .. } => here.clone(),
        _ => None,
    };
    let (body, on) = (dialog.clone(), tag.to_owned());
    let ends = !matches!(dialog, Dialog::Raise { .. });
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
            | Dialog::ForgetAll { says: words, .. } => says(ui, words),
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
