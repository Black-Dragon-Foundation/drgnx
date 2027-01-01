//! What a conversation draws: its models and its layout (docs/guide/agents-panel.md). [`super::chat`] is the one writer of
//! the models, and [`super::steps`] makes the lines. The panel of a window and a tab draw the same parts, each with models of
//! its own.
//!
//! A line of the list is one part of one block, so only what is in view is laid out, and a text that goes on changes its
//! last line only.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::{Tone, size};
use mynd::view::ViewModel;
use mynd::{Icon, Ink, Obj, Pad, Role, Size, Style, Ui};
use tafl::{AnyObj, List};

use super::list::CodeLine;
use super::words::{Part, Runs};
use crate::models::Keep;

/// The mark of a row of a list stands in this room; a number of three letters has more.
const MARK: f32 = 16.0;
const MARK_WIDE: f32 = 24.0;

/// What the agent hears of an undo is as wide as the look's.
const TELLS: f32 = 340.0;
/// So many names of files show before they scroll.
const NAMES: f32 = 8.0;

/// What a step did, in the picture before its words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Mark {
    Runs,
    Done,
    Failed,
    /// It was stopped, or nobody knows how it ended.
    Off,
    Check,
    File,
    Square,
    Private,
    Bot,
}

/// A thing that the agent did.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Step {
    pub mark: Mark,
    pub verb: String,
    /// What it did it to; empty: the verb says all.
    pub name: String,
    pub after: String,
    pub plus: u32,
    pub minus: u32,
    pub time: String,
    /// A click shows what is inside.
    pub opens: bool,
    /// The name is a file's: a click on it opens the file.
    pub file: bool,
    /// A rule of the project allowed it.
    pub ruled: bool,
}

/// What the line of a step says when a rule of the project allowed it.
const RULED: &str = "\u{b7} your rule";

impl Step {
    /// All that its line says, to copy it.
    pub fn words(&self) -> String {
        let ruled = if self.ruled { RULED } else { "" };
        let words = [&self.verb, &self.name, &self.after];
        let words = words.into_iter().map(String::as_str).chain([ruled]);
        words
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// The picture at the head of a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum TurnSign {
    Clock,
    Undo,
    Done,
    Warns,
}

/// The line at the head of a turn: when it was, and how its undo is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct TurnHead {
    pub sign: TurnSign,
    pub words: String,
    /// The command and the words of its button.
    pub button: Option<(&'static str, &'static str)>,
    pub turn: u64,
    pub operation: Option<u64>,
}

/// What the next message tells the agent of the undos.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Tell {
    pub words: String,
    /// What stands over the names of the files, and under them.
    pub title: String,
    pub lead: String,
    pub tail: String,
    /// What the cross takes away.
    pub entries: Vec<u64>,
    /// The names show.
    pub open: bool,
}

/// What one line of a conversation shows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Look {
    Blank,
    You(Arc<Part>),
    Part(Arc<Part>),
    Step(Step),
    Turn(TurnHead),
    /// What is before it does not go on with what is after it.
    Parting(String),
    Notice {
        words: String,
        error: bool,
        /// The agent says that nobody is signed in: a link shows how.
        sign_in: bool,
    },
    /// A rule of the project allowed the step above; a link shows the list.
    Ruled(String),
    /// Lines of code, each in its runs: a comparison, or what a program said.
    Code(Arc<Vec<Runs>>),
    /// There is more of the block; a click reads it.
    More(String),
    /// There is more before the first line; whether it could not be read.
    Early(bool),
}

tafl::model! {
    pub struct TalkLine {
        pub look: Keep<Look>,
        /// The room above it.
        pub gap: u32,
    }
}

/// Whose conversation it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Who {
    pub sign: String,
    pub number: u32,
    pub name: String,
    pub task: String,
    /// What the agent does, for a tab, which has no list that says it.
    pub state: String,
    /// It is an earlier conversation of no agent in the list; `task` says when it was.
    pub past: bool,
}

/// What stands where the lines are, when there are none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Bare {
    /// There are lines.
    #[default]
    No,
    Reads,
    Nothing,
    Unread(String),
}

