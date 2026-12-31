//! The Extensions view against the hub (`extensions/*`): what the hub says of each extension becomes a language of
//! the view, a yes of the user goes to the hub, and the questions of a project follow the states that the hub gives.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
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

/// The setting with the extensions that are turned off.
const OFF: &str = "packs.off";

pub(crate) type Why = (villa::Kind, String);

/// What the shelf's rows say beside their typed parts: for each id, whether its update asks for more, and the bytes
/// that came.
pub(crate) type Said = BTreeMap<String, (Option<bool>, Option<u64>)>;

/// What the hub answered.
#[derive(Clone, Debug, PartialEq)]
pub enum ExtMsg {
    Shelf(Result<(Shelf, Said), Why>),
    Missing(std::path::PathBuf, Result<Missing, Why>),
    /// `extensions/inspect`: the card that a yes is asked with.
    Card(Result<Value, Why>),
    /// `extensions/page` of this id.
    Page(String, Result<Value, Why>),
    /// The setting of what is turned off in the project at this root; none: the hub has no such setting.
    Off(std::path::PathBuf, Option<Vec<String>>),
    /// The setting was written, or why not.
    OffSet(Result<Value, Why>),
}

/// `extensions/shelf`'s answer in OF.
fn shelf_of(mut of: Value) -> Result<(Shelf, Said), Why> {
    let mut said = Said::new();
    let rows = of.get_mut("rows").and_then(Value::as_array_mut);
    for row in rows.into_iter().flatten().filter_map(Value::as_object_mut) {
        let asks = row.remove("asks_more").and_then(|v| v.as_bool());
        let got = row.remove("got").and_then(|v| v.as_u64());
        if let Some(id) = row.get("id").and_then(Value::as_str) {
            said.insert(id.to_owned(), (asks, got));
        }
    }
    let shelf: Shelf = serde_json::from_value(of).map_err(|e| {
        let e = villa::Error::internal(e.to_string());
        (e.kind(), e.message().to_owned())
    })?;
    Ok((shelf, said))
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
                let wrap = $wrap;
                link.tell(Msg::Extensions(Box::new(wrap(got))));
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
        "wait" => "waits for its turn",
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
    let about = if row.newer {
        "A newer one comes with the download. Yours stays.".to_owned()
    } else if row.needs_compiler {
        "Not for this computer yet.".to_owned()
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
        version: held.or_else(|| row.listed.clone()).unwrap_or_default(),
        not_here: row.needs_compiler,
        about,
        address: row.address.clone().unwrap_or_default(),
        signed: row.ours,
        stands,
        size: row.size,
        doing: row
            .step
            .as_deref()
            .map(|s| step_words(s).to_owned())
            .unwrap_or_default(),
        reason: row.reason.clone().unwrap_or_default(),
        ..Language::default()
    }
}

/// For each line of the question: the language and its servers.
pub(super) type Offers = Vec<(String, Vec<String>)>;

