//! The language packs as the editor sees them (docs/develop/packs.md, "The editor"). The lock on the disk says which
//! grammars there are, and the hub's bus says when a pack changed: the grammars are read again then. The strip over a
//! text asks to install the pack of the file's language; its truth is the hub's row of the pack and the project's
//! setting `packs.do-not-ask`, and the editor keeps only the last answer of the hub.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::methods::packs::{PackList, PackRow, PackState};
use runstav::methods::settings::{Got, SetDone};
use serde_json::{Value, json};
use skra::DocId;
use smidja::TabId;
use straumr::Delivery;
use tidindi::{Level, Notice};

use crate::frame::{App, Changed};
use crate::link::{Link, Msg};
use crate::models::chrome::Strip;

/// The setting with the packs that are not asked about.
const REFUSED: &str = "packs.do-not-ask";
/// How long a read, or a write of the setting, may take.
const DEADLINE: Duration = Duration::from_secs(10);
/// How long an install may take: the hub fetches the source and builds it.
const INSTALL: Duration = Duration::from_secs(600);

/// What the editor knows of the packs for the question of the strip.
#[derive(Default)]
pub(crate) struct Offers {
    /// The hub's rows, by pack name; none while the hub did not answer. The hub is their one writer.
    pub(crate) rows: Option<BTreeMap<String, PackRow>>,
    /// The packs that the setting says not to ask about, by the root of the project (empty: no project).
    pub(crate) refused: BTreeMap<PathBuf, BTreeSet<String>>,
    /// The packs that the user said no to for a file outside the open project: for this session only.
    here: BTreeSet<String>,
    /// The packs that the user closed the question of with "Not now": asked again at the next start of the editor.
    later: BTreeSet<String>,
    /// The number of the last read of the rows and of the setting: the answer to an older one is dropped.
    reads: u64,
}

/// What the strip says of an install that failed for REASON, the hub's words: what is missing and what to do, for the
/// usual causes. The hub's words are in the log.
fn why_words(reason: &str) -> &'static str {
    let has = |any: &[&str]| any.iter().any(|w| reason.contains(w));
    if has(&["no C compiler"]) {
        "It needs a C compiler, and this computer has none."
    } else if has(&[
        "Could not resolve host",
        "unable to access",
        "Failed to connect",
        "Connection refused",
        "Connection timed out",
        "Could not read from remote repository",
    ]) {
        "drgnx could not download it. Check the network."
    } else if has(&["tree hash is", "not the tree that you said yes to"]) {
        "The download is not what drgnx expected, so it was not used."
    } else if has(&["drgnx stopped before it ended"]) {
        "drgnx stopped before the install ended."
    } else {
        "The log of drgnx has the reason."
    }
}

/// What the strip says of ROW, the hub's row of the pack of a file's language, whose name the user reads as TITLE;
/// REFUSED: the user said not to ask; LARGE: the file is too large for colours. None: the strip says nothing of it.
pub(crate) fn strip_of(row: &PackRow, title: &str, refused: bool, large: bool) -> Option<Strip> {
    if !row.shipped || row.version.is_some() {
        return None;
    }
    let (ask, rest) = match row.state {
        PackState::Working if row.step.as_deref() != Some("release") => ("pack-working", ""),
        PackState::Absent if !refused && !large => ("pack", ""),
        PackState::Failed if !refused && !large => {
            let reason = row.reason.as_deref().unwrap_or("");
            ("pack-failed", why_words(reason))
        }
        _ => return None,
    };
    Some(Strip {
        ask: ask.to_owned(),
        name: title.to_owned(),
        rest: rest.to_owned(),
        ..Strip::default()
    })
}

/// The task that follows the bus store `packs`: each change, and each resync, says to read the grammars and the rows
/// again ([`Msg::Packs`]). Dropping it ends it.
pub fn follow(link: &Link) -> saman::Task<()> {
    let link = link.clone();
    let pool = link.pool().clone();
    pool.spawn("app:packs-follow", async move {
        let mut changes = link.hub().follow(&["packs"]);
        while let Some(d) = changes.recv().await {
            match d {
                Delivery::Change(_) | Delivery::Resync(_) => link.tell(Msg::Packs),
            }
        }
    })
}

