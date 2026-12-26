//! The `kit` scenes: each part of the kit in each of its states, with its name.

use mot::Token as T;
use mynd::kit::{State, Tone, size};
use mynd::{Size, Style, Ui};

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
                ui.tree_chevron(|_| 1);
                icon(ui, "folder");
                ui.label(name).cut();
                ui.spacer();
                ui.label("M").colour(T::Warn);
            });
            state(&mut row, s);
        }
        ui.tree_row(|ui| {
            ui.tree_indent(|_| 1);
            ui.tree_chevron(|_| 0);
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
        // selected without focus, the two ways it can be told from hover: A the tint alone, B the tint and a neutral ring
        ui.section_title("Selected without focus: A tint, B tint and ring");
        for (name, state_of, ringed) in [
            ("hover", State::Hover, false),
            ("A: tint", State::SelectedQuiet, false),
            ("B: tint and ring", State::SelectedQuiet, true),
            ("selected", State::Selected, false),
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
            if ringed {
                row.ring(T::BorderStrong);
            }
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

/// The page of the kit, as wide and as high as its window.
pub(super) fn page(ui: &mut Ui) {
    ui.row(|ui| {
        left(ui);
        right(ui);
    })
    .pad(mynd::Pad::xy(size::S6, size::S6))
    .gap(kvardi::Lp(size::S6))
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0))
    .fill(T::Editor);
}
