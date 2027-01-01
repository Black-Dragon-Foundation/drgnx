//! How Run and Debug is drawn: the toolbar of a session over one list of rows, and the two fields.

use kvardi::Lp;
use mot::Token as T;
use mynd::Pad;
use mynd::kit::{Tone, size};
use tafl::{List, Obj, State};

use super::{DOC, Head, rows::DebugRow};

/// The side of an action of a row (the look's `.fr .hb .ib`).
const ACTION: f32 = 22.0;
/// How far a level of a variable stands in.
const LEVEL: f32 = 12.0;

fn action(
    ui: &mut mynd::Ui,
    icon: &'static str,
    label: &'static str,
    cmd: &str,
    row: Obj<DebugRow>,
) {
    ui.row(move |ui| {
        ui.icon(move |_| mynd::Icon(icon))
            .width(Lp(size::CHEVRON))
            .colour(T::Muted);
    })
    .width(Lp(ACTION))
    .height(Lp(ACTION))
    .centre()
    .round(T::RBtn)
    .label(label)
    .press(cmd, Some(row.erase()));
}

/// The chevron of a row that opens (MORE), or its place.
fn chevron(ui: &mut mynd::Ui, row: Obj<DebugRow>, more: bool) {
    if !more {
        ui.row(|_| {}).width(Lp(size::CHEVRON));
        return;
    }
    ui.icon(move |r| {
        mynd::Icon(if row.get(r).open {
            "chevron-down"
        } else {
            "chevron-right"
        })
    })
    .width(Lp(size::CHEVRON))
    .colour(T::Muted);
}