/// The first message that waits for its turn, and how many wait after it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Next {
    pub words: String,
    pub more: usize,
}

/// The buttons under the field.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Send {
    pub words: String,
    pub command: String,
    pub on: bool,
    /// A turn runs: it can be stopped.
    pub stop: bool,
}

tafl::model! {
    /// What a conversation shows beside its lines.
    pub struct TalkPage {
        /// The conversation has the whole panel; else its last steps stand under the list of agents.
        pub open: bool,
        pub who: Keep<Who>,
        pub away: String,
        /// The model, the branch and what is left of the context.
        pub chips: Keep<Vec<(Option<&'static str>, String)>>,
        pub bare: Keep<Bare>,
        /// The heading of the last steps under the list; empty: they do not show.
        pub section: String,
        /// How many blocks came since the user left the end.
        pub newer: String,
        pub next: Keep<Option<Next>>,
        /// Another number for another view in the field; 0: there is no field.
        pub field: u64,
        pub hint: String,
        pub send: Keep<Send>,
        /// The last message may not have come to the agent.
        pub unsure: bool,
        /// What stands in the place of the field, and whether a button there goes on with the conversation.
        pub foot: String,
        pub go_on: bool,
        /// The agent of a tab asks the user something: the panel has the question.
        pub asks: String,
        /// How many files of the agent have changes that the user did not review.
        pub changed: u32,
        pub tell: Keep<Option<Tell>>,
    }
}

impl mynd::Present for TalkLine {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        line(ui, it);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        // no agent and no extension reads the conversation of another one
        c.user_only();
    }
}

/// The models of one conversation in one place. They stay when the place goes, for the next one.
#[derive(Clone)]
pub(super) struct Core {
    pub page: Obj<TalkPage>,
    pub lines: List<TalkLine>,
    /// The files that the next message names.
    pub names: List<CodeLine>,
    /// The view of the text in the field.
    pub field: Rc<Cell<Option<Obj<ViewModel>>>>,
}

/// The tag and the group of the lines of the place NAME.
pub(super) fn talk(name: &str) -> String {
    format!("agents-talk:{name}")
}

/// The tag of the field of the place NAME.
pub(super) fn field(name: &str) -> String {
    format!("agents-field:{name}")
}

/// The tag of the whole of a tab.
pub(super) fn whole(name: &str) -> String {
    format!("agents-tab:{name}")
}

/// The tag of the button that opens the menu of the place NAME.
pub(super) fn more(name: &str) -> String {
    format!("agents-talk-more:{name}")
}

/// The tag of what the next message tells, and of the line that opens it.
pub(super) fn tells(name: &str) -> String {
    format!("agents-tells:{name}")
}

/// The document NAME of a tab: the conversation of CORE in the place PLACE.
pub(super) fn install(docs: &mut mynd::Documents, name: &str, place: &str, core: &Core) {
    let (core, place) = (core.clone(), place.to_owned());
    docs.register(name, move |ui, _| {
        let (c, name) = (core.clone(), place.clone());
        ui.column(move |ui| {
            head(ui, &c, &name, false);
            read(ui, &c, &name);
            asks(ui, &c);
            foot(ui, &c, &name, true);
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0))
        .tag(&whole(&place))
        .fill(T::Editor)
        .user_only();
        Ok(())
    });
}

