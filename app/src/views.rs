//! What the views of the left dock and the panes share (docs/develop/ui.md, "The views"): the head of a view with its chips,
//! its type-to-filter field and the hub-away note, and the rules that the Explorer, the Search view and the index controls
//! read the same way. A view owns its rows; this module owns what is the same in each: the words, the count, the match.
//!
//! [`Head`] is a view's head as one model. Its writer is the view's owner (`Explorer::sync` for the Explorer); a document
//! reads it through [`Head`]'s presentation. It holds no truth of its own: the title is the project's, the away text is
//! [`away_text`] of the hub link's state, and the count is the owner's.

use tafl::Obj;

tafl::model! {
    /// The head of a view: the card's title row and the notes under it.
    pub struct Head {
        /// The view's name, or the project's.
        pub title: String,
        /// The first listing is still on its way.
        pub listing: bool,
        /// Why the hub is away (see [`away_text`]), or nothing when it is not.
        pub away: String,
        /// The "Changed" chip is on.
        pub changed_on: bool,
        /// The filter field shows (the user started it, or it holds text).
        pub filtering: bool,
        /// The text typed in the filter field.
        pub filter: String,
        /// How many rows match, of how many there are.
        pub found: u32,
        pub of: u32,
    }
}

/// The note that says the hub is away, from the link's typed state; empty when the hub answers or is still being dialled
/// for the first time. A failure names its typed reason.
pub fn away_text(state: &erindi::State) -> String {
    match state {
        erindi::State::Backoff { why, .. } | erindi::State::GaveUp { why } => {
            format!("Hub not connected: {why}.")
        }
        erindi::State::Mismatch { ours, theirs, .. } => {
            format!("The hub is another build (hub {theirs}, editor {ours}): restart it.")
        }
        erindi::State::Closed { .. } => "The link to the hub is closed.".to_owned(),
        erindi::State::Connecting { .. }
        | erindi::State::Handshake { .. }
        | erindi::State::Ready { .. } => String::new(),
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
    /// The title row (name, chips, "Listing…", the buttons), the filter field and the hub-away note.
    fn present(ui: &mut mynd::Ui, h: Obj<Self>) {
        use mot::Token as T;
        ui.column(move |ui| {
            ui.pane_head(move |ui| {
                ui.text(move |r| h.get(r).title).style(mynd::Style::Strong);
                ui.when(
                    move |r| h.get(r).changed_on,
                    move |ui| {
                        ui.label("Changed")
                            .fill(T::AccentTint)
                            .colour(T::Accent)
                            .ring_current()
                            .round(T::RChip);
                    },
                );
                ui.when(
                    move |r| !h.get(r).away.is_empty(),
                    move |ui| {
                        ui.label("Hub away")
                            .fill(T::WarnTint)
                            .colour(T::Warn)
                            .ring_current()
                            .round(T::RChip);
                    },
                );
                ui.spacer();
                ui.when(
                    move |r| h.get(r).listing,
                    move |ui| {
                        ui.label("Listing\u{2026}").style(mynd::Style::Subtle);
                    },
                );
                ui.icon_button(mynd::Icon("file-plus"), "New file", "file.new");
                ui.icon_button(mynd::Icon("filter"), "Filter", "explorer.filter");
                ui.icon_button(mynd::Icon("list"), "Collapse all", "explorer.collapse-all");
                ui.icon_button(
                    mynd::Icon("ellipsis"),
                    "Changed files only",
                    "explorer.toggle-changed",
                );
            });
            ui.when(
                move |r| h.get(r).filtering,
                move |ui| {
                    ui.row(move |ui| {
                        ui.icon(|_| mynd::Icon("filter")).colour(T::Subtle);
                        ui.text(move |r| h.get(r).filter);
                        ui.spacer();
                        ui.text(move |r| {
                            let h = h.get(r);
                            count_line(h.found, h.of)
                        })
                        .style(mynd::Style::Subtle);
                    })
                    .fill(T::Raised)
                    .round(T::RBtn);
                },
            );
            ui.when(
                move |r| !h.get(r).away.is_empty(),
                move |ui| {
                    ui.row(move |ui| {
                        ui.icon(|_| mynd::Icon("unplug")).colour(T::Warn);
                        ui.text(move |r| h.get(r).away);
                    })
                    .fill(T::WarnTint)
                    .ring_current()
                    .round(T::RBtn);
                },
            );
        });
    }
}

/// The icons the head draws (Lucide, the look's set): `tests::the_icons_of_the_head_are_in_the_look_set` holds each to it.
pub const ICONS: [&str; 5] = ["file-plus", "filter", "list", "ellipsis", "unplug"];

#[cfg(test)]
mod tests;