impl mynd::Present for DebugRow {
    fn present(ui: &mut mynd::Ui, row: Obj<Self>) {
        ui.switch(
            move |r| {
                let row = row.get(r);
                let memory = !row.memory.is_empty();
                // the heads of the breakpoints and of the probes have their own buttons
                let probing = row.kind == "section" && row.path == "probes";
                let points = row.kind == "section" && row.path == "breakpoints";
                (
                    row.kind.clone(),
                    row.depth,
                    row.current,
                    row.more,
                    memory,
                    points,
                    row.kind == "filter" && row.open,
                    row.lit,
                    probing,
                )
            },
            move |ui, (kind, depth, current, more, memory, points, conditional, lit, probing)| {
                let probing = *probing;
                let (depth, current, more, memory) = (*depth, *current, *more, *memory);
                let (points, conditional, lit) = (*points, *conditional, *lit);
                let kind = kind.clone();
                ui.tree_row(move |ui| match kind.as_str() {
                    "section" => {
                        chevron(ui, row, true);
                        ui.text(move |r| row.get(r).name)
                            .style(mynd::Style::Section)
                            .cut();
                        if probing {
                            ui.spacer();
                            action(
                                ui,
                                "plus",
                                "Probe the name at the cursor",
                                "debug.probe",
                                row,
                            );
                        }
                        if points {
                            ui.spacer();
                            action(
                                ui,
                                "circle",
                                "Turn all breakpoints off or on",
                                "debug.breakpoints-toggle-all",
                                row,
                            );
                            action(
                                ui,
                                "trash-2",
                                "Remove all breakpoints",
                                "debug.breakpoints-remove-all",
                                row,
                            );
                        }
                    }
                    "scope" | "var" => {
                        if depth > 0 {
                            ui.row(|_| {}).width(Lp(f32::from(depth as u16) * LEVEL));
                        }
                        chevron(ui, row, more);
                        ui.text(move |r| row.get(r).name).cut();
                        said(ui, row, current);
                        ui.spacer();
                        // a narrow view: the buttons of a variable are on its row only while it is marked or under
                        // the pointer; its menu has each of them
                        if memory && lit {
                            action(ui, "layers", "Read its memory", "debug.memory-row", row);
                        }
                        if kind == "var" && lit {
                            action(
                                ui,
                                "eye",
                                "Break when this value changes",
                                "debug.watch-change-row",
                                row,
                            );
                        }
                        // a scope's locals, or a local by its name
                        if lit && (kind == "scope" || (depth == 1 && more)) {
                            action(ui, "workflow", "Object graph", "debug.heap-row", row);
                        }
                    }
                    "run" => {
                        chevron(ui, row, true);
                        ui.text(move |r| row.get(r).name).cut();
                        ui.text(move |r| row.get(r).value)
                            .style(mynd::Style::Small)
                            .cut();
                        ui.spacer();
                        let pin = if current {
                            "Let it be removed"
                        } else {
                            "Keep it"
                        };
                        action(ui, "pin", pin, "debug.pin-row", row);
                    }
                    "stop" => {
                        ui.tree_lead(|_| 2, |_| 0);
                        ui.text(move |r| row.get(r).name).cut();
                        ui.spacer();
                        ui.text(move |r| row.get(r).value)
                            .style(mynd::Style::Small)
                            .cut();
                    }
                    "config" => {
                        ui.icon(|_| mynd::Icon("play")).colour(T::Ok);
                        ui.text(move |r| row.get(r).name).cut();
                        ui.spacer();
                        let mut kind = ui.text(move |r| row.get(r).value);
                        kind.style(mynd::Style::Small);
                        // "needs debugpy" is read whole: the name gives way
                        if !memory {
                            kind.cut();
                        }
                        if memory {
                            action(
                                ui,
                                "package",
                                "Install the adapter",
                                "debug.install-row",
                                row,
                            );
                        }
                    }
                    "exception" => {
                        ui.icon(|_| mynd::Icon("circle-alert"))
                            .width(Lp(size::CHEVRON))
                            .colour(T::Error);
                        ui.text(move |r| row.get(r).name).colour(T::Error);
                        ui.text(move |r| row.get(r).value)
                            .style(mynd::Style::Muted)
                            .cut();
                        ui.spacer();
                        action(
                            ui,
                            "copy",
                            "Copy the type and the message",
                            "debug.copy-row",
                            row,
                        );
                    }
                    "more" => {
                        ui.tree_lead(move |_| 1 + depth, |_| 0);
                        ui.text(move |r| row.get(r).name)
                            .style(mynd::Style::Muted)
                            .cut();
                    }
                    "lib" => {
                        ui.tree_lead(move |_| 1 + depth, move |_| 1);
                        ui.text(move |r| row.get(r).name)
                            .style(mynd::Style::Muted)
                            .cut();
                    }
                    "thread" => {
                        ui.tree_lead(|_| 1, move |_| if current { 2 } else { 1 });
                        ui.text(move |r| row.get(r).name).cut();
                    }
                    "frame" => {
                        ui.tree_lead(move |_| 1 + depth, |_| 0);
                        let mut name = ui.text(move |r| row.get(r).name);
                        name.cut();
                        if current {
                            name.colour(T::Warn);
                        }
                        ui.spacer();
                        ui.text(move |r| row.get(r).value).style(mynd::Style::Small);
                        if memory {
                            action(ui, "braces", "Machine code", "debug.code-row", row);
                        }
                    }
                    "filter" => {
                        ui.icon(move |_| mynd::Icon(if current { "circle-dot" } else { "circle" }))
                            .width(Lp(size::CHEVRON))
                            .colour(T::Error);
                        ui.text(move |r| row.get(r).name).cut();
                        if conditional {
                            ui.text(move |r| row.get(r).value)
                                .style(mynd::Style::Small)
                                .cut();
                            ui.spacer();
                            action(ui, "pencil", "Condition", "debug.edit-row", row);
                        }
                    }
                    "fn" => {
                        ui.icon(|_| mynd::Icon("square-function"))
                            .width(Lp(size::CHEVRON))
                            .colour(T::Error);
                        ui.text(move |r| row.get(r).name).cut();
                        ui.text(move |r| row.get(r).value)
                            .style(mynd::Style::Small)
                            .cut();
                        ui.spacer();
                        action(ui, "pencil", "Condition", "debug.edit-row", row);
                        action(ui, "x", "Remove the breakpoint", "debug.remove-row", row);
                    }
                    "probe" => {
                        let turn = if current {
                            "Turn the probe off"
                        } else {
                            "Turn the probe on"
                        };
                        ui.row(move |ui| {
                            ui.icon(move |_| {
                                mynd::Icon(if current { "circle-dot" } else { "circle" })
                            })
                            .width(Lp(size::CHEVRON))
                            .colour(T::Info);
                        })
                        .centre()
                        .round(T::RBtn)
                        .label(turn)
                        .press("debug.enable-row", Some(row.erase()));
                        ui.text(move |r| row.get(r).name).cut();
                        ui.text(move |r| row.get(r).value)
                            .style(mynd::Style::Small)
                            .cut();
                        ui.spacer();
                        action(ui, "x", "Remove the probe", "debug.remove-row", row);
                    }
                    "hypothesis" => {
                        let (icon, ink) = match (current, more) {
                            (true, _) => ("check", T::Ok),
                            (_, true) => ("x", T::Subtle),
                            _ => ("circle", T::Muted),
                        };
                        ui.icon(move |_| mynd::Icon(icon))
                            .width(Lp(size::CHEVRON))
                            .colour(ink);
                        ui.text(move |r| row.get(r).name).cut();
                        ui.text(move |r| row.get(r).value)
                            .style(mynd::Style::Small)
                            .cut();
                    }
                    "fix" => {
                        ui.tree_lead(|_| 1, |_| 0);
                        ui.text(move |r| row.get(r).name).cut();
                        ui.text(move |r| row.get(r).value)
                            .style(mynd::Style::Small)
                            .cut();
                    }
                    "ibp" => {
                        ui.icon(|_| mynd::Icon("braces"))
                            .width(Lp(size::CHEVRON))
                            .colour(T::Error);
                        ui.text(move |r| row.get(r).name)
                            .style(mynd::Style::Code)
                            .cut();
                        ui.spacer();
                        action(ui, "x", "Remove the breakpoint", "debug.remove-row", row);
                    }
                    "data" => {
                        ui.icon(|_| mynd::Icon("eye"))
                            .width(Lp(size::CHEVRON))
                            .colour(T::Error);
                        ui.text(move |r| row.get(r).name).cut();
                        ui.text(move |r| row.get(r).value)
                            .style(mynd::Style::Small)
                            .cut();
                        ui.spacer();
                        action(ui, "x", "Remove the breakpoint", "debug.remove-row", row);
                    }
                    "session" => {
                        ui.icon(move |_| mynd::Icon(if current { "circle-dot" } else { "circle" }))
                            .width(Lp(size::CHEVRON))
                            .colour(T::Ok);
                        ui.text(move |r| row.get(r).name).cut();
                        ui.spacer();
                        ui.text(move |r| row.get(r).value)
                            .style(mynd::Style::Small)
                            .cut();
                    }
                    "choice" | "process" => {
                        ui.tree_lead(|_| 1, |_| 0);
                        ui.text(move |r| row.get(r).name).cut();
                        ui.text(move |r| row.get(r).value)
                            .style(mynd::Style::Muted)
                            .cut();
                    }
                    "watch" => {
                        ui.tree_lead(
                            |_| 1,
                            move |r| match (more, row.get(r).open) {
                                (false, _) => 0,
                                (true, false) => 1,
                                (true, true) => 2,
                            },
                        );
                        ui.text(move |r| row.get(r).name).cut();
                        said(ui, row, current);
                        ui.spacer();
                        action(ui, "x", "Remove the watch", "debug.remove-row", row);
                    }
                    "bp" => {
                        // one that waits for another has the clock
                        let (dot, turn) = match (current, more) {
                            (true, true) => ("clock", "Disable the breakpoint"),
                            (true, false) => ("circle-dot", "Disable the breakpoint"),
                            (false, _) => ("circle", "Enable the breakpoint"),
                        };
                        ui.row(move |ui| {
                            ui.icon(move |_| mynd::Icon(dot))
                                .width(Lp(size::CHEVRON))
                                .colour(T::Error);
                        })
                        .centre()
                        .round(T::RBtn)
                        .label(turn)
                        .press("debug.enable-row", Some(row.erase()));
                        let mut name = ui.text(move |r| row.get(r).name);
                        name.cut();
                        if !current {
                            name.colour(T::Muted);
                        }
                        ui.text(move |r| row.get(r).value)
                            .style(mynd::Style::Small)
                            .cut();
                        ui.spacer();
                        ui.text(move |r| {
                            let row = row.get(r);
                            match row.column {
                                0 => row.line.to_string(),
                                column => format!("{}:{column}", row.line),
                            }
                        })
                        .style(mynd::Style::Small);
                        action(
                            ui,
                            "pencil",
                            "Condition or log message",
                            "debug.edit-row",
                            row,
                        );
                        action(ui, "x", "Remove the breakpoint", "debug.remove-row", row);
                    }
                    _ => {
                        ui.tree_lead(|_| 1, |_| 0);
                        ui.text(move |r| row.get(r).name)
                            .style(mynd::Style::Muted)
                            .cut();
                    }
                })
                .press("debug.open-row", Some(row.erase()));
            },
        );
    }