/// The head of the conversation of the place NAME, and what is so with its agent. DOCK: it is in the panel, and can go
/// back to the list.
pub(super) fn head(ui: &mut Ui, core: &Core, name: &str, dock: bool) {
    let (p, tag) = (core.page, more(name));
    ui.switch(
        move |r| (p.who(r).0, p.away(r).is_empty()),
        move |ui, (who, here)| {
            let (who, here, tag) = (who.clone(), *here, tag.clone());
            ui.pane_head(move |ui| {
                if dock {
                    ui.icon_button(Icon("arrow-left"), "Back to the agents", "agent.back");
                }
                if !who.sign.is_empty() {
                    let mark = super::mark(&who.sign, who.number);
                    ui.disc(&mark, super::identity(&who.sign, who.number));
                }
                ui.label(&who.name).style(Style::Strong).share(0.45);
                let beside = if dock { &who.task } else { &who.state };
                ui.label(beside)
                    .style(Style::Small)
                    .width(Size::Fill(1.0))
                    .cut();
                if !here {
                    ui.chip(Some(Tone::Warn), Some("unplug"), "Hub away");
                }
                if dock && !who.past {
                    ui.icon_button(
                        Icon("square"),
                        "Open the conversation in a tab",
                        "agent.open-tab",
                    )
                    .press("agent.open-tab", Some(p.erase()));
                }
                ui.icon_button(
                    Icon("ellipsis"),
                    if who.past {
                        "What you can do with the conversation"
                    } else {
                        "What you can do with the agent"
                    },
                    "menu.open",
                )
                .press("menu.open", Some(p.erase()))
                .tag(&tag);
                // a conversation in a tab has its tab's close button
                if dock {
                    super::list::hide_button(ui);
                }
            })
            .width(Size::Fill(1.0));
        },
    );
    ui.switch(
        move |r| p.chips(r).0,
        |ui, chips| {
            if chips.is_empty() {
                return;
            }
            let chips = chips.clone();
            ui.row(move |ui| {
                for (icon, words) in &chips {
                    ui.chip(None, *icon, words).round(T::RChip);
                }
            })
            .gap(Lp(size::TREE_GAP))
            .pad(Pad {
                left: size::S3,
                top: 0.0,
                right: size::S3,
                bottom: size::S2,
            })
            .width(Size::Fill(1.0))
            .rule_below(T::BorderSubtle);
        },
    );
    away(ui, move |r| p.away(r));
}

/// The hub is away: WORDS say what that means here.
pub(super) fn away(ui: &mut Ui, words: impl Fn(&tafl::Rd) -> String + 'static) {
    ui.switch(words, |ui, words| {
        if words.is_empty() {
            return;
        }
        let words = words.clone();
        ui.row(move |ui| {
            ui.notice_link("unplug", Tone::Warn, &words, |ui| {
                ui.label("Start the hub")
                    .style(Style::Link)
                    .press("agent.start-hub", None);
            })
            .width(Size::Fill(1.0));
        })
        .pad(Pad::all(size::S2))
        .width(Size::Fill(1.0));
    });
}

/// The lines of the conversation of the place NAME, with the pill over their foot, or what there is in place of them.
pub(super) fn read(ui: &mut Ui, core: &Core, name: &str) {
    let (p, lines, tag) = (core.page, core.lines, talk(name));
    let (names, over) = (core.names, tells(name));
    ui.switch(
        move |r| p.bare(r).0,
        move |ui, bare| self::bare(ui, bare, p),
    );
    ui.stack(move |ui| {
        let mut below = None;
        ui.column(|ui| {
            let (mut b, now) = ui.talk_list(lines, line);
            b.label("The conversation")
                .group(&tag)
                .tag(&tag)
                .thumb()
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
            // no line stands under the pill
            ui.pill_room(move |r| now.get(r).1);
            below = Some(now);
        })
        // each line has its room above it, and the last one has this
        .pad(Pad {
            bottom: size::S2,
            ..Pad::default()
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0));
        let Some(now) = below else {
            return;
        };
        ui.newer_pill(
            move |r| match (now.get(r).1, p.newer(r)) {
                (false, _) => String::new(),
                (true, words) if words.is_empty() => "End".to_owned(),
                (true, words) => words,
            },
            "agent.to-end",
            Some(p.erase()),
        );
        told(ui, p, names, &over);
    })
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}

