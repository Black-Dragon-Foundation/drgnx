//! How the Extensions view is drawn: the list of a tab beside the page of the picked one; in a narrow tile one of the
//! two, with a way back (pictures 4, 5, 6 and 12).

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::{Tone, size};
use mynd::{Pad, Size, Style, Ui};
use tafl::{List, Obj, State};

use super::rows::{ExtensionLine, ExtensionRow};
use super::sheet::{self, Item, Sheet};

/// Under this width one of the list and the page shows.
const BOTH: f32 = 720.0;
const LIST: f32 = 420.0;
const MARK: f32 = 32.0;
const BIG_MARK: f32 = 56.0;
/// The name's column of a box of the page.
const NAMES: f32 = 200.0;

tafl::model! {
    /// What stands over the lines of the page, and the counts of the tabs.
    #[derive(Default)]
    pub struct Head {
        /// 0 Installed, 1 Updates, 2 Available.
        pub tab: u8,
        pub installed: u32,
        pub updates: u32,
        pub available: u32,
        /// The footer's words: which list this is.
        pub source: String,
        /// The picked one's repository.
        pub address: String,
        /// A language is picked.
        pub picked: bool,
        pub mark: String,
        pub name: String,
        pub version: String,
        pub about: String,
        pub meta: String,
        pub trust: String,
        pub signed: bool,
        /// An update can run with no card.
        pub updates_run: bool,
        /// The words of "turn off in this project"; empty: no such button.
        pub off_words: String,
        /// The card's two buttons; an empty primary: nothing can be said yes to.
        pub primary: String,
        pub other: String,
        /// The field for an address is there.
        pub adding: bool,
        /// `available`, `installed`, `update` or `asks-more`.
        pub stands: String,
        /// Why the last action did not go.
        pub error: String,
        /// The name of the extension whose removal is asked about; empty: no question.
        pub ask: String,
    }
}

/// The tag of the question of a removal and of its buttons.
pub(super) const ASK: &str = "extensions.ask";

/// The question before the folder of an agent program goes: its sign-in and its files come back from nowhere.
fn ask(ui: &mut Ui, head: Obj<Head>) {
    ui.switch(
        move |r| head.get(r).ask,
        move |ui, name| {
            ui.dialog(
                ASK,
                &format!("Remove {name}?"),
                size::DIALOG_TOP,
                |ui| {
                    ui.row(|ui| {
                        ui.label(
                            "Its sign-in and its own files go away, and nothing brings them back. The files of \
                             your projects stay.",
                        )
                        .colour(T::Muted)
                        .width(Size::Fill(1.0))
                        .wrap();
                    })
                    .pad(Pad {
                        top: size::S2,
                        ..Pad::default()
                    })
                    .width(Size::Fill(1.0));
                },
                |ui| {
                    ui.command_button("extensions.keep")
                        .words("Keep")
                        .tag(ASK)
                        .autofocus();
                    ui.command_button("extensions.remove-yes")
                        .words("Remove")
                        .tag(ASK)
                        .danger();
                },
            );
        },
    );
}

fn mark(ui: &mut Ui, side: f32, words: impl Fn(&tafl::Rd) -> String + 'static) {
    ui.row(move |ui| {
        ui.spacer();
        ui.text(words).style(Style::Strong).colour(T::Muted);
        ui.spacer();
    })
    .width(Lp(side))
    .height(Lp(side))
    .centre()
    .round(T::RBtn)
    .fill(T::Control);
}

