//! The `kit` scenes: each part of the kit in each of its states, with its name.

use mot::Token as T;
use mynd::kit::{State, Tone, size};
use mynd::{Dot, Size, Style, Ui};

/// The states a row is drawn in, with their names.
const STATES: [(&str, Option<State>); 4] = [
    ("rest", None),
    ("hover", Some(State::Hover)),
    ("selected", Some(State::Selected)),
    ("selected, no focus", Some(State::SelectedQuiet)),
];

fn state(b: &mut mynd::BlockRef<'_>, s: Option<State>) {
    if let Some(s) = s {
        b.shows(s);
    }
}

fn icon(ui: &mut Ui, name: &'static str) {
    ui.icon(move |_| mynd::Icon(name)).colour(T::Muted);
}

fn left(ui: &mut Ui) {
    ui.column(|ui| {
        ui.section_title("Section title");
        ui.section_title("Tree row");
        for (name, s) in STATES {
            let mut row = ui.tree_row(move |ui| {
                ui.tree_lead(|_| 0, |_| 1);
                icon(ui, "folder");
                ui.label(name).cut();
                ui.spacer();
                // the three git letters, so that each is seen on each surface
                ui.label("M").colour(T::Warn);
                ui.label("U").colour(T::Ok);
                ui.label("D").colour(T::Error);
            });
            state(&mut row, s);
        }
        ui.tree_row(|ui| {
            ui.tree_lead(|_| 1, |_| 0);
            icon(ui, "file-code");
            ui.label("a_name_far_too_long_for_its_row_in_a_narrow_pane.rs")
                .cut();
            ui.spacer();
            ui.label("A").colour(T::Ok);
        });
        ui.section_title("List row");
        for (name, s) in STATES {
            let mut row = ui.list_row(move |ui| {
                icon(ui, "folder");
                ui.label(name).style(Style::Strong);
                ui.label("~/src/project")
                    .width(Size::Fill(1.0))
                    .style(Style::Subtle)
                    .colour(T::Muted);
                ui.keycap("1");
            });
            state(&mut row, s);
        }
        ui.section_title("Menu row");
        for (name, s) in STATES {
            let mut row = ui.menu_row(move |ui| {
                icon(ui, "terminal");
                ui.label(name);
                ui.spacer();
                ui.keycap("Ctrl P");
            });
            state(&mut row, s);
        }
        // selected without focus, beside hover and the focused selection: the theme says whether the quiet one has a ring
        ui.section_title("Selected without focus");
        for (name, state_of) in [
            ("hover", State::Hover),
            ("selected, not focused", State::SelectedQuiet),
            ("selected", State::Selected),
        ] {
            let mut row = ui.list_row(move |ui| {
                icon(ui, "folder");
                ui.label(name).style(Style::Strong);
                ui.label("~/src/project")
                    .width(Size::Fill(1.0))
                    .style(Style::Subtle)
                    .colour(T::Muted);
                ui.keycap("1");
            });
            row.shows(state_of);
        }
    })
    .width(kvardi::Lp(360.0))
    .gap(kvardi::Lp(size::S1));
}

fn right(ui: &mut Ui) {
    ui.column(|ui| {
        ui.section_title("Pane head");
        ui.pane_head(|ui| {
            ui.label("Title").style(Style::Strong);
            ui.spacer();
            ui.icon_button(mynd::Icon("file-plus"), "New file", "file.new");
            ui.icon_button(mynd::Icon("ellipsis"), "More", "explorer.toggle-changed");
        });
        ui.section_title("Buttons: default, primary, disabled, hover, focus");
        ui.row(|ui| {
            ui.command_button("file.new");
            ui.command_button("file.new").primary();
            ui.command_button("file.new").disabled();
            ui.command_button("file.new").shows(State::Hover);
            ui.command_button("file.new").shows(State::Focus);
        })
        .gap(kvardi::Lp(size::S2));
        ui.section_title("Key hint");
        ui.row(|ui| {
            ui.keycap("Ctrl Shift P");
        });
        ui.section_title("Notices");
        for (tone, text) in [
            (Tone::Info, "info: what is so, and why"),
            (Tone::Ok, "ok: it is done"),
            (Tone::Warn, "warn: what is wrong, and what needs it"),
            (
                Tone::Error,
                "error: a long reason that does not fit on one line of its box, so that it breaks and the box grows with it",
            ),
        ] {
            ui.notice("info", tone, move |_| text.to_owned());
        }
        ui.section_title("Empty state");
        ui.empty_state(
            "folder-open",
            "This folder is empty",
            |_| "Make the first file here, or open another folder.".to_owned(),
            |ui| {
                ui.command_button("file.new").primary();
                ui.command_button("file.open-folder");
            },
        );
    })
    .width(kvardi::Lp(420.0))
    .gap(kvardi::Lp(size::S2));
}