    fn commands(c: &mut mynd::Commands<Self>) {
        c.default("debug.open-row")
            .add("debug.heap-row")
            .add("debug.pin-row")
            .add("debug.install-row")
            .add("debug.memory-row")
            .add("debug.code-row")
            .add("debug.edit-row")
            .add("debug.enable-row")
            .add("debug.watch-change-row")
            .add("debug.breakpoints-toggle-all")
            .add("debug.breakpoints-remove-all")
            .add("debug.remove-row")
            .add("debug.set-row")
            .add("debug.copy-row")
            .add("debug.copy-expression-row")
            .add("debug.watch-row")
            .add("debug.write-row")
            .add("debug.edit-watch-row")
            .add("debug.watch-up-row")
            .add("debug.watch-down-row");
    }
}

/// The title and, with a session, its toolbar on a row of its own: beside the title the buttons have no room.
fn head(ui: &mut mynd::Ui, h: Obj<Head>, filter: State<String>) {
    ui.view_head(move |ui| {
        ui.view_title(|_| "Run and Debug".to_owned());
        ui.spacer();
        ui.icon_button(mynd::Icon("search"), "Filter the view", "debug.filter");
        ui.icon_button(
            mynd::Icon("file-cog"),
            "Open launch.json",
            "debug.open-launch-json",
        );
        ui.switch(
            move |r| h.get(r).state,
            |ui, state| {
                if state.is_empty() {
                    ui.icon_button(mynd::Icon("play"), "Start debugging", "debug.start");
                }
            },
        );
    });
    ui.switch(
        move |r| {
            let head = h.get(r);
            (head.state.clone(), head.attach, head.reload)
        },
        |ui, (state, attach, reload)| {
            if state.is_empty() {
                return;
            }
            let (attach, reload) = (*attach, *reload);
            let stopped = state == "stopped";
            ui.row(move |ui| {
                if stopped {
                    ui.icon_button(mynd::Icon("play"), "Continue", "debug.continue");
                    ui.icon_button(mynd::Icon("redo-dot"), "Step over", "debug.step-over");
                    ui.icon_button(
                        mynd::Icon("arrow-down-to-dot"),
                        "Step into",
                        "debug.step-in",
                    );
                    ui.icon_button(
                        mynd::Icon("arrow-up-from-dot"),
                        "Step out",
                        "debug.step-out",
                    );
                } else {
                    ui.icon_button(mynd::Icon("pause"), "Pause", "debug.pause");
                }
                ui.icon_button(mynd::Icon("rotate-ccw"), "Restart", "debug.restart");
                if stopped && reload {
                    ui.icon_button(mynd::Icon("refresh-cw"), "Hot reload", "debug.hot-reload");
                }
                if attach {
                    ui.icon_button(mynd::Icon("unplug"), "Disconnect", "debug.disconnect");
                    ui.icon_button(
                        mynd::Icon("square"),
                        "Stop and end the program",
                        "debug.stop-and-kill",
                    );
                } else {
                    ui.icon_button(mynd::Icon("square"), "Stop", "debug.stop");
                }
            })
            .pad(Pad::xy(size::S2, 0.0))
            .gap(Lp(size::TREE_GAP))
            .height(Lp(size::TREE_ROW))
            .centre();
        },
    );
    ui.when(
        move |r| h.get(r).filtering,
        move |ui| {
            ui.column(move |ui| {
                ui.field_box(move |ui| {
                    ui.icon(|_| mynd::Icon("search"))
                        .width(Lp(size::CHEVRON))
                        .colour(T::Subtle);
                    // the list of the view is the one that the field drives
                    ui.input(filter)
                        .hint("Filter")
                        .label("Filter")
                        .tag("debug-filter")
                        .group(DOC)
                        .plain()
                        .width(mynd::Size::Fill(1.0));
                    ui.text(move |r| h.get(r).hits)
                        .style(mynd::Style::Small)
                        .colour(T::Subtle);
                });
            })
            .pad(Pad::xy(size::S2, 0.0));
        },
    );
    ui.when(
        move |r| !h.get(r).error.is_empty(),
        move |ui| {
            ui.column(move |ui| {
                ui.notice("circle-alert", Tone::Error, move |r| h.get(r).error);
            })
            .pad(Pad::xy(size::TREE_PAD, size::S1));
        },
    );
}