impl App {
    /// Ask the hub for the rows of the packs and for the setting of the open project: they come back as
    /// [`Msg::PackRows`] and [`Msg::Refused`]. With no hub that answers there is no row, so no question.
    pub(crate) fn read_packs(&mut self) {
        // the same events say that a project's own values may have changed
        self.read_project_values();
        let Some(link) = self.link.as_ref().filter(|l| l.hub().state().is_ready()) else {
            // a made scene has no link: its rows stay
            if self.link.is_some() {
                self.offers.rows = None;
            }
            return;
        };
        self.offers.reads += 1;
        let number = self.offers.reads;
        let rows = link
            .hub()
            .call::<_, PackList>("packs/list", &json!({}), DEADLINE);
        let mut roots: Vec<PathBuf> = self.open_projects.roots().map(Path::to_path_buf).collect();
        if roots.is_empty() {
            roots.push(PathBuf::new());
        }
        let refused: Vec<_> = roots
            .into_iter()
            .map(|root| {
                let mut params = json!({ "key": REFUSED });
                if !root.as_os_str().is_empty() {
                    params["project"] = json!(root.to_string_lossy());
                }
                let got = link.hub().call::<_, Got>("settings/get", &params, DEADLINE);
                (root, got)
            })
            .collect();
        let link = link.clone();
        let pool = link.pool().clone();
        pool.spawn("app:packs-read", async move {
            match rows.await {
                Ok(list) => link.tell(Msg::PackRows(number, Box::new(list.packs))),
                Err(e) => tracing::warn!("the packs were not read: {e}"),
            }
            for (root, got) in refused {
                match got.await {
                    Ok(got) => link.tell(Msg::Refused(number, root, Box::new(got.value))),
                    Err(e) => tracing::warn!("{REFUSED} was not read: {e}"),
                }
            }
        })
        .detach("a read ends with the hub's answer");
        // once for each project: what it lacks of the signed list
        self.ask_missing();
    }

    /// The rows of the read NUMBER; whether they changed what the editor knows.
    pub(crate) fn rows_came(&mut self, number: u64, rows: &[PackRow]) -> bool {
        if number != self.offers.reads {
            return false;
        }
        let rows: BTreeMap<_, _> = rows.iter().map(|r| (r.name.clone(), r.clone())).collect();
        let changed = self.offers.rows.as_ref() != Some(&rows);
        if changed {
            for row in rows.values().filter(|r| r.state == PackState::Failed) {
                let why = row.reason.as_deref().unwrap_or("");
                tracing::warn!("the pack {} was not installed: {why}", row.name);
            }
        }
        self.offers.rows = Some(rows);
        changed
    }

    /// The value of the setting of the read NUMBER; whether it changed what the editor knows.
    pub(crate) fn refused_came(&mut self, number: u64, root: &Path, value: &Value) -> bool {
        if number != self.offers.reads {
            return false;
        }
        let names = value.as_array().into_iter().flatten();
        let refused: BTreeSet<String> = names
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        if self.refused_of(Some(root)) == refused {
            return false;
        }
        self.offers.refused.insert(root.to_path_buf(), refused);
        true
    }

    /// The packs that are not asked about in the project at ROOT; none: in no project.
    pub(crate) fn refused_of(&self, root: Option<&Path>) -> BTreeSet<String> {
        let root = root.unwrap_or_else(|| Path::new(""));
        self.offers.refused.get(root).cloned().unwrap_or_default()
    }