/// What the agent hears of the undos, over the foot of the conversation; TAG names it.
fn told(ui: &mut Ui, p: Obj<TalkPage>, names: List<CodeLine>, tag: &str) {
    let tag = tag.to_owned();
    ui.switch(
        move |r| p.tell(r).0.filter(|t| t.open),
        move |ui, tell| {
            let Some(tell) = tell.clone() else {
                return;
            };
            let tag = tag.clone();
            ui.column(move |ui| {
                ui.spacer();
                ui.row(move |ui| {
                    ui.card(mynd::Level::Overlay, move |ui| {
                        let line = |ui: &mut Ui, words: &str| {
                            ui.label(words)
                                .style(Style::Small)
                                .width(Size::Fill(1.0))
                                .wrap();
                        };
                        ui.label(&tell.title)
                            .style(Style::LabelStrong)
                            .width(Size::Fill(1.0))
                            .wrap();
                        line(ui, &tell.lead);
                        ui.list(names, name_line)
                            .label("The files that it hears of")
                            .reader()
                            .width(Size::Fill(1.0))
                            .max_height(NAMES * size::CODE_LINE);
                        if !tell.tail.is_empty() {
                            line(ui, &tell.tail);
                        }
                    })
                    .pad(Pad::xy(size::S3, size::CHOICE_PAD))
                    .round(T::RPop)
                    .width(Lp(TELLS))
                    .tag(&tag);
                })
                .pad(Pad::xy(size::S2, 0.0));
            })
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
        },
    );
}

fn name_line(ui: &mut Ui, it: Obj<CodeLine>) {
    ui.text(move |r| it.text(r))
        .style(Style::Small)
        .colour(T::Fg)
        .height(Lp(size::CODE_LINE))
        .width(Size::Fill(1.0))
        .cut();
}

fn bare(ui: &mut Ui, bare: &Bare, p: Obj<TalkPage>) {
    let words = match bare {
        Bare::No => return,
        Bare::Reads => "The conversation is on its way",
        Bare::Nothing => "Nothing was said yet",
        Bare::Unread(why) => {
            let words = format!("The conversation was not read. {why}");
            ui.row(move |ui| {
                ui.notice_with(
                    "triangle-alert",
                    Tone::Warn,
                    move |_| words.clone(),
                    move |ui| {
                        ui.label("Try again")
                            .style(Style::Link)
                            .press("agent.read-again", Some(p.erase()));
                    },
                )
                .width(Size::Fill(1.0));
            })
            .pad(Pad::all(size::S2))
            .width(Size::Fill(1.0));
            return;
        }
    };
    ui.row(move |ui| {
        ui.label(words).style(Style::Small).role(Role::Status);
    })
    .pad(Pad::xy(size::CHEVRON, 0.0))
    .height(Lp(size::STEP))
    .centre()
    .width(Size::Fill(1.0));
}

/// The last steps of the selected agent, under the list of agents.
pub(super) fn section(ui: &mut Ui, core: &Core) {
    let (p, lines) = (core.page, core.lines);
    ui.when(
        move |r| !p.section(r).is_empty(),
        move |ui| {
            ui.row(move |ui| {
                ui.icon(|_| Icon("bot"))
                    .width(Lp(size::CHEVRON))
                    .colour(T::Muted);
                ui.text(move |r| p.section(r))
                    .style(Style::Section)
                    .width(Size::Fill(1.0))
                    .cut();
                ui.row(|ui| {
                    ui.label("Conversation").style(Style::LinkSmall);
                    ui.icon(|_| Icon("chevron-right"))
                        .width(Lp(size::MARK_CHECK))
                        .colour(T::Accent);
                })
                .gap(Lp(size::S1))
                .centre()
                .press("agent.open", Some(p.erase()));
            })
            .gap(Lp(size::TREE_GAP))
            .pad(Pad {
                left: size::CHEVRON,
                top: size::S2,
                right: size::CHEVRON,
                bottom: size::S1,
            })
            .centre()
            .width(Size::Fill(1.0));
            ui.column(move |ui| {
                ui.each(lines, line);
            })
            .width(Size::Fill(1.0));
        },
    );
}

/// The agent of a tab asks something: the panel has the question, with all that the user has to read before the answer.
fn asks(ui: &mut Ui, core: &Core) {
    let p = core.page;
    ui.when(
        move |r| !p.asks(r).is_empty(),
        move |ui| {
            ui.row(move |ui| {
                ui.note(
                    "shield",
                    Some(Tone::Warn),
                    move |r| p.asks(r),
                    move |ui| {
                        ui.button_any("agent.show-question", Some(p.erase()))
                            .words("Show");
                    },
                )
                .width(Size::Fill(1.0));
            })
            .pad(under())
            .width(Size::Fill(1.0));
        },
    );
}

