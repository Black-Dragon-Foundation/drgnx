//! What the Work view draws: the list in the left panel, and in a tab the list or the board with the task beside it.
//! [`super`] is the one writer of the models. A surface has a number: 0 for the panel, else its tab.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::size;
use mynd::{Obj, Pad, Role, Size, Style, Ui};
use tafl::{List, State as Cell};

use super::state::{self, State};
use crate::models::Keep;

/// The tab's width below which the task stands in the place of the list and not beside it.
const BESIDE_FROM: f32 = 760.0;
/// The width of the task beside the list.
const BESIDE: f32 = 360.0;
/// The height of the list of choices.
const CHOICES_HIGH: f32 = 160.0;

/// One line of the list, or one card of the board.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub(super) struct Card {
    pub id: String,
    pub title: String,
    pub word: String,
    /// At the right end: the sum of the parts, or who holds it.
    pub tail: String,
    /// The parents, for a hit of the filter and for a card.
    pub path: String,
    pub level: u32,
    /// 0: no parts, 1: closed, 2: open.
    pub chevron: u32,
    pub state: Option<State>,
    pub selected: bool,
}

/// What the surface shows around the list.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub(super) struct HeadData {
    pub board: bool,
    /// What waits for the user (empty: nothing).
    pub strip: String,
    /// Why there is no row, or that the rows are old.
    pub note: String,
    /// The label of the field that asks for words (empty: none).
    pub input: String,
    /// The hub's words about the last act that did not go.
    pub refused: String,
    /// The field has a list to choose from.
    pub choosing: bool,
    /// The heads of the columns of the board.
    pub columns: [String; 5],
    /// The tasks that wait for others, as one line.
    pub waiting: String,
    /// The task is shown.
    pub detail: bool,
}

/// The head of the task that is read; its words are lines below it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub(super) struct DetailData {
    pub crumbs: String,
    pub title: String,
    pub meta: String,
    /// The hub lets the user change it (false: it comes from a plan file).
    pub acts: bool,
    /// An agent holds it: "Take it back".
    pub held: bool,
}

tafl::model! {
    pub struct Line {
        pub card: Keep<Card>,
    }
}

tafl::model! {
    pub struct Head {
        pub data: Keep<HeadData>,
    }
}

tafl::model! {
    pub struct Detail {
        pub data: Keep<DetailData>,
    }
}

impl mynd::Present for Line {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        line(ui, it);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.user_only();
    }
}

/// The models of one surface. They stay when its tab closes, for the next one.
#[derive(Clone, Copy)]
pub(super) struct Core {
    pub head: Obj<Head>,
    pub detail: Obj<Detail>,
    pub lines: List<Line>,
    pub columns: [List<Line>; 5],
    /// The words of the task that is read: a line with the level 1 is a heading.
    pub read: List<Line>,
    /// What the field that asks can be answered with.
    pub choices: List<Line>,
    /// The words of the filter.
    pub words: Cell<String>,
    /// The words of the field that asks.
    pub entry: Cell<String>,
}

pub(super) fn blank_line() -> Line {
    Line {
        card: Keep(Card::default()),
    }
}

/// The tag of the list of surface KEY, of its filter and of its field.
pub(super) fn list(key: u64) -> String {
    format!("work:{key}:list")
}

pub(super) fn filter(key: u64) -> String {
    format!("work:{key}:filter")
}

pub(super) fn entry(key: u64) -> String {
    format!("work:{key}:entry")
}

fn button(key: u64) -> String {
    format!("work:{key}:button")
}

/// The surface KEY, as the document NAME.
pub(super) fn install(docs: &mut mynd::Documents, name: &str, key: u64, core: Core) {
    docs.register(name, move |ui, _| {
        ui.room(&[BESIDE_FROM], &[], move |ui, now| {
            ui.switch(
                move |r| now.get(r).0 > 0 && !super::is_panel(key),
                move |ui, wide| body(ui, core, key, *wide),
            );
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0))
        .user_only();
        Ok(())
    });
}

