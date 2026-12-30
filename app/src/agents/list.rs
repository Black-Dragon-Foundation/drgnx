//! What the panel draws: its models and its layout (docs/guide/agents-panel.md). [`super::view`] is the one writer of the
//! models; nothing here decides anything but where a part stands.
//!
//! Each window has three documents of the panel: the panel itself (in the right dock, or in the drawer), the strip of the
//! folded dock, and the drawer that opens over a narrow window.

use kvardi::Lp;
use mot::Token as T;
use mynd::kit::{Tone, size};
use mynd::{Dot, Obj, Pad, Role, Size, Style, Ui};
use tafl::{List, State};

use super::rows::Note;
use super::{ask, talk};
use crate::models::Keep;

/// From here on the head has all its counts, and the rows have their times.
const WIDE: f32 = 340.0;

/// The room of the line between two parts of a menu.
pub(super) const RULE: f32 = 9.0;

/// The guide of the agents that other programs run says this command.
pub(super) const SETUP: &str = "drgnx agents setup";

tafl::model! {
    /// A line of the list as it is drawn: an agent, or the heading of a group.
    pub struct AgentLine {
        /// The words of a heading, and what a click on it does; both empty for an agent.
        pub heading: String,
        pub link: String,
        /// The heading stands under an agent: with more room above it.
        pub under: bool,
        pub sign: String,
        pub number: u32,
        pub dot: Keep<Dot>,
        pub name: String,
        pub what: String,
        pub time: String,
        pub need: bool,
        /// The hub is away: what the line says was so once.
        pub faded: bool,
        /// What a screen reader says for it.
        pub says: String,
    }
}

tafl::model! {
    /// A line of what the user is asked about.
    pub struct CodeLine {
        pub text: String,
        /// The words of a question, not a command or a path.
        pub prose: bool,
    }
}

tafl::model! {
    /// An answer that the user can give: the option of the agent, its words, and its command.
    pub struct Choice {
        pub option: String,
        pub words: String,
        pub command: String,
    }
}

tafl::model! {
    /// A row of the menu of an agent, or of a step.
    pub struct MenuLine {
        pub words: String,
        pub command: String,
        /// The chord that does it too.
        pub keys: String,
        /// It is not possible now.
        pub off: bool,
        /// A line parts it from the row before it.
        pub rule: bool,
    }
}

tafl::model! {
    /// What the panel of a window shows beside the lines.
    pub struct Page {
        pub counts: String,
        pub counts_narrow: String,
        /// The rows were read, and there is none.
        pub empty: bool,
        /// The hub is away: what the user has to know (empty: it answers).
        pub away: String,
        /// The program of the selected agent ended: the words, and its last lines.
        pub ended: Keep<Option<(String, Vec<String>)>>,
        pub notes: Keep<Vec<Note>>,
        /// The question of the selected agent, and whether its card has the keys.
        pub ask: Keep<Option<ask::Card>>,
        pub ask_keys: bool,
        /// How the last question of the selected agent went.
        pub gone: String,
        /// The selected agent can start again, and end.
        pub again: bool,
        /// The agents of another project that need the user.
        pub others: String,
        pub dialog: Keep<Option<ask::Dialog>>,
        /// The list has two rows or more: a dialog stands under the second one.
        pub low: bool,
        /// Where the menu of the selected agent stands, while it is open.
        pub menu: Keep<Option<(u32, u32)>>,
        /// How many agents need the user, for the strip; and whether the panel shows.
        pub badge: String,
        pub shown: bool,
    }
}

impl mynd::Present for AgentLine {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        line(ui, it, true);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        // no agent and no extension reads the panel
        c.user_only();
    }
}

impl mynd::Present for CodeLine {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        code_line(ui, it);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.user_only();
    }
}

impl mynd::Present for Choice {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| it.words(r));
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.user_only();
    }
}

impl mynd::Present for MenuLine {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        menu_line(ui, it);
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.user_only();
    }
}

/// The models of the panel of one window. They stay when the window closes, for the next one.
#[derive(Clone, Copy)]
pub(crate) struct Core {
    pub page: Obj<Page>,
    pub lines: List<AgentLine>,
    pub code: List<CodeLine>,
    pub choices: List<Choice>,
    pub menu: List<MenuLine>,
}

/// The document of the panel of window OS; its list has this name as its tag and its group too.
pub(crate) fn panel(os: u64) -> String {
    format!("agents:{os}")
}

/// The document of the folded dock.
pub(crate) fn strip(os: u64) -> String {
    format!("agents-strip:{os}")
}

/// The document of the drawer.
pub(crate) fn drawer(os: u64) -> String {
    format!("agents-drawer:{os}")
}

/// The tag of the panel's column.
pub(super) fn whole(os: u64) -> String {
    format!("agents-panel:{os}")
}