/// A value's words: in the warn colour when the stop before had another.
fn said(ui: &mut mynd::Ui, row: Obj<DebugRow>, changed: bool) {
    let mut text = ui.text(move |r| row.get(r).value);
    text.style(mynd::Style::Muted).cut();
    if changed {
        text.colour(T::Warn);
    }
}

pub(super) fn field(
    ui: &mut mynd::Ui,
    text: State<String>,
    label: &'static str,
    tag: &'static str,
) {
    ui.column(move |ui| {
        ui.field_box(move |ui| {
            ui.input(text)
                .hint(label)
                .label(label)
                .tag(tag)
                .group(tag)
                .plain()
                .width(mynd::Size::Fill(1.0));
        });
    })
    .pad(Pad::xy(size::S2, size::S1));
}

/// The typed fields of the view.
#[derive(Clone, Copy)]
pub(super) struct Fields {
    pub watch: State<String>,
    pub condition: State<String>,
    pub log: State<String>,
    pub hit: State<String>,
    pub function: State<String>,
    pub answer: State<String>,
    pub filter: State<String>,
    /// The field of a change, and the words over it.
    pub set: State<String>,
    pub set_head: Obj<super::value::SetHead>,
}

/// What a start asks before it runs: the words over the choices, a field, or the button that trusts the folder.
fn asking(ui: &mut mynd::Ui, h: Obj<Head>, fields: Fields) {
    ui.column(move |ui| {
        ui.text(move |r| h.get(r).ask_title)
            .style(mynd::Style::Label);
    })
    .pad(Pad::xy(size::S2, size::S1));
    ui.when(
        move |r| h.get(r).ask == "text",
        move |ui| field(ui, fields.answer, "Your answer", "debug-answer"),
    );
    ui.when(
        move |r| h.get(r).ask == "secret",
        move |ui| {
            ui.column(move |ui| {
                ui.field_box(move |ui| {
                    ui.input(fields.answer)
                        .secret()
                        .hint("Password")
                        .label("Password")
                        .tag("debug-secret")
                        .group("debug-secret")
                        .plain()
                        .width(mynd::Size::Fill(1.0));
                });
            })
            .pad(Pad::xy(size::S2, size::S1));
        },
    );
    ui.switch(
        move |r| (h.get(r).ask, fields.answer.get(r).is_empty()),
        |ui, (ask, empty)| {
            let (ask, empty) = (ask.clone(), *empty);
            ui.row(move |ui| {
                match ask.as_str() {
                    "secret" => {
                        let mut start = ui.command_button("debug.ask-ok");
                        start.primary().small();
                        if empty {
                            start.disabled();
                        }
                    }
                    "trust" => {
                        ui.command_button("debug.trust").primary().small();
                    }
                    "text" => {
                        ui.command_button("debug.ask-ok").primary().small();
                    }
                    _ => {}
                }
                ui.command_button("debug.ask-cancel").quiet().small();
            })
            .gap(Lp(size::S1))
            .pad(Pad::xy(size::S2, size::S1));
        },
    );
}