fn body(ui: &mut Ui, core: Core, key: u64, wide: bool) {
    let p = core.head;
    ui.column(move |ui| {
        head(ui, core, key);
        ui.switch(
            move |r| p.data(r),
            move |ui, Keep(head)| {
                if !head.strip.is_empty() {
                    ui.row(|ui| {
                        ui.icon(|_| mynd::Icon("triangle-alert"))
                            .width(Lp(size::CHEVRON))
                            .colour(T::Warn);
                        ui.label(&head.strip)
                            .style(Style::Label)
                            .width(Size::Fill(1.0))
                            .cut();
                    })
                    .pad(Pad::xy(size::S3, size::S1))
                    .gap(Lp(size::S2))
                    .width(Size::Fill(1.0))
                    .press("work.needs-you.jump", None)
                    .role(Role::Button)
                    .label(&head.strip)
                    .tag(&button(key));
                }
                if !head.refused.is_empty() {
                    ui.label(&head.refused)
                        .style(Style::Small)
                        .role(Role::Status)
                        .wrap();
                }
                ask(ui, core, key, &head.input);
                if head.choosing {
                    ui.list(core.choices, choice)
                        .label("Choices")
                        .tag(&format!("work:{key}:choices"))
                        .width(Size::Fill(1.0))
                        .height(Size::Fixed(Lp(CHOICES_HIGH)));
                }
            },
        );
        ui.switch(
            move |r| {
                let Keep(h) = p.data(r);
                let tab = !super::is_panel(key);
                (h.board && tab, h.detail && tab, h.note)
            },
            move |ui, (board, shown, note)| {
                if !note.is_empty() {
                    ui.label(note).style(Style::State).role(Role::Status).wrap();
                }
                if *shown && !wide {
                    detail(ui, core, key, false);
                    return;
                }
                ui.row(move |ui| {
                    if *board {
                        columns(ui, core, key);
                    } else {
                        let mut tasks = ui.list(core.lines, line);
                        tasks
                            .label("Tasks")
                            .tag(&list(key))
                            .width(Size::Fill(1.0))
                            .height(Size::Fill(1.0));
                        // the left panel's list is where "Focus Work" puts the keys: by the name of its view
                        if super::is_panel(key) {
                            tasks.group(super::PLACE);
                        }
                    }
                    if *shown {
                        detail(ui, core, key, true);
                    }
                })
                .gap(Lp(size::S3))
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
            },
        );
    })
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}

fn head(ui: &mut Ui, core: Core, key: u64) {
    let p = core.head;
    // a view of the left panel has the title that opens the list of the views
    if super::is_panel(key) {
        ui.view_head(|ui| {
            ui.view_title(|_| "Work".to_owned());
        });
    }
    ui.row(move |ui| {
        if !super::is_panel(key) {
            ui.choice(
                "List or board",
                &[("work.list", "List"), ("work.board", "Board")],
                move |r| usize::from(p.data(r).0.board),
            )
            .tag(&button(key));
        }
        ui.input(core.words)
            .hint("Filter")
            .label("Filter the tasks")
            .group(&filter(key))
            .tag(&filter(key))
            .width(Size::Fill(1.0));
        ui.command_button("work.new")
            .words(if super::is_panel(key) {
                "New"
            } else {
                "New task"
            })
            .tag(&button(key));
    })
    .pad(Pad::xy(size::S2, size::S1))
    .gap(Lp(size::S2))
    .centre()
    .width(Size::Fill(1.0));
}

/// The field that asks for words, when one does.
fn ask(ui: &mut Ui, core: Core, key: u64, label: &str) {
    if label.is_empty() {
        return;
    }
    ui.row(|ui| {
        ui.label(label).style(Style::Label);
        ui.input(core.entry)
            .label(label)
            .group(&entry(key))
            .tag(&entry(key))
            .width(Size::Fill(1.0));
        ui.command_button("work.input-ok")
            .words("OK")
            .tag(&button(key));
        ui.command_button("work.input-cancel")
            .words("Cancel")
            .tag(&button(key));
    })
    .pad(Pad::xy(size::S2, size::S1))
    .gap(Lp(size::S2))
    .centre()
    .width(Size::Fill(1.0));
}

fn choice(ui: &mut Ui, it: Obj<Line>) {
    ui.switch(
        move |r| it.card(r),
        move |ui, Keep(card)| {
            ui.row(|ui| {
                ui.label(&card.title).cut();
            })
            .pad(Pad::xy(size::S3, size::S1))
            .width(Size::Fill(1.0))
            .press("work.choose", Some(it.erase()))
            .role(Role::Button)
            .label(&card.title);
        },
    );
}

fn columns(ui: &mut Ui, core: Core, key: u64) {
    let p = core.head;
    ui.column(move |ui| {
        ui.row(move |ui| {
            for (at, list) in core.columns.into_iter().enumerate() {
                ui.column(move |ui| {
                    ui.switch(
                        move |r| p.data(r).0.columns[at].clone(),
                        |ui, words| {
                            ui.label(words).style(Style::LabelStrong).cut();
                        },
                    );
                    ui.list(list, line)
                        .label(state::COLUMNS[at].words())
                        .tag(&format!("work:{key}:column:{at}"))
                        .width(Size::Fill(1.0))
                        .height(Size::Fill(1.0));
                })
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
            }
        })
        .gap(Lp(size::S2))
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0));
        ui.switch(
            move |r| p.data(r).0.waiting,
            |ui, waiting| {
                if !waiting.is_empty() {
                    ui.label(waiting).style(Style::Small);
                }
            },
        );
    })
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}