    /// The question about the pack of the language of the document DOC, the file PATH.
    pub(crate) fn pack_strip(&self, path: &Path, doc: DocId) -> Option<Strip> {
        let rows = self.offers.rows.as_ref()?;
        let docs = self.docs.docs();
        let of = |d: &skjal::Document| (d.language.0.clone(), d.buffer().len_bytes() as u64);
        let (language, size) = docs.text_doc(doc, of).ok()?;
        let manifest = self.languages().get(&language)?;
        if manifest.grammars.is_empty() {
            return None;
        }
        let limit = self.settings().get::<i64>("view.highlight-above");
        let limit = limit.map_or(0, |n| u64::try_from(n).unwrap_or(0));
        let project = self.open_projects.holding(path).map(|p| p.root());
        let refused = self.refused_of(project).contains(&language)
            || self.offers.later.contains(&language)
            || (!self.in_project(path) && self.offers.here.contains(&language));
        strip_of(rows.get(&language)?, &manifest.name, refused, size > limit)
    }

    fn in_project(&self, path: &Path) -> bool {
        self.open_projects.holding(path).is_some()
    }

    /// The command ID (`pack.install`, `pack.later`, `pack.refuse`) for the file of tab TAB, or of the text of window OS
    /// that the
    pub(crate) fn pack_command(
        &mut self,
        os: u64,
        id: &str,
        tab: Option<TabId>,
    ) -> villa::Result<Changed> {
        let tab = tab
            .or_else(|| self.focused_tab(os).map(|(t, _)| t))
            .or_else(|| self.current_tab(os));
        let of = tab.and_then(|t| Some((t, self.path_of_tab(t)?, self.doc_of_tab(t)?)));
        let (tab, path, doc) = of.ok_or_else(|| villa::Error::invalid("No file is open."))?;
        let docs = self.docs.docs();
        let language = docs.text_doc(doc, |d| d.language.0.clone())?;
        let manifest = self.languages().get(&language);
        if manifest.is_none_or(|m| m.grammars.is_empty()) {
            return Err(villa::Error::invalid(
                "drgnx has no language pack for this file.",
            ));
        }
        match id {
            "pack.install" => {
                self.offers.later.remove(&language);
                self.install_pack(&language)?;
            }
            "pack.later" => {
                self.offers.later.insert(language);
                self.sync_chrome();
            }
            _ => self.refuse_pack(&path, language)?,
        }
        // the button that was used may go with the answer
        self.keys_to(os, Some(tab));
        Ok(self.all_dirty())
    }

    fn ready_link(&self) -> villa::Result<Link> {
        let link = self.link.as_ref().filter(|l| l.hub().state().is_ready());
        link.cloned()
            .ok_or_else(|| villa::Error::refused("The hub is not running."))
    }

    fn install_pack(&mut self, name: &str) -> villa::Result<()> {
        let link = self.ready_link()?;
        // the states of the install come on the bus
        let call =
            link.hub()
                .call::<_, PackRow>("packs/install", &json!({ "name": name }), INSTALL);
        let notices = self.notices.clone();
        let name = name.to_owned();
        link.pool()
            .clone()
            .spawn("app:pack-install", async move {
                if let Err(e) = call.await {
                    notices.post(failed(&format!("{name} was not installed"), &e.to_string()));
                }
                link.tell(Msg::Packs);
            })
            .detach("an install ends with the hub's answer");
        Ok(())
    }

    fn refuse_pack(&mut self, path: &Path, name: String) -> villa::Result<()> {
        let Some(project) = self.open_projects.holding(path) else {
            self.offers.here.insert(name);
            self.sync_chrome();
            return Ok(());
        };
        let project = project.root().to_string_lossy().into_owned();
        self.save_refused(project, [name].into())
    }

    /// Do not ask about NAMES in the project at ROOT.
    pub(crate) fn refuse_languages(
        &mut self,
        root: Option<&Path>,
        names: BTreeSet<String>,
    ) -> villa::Result<()> {
        let root = root.ok_or_else(|| villa::Error::refused("No project is open."))?;
        self.save_refused(root.to_string_lossy().into_owned(), names)
    }

    fn save_refused(&mut self, project: String, mut names: BTreeSet<String>) -> villa::Result<()> {
        let link = self.ready_link()?;
        names.extend(self.refused_of(Some(Path::new(&project))));
        let params =
            json!({"key": REFUSED, "value": names, "level": "project-local", "project": project});
        let call = link
            .hub()
            .call::<_, SetDone>("settings/set", &params, DEADLINE);
        let notices = self.notices.clone();
        link.pool()
            .clone()
            .spawn("app:pack-refuse", async move {
                if let Err(e) = call.await {
                    notices.post(failed("Your answer was not saved", &e.to_string()));
                }
                // the bus does not tell a change of a project's own file
                link.tell(Msg::Packs);
            })
            .detach("a write ends with the hub's answer");
        Ok(())
    }
}

