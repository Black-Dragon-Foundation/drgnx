//! What the small list of the clipboard draws (docs/guide/clipboard.md): its head with the filters and the search, the rows of
//! the Clipboard view, and a foot that says the keys.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Level, Obj, Pad, Role, Size, Style, Ui};
use tafl::State;

use super::page::{self, Core, Page};
use super::rows::Filter;
use super::small::TOP;
use crate::parts::{ENTER, SIDE};

/// The height of the head and of the foot.
pub(super) const HEAD: f32 = 30.0;
pub(super) const FOOT: f32 = 34.0;

/// The small list with the number TAB, as the document NAME.
pub(super) fn install(docs: &mut mynd::Documents, name: &str, tab: u64, core: &Core) {
    let core = core.clone();
    docs.register(name, move |ui, _| {
        let core = core.clone();
        ui.card(Level::Overlay, move |ui| {
            let p = core.page;
            head(ui, &core, tab);
            middle(ui, &core, tab);
            ui.when(
                move |r| !p.note(r).is_empty(),
                move |ui| {
                    ui.row(move |ui| {
                        ui.text(move |r| p.note(r))
                            .style(Style::Small)
                            .role(Role::Status)
                            .width(Size::Fill(1.0))
                            .cut();
                    })
                    .pad(Pad {
                        left: SIDE,
                        top: TOP,
                        right: SIDE,
                        bottom: 0.0,
                    })
                    .width(Size::Fill(1.0));
                },
            );
            ui.row(|_| {}).height(Lp(TOP - 1.0));
            ui.row(|_| {})
                .width(Size::Fill(1.0))
                .height(Lp(1.0))
                .fill(T::Border);
            let name = core.name;
            ui.switch(
                move |r| (p.asks(r), p.naming(r)),
                move |ui, (asks, names)| {
                    if !asks.is_empty() {
                        question(ui, asks, &page::button(tab));
                    } else if *names {
                        naming(ui, name, tab);
                    } else {
                        foot(ui, p);
                    }
                },
            );
            ui.text(move |r| p.said(r))
                .role(Role::Status)
                .width(Lp(0.0))
                .height(Lp(0.0));
        })
        .pad(Pad {
            left: 0.0,
            top: TOP,
            right: 0.0,
            bottom: 0.0,
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0))
        .label("Older pieces")
        .user_only();
        Ok(())
    });
}

/// The filters with the key that steps through them, and the search.
fn head(ui: &mut Ui, core: &Core, tab: u64) {
    let (p, words, tag) = (core.page, core.words, page::tag(tab));
    ui.row(move |ui| {
        let parts = Filter::SMALL.map(page::part);
        ui.small_choice("Filter", &parts, move |r| {
            let on = Filter::ALL[p.filter(r) as usize % Filter::ALL.len()];
            Filter::SMALL.iter().position(|f| *f == on).unwrap_or(0)
        })
        .tag(&tag);
        ui.keycap("Tab");
        ui.input(words)
            .label("Search the clipboard")
            .hint("Type to search")
            .hint_at_end()
            .group(&tag)
            .tag(&tag)
            .plain()
            .width(Size::Fill(1.0));
    })
    .pad(Pad {
        left: size::S2,
        top: 0.0,
        right: size::S2,
        bottom: TOP,
    })
    .gap(Lp(size::S2))
    .height(Lp(HEAD))
    .centre()
    .width(Size::Fill(1.0));
}

