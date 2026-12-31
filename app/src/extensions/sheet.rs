//! The questions over the Extensions view: the languages of a project at first use, their installation as it goes, and
//! what is not there after the address gave no answer (pictures 1, 2 and 3 of the design "Languages and agents come
//! from extensions").

use mot::Token as T;
use mynd::kit::size;
use mynd::{Size, Style, Ui};
use tafl::{List, Obj};

use kvardi::Lp;

const NAME: f32 = 120.0;
const NUMBER: f32 = 80.0;

/// How a language stands that is there; its line has a check.
pub(super) const READY: &str = "ready";

/// One line of a question: a language, a server, or a group of them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Offered {
    pub name: String,
    /// How many files, or how it stands.
    pub state: String,
    pub size: String,
    /// The language's server, or why there is none.
    pub server: String,
    pub server_size: String,
    /// What the language and its servers bring, in bytes.
    pub bytes: u64,
    pub server_bytes: u64,
    /// The box of the language; none where nothing can be chosen.
    pub on: Option<bool>,
    /// The box of the server; none where nothing can be chosen.
    pub server_on: Option<bool>,
    /// Bytes come: DONE of OF. 0 of 0: no line.
    pub done: u32,
    pub of: u32,
    pub warn: bool,
}

/// A question as the view holds it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Offer {
    /// `first`, `progress` or `offline`.
    pub kind: &'static str,
    pub title: String,
    pub lead: String,
    pub lines: Vec<Offered>,
    pub note: String,
    /// The words of the button that goes on; empty: none.
    pub primary: String,
    pub close: String,
}

impl Offer {
    /// Choose or leave the language (or, with SERVER, the server) of line LINE, where it has a box.
    pub(crate) fn tick(&mut self, line: u64, server: bool) {
        let Some(l) = usize::try_from(line)
            .ok()
            .and_then(|n| self.lines.get_mut(n))
        else {
            return;
        };
        let on = if server { &mut l.server_on } else { &mut l.on };
        if let Some(on) = on {
            *on = !*on;
        }
        if self.kind == "first" {
            self.primary = self.total_words();
        }
    }

    /// The words of the button that installs what is chosen, with what that brings.
    pub(crate) fn total_words(&self) -> String {
        let bytes = |l: &Offered| {
            if l.on == Some(true) {
                l.bytes
                    + if l.server_on == Some(true) {
                        l.server_bytes
                    } else {
                        0
                    }
            } else {
                0
            }
        };
        let all = self.lines.iter().all(|l| l.on != Some(false));
        let words = if all { "Install all" } else { "Install" };
        match super::live::size_words(self.lines.iter().map(bytes).sum()) {
            size if size.is_empty() => words.to_owned(),
            size => format!("{words} \u{b7} {size}"),
        }
    }
}

tafl::model! {
    #[derive(Default)]
    pub struct Sheet {
        /// Empty: no question.
        pub kind: String,
        pub title: String,
        pub lead: String,
        pub note: String,
        pub primary: String,
        pub close: String,
        /// The button that stops the question for good is there.
        pub never: bool,
    }
}

tafl::model! {
    #[derive(Default)]
    pub struct Item {
        pub name: String,
        pub state: String,
        pub size: String,
        pub server: String,
        pub server_size: String,
        /// `on`, `off`, or empty for no box.
        pub tick: String,
        pub server_tick: String,
        pub done: u32,
        pub of: u32,
        pub warn: bool,
    }
}

fn tick(on: Option<bool>) -> String {
    match on {
        Some(true) => "on",
        Some(false) => "off",
        None => "",
    }
    .to_owned()
}

/// The question's head and lines as they are drawn; a line's id is its place.
pub(super) fn parts(offer: Option<&Offer>) -> (Sheet, Vec<(u64, Item)>) {
    let Some(o) = offer else {
        return (Sheet::default(), Vec::new());
    };
    let head = Sheet {
        kind: o.kind.to_owned(),
        title: o.title.clone(),
        lead: o.lead.clone(),
        note: o.note.clone(),
        primary: o.primary.clone(),
        close: o.close.clone(),
        never: o.kind == "first",
    };
    let lines = (0u64..)
        .zip(&o.lines)
        .map(|(id, l)| {
            let item = Item {
                name: l.name.clone(),
                state: l.state.clone(),
                size: l.size.clone(),
                server: l.server.clone(),
                server_size: l.server_size.clone(),
                tick: tick(l.on),
                server_tick: tick(l.server_on),
                done: l.done,
                of: l.of,
                warn: l.warn,
            };
            (id, item)
        })
        .collect();
    (head, lines)
}

