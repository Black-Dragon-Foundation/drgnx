//! The Extensions view against the hub (`extensions/*`): what the hub says of each extension becomes a language of
//! the view, a yes of the user goes to the hub, and the questions of a project follow the states that the hub gives.

use std::collections::BTreeSet;
use std::time::Duration;

use runstav::methods::shelf::{Missing, Shelf, ShelfRow, ShelfState};
use runstav::path_text;
use serde_json::{Value, json};

use super::Language;
use super::rows::Stands;
use super::sheet::{Offer, Offered};
use crate::frame::App;
use crate::link::Msg;

/// A call answers at once: the work goes on in the hub and the bus says how far it is.
const DEADLINE: Duration = Duration::from_secs(60);

pub(crate) type Why = (villa::Kind, String);

/// What the hub answered.
#[derive(Clone, Debug, PartialEq)]
pub enum ExtMsg {
    Shelf(Result<Shelf, Why>),
    Missing(Result<Missing, Why>),
}

/// Ask the hub METHOD with PARAMS for a TY, told back as WRAP says.
macro_rules! ask {
    ($app:expr, $ty:ty, $method:expr, $params:expr, $wrap:expr) => {
        if let Some(link) = $app.link.as_ref() {
            let call = link.hub().call::<_, $ty>($method, &$params, DEADLINE);
            let link = link.clone();
            let pool = link.pool().clone();
            pool.spawn("app:extensions", async move {
                let got = call.await.map_err(|e| (e.kind(), e.message().to_owned()));
                link.tell(Msg::Extensions(Box::new($wrap(got))));
            })
            .detach("a call about the extensions ends with the hub's answer");
        }
    };
}

/// A download's size in words.
pub(super) fn size_words(bytes: u64) -> String {
    match bytes {
        0 => String::new(),
        b if b < 1_000_000 => format!("{} KB", b.div_ceil(1000)),
        b => format!("{}.{} MB", b / 1_000_000, (b % 1_000_000) / 100_000),
    }
}

fn step_words(step: &str) -> &'static str {
    match step {
        "fetch" => "downloading",
        "check" => "checking",
        "build" => "building",
        "server" => "getting the server",
        _ => "working",
    }
}

/// The language of the view that ROW says.
pub(super) fn language(row: &ShelfRow) -> Language {
    let stands = match row.state {
        ShelfState::Absent => Stands::Available,
        ShelfState::Installed if row.update.is_some() => Stands::Update,
        ShelfState::Installed => Stands::Installed,
        ShelfState::Working => Stands::Working,
        ShelfState::Failed => Stands::Failed,
        ShelfState::Withdrawn => Stands::Withdrawn,
    };
    let size = size_words(row.size);
    let about = if row.needs_compiler {
        format!("Needs a C compiler to install. {size}")
    } else if stands == Stands::Available && !size.is_empty() {
        format!("A download of {size}.")
    } else {
        String::new()
    };
    let held = row.version.clone();
    Language {
        id: row.id.clone(),
        name: row.name.clone(),
        next: held
            .is_some()
            .then(|| row.update.clone())
            .flatten()
            .unwrap_or_default(),
        version: held.or_else(|| row.update.clone()).unwrap_or_default(),
        about,
        address: row.address.clone().unwrap_or_default(),
        signed: row.ours,
        stands,
        on_here: stands != Stands::Available,
        doing: row
            .step
            .as_deref()
            .map(|s| step_words(s).to_owned())
            .unwrap_or_default(),
        reason: row.reason.clone().unwrap_or_default(),
        ..Language::default()
    }
}

/// The question of a project that lacks languages, and for each of its lines the language and its servers. None when
/// nothing is left to ask: REFUSED names the ones that the user said not to ask about.
pub(super) fn first_question(
    missing: &Missing,
    refused: &BTreeSet<String>,
) -> Option<(Offer, Vec<(String, Vec<String>)>)> {
    let asked: Vec<_> = missing
        .languages
        .iter()
        .filter(|l| !refused.contains(&l.id))
        .collect();
    if asked.is_empty() {
        return None;
    }
    let lines = asked
        .iter()
        .map(|l| Offered {
            name: l.name.clone(),
            state: format!("{} files here", l.files),
            size: size_words(l.size),
            server: l
                .servers
                .iter()
                .map(|s| s.name.clone())
                .collect::<Vec<_>>()
                .join(", "),
            server_size: size_words(l.servers.iter().map(|s| s.size).sum()),
            bytes: l.size,
            server_bytes: l.servers.iter().map(|s| s.size).sum(),
            on: Some(true),
            server_on: (!l.servers.is_empty()).then_some(true),
            ..Offered::default()
        })
        .collect();
    let n = asked.len();
    let title = "Install the languages of this project?".to_owned();
    let lead = format!(
        "One answer for all {n}. A language gives colours, folding and the search for definitions. A language \
         server adds errors and completion."
    );
    let ids = asked
        .iter()
        .map(|l| {
            (
                l.id.clone(),
                l.servers.iter().map(|s| s.id.clone()).collect(),
            )
        })
        .collect();
    let mut offer = Offer {
        kind: "first",
        title,
        lead,
        lines,
        note: "From github.com, checked with the signature of drgnx. Nothing is downloaded before you press Install."
            .to_owned(),
        primary: String::new(),
        close: "Not now".to_owned(),
    };
    offer.primary = offer.total_words();
    Some((offer, ids))
}