/// The room round a box at the foot.
fn under() -> Pad {
    Pad {
        left: size::S2,
        top: 0.0,
        right: size::S2,
        bottom: size::S2,
    }
}

/// What is below the conversation, or below the list: the message that waits, and the field of the place NAME. WIDE: the
/// buttons have their words.
pub(super) fn foot(ui: &mut Ui, core: &Core, name: &str, wide: bool) {
    let p = core.page;
    ui.switch(
        move |r| p.next(r).0,
        move |ui, next| {
            if let Some(next) = next {
                waits(ui, next.clone(), p);
            }
        },
    );
    ui.when(
        move |r| p.unsure(r),
        |ui| {
            ui.row(|ui| {
                ui.label(
                    "Not certain that the message was sent. It is sent again when the hub is back, and never two times.",
                )
                .style(Style::Small)
                .role(Role::Status)
                .width(Size::Fill(1.0))
                .wrap();
            })
            .pad(Pad {
                left: size::CHEVRON,
                top: 0.0,
                right: size::CHEVRON,
                bottom: size::S2,
            })
            .width(Size::Fill(1.0));
        },
    );
    ui.switch(
        move |r| p.changed(r),
        move |ui, n| {
            if *n > 0 {
                changed(ui, *n, p, wide);
            }
        },
    );
    let (view, tag) = (Rc::clone(&core.field), field(name));
    let chip = tells(name);
    ui.switch(
        move |r| (p.field(r), p.hint(r), p.who(r).0.name),
        move |ui, (field, hint, who)| {
            let Some(v) = view.get().filter(|_| *field > 0) else {
                return;
            };
            let name = format!("Your message to {who}");
            let (hint, tag, chip) = (hint.clone(), tag.clone(), chip.clone());
            ui.row(move |ui| {
                let over = move |ui: &mut Ui| tell(ui, p, &chip);
                ui.composer(v, (&name, &hint, &tag), over, move |ui| bar(ui, p, wide));
            })
            .pad(under())
            .width(Size::Fill(1.0));
        },
    );
    ui.when(
        move |r| !p.foot(r).is_empty(),
        move |ui| {
            ui.foot_line(move |ui| {
                ui.text(move |r| p.foot(r))
                    .style(Style::Label)
                    .colour(T::Muted)
                    .width(Size::Fill(1.0))
                    .cut();
                ui.when(
                    move |r| p.go_on(r),
                    move |ui| {
                        ui.button_any("agent.go-on", Some(p.erase()))
                            .words("Go on")
                            .small();
                    },
                );
            });
        },
    );
}

/// What the message tells of the undos, over its text; TAG names it.
fn tell(ui: &mut Ui, p: Obj<TalkPage>, tag: &str) {
    let tag = tag.to_owned();
    ui.switch(
        move |r| p.tell(r).0.map(|t| t.words),
        move |ui, words| {
            if let Some(words) = words {
                let drop = ("Do not tell it with this message", "agent.untell");
                let (words, tag) = (words.clone(), tag.clone());
                // it is as wide as its words
                ui.row(move |ui| {
                    let what = ("rotate-ccw", words.as_str());
                    ui.goes_with(what, "agent.told", drop, Some(p.erase()))
                        .tag(&tag);
                })
                .width(Size::Fill(1.0));
            }
        },
    );
}

/// N files have changes that the user did not review.
fn changed(ui: &mut Ui, n: u32, p: Obj<TalkPage>, wide: bool) {
    let files = crate::parts::plural(n as usize, "file");
    let words = if wide {
        format!("{files} changed")
    } else {
        files
    };
    ui.row(move |ui| {
        ui.result_line(move |ui| {
            ui.icon(|_| Icon("git-branch"))
                .width(Lp(size::CHEVRON))
                .colour(T::Muted);
            ui.label(&words)
                .style(Style::Label)
                .width(Size::Fill(1.0))
                .cut();
            ui.button_any("agent.review", Some(p.erase()))
                .words("Review")
                .small();
        });
    })
    .pad(Pad {
        bottom: size::TREE_GAP,
        ..under()
    })
    .width(Size::Fill(1.0));
}