/// The tag of the parts of the question's card that take the keys, and the group of its command.
pub(super) fn card(os: u64) -> String {
    format!("agents-ask:{os}")
}

/// The tag and the group of the menu.
pub(super) fn menu(os: u64) -> String {
    format!("agents-menu:{os}")
}

/// The tag of a dialog and of its buttons.
pub(super) fn dialog(os: u64) -> String {
    format!("agents-dialog:{os}")
}

/// The documents of window OS over CORE, with the conversation TALK.
pub(super) fn install(docs: &mut mynd::Documents, os: u64, core: Core, talk: &talk::Core) {
    let talk = talk.clone();
    docs.register(&panel(os), move |ui, _| {
        let talk = talk.clone();
        ui.room(&[WIDE], &[], move |ui, now| over(ui, core, &talk, os, now))
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0))
            .user_only();
        Ok(())
    });
    docs.register(&strip(os), move |ui, _| {
        narrow_strip(ui, core.page);
        Ok(())
    });
    docs.register(&drawer(os), move |ui, _| {
        let mut built = Ok(());
        ui.card(mynd::Level::Modal, |ui| built = ui.embed(&panel(os)))
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0))
            // the surface that it has in the dock
            .fill(T::Panel);
        built
    });
}

/// The folded dock: one button, with how many agents need the user.
fn narrow_strip(ui: &mut Ui, p: Obj<Page>) {
    ui.column(move |ui| {
        ui.switch(
            move |r| (p.badge(r), p.shown(r)),
            |ui, (badge, on)| {
                let name = match badge.parse() {
                    Ok(n) => format!("Agents, {}", super::view::need(n)),
                    Err(_) => "Agents".to_owned(),
                };
                let mut b = ui.icon_button(mynd::Icon("bot"), &name, "agent.focus");
                b.width(Lp(size::NARROW_BUTTON))
                    .height(Lp(size::NARROW_BUTTON))
                    .round(T::RBtn);
                if !badge.is_empty() {
                    b.badge(badge);
                }
                if *on {
                    b.fill(T::SelQuiet).colour(T::Fg);
                }
            },
        );
    })
    .pad(Pad::all((size::NARROW - size::NARROW_BUTTON) / 2.0))
    .width(Size::Fill(1.0))
    .user_only();
}

/// The panel, with what stands over it.
fn over(ui: &mut Ui, core: Core, talk: &talk::Core, os: u64, now: State<(usize, usize)>) {
    let (p, talk, steps) = (core.page, talk.clone(), talk.clone());
    ui.stack(move |ui| {
        let t = talk.page;
        ui.switch(
            move |r| (now.get(r).0 > 0, t.open(r)),
            move |ui, (wide, open)| {
                let (wide, open, talk) = (*wide, *open, talk.clone());
                ui.column(move |ui| {
                    if open {
                        conversation(ui, core, &talk, os, wide);
                    } else {
                        parts(ui, core, &talk, os, wide);
                    }
                })
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0))
                .tag(&whole(os));
            },
        );
        talk::step_menu(ui, &steps, &place(os));
        ui.switch(
            move |r| p.menu(r).0,
            move |ui, at| {
                let Some((x, y)) = *at else {
                    return;
                };
                ui.row(move |ui| {
                    ui.pop_menu(&menu(os), move |ui| {
                        ui.list(core.menu, menu_line)
                            .label("What you can do with the agent")
                            .group(&menu(os))
                            .tag(&menu(os))
                            .width(Size::Fill(1.0))
                            .max_height(size::CODE_MOST);
                    });
                })
                .pad(Pad {
                    left: x as f32,
                    top: y as f32,
                    right: 0.0,
                    bottom: 0.0,
                });
            },
        );
        ui.switch(
            move |r| (p.dialog(r).0, p.low(r)),
            move |ui, (dialog, low)| {
                if let Some(d) = dialog {
                    ask::dialog(ui, d, &self::dialog(os), *low);
                }
            },
        );
    })
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}

/// The name of the panel of window OS as a place of a conversation.
pub(super) fn place(os: u64) -> String {
    format!("dock-{os}")
}

/// The conversation of the selected agent in place of the list, with what the agent waits for over the field.
fn conversation(ui: &mut Ui, core: Core, talk: &talk::Core, os: u64, wide: bool) {
    talk::head(ui, talk, true);
    talk::read(ui, talk, &place(os));
    waits(ui, core, os);
    talk::foot(ui, talk, &place(os), wide);
}

