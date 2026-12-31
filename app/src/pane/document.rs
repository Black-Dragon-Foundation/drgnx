//! The document of a tab's place: what it shows while its file is read, the view of the file with its find card, and the
//! compare view.

use super::*;

/// The document of a tab's place: the view of its file, or the compare view with ROWS, or the History of the file; what it
/// waits for while the file is read, with "Try again" and "Cancel" (the look's `opening.html`); else the kit's empty state
/// with the reason.
pub(super) fn install(
    docs: &mut mynd::Documents,
    tab: u64,
    model: Obj<Source>,
    view: Rc<Cell<Option<Obj<ViewModel>>>>,
    (rows, words): (tafl::List<CompareRow>, FindWords),
) {
    docs.register(&source_name(tab), move |ui, _| {
        let view = view.clone();
        ui.column(move |ui| {
            ui.switch(
                move |r| {
                    let s = model.get(r);
                    s.round * 8 + s.status
                },
                move |ui, key| {
                    let status = key % 8;
                    if status == HISTORY {
                        // it has a breadcrumb of its own at the top
                        if let Err(e) = ui.embed(&crate::history::page::name_of(tab)) {
                            tracing::error!("the history of a file has no place: {e}");
                        }
                        return;
                    }
                    let view = view.get();
                    ui.column(move |ui| place(ui, status, model, view, (rows, words)))
                        // the look's `.code`: 4 px above the lines; at the bottom the last one is cut at the card's edge
                        .pad(mynd::Pad {
                            left: 0.0,
                            top: 4.0,
                            right: 0.0,
                            bottom: 0.0,
                        })
                        .width(mynd::Size::Fill(1.0))
                        .height(mynd::Size::Fill(1.0));
                },
            );
        })
        .width(mynd::Size::Fill(1.0))
        .height(mynd::Size::Fill(1.0));
        Ok(())
    });
}

/// The place of a file whose STATUS is not its history.
fn place(
    ui: &mut mynd::Ui,
    status: u64,
    model: Obj<Source>,
    view: Option<Obj<ViewModel>>,
    (rows, words): (tafl::List<CompareRow>, FindWords),
) {
    match (status, view) {
        (READY, Some(v)) => {
            // the find card lies over the text at its top right: no line moves when it opens
            ui.stack(move |ui| {
                ui.view(v)
                    // its caret blinks only where the settings say so: an idle editor wakes for nothing
                    .file_text()
                    .width(mynd::Size::Fill(1.0))
                    .height(mynd::Size::Fill(1.0));
                ui.when(
                    move |r| model.find(r),
                    move |ui| find_card(ui, model, words),
                );
            })
            .width(mynd::Size::Fill(1.0))
            .height(mynd::Size::Fill(1.0));
        }
        (COMPARE, _) => {
            ui.column(move |ui| {
                ui.list(rows, |ui, it| {
                    ui.show(it);
                })
                .label("The lines that are different")
                .width(mynd::Size::Fill(1.0))
                .height(mynd::Size::Fill(1.0));
            })
            // 6 px above the first row (`typing.css`, `.dvw`): the place has 4 of them
            .pad(mynd::Pad {
                left: 0.0,
                top: 2.0,
                right: 0.0,
                bottom: 0.0,
            })
            .width(mynd::Size::Fill(1.0))
            .height(mynd::Size::Fill(1.0));
        }
        (HELD | NOT_THERE | NO_RIGHT, _) => {
            let page = match status {
                HELD => Page::Held,
                NOT_THERE => Page::NotThere,
                _ => Page::NoRight,
            };
            ui.switch(
                move |r| model.of(r).0,
                move |ui, of| page.draw(ui, of, model.erase()),
            );
        }
        (LOADING, _) => waiting(ui, model),
        (FAILED, _) => {
            ui.centred_state("file", move |r| model.get(r).sentence)
                .width(mynd::Size::Fill(1.0))
                .height(mynd::Size::Fill(1.0));
        }
        _ => {}
    }
}

/// How wide the find card is (the design of 2026-12-30, section 3).
const FIND_WIDE: f32 = 424.0;

/// The texts of the card's two fields: what is looked for, and what takes its place.
pub(super) type FindWords = (tafl::State<String>, tafl::State<String>);