/// The rows, or why there is none.
fn middle(ui: &mut Ui, core: &Core, tab: u64) {
    let (p, rows) = (core.page, core.rows);
    ui.switch(
        move |r| (p.empty(r), !p.none(r).is_empty()),
        move |ui, (empty, none)| {
            if *empty {
                ui.column(|ui| {
                    ui.spacer();
                    ui.row(|ui| {
                        ui.spacer();
                        ui.label("What you copy, cut or delete comes here.")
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
            } else if *none {
                page::none(ui, p);
            } else {
                ui.list(rows, |ui, it| page::piece_row(ui, it, page::Ends::Lines))
                    .label("Pieces")
                    .group(&page::tag(tab))
                    .tag(&page::list(tab))
                    .letters_to_field()
                    .width(Size::Fill(1.0))
                    .height(Size::Fill(1.0));
            }
        },
    );
}

/// The words WHAT with their KEY, which run CMD on a click. What has the lowest ORDER goes first when there is no room.
fn key(ui: &mut Ui, what: &str, key: &str, cmd: &str, order: u32) {
    let (what, key) = (what.to_owned(), key.to_owned());
    let name = what.clone();
    ui.row(move |ui| {
        ui.label(&what).style(Style::Small).colour(T::Muted);
        if !key.is_empty() {
            ui.keycap(&key);
        }
    })
    .gap(Lp(size::TREE_GAP))
    .centre()
    .label(&name)
    .press(cmd, None)
    .drop_order(order);
}

fn foot(ui: &mut Ui, p: Obj<Page>) {
    ui.row(move |ui| {
        ui.switch(
            move |r| (p.act(r), p.act_cmd(r), p.passive(r), p.older_key(r)),
            move |ui, (act, cmd, passive, older)| {
                if *passive {
                    key(ui, "Older", older, "edit.yank-older", 0);
                } else {
                    key(ui, act, ENTER, cmd, 3);
                }
            },
        );
        ui.switch(
            move |r| (p.passive(r), p.replace(r), p.replace_key(r)),
            move |ui, (passive, replace, keys)| {
                if *replace && !passive {
                    key(ui, "Replace the last paste", keys, "clipboard.replace", 2);
                }
            },
        );
        ui.switch(
            move |r| (p.passive(r) || p.replace(r), p.older_key(r)),
            move |ui, (none, keys)| {
                if !none {
                    key(ui, "Older", keys, "clipboard.next", 0);
                }
            },
        );
        ui.switch(
            move |r| (p.passive(r), p.indent(r), p.indent_key(r)),
            move |ui, (passive, here, keys)| {
                let words = if *here {
                    "Indent as here"
                } else {
                    "Indent as copied"
                };
                if !passive {
                    key(ui, words, keys, "clipboard.indent", 1);
                }
            },
        );
    })
    .pad(Pad::xy(SIDE, 0.0))
    .gap(Lp(size::S4))
    .height(Lp(FOOT))
    .centre()
    .width(Size::Fill(1.0));
}

/// The field for the name of a piece, with its two answers.
fn naming(ui: &mut Ui, words: State<String>, tab: u64) {
    let (group, tag) = (page::name(tab), page::button(tab));
    ui.row(move |ui| {
        page::name_field(ui, words, &group);
        ui.command_button("clipboard.back")
            .words("Cancel")
            .small()
            .tag(&tag);
        ui.command_button("clipboard.name-yes")
            .words("Save the name")
            .small()
            .tag(&tag);
    })
    .pad(Pad {
        left: SIDE,
        top: 0.0,
        right: size::S2,
        bottom: 0.0,
    })
    .gap(Lp(size::S2))
    .height(Lp(FOOT))
    .centre()
    .width(Size::Fill(1.0));
}

/// The question ASKS before a pinned piece goes. The answer that changes nothing takes the keyboard.
fn question(ui: &mut Ui, asks: &str, tag: &str) {
    let (asks, tag) = (asks.to_owned(), tag.to_owned());
    ui.row(move |ui| {
        ui.label(&asks)
            .role(Role::Alert)
            .width(Size::Fill(1.0))
            .cut();
        ui.command_button("clipboard.delete-no")
            .words("Keep it")
            .small()
            .tag(&tag)
            .autofocus();
        ui.command_button("clipboard.delete-yes")
            .words("Delete")
            .small()
            .tag(&tag);
    })
    .pad(Pad {
        left: SIDE,
        top: 0.0,
        right: size::S2,
        bottom: 0.0,
    })
    .gap(Lp(size::S2))
    .height(Lp(FOOT))
    .centre()
    .width(Size::Fill(1.0));
}