fn sign(state: State) -> (&'static str, T) {
    match state {
        State::NeedsYou => ("triangle-alert", T::Warn),
        State::Review => ("eye", T::Accent),
        State::Running => ("play", T::Accent),
        State::Ready => ("circle", T::Muted),
        State::Waiting => ("clock", T::Subtle),
        State::Done => ("circle-check", T::Subtle),
    }
}

fn line(ui: &mut Ui, it: Obj<Line>) {
    ui.switch(
        move |r| it.card(r),
        move |ui, Keep(card)| {
            let (icon, colour) = sign(card.state.unwrap_or(State::Waiting));
            let words = card.state.map_or("", State::words);
            let level = card.level;
            let chevron = card.chevron;
            let mut row = ui.tree_row(|ui| {
                ui.row(move |ui| ui.tree_lead(move |_| level, move |_| chevron))
                    .press("work.twisty", Some(it.erase()));
                ui.icon(move |_| mynd::Icon(icon))
                    .width(Lp(size::CHEVRON))
                    .colour(colour);
                if !card.word.is_empty() {
                    ui.label(&card.word).style(Style::Small).colour(T::Muted);
                }
                ui.label(&card.title).cut();
                if !card.path.is_empty() {
                    ui.label(&card.path)
                        .style(Style::Small)
                        .colour(T::Subtle)
                        .cut();
                }
                ui.spacer();
                ui.label(&card.tail).style(Style::Small).colour(T::Muted);
            });
            row.width(Size::Fill(1.0))
                .press("work.pick", Some(it.erase()))
                .role(Role::Button)
                .label(&format!(
                    "{}, {}, {words}, level {}",
                    card.title,
                    card.word,
                    level + 1
                ));
            if card.selected {
                row.fill(T::Panel).ring(T::Accent);
            }
        },
    );
}

/// The task that is read: WIDE: beside the list.
fn detail(ui: &mut Ui, core: Core, key: u64, wide: bool) {
    let p = core.detail;
    ui.column(move |ui| {
        ui.switch(
            move |r| p.data(r),
            move |ui, Keep(d)| {
                ui.command_button("work.back")
                    .words("Back")
                    .tag(&button(key));
                if !d.crumbs.is_empty() {
                    ui.label(&d.crumbs).style(Style::Small).wrap();
                }
                ui.label(&d.title).style(Style::LabelStrong).wrap();
                ui.label(&d.meta).style(Style::Small).wrap();
                if d.acts {
                    acts(ui, key, d.held);
                } else {
                    ui.label("It comes from a plan file: change it there.")
                        .style(Style::Small)
                        .wrap();
                }
            },
        );
        ui.list(core.read, |ui, it: Obj<Line>| {
            ui.switch(
                move |r| it.card(r),
                |ui, Keep(card)| {
                    let mut block = ui.label(&card.title);
                    if card.level > 0 {
                        block.style(Style::LabelStrong);
                    } else {
                        block.wrap();
                    }
                },
            );
        })
        .label("The task")
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0));
    })
    .pad(Pad::all(size::S3))
    .gap(Lp(size::S2))
    .width(if wide {
        Size::Fixed(Lp(BESIDE))
    } else {
        Size::Fill(1.0)
    })
    .height(Size::Fill(1.0));
}

fn acts(ui: &mut Ui, key: u64, held: bool) {
    const ACTS: [(&str, &str); 11] = [
        ("work.part", "Add part"),
        ("work.type", "Type"),
        ("work.title", "Title"),
        ("work.state", "State"),
        ("work.label", "Labels"),
        ("work.ready", "Ready"),
        ("work.review", "Review"),
        ("work.done", "Done"),
        ("work.drop", "Drop"),
        ("work.move", "Move under"),
        ("work.note", "Note"),
    ];
    for three in ACTS.chunks(3) {
        ui.row(|ui| {
            for (id, words) in three {
                ui.command_button(id).words(words).tag(&button(key));
            }
        })
        .gap(Lp(size::S1));
    }
    if held {
        ui.command_button("work.take-back")
            .words("Take it back")
            .tag(&button(key));
    }
}