/// The card of Find in file: a field, the count, previous, next and close; with Replace a second row.
fn find_card(ui: &mut mynd::Ui, model: Obj<Source>, (words, with): FindWords) {
    use mynd::{Icon, Level, Pad, Size};
    ui.row(move |ui| {
        ui.spacer();
        ui.card(Level::Overlay, move |ui| {
            ui.row(move |ui| {
                ui.field_box(move |ui| {
                    ui.input(words)
                        .label("Find in this file")
                        .hint("Find")
                        .group(crate::find::FIELD)
                        .tag(crate::find::FIELD)
                        .plain()
                        .width(Size::Fill(1.0));
                })
                .width(Size::Fill(1.0));
                ui.text(move |r| model.count(r)).colour(mot::Token::Muted);
                ui.icon_button(Icon("chevron-up"), "Previous match", "find.previous");
                ui.icon_button(Icon("chevron-down"), "Next match", "find.next");
                ui.icon_button(Icon("x"), "Close", "find.close");
            })
            .gap(Lp(mynd::kit::size::S1))
            .centre()
            .pad(Pad::xy(mynd::kit::size::S1, 4.0))
            .width(Size::Fill(1.0));
            // the options; the count says which are on
            ui.row(move |ui| {
                for (words, name, command) in [
                    ("Aa", "Match case", "find.case"),
                    ("Word", "Whole words", "find.word"),
                    (".*", "Pattern", "find.regex"),
                    ("Selection", "Only in the selection", "find.in-selection"),
                    ("Replace", "Show the replace field", "find.replace"),
                ] {
                    ui.row(move |ui| {
                        ui.text(move |_| words.to_owned()).colour(mot::Token::Muted);
                    })
                    .pad(Pad::xy(mynd::kit::size::S1, 0.0))
                    .label(name)
                    .press(command, None);
                }
            })
            .gap(Lp(mynd::kit::size::S1))
            .pad(Pad::xy(mynd::kit::size::S1, 2.0))
            .width(Size::Fill(1.0));
            ui.when(
                move |r| model.replace(r),
                move |ui| {
                    ui.row(move |ui| {
                        ui.field_box(move |ui| {
                            ui.input(with)
                                .label("Replace with")
                                .hint("Replace")
                                .group(crate::find::WITH)
                                .tag(crate::find::WITH)
                                .plain()
                                .width(Size::Fill(1.0));
                        })
                        .width(Size::Fill(1.0));
                        ui.button("find.replace-one", model);
                        ui.button("find.replace-all", model);
                    })
                    .gap(Lp(mynd::kit::size::S1))
                    .centre()
                    .pad(Pad::xy(mynd::kit::size::S1, 4.0))
                    .width(Size::Fill(1.0));
                },
            );
        })
        .width(Size::Fixed(Lp(FIND_WIDE)));
    })
    .pad(Pad {
        left: 0.0,
        top: 8.0,
        right: mynd::kit::size::S2,
        bottom: 0.0,
    })
    .width(Size::Fill(1.0));
}

/// The quiet line of a file that is still read, and its two words; nothing before the place knows its file.
fn waiting(ui: &mut mynd::Ui, model: Obj<Source>) {
    ui.when(
        move |r| !model.get(r).sentence.is_empty(),
        move |ui| {
            ui.column(move |ui| {
                // two lines, 21 px from one to the next (`opening.html`, `.waits`)
                ui.row(move |ui| {
                    ui.text(move |r| format!("Waiting for {}", model.get(r).sentence))
                        .colour(mot::Token::Muted)
                        .cut();
                })
                .centre()
                .height(Lp(21.0));
                ui.row(move |ui| {
                    for (words, command) in [
                        ("Try again", "file.read-again"),
                        ("Cancel", "file.stop-wait"),
                    ] {
                        ui.text(move |_| words.to_owned())
                            .press(command, Some(model.erase()));
                    }
                })
                .centre()
                .gap(Lp(14.0))
                .height(Lp(21.0));
            })
            .pad(mynd::Pad {
                left: 53.0,
                top: 0.0,
                right: 16.0,
                bottom: 0.0,
            });
        },
    );
}