fn tick_box(ui: &mut Ui, row: Obj<Item>, server: bool) {
    ui.switch(
        move |r| {
            let i = row.get(r);
            if server {
                (i.server_tick, i.server)
            } else {
                (i.tick, i.name)
            }
        },
        move |ui, (tick, name)| {
            if tick.is_empty() {
                ui.row(|_| {}).width(Lp(size::MARK));
                return;
            }
            let cmd = if server {
                "extensions.tick-server"
            } else {
                "extensions.tick"
            };
            ui.check_box(tick == "on", name, cmd, Some(row.erase()));
        },
    );
}

impl mynd::Present for Item {
    fn present(ui: &mut Ui, row: Obj<Self>) {
        ui.row(move |ui| {
            tick_box(ui, row, false);
            ui.row(move |ui| {
                ui.text(move |r| row.get(r).name).cut();
            })
            .width(Lp(NAME));
            ui.column(move |ui| {
                ui.when(
                    move |r| row.get(r).of > 0,
                    move |ui| {
                        ui.switch(
                            move |r| {
                                let i = row.get(r);
                                (i.done, i.of)
                            },
                            |ui, (done, of)| {
                                ui.progress(*done, *of);
                            },
                        );
                    },
                );
                ui.switch(
                    move |r| {
                        let i = row.get(r);
                        (i.warn, i.state == READY)
                    },
                    move |ui, (warn, ready)| {
                        let tone = match (*warn, *ready) {
                            (true, _) => T::Warn,
                            (_, true) => T::Ok,
                            _ => T::Muted,
                        };
                        let ready = *ready;
                        ui.row(move |ui| {
                            if ready {
                                ui.icon(|_| mynd::Icon("check"))
                                    .width(Lp(size::CHEVRON))
                                    .height(Lp(size::CHEVRON))
                                    .colour(tone);
                            }
                            ui.text(move |r| row.get(r).state)
                                .style(Style::Small)
                                .colour(tone)
                                .cut();
                        })
                        .gap(Lp(size::S1))
                        .centre();
                    },
                );
            })
            .width(Size::Fill(1.0));
            ui.row(move |ui| {
                ui.spacer();
                ui.text(move |r| row.get(r).size).style(Style::Small);
            })
            .width(Lp(NUMBER));
            tick_box(ui, row, true);
            ui.row(move |ui| {
                ui.text(move |r| row.get(r).server)
                    .style(Style::Small)
                    .cut();
            })
            .width(Lp(NAME));
            ui.row(move |ui| {
                ui.spacer();
                ui.text(move |r| row.get(r).server_size).style(Style::Small);
            })
            .width(Lp(NUMBER));
        })
        .gap(Lp(size::S2))
        // the state's column takes the room that is left: without this it has none
        .width(Size::Fill(1.0))
        .centre();
    }
}

/// The question, over the page.
pub(super) fn dialog(ui: &mut Ui, head: Obj<Sheet>, items: List<Item>) {
    ui.switch(
        move |r| head.get(r).title,
        move |ui, title| {
            ui.dialog_with_x(
                "extensions.sheet",
                title,
                size::DIALOG_TOP,
                "extensions.sheet-hide",
                move |ui| {
                    ui.text(move |r| head.get(r).lead)
                        .style(Style::Label)
                        .colour(T::Muted)
                        .width(Size::Fill(1.0))
                        .wrap();
                    ui.list(items, |ui, item| {
                        ui.show(item);
                    })
                    .label("What is offered")
                    .width(Size::Fill(1.0));
                    ui.text(move |r| head.get(r).note)
                        .style(Style::Small)
                        .width(Size::Fill(1.0))
                        .wrap();
                },
                move |ui| {
                    ui.switch(
                        move |r| {
                            let h = head.get(r);
                            (h.primary, h.close, h.never)
                        },
                        |ui, (primary, close, never)| {
                            if *never {
                                ui.command_button("extensions.sheet-never").quiet();
                            }
                            ui.command_button("extensions.sheet-close").words(close);
                            if !primary.is_empty() {
                                ui.command_button("extensions.sheet-go")
                                    .words(primary)
                                    .primary();
                            }
                        },
                    );
                },
            );
        },
    );
}