/// The parts of the panel from its head to its foot.
fn parts(ui: &mut Ui, core: Core, talk: &talk::Core, os: u64, wide: bool) {
    let p = core.page;
    ui.pane_head(move |ui| {
        ui.label("Agents").style(Style::Strong);
        ui.switch(
            move |r| p.away(r).is_empty(),
            move |ui, here| {
                if *here {
                    ui.text(move |r| {
                        if wide {
                            p.counts(r)
                        } else {
                            p.counts_narrow(r)
                        }
                    })
                    .style(Style::Small)
                    .role(Role::Status)
                    .cut();
                } else {
                    ui.chip(Some(Tone::Warn), Some("unplug"), "Hub away");
                }
            },
        );
    })
    .gap(Lp(size::S3));
    ui.when(
        move |r| !p.away(r).is_empty(),
        move |ui| {
            ui.row(move |ui| {
                ui.notice_with(
                    "unplug",
                    Tone::Warn,
                    move |r| p.away(r),
                    |ui| {
                        ui.label("Start the hub")
                            .style(Style::Link)
                            .press("agent.start-hub", None);
                    },
                )
                .width(Size::Fill(1.0));
            })
            .pad(Pad::all(size::S2));
        },
    );
    ui.when(
        move |r| p.empty(r) && p.away(r).is_empty(),
        |ui| {
            ui.empty_state(
                "bot",
                "No agent is running",
                |_| "Connect an agent that you use.".to_owned(),
                |ui| {
                    ui.command_button("agent.connect").words("Connect\u{2026}");
                },
            );
        },
    );
    // the room at the list's sides is the panel's: the list itself takes what is left when the panel is full
    ui.column(move |ui| {
        ui.list(core.lines, move |ui, it| line(ui, it, wide))
            .label("Agents")
            .group(&panel(os))
            .tag(&panel(os))
            .gap(Lp(size::CHOICE_GAP))
            .width(Size::Fill(1.0))
            .shrink();
    })
    // the last row has the list's gap under it
    .pad(Pad {
        left: size::TREE_PAD,
        top: size::S1,
        right: size::TREE_PAD,
        bottom: size::S1 - size::CHOICE_GAP,
    })
    .width(Size::Fill(1.0))
    .shrink();
    ui.switch(
        move |r| p.ended(r).0,
        |ui, ended| {
            if let Some((words, last)) = ended {
                program_ended(ui, words, last);
            }
        },
    );
    talk::section(ui, talk);
    ui.spacer();
    waits(ui, core, os);
    ui.when(
        move |r| p.again(r),
        |ui| {
            ui.foot_buttons(|ui| {
                ui.command_button("agent.resume")
                    .words("Start again")
                    .lead(mynd::Icon("play"))
                    .primary();
                ui.command_button("agent.end").words("End");
            });
        },
    );
    ui.when(
        move |r| !p.others(r).is_empty(),
        move |ui| {
            ui.foot_line(move |ui| {
                ui.dot(|_| Dot::NeedsYou);
                ui.text(move |r| p.others(r))
                    .style(Style::Label)
                    .colour(T::Muted)
                    .width(Size::Fill(1.0))
                    .cut();
                ui.command_button("agent.show-project")
                    .words("Show")
                    .small();
            });
        },
    );
    talk::foot(ui, talk, &place(os), wide);
}

/// What the selected agent waits for: its holds, its question, and how the last one went.
fn waits(ui: &mut Ui, core: Core, os: u64) {
    let p = core.page;
    ui.switch(
        move |r| p.notes(r).0,
        |ui, notes| {
            for note in notes {
                hold_note(ui, note);
            }
        },
    );
    ui.switch(
        move |r| p.ask(r).0,
        move |ui, card| {
            if let Some(card) = card {
                ask::draw(ui, core, card, os);
            }
        },
    );
    ui.when(
        move |r| !p.gone(r).is_empty(),
        move |ui| {
            ui.row(move |ui| {
                ui.text(move |r| p.gone(r))
                    .style(Style::Small)
                    .role(Role::Status)
                    .width(Size::Fill(1.0))
                    .cut();
            })
            .pad(Pad::xy(size::CHEVRON, 0.0))
            .height(Lp(size::STEP))
            .centre()
            .width(Size::Fill(1.0));
        },
    );
}

/// A line of the list. WIDE: there is room for the time.
fn line(ui: &mut Ui, it: Obj<AgentLine>, wide: bool) {
    ui.switch(
        move |r| {
            let under = it.under(r);
            (it.heading(r).is_empty(), it.need(r), it.faded(r), under)
        },
        move |ui, (agent, need, faded, under)| {
            if *agent {
                agent_line(ui, it, wide, (*need, *faded));
            } else {
                let top = if *under { size::TREE_GAP } else { 0.0 };
                ui.column(move |ui| heading(ui, it))
                    .pad(Pad {
                        top,
                        ..Pad::default()
                    })
                    .width(Size::Fill(1.0));
            }
        },
    );
}