/// The message NEXT waits for its turn.
fn waits(ui: &mut Ui, next: Next, p: Obj<TalkPage>) {
    ui.row(move |ui| {
        ui.queue_line(move |ui| {
            ui.label("Next").style(Style::Label).colour(T::Muted);
            ui.label(&next.words)
                .style(Style::Label)
                .width(Size::Fill(1.0))
                .cut();
            if next.more > 0 {
                ui.label(&format!("and {} more", next.more))
                    .style(Style::Small);
            }
            ui.icon_button(
                Icon("pencil"),
                "Take the message back into the field",
                "agent.queue-edit",
            )
            .press("agent.queue-edit", Some(p.erase()));
            ui.icon_button(Icon("x"), "Do not send the message", "agent.queue-drop")
                .press("agent.queue-drop", Some(p.erase()));
        });
    })
    .pad(Pad {
        bottom: size::TREE_GAP,
        ..under()
    })
    .width(Size::Fill(1.0));
}

/// The row under the text of the field.
fn bar(ui: &mut Ui, p: Obj<TalkPage>, wide: bool) {
    let arg = || Some(p.erase());
    let mut file = ui.row(move |ui| {
        ui.icon(|_| Icon("at-sign"))
            .width(Lp(size::CHEVRON))
            .colour(T::Muted);
        if wide {
            ui.label("@file").style(Style::Label).colour(T::Muted);
        }
    });
    file.gap(Lp(size::TREE_GAP))
        .height(Lp(size::BUTTON))
        .centre()
        .press("agent.mention", arg());
    if !wide {
        file.width(Lp(size::STEP));
    }
    ui.spacer();
    ui.switch(
        move |r| p.send(r).0,
        move |ui, send| {
            let send = send.clone();
            ui.row(move |ui| {
                if send.stop {
                    ui.button_any("agent.stop", Some(p.erase()))
                        .words("Stop")
                        .lead(Icon("square"));
                }
                let mut b = ui.button_any(&send.command, Some(p.erase()));
                b.words(&send.words).lead(Icon("send"));
                if send.on {
                    b.primary();
                } else {
                    b.disabled();
                }
            })
            .gap(Lp(size::TREE_GAP));
        },
    );
}

/// A line of the conversation.
fn line(ui: &mut Ui, it: Obj<TalkLine>) {
    ui.switch(
        move |r| (it.look(r).0, it.gap(r)),
        move |ui, (look, gap)| {
            let (look, gap) = (look.clone(), *gap);
            ui.column(move |ui| draw(ui, &look, it.erase()))
                .pad(Pad {
                    left: size::CHEVRON,
                    top: gap as f32,
                    right: size::CHEVRON,
                    bottom: 0.0,
                })
                .width(Size::Fill(1.0));
        },
    );
}

fn draw(ui: &mut Ui, look: &Look, it: AnyObj) {
    match look {
        Look::Blank => {}
        Look::You(part) => {
            if let Part::Words { runs, .. } = part.as_ref() {
                ui.said_by_user(runs);
            }
        }
        Look::Part(part) => said(ui, part),
        Look::Step(s) => step(ui, s.clone(), it),
        Look::Turn(head) => turn(ui, head, it),
        Look::Parting(words) => {
            ui.parting_line(words);
        }
        Look::Notice {
            words,
            error: true,
            sign_in,
        } => {
            ui.said_notice("circle-x", Tone::Error, words, |ui| {
                if *sign_in {
                    ui.label("How to sign in")
                        .style(Style::Link)
                        .press("agent.how-to-sign-in", Some(it));
                }
            })
            .width(Size::Fill(1.0));
        }
        Look::Notice { words, .. } => {
            ui.rich(&[(Ink::Plain, words.clone())])
                .style(Style::Small)
                .width(Size::Fill(1.0))
                .wrap()
                .selectable(0);
        }
        Look::Ruled(words) => {
            let words = words.clone();
            ui.column(move |ui| {
                ui.label(&words)
                    .style(Style::Small)
                    .width(Size::Fill(1.0))
                    .wrap();
                ui.label("Show the rule")
                    .style(Style::LinkSmall)
                    .press("agent.rules", Some(it));
            })
            .pad(Pad::all(size::S2))
            .width(Size::Fill(1.0))
            .fill(T::Control)
            .round(T::RBtn);
        }
        Look::Code(lines) => code(ui, lines),
        Look::More(words) => {
            ui.row(move |ui| {
                ui.label(words)
                    .style(Style::Link)
                    .press("agent.step-more", Some(it));
            })
            .height(Lp(size::STEP))
            .centre();
        }
        Look::Early(failed) => early(ui, *failed, it),
    }
}