/// The question of a project that lacks languages, and for each of its lines the language and its servers. None when
/// nothing is left to ask: REFUSED names the ones that the user said not to ask about.
pub(super) fn first_question(
    missing: &Missing,
    refused: &BTreeSet<String>,
) -> Option<(Offer, Offers)> {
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

fn kilobytes(bytes: u64) -> u32 {
    u32::try_from(bytes / 1000).unwrap_or(u32::MAX)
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
            done: kilobytes(l.got.filter(|_| l.stands == Stands::Working).unwrap_or(0)),
            of: match l.got {
                Some(_) if l.stands == Stands::Working => kilobytes(l.size),
                _ => 0,
            },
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

impl App {
    /// Read what there is and what is installed.
    pub(crate) fn read_shelf(&mut self) {
        ask!(self, Value, "extensions/shelf", json!({}), |got: Result<
            Value,
            Why,
        >| {
            ExtMsg::Shelf(got.and_then(shelf_of))
        });
        self.read_off();
    }

    /// Read what is turned off in each project that a window shows.
    pub(crate) fn read_off(&mut self) {
        // only a page says it
        if self.extensions.pages.is_empty() {
            return;
        }
        let roots: Vec<PathBuf> = self.open_projects.roots().map(Path::to_path_buf).collect();
        for root in roots {
            let params = json!({ "key": OFF, "project": root.to_string_lossy() });
            ask!(self, Value, "settings/get", params, |got: Result<
                Value,
                Why,
            >| {
                ExtMsg::Off(
                    root,
                    got.ok().map(|v| {
                        let names = v
                            .get("value")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten();
                        names
                            .filter_map(|n| n.as_str().map(str::to_owned))
                            .collect()
                    }),
                )
            });
        }
    }

    /// Turn ID off in the project of window OS, or on again.
    pub(super) fn turn_off_here(&mut self, os: u64, id: &str) -> villa::Result<()> {
        let root = self.root_at(os).map(Path::to_path_buf);
        let root = root.ok_or_else(|| villa::Error::refused("No project is open."))?;
        let project = root.to_string_lossy().into_owned();
        let mut off = self.extensions.off.get(&root).cloned().unwrap_or_default();
        match off.iter().position(|o| o == id) {
            Some(at) => {
                off.remove(at);
            }
            None => off.push(id.to_owned()),
        }
        let params =
            json!({"key": OFF, "value": off, "level": "project-local", "project": project});
        ask!(self, Value, "settings/set", params, ExtMsg::OffSet);
        Ok(())
    }

    /// The card of ID's newer version, or of what ADDRESS gives.
    pub(super) fn inspect(&mut self, params: Value) -> villa::Result<()> {
        self.hub_runs()?;
        ask!(self, Value, "extensions/inspect", params, ExtMsg::Card);
        Ok(())
    }

    /// Read the page of ID: its card and versions.
    pub(super) fn read_page(&mut self, id: String) {
        let params = json!({ "id": id });
        ask!(self, Value, "extensions/page", params, move |got| {
            ExtMsg::Page(id, got)
        });
    }

    fn hub_runs(&self) -> villa::Result<()> {
        match self.link {
            Some(_) => Ok(()),
            None => Err(villa::Error::refused("The hub is not running.")),
        }
    }

    /// Read what each project that a window shows lacks: once for each project.
    pub(crate) fn ask_missing(&mut self) {
        let roots: Vec<_> = self
            .open_projects
            .roots()
            .filter(|root| !self.extensions.asked_of.contains(*root))
            .map(std::path::Path::to_path_buf)
            .collect();
        for root in roots {
            let params = json!({ "project": path_text::encode(&root) });
            self.extensions.asked_of.insert(root.clone());
            ask!(self, Missing, "extensions/missing", params, move |got| {
                ExtMsg::Missing(root, got)
            });
        }
    }

    /// A change that the user asked for: the answer is the states as they are now.
    pub(super) fn shelf_call(&mut self, method: &'static str, params: Value) -> villa::Result<()> {
        self.hub_runs()?;
        ask!(self, Value, method, params, |got: Result<Value, Why>| {
            ExtMsg::Shelf(got.and_then(shelf_of))
        });
        Ok(())
    }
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
            listed: None,
            size: 2_900_000,
            needs_compiler: false,
            reason: (state == ShelfState::Failed).then(|| "no answer".to_owned()),
            address: None,
            asks_more: None,
            got: None,
            newer: false,
        }
    }

    /// Catches: a language of the list that the user cannot find, or one with no version while it is not installed.
    #[test]
    fn each_extension_of_the_list_is_found_with_its_version() {
        use super::super::rows::{Tab, list};
        let listed = |id: &str, state| {
            let mut r = row(id, state, None);
            r.listed = Some("1.0".to_owned());
            language(&r)
        };
        let all = [
            listed("made-up-here", ShelfState::Installed),
            listed("made-up-one", ShelfState::Absent),
            listed("made-up-two", ShelfState::Absent),
        ];
        let none = BTreeSet::new();
        let found = |tab, query: &str| -> Vec<(String, String, String)> {
            list(&all, tab, query, "", &none)
                .into_iter()
                .filter(|r| r.kind == "language")
                .map(|r| (r.key, r.version, r.button))
                .collect()
        };
        let of = |id: &str, button: &str| (id.to_owned(), "1.0".to_owned(), button.to_owned());
        assert_eq!(found(Tab::Installed, "made"), [of("made-up-here", "")]);
        assert_eq!(
            found(Tab::Available, "made"),
            [of("made-up-one", "Install"), of("made-up-two", "Install")]
        );
        assert_eq!(found(Tab::Available, "two"), [of("made-up-two", "Install")]);
        let mut r = row("made-up-far", ShelfState::Absent, None);
        r.needs_compiler = true;
        let far = language(&r);
        assert_eq!(far.about, "Not for this computer yet.");
        assert_eq!(list(&[far], Tab::Available, "", "", &none)[1].button, "");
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