/// The parts of the views that hold a list and what is done with its rows.
fn controls(ui: &mut Ui) {
    const SHOW: [(&str, &str); 5] = [
        ("kit.all", "All"),
        ("kit.copied", "Copied"),
        ("kit.deleted", "Deleted"),
        ("kit.outside", "From outside"),
        ("kit.pinned", "Pinned"),
    ];
    ui.column(|ui| {
        ui.section_title("Choice: at rest, with the focus");
        ui.row(|ui| {
            ui.choice("Show", &SHOW, |_| 0);
        });
        ui.row(|ui| {
            ui.choice("Show", &SHOW, |_| 2).shows(State::Focus);
        });
        ui.section_title("Choice: small, over the whole width");
        ui.row(|ui| {
            ui.small_choice("Show", &SHOW[..3], |_| 1);
        });
        ui.row(|ui| {
            ui.wide_choice("Show", &SHOW[..3], |_| 1);
        })
        .width(kvardi::Lp(300.0));
        ui.section_title("Box that is chosen or not, signs of writers");
        ui.row(|ui| {
            for on in [false, true] {
                ui.check_box(on, "Delete this one", "kit.check", None);
            }
            ui.part_box("Some are chosen", "kit.check", None);
            for (name, colour) in [("Claude", T::A2), ("gemini", T::A3), ("an agent", T::A4)] {
                ui.initial(name, colour);
            }
        })
        .centre()
        .gap(kvardi::Lp(size::S4));
        ui.section_title("Switch: off, on");
        ui.row(|ui| {
            ui.toggle("Off", "kit.switch", |_| false);
            ui.toggle("On", "kit.switch", |_| true);
        })
        .gap(kvardi::Lp(size::S4));
        ui.section_title("Drop-down and number, at rest");
        ui.row(|ui| {
            ui.drop_down(
                "Theme",
                &[("dark", "Dark"), ("light", "Light")],
                |_| "dark".to_owned(),
                "kit.again",
                None,
            );
            let bounds = mynd::Bounds {
                min: Some(1.0),
                max: Some(32.0),
                whole: true,
            };
            ui.number_field("Tab size", |_| 4.0, bounds, "columns", "kit.again", None);
        })
        .gap(kvardi::Lp(size::S4));
        ui.section_title("Box of a row: empty, marked");
        ui.row(|ui| {
            for number in [None, Some(1), Some(12)] {
                ui.mark_box(number, "kit.mark", None);
            }
        })
        .gap(kvardi::Lp(size::S4));
        ui.section_title("Buttons with a key: flat, default, primary");
        ui.row(|ui| {
            ui.command_button("kit.delete")
                .words("Delete")
                .flat()
                .key_hint("Shift Del");
            ui.command_button("kit.again")
                .words("Keep again")
                .key_hint("Enter");
            ui.command_button("kit.paste")
                .words("Paste into gateway.rs")
                .primary()
                .key_hint("\u{21b5}");
        })
        .gap(kvardi::Lp(size::S2));
        ui.section_title("The same: hover, focus, disabled");
        ui.row(|ui| {
            for state in [State::Hover, State::Focus] {
                ui.command_button("kit.delete")
                    .words("Delete")
                    .key_hint("Shift Del")
                    .shows(state);
            }
            ui.command_button("kit.paste")
                .words("Paste")
                .primary()
                .key_hint("\u{21b5}")
                .disabled();
        })
        .gap(kvardi::Lp(size::S2));
        ui.section_title("A long name in a narrow row");
        ui.row(|ui| {
            ui.command_button("kit.paste")
                .words("Paste into a_name_far_too_long_for_its_row.rs")
                .primary()
                .cut()
                .key_hint("\u{21b5}");
        })
        .width(kvardi::Lp(220.0));
        states(ui);
    })
    .width(kvardi::Lp(440.0))
    .gap(kvardi::Lp(size::S2));
}

/// What a list of things that run is made of, and what asks the user.
fn states(ui: &mut Ui) {
    ui.section_title("Dots: runs, done, needs you, waits, failed, off. Discs");
    ui.row(|ui| {
        for dot in [
            Dot::Runs,
            Dot::Done,
            Dot::NeedsYou,
            Dot::Waits,
            Dot::Failed,
            Dot::Off,
        ] {
            ui.dot(move |_| dot);
        }
        for (sign, number) in [
            ("C", 1),
            ("X", 1),
            ("A", 1),
            ("O", 1),
            ("K", 1),
            ("C", 2),
            ("X", 12),
        ] {
            let mark = crate::agents::mark(sign, number);
            ui.disc(&mark, crate::agents::identity(sign, number));
        }
        ui.big_disc("C", T::A1);
        ui.icon_button(mynd::Icon("bot"), "Agents, 3 need you", "kit.again")
            .width(kvardi::Lp(size::NARROW_BUTTON))
            .height(kvardi::Lp(size::NARROW_BUTTON))
            .badge("3");
        ui.command_button("kit.delete").words("End it").danger();
    })
    .gap(kvardi::Lp(size::S3))
    .centre();
    ui.group_line(|_| "Group of rows".to_owned(), |_| "Show".to_owned())
        .width(Size::Fill(1.0));
    ui.section_title("Notes: without a tone, and with one");
    for (icon, tone, words) in [
        (
            "info",
            None,
            "What is so with the thing that the pane shows.",
        ),
        (
            "triangle-alert",
            Some(Tone::Warn),
            "What is wrong, and what the user can do.",
        ),
    ] {
        ui.note(
            icon,
            tone,
            move |_| words.to_owned(),
            |ui| {
                ui.command_button("kit.again").words("Do it");
            },
        )
        .width(Size::Fill(1.0));
    }
    ui.section_title("How far something is");
    ui.progress(18, 30);
    ui.section_title("A question, and what a program said");
    ui.ask_box(|ui| {
        ui.label("May this be done?").style(Style::LabelStrong);
        ui.row(|ui| {
            ui.command_button("kit.paste").words("Allow once").primary();
            ui.command_button("kit.delete").words("Deny");
        })
        .gap(kvardi::Lp(size::S2))
        .flow();
    })
    .gap(kvardi::Lp(size::S2))
    .width(Size::Fill(1.0));
    ui.code_box(|_| vec!["error: login expired".to_owned()])
        .width(Size::Fill(1.0));
}

/// The page of the kit, as wide and as high as its window.
pub(super) fn page(ui: &mut Ui) {
    ui.row(|ui| {
        left(ui);
        right(ui);
        controls(ui);
    })
    .pad(mynd::Pad::xy(size::S6, size::S6))
    .gap(kvardi::Lp(size::S6))
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0))
    .fill(T::Editor);
}