impl mynd::Present for ExtensionRow {
    fn present(ui: &mut Ui, row: Obj<Self>) {
        ui.switch(
            move |r| {
                let row = row.get(r);
                (row.kind, row.open, row.picked)
            },
            move |ui, (kind, open, picked)| match kind.as_str() {
                "section" => {
                    let chevron = if *open {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    };
                    ui.tree_row(move |ui| {
                        ui.icon(move |_| mynd::Icon(chevron))
                            .width(Lp(size::CHEVRON))
                            .colour(T::Muted);
                        ui.text(move |r| row.get(r).name).style(Style::Section);
                        ui.text(move |r| row.get(r).version).style(Style::Small);
                    })
                    .press("extensions.fold", Some(row.erase()));
                }
                "language" => language(ui, row, *picked),
                "get" => {
                    ui.column(move |ui| {
                        ui.switch(
                            move |r| row.get(r).button,
                            |ui, words| {
                                // in a row, so that the button has its own width
                                ui.row(|ui| {
                                    ui.command_button("extensions.refresh").words(words).small();
                                });
                            },
                        );
                        ui.when(
                            move |r| !row.get(r).about.is_empty(),
                            move |ui| {
                                ui.text(move |r| row.get(r).about)
                                    .style(Style::Small)
                                    .colour(T::Warn)
                                    .wrap();
                            },
                        );
                    })
                    .gap(Lp(size::S1))
                    .pad(Pad::xy(size::S2, size::S1));
                }
                _ => {
                    ui.tree_row(move |ui| {
                        ui.text(move |r| row.get(r).name).style(Style::Muted).cut();
                    });
                }
            },
        );
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("extensions.pick")
            .add("extensions.install")
            .add("extensions.remove");
    }
}

fn language(ui: &mut Ui, row: Obj<ExtensionRow>, picked: bool) {
    let mut block = ui.row(move |ui| {
        mark(ui, MARK, move |r| row.get(r).mark);
        ui.column(move |ui| {
            ui.row(move |ui| {
                ui.text(move |r| row.get(r).name).style(Style::Medium).cut();
                ui.text(move |r| row.get(r).version).style(Style::Small);
                ui.text(move |r| row.get(r).chip)
                    .style(Style::Small)
                    .colour(T::Warn)
                    .cut();
                ui.spacer();
                ui.text(move |r| {
                    if row.get(r).signed {
                        "drgnx".to_owned()
                    } else {
                        "not checked".to_owned()
                    }
                })
                .style(Style::Small)
                .colour(T::Subtle);
            })
            .gap(Lp(size::S1))
            .centre()
            // a long chip is cut before the name is
            .first_kept();
            // with nothing to say the name is the one line, level with the middle of the mark
            ui.when(
                move |r| !row.get(r).about.is_empty(),
                move |ui| {
                    ui.text(move |r| row.get(r).about).style(Style::Small).cut();
                },
            );
        })
        .width(Size::Fill(1.0));
        ui.switch(
            move |r| row.get(r).button,
            move |ui, words| {
                let cmd = match words.as_str() {
                    "" => return,
                    "Install" | "Add\u{2026}" => "extensions.install",
                    "Update" => "extensions.update",
                    "Review\u{2026}" => "extensions.review",
                    "Stop" => "extensions.stop",
                    "Try again" => "extensions.install",
                    _ => "extensions.pick",
                };
                ui.button(cmd, row).words(words).small();
            },
        );
    });
    block
        .gap(Lp(size::S2))
        .pad(Pad::xy(size::S2, size::S1))
        .centre()
        .round(T::RBtn)
        .press("extensions.pick", Some(row.erase()));
    if picked {
        block.fill(T::Sel);
    }
}

impl mynd::Present for ExtensionLine {
    fn present(ui: &mut Ui, line: Obj<Self>) {
        ui.switch(
            move |r| line.get(r).kind,
            move |ui, kind| {
                if kind == "head" {
                    ui.row(move |ui| {
                        ui.text(move |r| line.get(r).name).style(Style::Strong);
                    })
                    .pad(Pad::xy(size::S2, size::S1));
                    return;
                }
                let kept = kind == "kept";
                ui.row(move |ui| {
                    // the user says yes to these words: none is ever cut
                    ui.row(move |ui| {
                        ui.text(move |r| line.get(r).name)
                            .wrap()
                            .width(Size::Fill(1.0));
                    })
                    .width(Lp(NAMES));
                    ui.column(move |ui| {
                        ui.text(move |r| line.get(r).words)
                            .style(Style::Muted)
                            .wrap();
                    })
                    .width(Size::Fill(1.0));
                    ui.switch(
                        move |r| match line.get(r).state.as_str() {
                            "new" => T::Warn,
                            "on" => T::Ok,
                            _ => T::Subtle,
                        },
                        move |ui, colour| {
                            ui.text(move |r| line.get(r).state)
                                .style(Style::Small)
                                .colour(*colour);
                        },
                    );
                    if kept {
                        ui.button("extensions.go-back", line)
                            .words("Go back")
                            .small();
                    }
                })
                .gap(Lp(size::S2))
                .pad(Pad::xy(size::S2, size::S1));
            },
        );
    }
}