fn heading(ui: &mut Ui, it: Obj<AgentLine>) {
    ui.item_row(
        move |r| it.says(r),
        move |ui| {
            ui.group_line(move |r| it.heading(r), move |r| it.link(r))
                .width(Size::Fill(1.0));
        },
    )
    .pad(Pad::default())
    .height(Size::Fit)
    .width(Size::Fill(1.0))
    .press("agent.group", Some(it.erase()));
}

fn agent_line(ui: &mut Ui, it: Obj<AgentLine>, wide: bool, (need, faded): (bool, bool)) {
    let mut row = ui.item_row(
        move |r| it.says(r),
        move |ui| {
            ui.dot(move |r| it.dot(r).0);
            ui.switch(
                move |r| (it.sign(r), it.number(r)),
                |ui, (sign, number)| {
                    ui.disc(sign, super::identity(*number));
                },
            );
            ui.text(move |r| it.name(r))
                .style(Style::LabelStrong)
                .share(0.45);
            ui.text(move |r| it.what(r))
                .style(Style::Label)
                .colour(if need { T::AttentionFg } else { T::Muted })
                .width(Size::Fill(1.0))
                .cut();
            if wide {
                let mut time = ui.text(move |r| it.time(r));
                time.style(Style::Time);
                if need {
                    time.colour(T::Muted);
                }
            }
        },
    );
    row.width(Size::Fill(1.0))
        .press("agent.select", Some(it.erase()));
    if need {
        row.fill(T::AttentionTint)
            .colour(T::Attention)
            .ring_current();
    }
    if faded {
        row.dim();
    }
}

pub(super) fn code_line(ui: &mut Ui, it: Obj<CodeLine>) {
    ui.switch(
        move |r| it.prose(r),
        move |ui, prose| {
            ui.text(move |r| it.text(r))
                .style(if *prose {
                    Style::Label
                } else {
                    Style::SmallCode
                })
                .width(Size::Fill(1.0))
                .wrap();
        },
    );
}

pub(super) fn menu_line(ui: &mut Ui, it: Obj<MenuLine>) {
    ui.switch(
        move |r| (it.rule(r), it.off(r)),
        move |ui, (rule, off)| {
            if *rule {
                ui.column(|ui| {
                    ui.row(|_| {})
                        .width(Size::Fill(1.0))
                        .height(Lp(1.0))
                        .fill(T::Border);
                })
                .pad(Pad::xy(0.0, (RULE - 1.0) / 2.0))
                .width(Size::Fill(1.0));
            }
            menu_row(ui, it, *off);
        },
    );
}

fn menu_row(ui: &mut Ui, it: Obj<MenuLine>, off: bool) {
    let mut row = ui.item_row(
        move |r| it.words(r),
        move |ui| {
            ui.pop_row(move |ui| {
                ui.text(move |r| it.words(r))
                    .style(Style::Normal)
                    .width(Size::Fill(1.0))
                    .cut();
                ui.text(move |r| it.keys(r)).style(Style::Small);
            })
            .width(Size::Fill(1.0));
        },
    );
    row.pad(Pad::default())
        .height(Lp(size::FIELD))
        .width(Size::Fill(1.0));
    if off {
        row.disabled();
    } else {
        row.press("agent.choose", Some(it.erase()));
    }
}

/// What the program of an agent said last.
fn program_ended(ui: &mut Ui, words: &str, last: &[String]) {
    let (words, last) = (words.to_owned(), last.to_vec());
    ui.column(move |ui| {
        ui.row(move |ui| {
            ui.icon(|_| mynd::Icon("circle-x"))
                .width(Lp(size::CHEVRON))
                .colour(T::Error);
            ui.label(&words)
                .style(Style::Label)
                .colour(T::Muted)
                .width(Size::Fill(1.0))
                .cut();
        })
        .gap(Lp(size::S2))
        .height(Lp(size::STEP))
        .centre();
        if !last.is_empty() {
            ui.code_box(move |_| last.clone()).width(Size::Fill(1.0));
        }
    })
    .pad(Pad::xy(size::CHEVRON, size::S1))
    .gap(Lp(size::TREE_PAD))
    .width(Size::Fill(1.0));
}

fn hold_note(ui: &mut Ui, note: &Note) {
    let (icon, tone) = if note.warns {
        ("triangle-alert", Some(Tone::Warn))
    } else {
        ("info", None)
    };
    let (words, act) = (note.words.clone(), note.act);
    ui.row(move |ui| {
        ui.note(
            icon,
            tone,
            move |_| words.clone(),
            move |ui| {
                if let Some((command, words)) = act {
                    ui.command_button(command).words(words);
                }
            },
        )
        .width(Size::Fill(1.0));
    })
    .pad(Pad {
        left: size::S2,
        top: 0.0,
        right: size::S2,
        bottom: size::S2,
    })
    .width(Size::Fill(1.0));
}