/// What the status bar says while IDS are installed, as ALL says they stand. Empty when all of them are there.
pub(super) fn status_words(all: &[Language], ids: &[String]) -> String {
    let of: Vec<&Language> = all.iter().filter(|l| ids.contains(&l.id)).collect();
    let count = |s: Stands| of.iter().filter(|l| l.stands == s).count();
    let (working, failed) = (count(Stands::Working), count(Stands::Failed));
    if working > 0 {
        format!("Languages {} of {}", of.len() - working - failed, of.len())
    } else if failed == 1 {
        "1 language waits".to_owned()
    } else if failed > 0 {
        format!("{failed} languages wait")
    } else {
        String::new()
    }
}

/// The question while IDS are installed, as ALL says they stand: how each does, then what failed. None when all of
/// them are there.
pub(super) fn progress(all: &[Language], ids: &[String]) -> Option<Offer> {
    let of: Vec<&Language> = all.iter().filter(|l| ids.contains(&l.id)).collect();
    let working = of.iter().any(|l| l.stands == Stands::Working);
    let failed = of.iter().any(|l| l.stands == Stands::Failed);
    if !working && !failed {
        return None;
    }
    let lines = of
        .iter()
        .map(|l| Offered {
            name: l.name.clone(),
            state: match l.stands {
                Stands::Working => l.doing.clone(),
                Stands::Failed => l.reason.clone(),
                _ => "ready".to_owned(),
            },
            warn: l.stands == Stands::Failed,
            ..Offered::default()
        })
        .collect();
    Some(if working {
        Offer {
            kind: "progress",
            title: "Getting the languages".to_owned(),
            lead: "You can go on with your work.".to_owned(),
            lines,
            note: "Each file gets its colours when its language is ready.".to_owned(),
            primary: String::new(),
            close: "Stop".to_owned(),
        }
    } else {
        Offer {
            kind: "offline",
            title: "Some languages are not installed".to_owned(),
            lead: "drgnx does not try again by itself. Nothing is half installed.".to_owned(),
            lines,
            note: String::new(),
            primary: "Try again".to_owned(),
            close: "Close".to_owned(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, state: ShelfState, update: Option<&str>) -> ShelfRow {
        ShelfRow {
            id: id.to_owned(),
            name: id.to_owned(),
            ours: true,
            state,
            step: (state == ShelfState::Working).then(|| "build".to_owned()),
            version: (state == ShelfState::Installed).then(|| "1.0".to_owned()),
            update: update.map(str::to_owned),
            size: 2_900_000,
            needs_compiler: false,
            reason: (state == ShelfState::Failed).then(|| "no answer".to_owned()),
            address: None,
        }
    }

    /// Catches: a yes that shows no progress, or a failed download that closes the question as if all were there.
    #[test]
    fn the_question_follows_the_states_until_all_are_there() {
        let ids = ["a".to_owned(), "b".to_owned()];
        let of = |a, b| [language(&row("a", a, None)), language(&row("b", b, None))];
        let q = progress(&of(ShelfState::Working, ShelfState::Installed), &ids);
        assert_eq!(q.as_ref().map(|q| q.kind), Some("progress"));
        let states: Vec<_> = q
            .into_iter()
            .flat_map(|q| q.lines)
            .map(|l| l.state)
            .collect();
        assert_eq!(states, ["building", "ready"]);
        let q = progress(&of(ShelfState::Failed, ShelfState::Installed), &ids);
        assert_eq!(q.map(|q| q.kind), Some("offline"));
        let done = of(ShelfState::Installed, ShelfState::Installed);
        assert!(progress(&done, &ids).is_none());
        let now = of(ShelfState::Working, ShelfState::Installed);
        assert_eq!(status_words(&now, &ids), "Languages 1 of 2");
        let now = of(ShelfState::Failed, ShelfState::Installed);
        assert_eq!(status_words(&now, &ids), "1 language waits");
        assert_eq!(status_words(&done, &ids), "");
        let updated = language(&row("a", ShelfState::Installed, Some("2.0")));
        assert_eq!(
            (updated.stands, updated.version, updated.next),
            (Stands::Update, "1.0".to_owned(), "2.0".to_owned())
        );
        assert_eq!(size_words(2_900_000), "2.9 MB");
    }
}

impl App {
    /// Read what there is and what is installed.
    pub(crate) fn read_shelf(&mut self) {
        ask!(self, Shelf, "extensions/shelf", json!({}), ExtMsg::Shelf);
    }

    /// Read what the open project lacks: once for each project.
    pub(crate) fn ask_missing(&mut self) {
        let Some(root) = self.project.as_ref().map(|p| p.root().to_path_buf()) else {
            return;
        };
        if self.extensions.asked_of.as_ref() == Some(&root) {
            return;
        }
        let params = json!({ "project": path_text::encode(&root) });
        self.extensions.asked_of = Some(root);
        ask!(self, Missing, "extensions/missing", params, ExtMsg::Missing);
    }

    /// A change that the user asked for: the answer is the states as they are now.
    pub(super) fn shelf_call(&mut self, method: &'static str, params: Value) -> villa::Result<()> {
        if self.link.is_none() {
            return Err(villa::Error::refused("The hub is not running."));
        }
        ask!(self, Shelf, method, params, ExtMsg::Shelf);
        Ok(())
    }
}