/// What the pages of all tabs have in common: the words of the search, the question and the address.
#[derive(Clone, Copy)]
pub(super) struct Shared {
    pub query: State<String>,
    pub sheet: Obj<Sheet>,
    pub items: List<Item>,
    pub address: State<String>,
}

/// The objects of one tab's page: the head, the list and the picked one's lines are of the project of its window.
#[derive(Clone, Copy)]
pub(super) struct Core {
    pub head: Obj<Head>,
    pub rows: List<ExtensionRow>,
    pub lines: List<ExtensionLine>,
    pub query: State<String>,
    pub sheet: Obj<Sheet>,
    pub items: List<Item>,
    pub address: State<String>,
}

fn list_side(ui: &mut Ui, core: Core, beside: bool) {
    let h = core.head;
    let width = if beside {
        Size::Fixed(Lp(LIST))
    } else {
        Size::Fill(1.0)
    };
    ui.column(move |ui| {
        ui.field_box(move |ui| {
            ui.input(core.query)
                .hint("Search extensions")
                .label("Search extensions")
                .tag("extensions-search")
                .plain()
                .width(Size::Fill(1.0));
        });
        ui.switch(
            move |r| {
                let h = h.get(r);
                (h.installed, h.updates, h.available)
            },
            move |ui, (installed, updates, available)| {
                let words = [
                    format!("Installed {installed}"),
                    format!("Updates {updates}"),
                    format!("Available {available}"),
                ];
                let parts = [
                    ("extensions.installed", words[0].as_str()),
                    ("extensions.updates", words[1].as_str()),
                    ("extensions.available", words[2].as_str()),
                ];
                ui.choice("Which extensions show", &parts, move |r| {
                    usize::from(h.get(r).tab)
                });
            },
        );
        ui.list(core.rows, |ui, row| {
            ui.show(row);
        })
        .group("extensions")
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0));
        ui.when(
            move |r| h.get(r).adding,
            move |ui| {
                ui.field_box(move |ui| {
                    ui.input(core.address)
                        .label("Address of the extension's repository")
                        .tag("extensions-address")
                        .plain()
                        .width(Size::Fill(1.0));
                });
                ui.text(|_| "drgnx did not check what an address gives.".to_owned())
                    .style(Style::Small)
                    .colour(T::Warn);
                ui.row(|ui| {
                    ui.command_button("extensions.add-go").primary().small();
                })
                .gap(Lp(size::S1));
            },
        );
        ui.row(move |ui| {
            ui.text(move |r| h.get(r).source).style(Style::Small).cut();
            ui.spacer();
            ui.command_button("extensions.add").quiet().small();
            ui.icon_button(
                mynd::Icon("refresh-cw"),
                "Get the list again",
                "extensions.refresh",
            );
        })
        .centre();
    })
    .gap(Lp(size::S1))
    .pad(Pad::xy(size::S2, size::S1))
    .width(width)
    .height(Size::Fill(1.0));
}

fn buttons(ui: &mut Ui, h: Obj<Head>) {
    ui.switch(
        move |r| {
            let h = h.get(r);
            (h.stands, h.updates_run, h.off_words, h.primary, h.other)
        },
        |ui, (stands, updates_run, off_words, primary, other)| {
            let updates_run = *updates_run;
            ui.row(move |ui| {
                match stands.as_str() {
                    "card" => {
                        if !primary.is_empty() {
                            ui.command_button("extensions.card-go")
                                .words(primary)
                                .primary();
                        }
                        ui.command_button("extensions.card-close").words(other);
                        return;
                    }
                    "available" => {
                        ui.command_button("extensions.install").primary();
                        return;
                    }
                    "announced" => {
                        ui.command_button("extensions.install")
                            .words("Add\u{2026}")
                            .primary();
                        return;
                    }
                    "no-parser" => {
                        ui.command_button("extensions.install").primary();
                    }
                    "update" if updates_run => {
                        ui.command_button("extensions.update").primary();
                    }
                    "update" | "asks-more" => {
                        ui.command_button("extensions.review").primary();
                    }
                    "working" => {
                        ui.command_button("extensions.stop").words("Stop");
                        return;
                    }
                    "failed" | "failed-new" => {
                        ui.command_button("extensions.install")
                            .words("Try again")
                            .primary();
                        if stands == "failed-new" {
                            return;
                        }
                    }
                    "unbuilt" => {
                        ui.command_button("extensions.install")
                            .words("Build")
                            .primary();
                    }
                    "withdrawn" => {
                        ui.command_button("extensions.remove");
                        return;
                    }
                    _ => {}
                }
                if !off_words.is_empty() {
                    ui.command_button("extensions.turn-off-here")
                        .words(off_words);
                }
                ui.command_button("extensions.remove");
            })
            .gap(Lp(size::S1));
        },
    );
}

