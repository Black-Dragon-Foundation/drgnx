//! What the views of the left dock and the panes share (docs/develop/ui.md, "The views"): the head of a view with its chips,
//! its type-to-filter field and the hub-away note, and the rules that the Explorer, the Search view and the index controls
//! read the same way. A view owns its rows; this module owns what is the same in each: the words, the count, the match.
//!
//! [`Head`] is a view's head as one model. Its writer is the view's owner (`Explorer::sync` for the Explorer); a document
//! reads it through [`Head`]'s presentation. It holds no truth of its own: the title is the view's name, the away text is
//! [`away_text`] of the hub link's state, and the count is the owner's.

use kvardi::Lp;
use tafl::{Obj, State};

/// The three lines of the Explorer's filter, on its button and in its field.
const FILTER: mynd::Icon = mynd::Icon("list-filter");

/// The head of a view: HEAD's title row, then its filter field (QUERY is the field's text, and the list of the group
/// `explorer` is the one it drives) and the hub-away note.
pub fn head(ui: &mut mynd::Ui, h: Obj<Head>, query: State<String>) {
    use mot::Token as T;
    use mynd::Pad;
    use mynd::kit::{Tone, size};
    ui.show(h);
    ui.when(
        move |r| h.get(r).filtering,
        move |ui| {
            ui.column(move |ui| {
                ui.field_box(move |ui| {
                    ui.icon(|_| FILTER)
                        .width(Lp(size::CHEVRON))
                        .colour(T::Subtle);
                    ui.input(query)
                        .label("Filter")
                        .group("explorer")
                        .plain()
                        .width(mynd::Size::Fill(1.0));
                    ui.text(move |r| {
                        let h = h.get(r);
                        count_line(h.found, h.of)
                    })
                    .style(mynd::Style::Small)
                    .colour(T::Subtle);
                });
            })
            .pad(Pad::xy(size::S2, 0.0));
        },
    );
    ui.when(
        move |r| !h.get(r).away.is_empty(),
        move |ui| {
            ui.column(move |ui| {
                ui.notice("unplug", Tone::Warn, move |r| h.get(r).away);
            })
            .pad(Pad::xy(size::TREE_PAD, size::S1));
        },
    );
}

/// What the Explorer has in place of its rows when the folder of the project does not open: GONE, and HEAD's words.
pub(crate) fn no_folder(ui: &mut mynd::Ui, gone: &str, head: Obj<Head>) {
    ui.empty_state(
        "folder",
        gone,
        move |r| head.get(r).gone_words,
        |ui| {
            ui.command_button("file.open-folder")
                .words("Open folder\u{2026}");
        },
    );
}

tafl::model! {
    /// The head of a view: the card's title row and the notes under it.
    pub struct Head {
        /// The view's name. The project's is in the title row of the window.
        pub title: String,
        /// The first listing is still on its way.
        pub listing: bool,
        /// Why the hub is away (see [`away_text`]), or nothing when it is not.
        pub away: String,
        /// The "Changed" chip is on.
        pub changed_on: bool,
        /// The filter field shows (the user started it, or it holds text).
        pub filtering: bool,
        /// How many rows match, of how many there are.
        pub found: u32,
        pub of: u32,
        /// Why a narrowed list has no row (empty: it has rows, or nothing narrows it).
        pub none: String,
        /// The folder of the project does not open: a title (empty: it is there) and what comes then.
        pub gone: String,
        pub gone_words: String,
    }
}

/// Whether NAME matches the query QUERY: the query is in the name in one piece, without regard to case. An empty query
/// matches every name.
pub fn matches(query: &str, name: &str) -> bool {
    query.is_empty() || name.to_lowercase().contains(&query.to_lowercase())
}

/// `5 of 9,412`: how many rows match, of how many there are, with a comma between thousands.
pub fn count_line(found: u32, of: u32) -> String {
    format!("{} of {}", thousands(found), thousands(of))
}

fn thousands(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl mynd::Present for Head {
    /// The title row: name, chips, "Listing…" and the buttons. In too little room the name is cut, then the chips: a button
    /// stays whole. The field and the note under it are [`head`]'s.
    fn present(ui: &mut mynd::Ui, h: Obj<Self>) {
        use mynd::kit::Tone;
        ui.view_head(move |ui| {
            ui.view_title(move |r| h.get(r).title);
            ui.when(
                move |r| h.get(r).changed_on,
                move |ui| {
                    ui.chip(None, None, "Changed").cut();
                },
            );
            ui.when(
                move |r| !h.get(r).away.is_empty(),
                move |ui| {
                    ui.chip(Some(Tone::Warn), Some("unplug"), "Hub away").cut();
                },
            );
            ui.spacer();
            ui.when(
                move |r| h.get(r).listing,
                move |ui| {
                    ui.label("Listing\u{2026}")
                        .style(mynd::Style::Small)
                        .drop_order(1);
                },
            );
            // a new file and the filter need the listing, which needs the hub and the folder
            let lists = move |r: &tafl::Rd| {
                let h = h.get(r);
                h.away.is_empty() && h.gone.is_empty()
            };
            ui.when(lists, move |ui| {
                ui.icon_button(mynd::Icon("file-plus"), "New file", "file.new")
                    .drop_order(2);
            });
            ui.when(lists, move |ui| {
                ui.icon_button(FILTER, "Filter", "explorer.filter")
                    .drop_order(3);
            });
            ui.when(
                move |r| h.get(r).gone.is_empty(),
                move |ui| {
                    ui.icon_button(mynd::Icon("ellipsis"), "More", "menu.open")
                        .tag("explorer-more");
                },
            );
        });
    }
}

/// The icons the head draws (Lucide, the look's set): `tests::the_icons_of_the_head_are_in_the_look_set` holds each to it.
pub const ICONS: [&str; 4] = ["file-plus", "list-filter", "ellipsis", "unplug"];

#[cfg(test)]
mod tests;