/// There is more before the first line.
fn early(ui: &mut Ui, failed: bool, it: AnyObj) {
    ui.row(move |ui| {
        if failed {
            ui.label("The earlier text was not read")
                .style(Style::Small);
            ui.label("Try again")
                .style(Style::LinkSmall)
                .press("agent.read-again", Some(it));
        } else {
            ui.icon(|_| Icon("clock"))
                .width(Lp(size::CHEVRON))
                .colour(T::Muted);
            ui.label("Earlier text is on its way")
                .style(Style::Small)
                .role(Role::Status);
        }
    })
    .gap(Lp(size::S2))
    .height(Lp(size::STEP))
    .centre()
    .width(Size::Fill(1.0));
}

/// A part of what the agent said.
fn said(ui: &mut Ui, part: &Part) {
    match part {
        Part::Words {
            runs,
            mark: None,
            deep: _,
        } => {
            ui.rich(runs)
                .line_high(Lp(size::READ_LINE))
                .width(Size::Fill(1.0))
                .wrap()
                .selectable(0);
        }
        Part::Words {
            runs,
            mark: Some(mark),
            deep,
        } => {
            let (runs, mark) = (runs.clone(), mark.clone());
            let wide = if mark.chars().count() > 2 {
                MARK_WIDE
            } else {
                MARK
            };
            ui.row(move |ui| {
                ui.label(&mark)
                    .colour(T::Muted)
                    .width(Lp(wide))
                    .height(Lp(size::READ_LINE));
                ui.rich(&runs)
                    .line_high(Lp(size::READ_LINE))
                    .width(Size::Fill(1.0))
                    .wrap()
                    .selectable(0);
            })
            .pad(Pad {
                left: *deep as f32 * MARK,
                ..Pad::default()
            })
            .width(Size::Fill(1.0));
        }
        Part::Code(lines) => {
            let line = |l: &String| vec![(Ink::Plain, l.clone())];
            code(ui, &Arc::new(lines.iter().map(line).collect()));
        }
        Part::Rule => {
            ui.row(|_| {})
                .height(Lp(1.0))
                .width(Size::Fill(1.0))
                .fill(T::BorderSubtle);
        }
    }
}

/// The texts of LOOK that the user can select, each at the number that [`draw`] gives it. What an agent did is no text that
/// it said: a step has none.
pub(super) fn texts(look: &Look) -> Vec<String> {
    let whole = |runs: &Runs| runs.iter().map(|(_, t)| t.as_str()).collect::<String>();
    match look {
        Look::You(part) | Look::Part(part) => match part.as_ref() {
            Part::Words { runs, .. } => vec![whole(runs)],
            Part::Code(lines) => lines.clone(),
            Part::Rule => Vec::new(),
        },
        Look::Notice { words, .. } | Look::Ruled(words) => vec![words.clone()],
        Look::Code(lines) => lines.iter().map(whole).collect(),
        Look::Blank
        | Look::Step(_)
        | Look::Turn(_)
        | Look::Parting(_)
        | Look::More(_)
        | Look::Early(_) => Vec::new(),
    }
}