fn page_side(ui: &mut Ui, core: Core, back: bool) {
    let h = core.head;
    ui.column(move |ui| {
        if back {
            ui.row(|ui| {
                ui.command_button("extensions.back").quiet().small();
            });
        }
        ui.row(move |ui| {
            mark(ui, BIG_MARK, move |r| h.get(r).mark);
            ui.column(move |ui| {
                ui.row(move |ui| {
                    ui.text(move |r| h.get(r).name).style(Style::Strong);
                    ui.text(move |r| h.get(r).version).style(Style::Small);
                })
                .gap(Lp(size::S2))
                .centre();
                ui.text(move |r| h.get(r).about);
                ui.text(move |r| h.get(r).meta).style(Style::Small);
                ui.text(move |r| h.get(r).address)
                    .style(Style::Small)
                    .colour(T::Subtle)
                    .cut();
            })
            .width(Size::Fill(1.0));
        })
        .gap(Lp(size::S3));
        ui.switch(
            move |r| h.get(r).signed,
            move |ui, signed| {
                let (icon, tone) = if *signed {
                    ("shield-check", Tone::Info)
                } else {
                    ("shield-off", Tone::Warn)
                };
                ui.notice(icon, tone, move |r| h.get(r).trust);
            },
        );
        buttons(ui, h);
        ui.when(
            move |r| !h.get(r).error.is_empty(),
            move |ui| {
                ui.notice("circle-alert", Tone::Error, move |r| h.get(r).error);
            },
        );
        ui.list(core.lines, |ui, line| {
            ui.show(line);
        })
        .label("About the extension")
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0));
    })
    .gap(Lp(size::S3))
    .pad(Pad::xy(size::S3, size::S3))
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}

pub(super) fn install(docs: &mut mynd::Documents, name: &str, core: Core) {
    docs.present::<ExtensionRow>();
    docs.present::<ExtensionLine>();
    docs.present::<Item>();
    docs.register(name, move |ui, _| {
        // a question stands over the page
        ui.stack(move |ui| {
            pages(ui, core);
            ui.when(
                move |r| !core.sheet.get(r).kind.is_empty(),
                move |ui| sheet::dialog(ui, core.sheet, core.items),
            );
            ui.when(
                move |r| !core.head.get(r).ask.is_empty(),
                move |ui| ask(ui, core.head),
            );
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0));
        Ok(())
    });
}

fn pages(ui: &mut Ui, core: Core) {
    let h = core.head;
    ui.room(&[BOTH], &[], move |ui, now| {
        ui.switch(
            move |r| (now.get(r).0 > 0, h.get(r).picked),
            move |ui, (both, picked)| {
                let (both, picked) = (*both, *picked);
                ui.row(move |ui| {
                    if both || !picked {
                        list_side(ui, core, both);
                    }
                    if both {
                        ui.row(|_| {})
                            .width(Lp(1.0))
                            .height(Size::Fill(1.0))
                            .fill(T::BorderSubtle);
                    }
                    if picked {
                        page_side(ui, core, !both);
                    } else if both {
                        ui.centred_state("blocks", |_| "Pick an extension.".to_owned())
                            .width(Size::Fill(1.0))
                            .height(Size::Fill(1.0));
                    }
                })
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
            },
        );
    })
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}