/// The condition and the log message of one breakpoint.
fn editing(ui: &mut mynd::Ui, h: Obj<Head>, fields: Fields) {
    ui.column(move |ui| {
        ui.text(move |r| h.get(r).editing)
            .style(mynd::Style::Small)
            .cut();
    })
    .pad(Pad::xy(size::S2, size::S1));
    field(
        ui,
        fields.condition,
        "Condition: stop only when this is true",
        "debug-condition",
    );
    ui.when(
        move |r| !h.get(r).condition_only,
        move |ui| {
            field(
                ui,
                fields.hit,
                "Hit count: stop only after, e.g. > 5",
                "debug-hit",
            );
            field(
                ui,
                fields.log,
                "Log message: print, do not stop",
                "debug-log",
            );
        },
    );
    ui.switch(
        move |r| h.get(r).after_choices.clone(),
        move |ui, lines| {
            if lines.is_empty() {
                return;
            }
            let lines = lines.clone();
            ui.column(move |ui| {
                ui.label("Waits for").style(mynd::Style::Small);
                let choices: Vec<(&str, &str)> =
                    lines.lines().filter_map(|l| l.split_once('\t')).collect();
                let after = move |r: &tafl::Rd| h.get(r).after.clone();
                ui.drop_down("Waits for", &choices, after, super::waits::COMMAND, None);
            })
            .gap(Lp(size::S1))
            .pad(Pad::xy(size::S2, size::S1));
        },
    );
    ui.row(|ui| {
        ui.command_button("debug.bp-save").primary().small();
        ui.command_button("debug.bp-cancel").quiet().small();
    })
    .gap(Lp(size::S1))
    .pad(Pad::xy(size::S2, size::S1));
}