fn failed(title: &str, why: &str) -> Notice {
    Notice {
        source: "packs".into(),
        level: Level::Warning,
        title: title.to_owned(),
        text: why.to_owned(),
        ..Notice::default()
    }
}

macro_rules! pack_command {
    ($id:literal, $title:literal, $doc:literal) => {
        bod::command! {
            id: $id,
            title: $title,
            doc: $doc,
            args: bod::ArgSpec::NONE,
            exposure: bod::Exposure::Palette,
            handler: |_cx, _args| Ok(json!({ "pack": $id })),
        }
    };
}

pack_command!(
    "pack.install",
    "Install the language support of this file",
    "Install the language pack of the file that shows, so that it has colours. drgnx downloads the grammar from github.com and builds it. It works also after Not for this project."
);
pack_command!(
    "pack.later",
    "Not now for this language",
    "Close the question of the strip about the language pack of this file's language. It asks again at the next start of the editor."
);
pack_command!(
    "pack.refuse",
    "Do not ask for this language in this project",
    "The strip does not ask again to install the language pack of this file's language in this project. It is the setting packs.do-not-ask."
);

#[cfg(test)]
mod tests {
    use super::*;

    fn row(state: PackState) -> PackRow {
        PackRow {
            name: "markdown".into(),
            shipped: true,
            state,
            step: None,
            version: None,
            offer: None,
            reason: None,
        }
    }

    fn said(row: &PackRow, refused: bool, large: bool) -> String {
        strip_of(row, "Markdown", refused, large).map_or_else(String::new, |s| s.ask)
    }

    #[test]
    fn a_pack_that_is_not_installed_is_asked_about_unless_the_user_said_no() {
        assert_eq!(said(&row(PackState::Absent), false, false), "pack");
        assert_eq!(said(&row(PackState::Absent), true, false), "");
        assert_eq!(said(&row(PackState::Absent), false, true), "");
        assert_eq!(said(&row(PackState::Failed), false, false), "pack-failed");
        assert_eq!(said(&row(PackState::Working), true, false), "pack-working");
    }

    #[test]
    fn a_failure_says_what_is_missing_in_plain_words() {
        let said = |raw: &str| {
            let mut failed = row(PackState::Failed);
            failed.reason = Some(raw.into());
            strip_of(&failed, "Markdown", false, false).map_or_else(String::new, |s| s.rest)
        };
        let compiler =
            "markdown: no C compiler in /usr/bin or /bin: install one (failed to find tool)";
        assert_eq!(
            said(compiler),
            "It needs a C compiler, and this computer has none."
        );
        let network =
            "fatal: unable to access 'https://github.com/x/y/': Could not resolve host: github.com";
        assert_eq!(
            said(network),
            "drgnx could not download it. Check the network."
        );
        let hash = "the markdown tree hash is aa, the pack pins bb";
        assert_eq!(
            said(hash),
            "The download is not what drgnx expected, so it was not used."
        );
        assert_eq!(said("exit 1"), "The log of drgnx has the reason.");
    }

    #[test]
    fn an_installed_or_removed_or_foreign_pack_is_not_asked_about() {
        for state in [PackState::Installed, PackState::Removed, PackState::Asked] {
            assert_eq!(said(&row(state), false, false), "");
        }
        let mut foreign = row(PackState::Absent);
        foreign.shipped = false;
        assert_eq!(said(&foreign, false, false), "");
        let mut updating = row(PackState::Failed);
        updating.version = Some("1".into());
        assert_eq!(said(&updating, false, false), "");
        let mut removing = row(PackState::Working);
        removing.step = Some("release".into());
        assert_eq!(said(&removing, false, false), "");
    }
}