/// What stands before the first text of LOOK and is copied with its start: the mark of a row of a list.
pub(super) fn lead(look: &Look) -> String {
    match look {
        Look::Part(part) => match part.as_ref() {
            Part::Words {
                mark: Some(m),
                deep,
                ..
            } if !m.is_empty() => format!("{}{m} ", "  ".repeat(*deep as usize)),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// Lines of code with marks in them, in the kit's box of code.
fn code(ui: &mut Ui, lines: &Arc<Vec<Runs>>) {
    let lines = Arc::clone(lines);
    ui.column(move |ui| {
        for (i, runs) in lines.iter().enumerate() {
            ui.rich(runs)
                .style(Style::SmallCode)
                .width(Size::Fill(1.0))
                .wrap()
                .selectable(i);
        }
    })
    .pad(Pad::xy(size::S2, size::TREE_PAD))
    .fill(T::Control)
    .round(T::RBtn)
    .width(Size::Fill(1.0));
}

/// The head of a turn.
fn turn(ui: &mut Ui, head: &TurnHead, it: AnyObj) {
    let (icon, colour) = match head.sign {
        TurnSign::Clock => ("clock", T::Muted),
        TurnSign::Undo => ("rotate-ccw", T::Muted),
        TurnSign::Done => ("circle-check", T::Ok),
        TurnSign::Warns => ("triangle-alert", T::Warn),
    };
    let (words, button) = (head.words.clone(), head.button);
    ui.step_line(move |ui| {
        ui.icon(move |_| Icon(icon))
            .width(Lp(size::CHEVRON))
            .colour(colour);
        ui.label(&words)
            .style(Style::Small)
            .width(Size::Fill(1.0))
            .cut();
        if let Some((cmd, words)) = button {
            ui.button_any(cmd, Some(it)).words(words).small();
        }
    });
}

fn step(ui: &mut Ui, s: Step, it: AnyObj) {
    let opens = s.opens;
    let mut row = ui.step_line(move |ui| {
        mark(ui, s.mark);
        did(ui, &s, it);
        if !s.time.is_empty() {
            ui.label(&s.time).style(Style::Time);
        }
    });
    if opens {
        row.press("agent.step", Some(it));
    }
}

/// The words of the step S, one blank apart.
fn did(ui: &mut Ui, s: &Step, it: AnyObj) {
    ui.row(|ui| {
        let mut verb = ui.label(&s.verb);
        verb.style(Style::Label).colour(T::Muted);
        if s.name.is_empty() {
            verb.width(Size::Fill(1.0)).cut();
        } else {
            let mut name = ui.label(&s.name);
            name.style(Style::LabelStrong).share(0.6);
            if s.file {
                name.press("agent.open-file", Some(it));
            }
        }
        if !s.after.is_empty() {
            ui.label(&s.after)
                .style(Style::Label)
                .colour(T::Muted)
                .cut();
        }
        if s.plus + s.minus > 0 {
            ui.rich(&[
                (Ink::Added, format!("+{} ", s.plus)),
                (Ink::Gone, format!("\u{2212}{}", s.minus)),
            ])
            .style(Style::Label);
        }
        if s.ruled {
            ui.label(RULED).style(Style::Label).colour(T::Muted).cut();
        }
    })
    .gap(Lp(size::S1))
    .centre()
    .width(Size::Fill(1.0));
}

fn mark(ui: &mut Ui, mark: Mark) {
    use mynd::Dot;
    let (icon, colour) = match mark {
        Mark::Runs => return dot(ui, Dot::Runs),
        Mark::Done => return dot(ui, Dot::Done),
        Mark::Failed => return dot(ui, Dot::Failed),
        Mark::Off => return dot(ui, Dot::Waits),
        Mark::Check => ("circle-check", T::Ok),
        Mark::File => ("file-code", T::Accent),
        Mark::Square => ("square", T::Muted),
        Mark::Private => ("shield", T::Muted),
        Mark::Bot => ("bot", T::Muted),
    };
    ui.icon(move |_| Icon(icon))
        .width(Lp(size::CHEVRON))
        .colour(colour);
}

/// A dot in the column of the icons.
fn dot(ui: &mut Ui, dot: mynd::Dot) {
    ui.row(move |ui| {
        ui.spacer();
        ui.dot(move |_| dot);
        ui.spacer();
    })
    .width(Lp(size::CHEVRON))
    .centre();
}