pub(super) fn install(
    docs: &mut mynd::Documents,
    name: &str,
    h: Obj<Head>,
    list: List<DebugRow>,
    fields: Fields,
) {
    docs.present::<DebugRow>();
    docs.register(name, move |ui, _| {
        ui.column(move |ui| {
            head(ui, h, fields.filter);
            ui.when(
                move |r| !h.get(r).ask.is_empty(),
                move |ui| asking(ui, h, fields),
            );
            ui.column(move |ui| {
                ui.list(list, |ui, row| {
                    ui.show(row);
                })
                .group(DOC)
                .tag(super::LIST)
                .height(mynd::Size::Fill(1.0));
            })
            .height(mynd::Size::Fill(1.0))
            .pad(Pad {
                left: size::TREE_PAD,
                top: 2.0,
                right: size::TREE_PAD,
                bottom: size::S1,
            });
            ui.when(
                move |r| !h.get(r).editing.is_empty(),
                move |ui| editing(ui, h, fields),
            );
            super::value::editing(ui, fields.set_head, fields.set);
            field(ui, fields.function, "Break on a function", "debug-function");
            field(ui, fields.watch, "Add a watch expression", "debug-watch");
        })
        .tag(DOC)
        .height(mynd::Size::Fill(1.0));
        Ok(())
    });
}
