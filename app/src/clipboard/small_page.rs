//! What the small list of the clipboard draws (docs/guide/clipboard.md): its head with the filters and the search, the rows of
//! the Clipboard view, and a foot that says the keys.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Level, Obj, Pad, Role, Size, Style, Ui};
use tafl::{Rd, State};

use super::page::{self, Core, Page};
use super::rows::Filter;
use super::small::TOP;
use crate::parts::{ENTER, SIDE, Says, foot_says};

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
            ui.switch(
                move |r| (!p.note(r).is_empty(), p.note_failed(r)),
                move |ui, (shows, failed)| {
                    if !shows {
                        return;
                    }
                    let failed = *failed;
                    ui.row(move |ui| {
                        let mut words = page::note(ui, p, failed);
                        if !failed {
                            words.cut();
                        }
                    })
                    .pad(Pad {
                        left: SIDE,
                        top: TOP,
                        right: SIDE,
                        bottom: 0.0,
                    })
                    .gap(Lp(size::S2))
                    .centre()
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
                move |r| (p.asks(r), (p.asks_no(r), p.asks_yes(r)), p.naming(r)),
                move |ui, (asks, answers, names)| {
                    if !asks.is_nothing() {
                        question(ui, asks, *answers, &page::button(tab));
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

/// The words WHAT with their KEY, which run CMD on a click, or stand there OFF. What has the lowest ORDER goes first when
/// there is no room.
fn key(ui: &mut Ui, (what, key): (&str, &str), cmd: &str, order: u32, off: bool) {
    let (what, key) = (what.to_owned(), key.to_owned());
    let name = what.clone();
    let mut b = ui.row(move |ui| {
        ui.label(&what).style(Style::Small).colour(T::Muted);
        if !key.is_empty() && !off {
            ui.keycap(&key);
        }
    });
    b.gap(Lp(size::TREE_GAP))
        .centre()
        .label(&name)
        .press(cmd, None)
        .drop_order(order);
    if off {
        b.disabled();
    }
}

fn foot(ui: &mut Ui, p: Obj<Page>) {
    // with no row there is nothing older
    let no_row = move |r: &Rd| p.empty(r) || !p.none(r).is_empty();
    ui.row(move |ui| {
        ui.switch(
            move |r| {
                let act = (p.act(r), p.act_cmd(r), p.act_off(r));
                (act, p.passive(r), p.older_key(r))
            },
            move |ui, ((act, cmd, off), passive, older)| {
                if *passive {
                    key(ui, ("Older", older), "edit.yank-older", 0, false);
                } else {
                    key(ui, (act, ENTER), cmd, 3, *off);
                }
            },
        );
        ui.switch(
            move |r| (p.passive(r), p.replace(r), p.replace_key(r), p.no_text(r)),
            move |ui, (passive, replace, keys, off)| {
                if *replace && !passive {
                    let what = ("Replace the last paste", keys.as_str());
                    key(ui, what, "clipboard.replace", 2, *off);
                }
            },
        );
        ui.switch(
            move |r| (p.passive(r) || p.replace(r), p.older_key(r), no_row(r)),
            move |ui, (none, keys, off)| {
                if !none {
                    key(ui, ("Older", keys), "clipboard.next", 0, *off);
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
                    key(ui, (words, keys), "clipboard.indent", 1, false);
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
fn question(ui: &mut Ui, asks: &Says, (no, yes): (&'static str, &'static str), tag: &str) {
    let tag = tag.to_owned();
    foot_says(ui, false, asks, move |ui| {
        ui.command_button("clipboard.delete-no")
            .words(no)
            .small()
            .tag(&tag)
            .autofocus();
        ui.command_button("clipboard.delete-yes")
            .words(yes)
            .small()
            .tag(&tag);
    });
}
