//! The rows of the Extensions view, made from what is known of each language: the list of a tab (pictures 4, 5 and
//! 6 of the design "Languages and agents come from extensions").

/// Where a language stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Stands {
    #[default]
    Available,
    Installed,
    /// A newer version is in the list.
    Update,
    /// The newer version wants more than this one: nothing of it runs before the user allows it.
    AsksMore,
    /// The hub fetches, checks or builds it.
    Working,
    /// The last operation failed.
    Failed,
    /// Installed, and its parser is not built.
    Unbuilt,
    /// The list withdrew the installed version.
    Withdrawn,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Language {
    pub id: String,
    pub name: String,
    /// The file endings that it opens, without the dot; an announced one has none.
    pub endings: Vec<String>,
    /// The version here, or the list's for one that is not installed.
    pub version: String,
    /// The newer version, for an update.
    pub next: String,
    pub about: String,
    /// The repository that this extension comes from (`…/drgnx-ext-NAME` for one of drgnx's).
    pub address: String,
    /// drgnx checked and signed this file.
    pub signed: bool,
    pub stands: Stands,
    /// The hub said that the newer version asks for more (`Some(true)`) or nothing more; none: it did not say. Only
    /// `Some(false)` lets an update run with no card: the signature of the list is not the user's yes to a new program
    /// or a new download address.
    pub asks: Option<bool>,
    /// The bytes of `size` that are on the disk while it is fetched.
    pub got: Option<u64>,
    pub size: u64,
    /// The files of the open project that are in this language.
    pub files: u32,
    /// What the hub does with it now, in words; empty: nothing.
    pub doing: String,
    /// Why it failed or was withdrawn; empty: it did not.
    pub reason: String,
    /// It cannot be installed on this computer: there is no parser for it.
    pub not_here: bool,
    /// It is installed without its parser: an install brings it.
    pub no_parser: bool,
    /// The list only announces it: an extension of another person, not installed and not checked. A press of
    /// "Add" fetches its card.
    pub announced: bool,
    /// What an announced one says that it gives.
    pub gives: String,
    /// It brings an agent program and no language.
    pub agent: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Tab {
    #[default]
    Installed,
    Updates,
    Available,
}

impl Tab {
    pub(crate) fn holds(self, l: &Language) -> bool {
        match self {
            Tab::Installed => l.stands != Stands::Available,
            Tab::Updates => matches!(l.stands, Stands::Update | Stands::AsksMore),
            Tab::Available => l.stands == Stands::Available,
        }
    }
}

tafl::model! {
    #[derive(Default)]
    pub struct ExtensionRow {
        pub id: u64,
        /// `section`, `language` or `none`.
        pub kind: String,
        /// The section's or the language's id.
        pub key: String,
        pub name: String,
        /// Two letters in place of a picture.
        pub mark: String,
        pub version: String,
        pub about: String,
        pub signed: bool,
        /// `asks for more`, or empty.
        pub chip: String,
        /// The words of the row's button; empty: none.
        pub button: String,
        pub open: bool,
        pub picked: bool,
    }
}

tafl::model! {
    /// A line of the picked one's page.
    #[derive(Default)]
    pub struct ExtensionLine {
        /// `head` (a box's title) or `line`.
        pub kind: String,
        pub name: String,
        pub words: String,
        /// `on`, `off` or empty.
        pub state: String,
    }
}

pub(crate) fn mark_of(name: &str) -> String {
    let mut chars = name.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    let second = name
        .chars()
        .skip(1)
        .find(|c| !"aeiou ".contains(*c))
        .into_iter();
    first.chain(second).collect()
}

/// The row under "the list is gone": the button that gets it, and why it did not come, at the same place.
pub(super) fn get_row(getting: bool, error: &str) -> ExtensionRow {
    let button = if getting {
        "Getting\u{2026}"
    } else {
        "Get the list"
    };
    ExtensionRow {
        id: id_of("get", ""),
        kind: "get".to_owned(),
        about: error.to_owned(),
        button: button.to_owned(),
        ..ExtensionRow::default()
    }
}

/// QUERY is in the name or the id, or it is one of the file endings, with its dot or without.
fn matches(l: &Language, query: &str) -> bool {
    let end = query.strip_prefix('.').unwrap_or(query);
    query.is_empty()
        || l.name.to_lowercase().contains(query)
        || l.id.contains(query)
        || l.endings.iter().any(|e| e.eq_ignore_ascii_case(end))
}

/// A row's id: the same for the same section or language in each plan.
fn id_of(kind: &str, key: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    (kind, key).hash(&mut h);
    h.finish()
}

/// What an extension with parts of KINDS (the kinds of `card::parts`) gives, as one sentence; empty: nothing to say.
/// A language server is not named: drgnx does not install one yet.
pub(crate) fn gives(kinds: &[String]) -> String {
    let has = |kind: &str| kinds.iter().any(|k| k == kind);
    let mut what = Vec::new();
    if has("colours") {
        what.extend(["colours", "folding"]);
    }
    if has("definitions") {
        what.push("the search for definitions");
    }
    if has("formatter") {
        what.push("formatting");
    }
    if has("debugger") {
        what.push("debugging");
    }
    let said = super::live::listed(&what);
    let mut chars = said.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn language_row(l: &Language, picked: &str) -> ExtensionRow {
    let version = if l.next.is_empty() {
        l.version.clone()
    } else {
        format!("{} \u{2192} {}", l.version, l.next)
    };
    let button = match l.stands {
        _ if l.announced => "Add\u{2026}",
        Stands::Available | Stands::Failed if l.not_here => "",
        Stands::Available => "Install",
        Stands::Update if l.asks == Some(false) => "Update",
        Stands::Update => "Review\u{2026}",
        Stands::AsksMore => "Review\u{2026}",
        Stands::Installed if l.no_parser && !l.not_here && l.signed => "Install",
        Stands::Installed | Stands::Withdrawn => "",
        Stands::Working => "Stop",
        Stands::Failed => "Try again",
        Stands::Unbuilt => "Build",
    };
    ExtensionRow {
        id: id_of("language", &l.id),
        kind: "language".to_owned(),
        key: l.id.clone(),
        name: l.name.clone(),
        mark: mark_of(&l.name),
        version,
        // a row is narrow: the short word, and the page says it in full
        // an announced one shows where it comes from: its words are its author's, and stand on its page
        about: if l.announced {
            l.address.trim_start_matches("https://").to_owned()
        } else {
            l.about.replace("the search for definitions", "definitions")
        },
        signed: l.signed,
        chip: match l.stands {
            Stands::AsksMore => "asks for more".to_owned(),
            // one word beside the name: the second line has the sentence
            Stands::Working if l.doing == super::live::step_words("build") => "building".to_owned(),
            Stands::Working => l.doing.clone(),
            Stands::Failed => "failed".to_owned(),
            Stands::Unbuilt => "not built".to_owned(),
            Stands::Withdrawn => "withdrawn".to_owned(),
            Stands::Available | Stands::Installed | Stands::Update => String::new(),
        },
        button: button.to_owned(),
        open: false,
        picked: l.id == picked,
    }
}

/// The user has something to decide about L.
fn needs_you(l: &Language) -> bool {
    matches!(
        l.stands,
        Stands::AsksMore | Stands::Failed | Stands::Unbuilt | Stands::Withdrawn
    )
}

/// Which languages a section takes.
type Takes = fn(&Language) -> bool;

/// The list of TAB: the sections with their languages, those whose name has QUERY.
pub(crate) fn list(
    all: &[Language],
    tab: Tab,
    query: &str,
    picked: &str,
    folded: &std::collections::BTreeSet<String>,
) -> Vec<ExtensionRow> {
    let query = query.trim().to_lowercase();
    let shown: Vec<&Language> = all
        .iter()
        .filter(|l| tab.holds(l) && matches(l, &query))
        .collect();
    let sections: Vec<(&str, Takes)> = match tab {
        Tab::Installed => vec![
            ("Needs you", needs_you),
            ("Agents", |l| !needs_you(l) && l.agent),
            ("Languages", |l| !needs_you(l) && !l.agent),
        ],
        Tab::Updates => vec![
            ("Needs you", |l| l.stands == Stands::AsksMore),
            ("Ready", |l| l.stands == Stands::Update),
        ],
        Tab::Available => vec![
            ("For this project", |l| l.files > 0),
            ("Agents", |l| l.files == 0 && !l.announced && l.agent),
            ("Languages", |l| l.files == 0 && !l.announced && !l.agent),
            // under ours
            ("Not checked by drgnx", |l| l.announced),
        ],
    };
    let mut out = Vec::new();
    for (title, takes) in sections {
        let inside: Vec<&&Language> = shown.iter().filter(|l| takes(l)).collect();
        if inside.is_empty() {
            continue;
        }
        let open = !folded.contains(title);
        out.push(ExtensionRow {
            id: id_of("section", title),
            kind: "section".to_owned(),
            key: title.to_owned(),
            name: title.to_owned(),
            version: inside.len().to_string(),
            open,
            ..ExtensionRow::default()
        });
        if open {
            out.extend(inside.into_iter().map(|l| language_row(l, picked)));
        }
    }
    if out.is_empty() {
        let words = if !query.is_empty() {
            "No language has these letters."
        } else {
            match tab {
                Tab::Installed => "No language is installed.",
                Tab::Updates => "All are up to date.",
                Tab::Available => "Every language of the list is installed.",
            }
        };
        out.push(ExtensionRow {
            id: id_of("none", ""),
            kind: "none".to_owned(),
            name: words.to_owned(),
            ..ExtensionRow::default()
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn language(id: &str, stands: Stands, files: u32) -> Language {
        Language {
            id: id.to_owned(),
            name: id.to_owned(),
            version: "1.0".to_owned(),
            stands,
            files,
            ..Language::default()
        }
    }

    fn keys(rows: &[ExtensionRow]) -> Vec<&str> {
        rows.iter().map(|r| r.key.as_str()).collect()
    }

    /// Catches: an update that asks for more shown among the ready ones, or a language in two tabs that exclude
    /// each other.
    #[test]
    fn each_tab_has_its_sections() {
        let all = [
            language("rust", Stands::Installed, 3),
            language("k8s", Stands::AsksMore, 0),
            language("python", Stands::Update, 0),
            language("zig", Stands::Available, 0),
            language("java", Stands::Available, 2),
        ];
        let none = BTreeSet::new();
        let got = list(&all, Tab::Installed, "", "", &none);
        assert_eq!(
            keys(&got),
            ["Needs you", "k8s", "Languages", "rust", "python"]
        );
        let got = list(&all, Tab::Updates, "", "", &none);
        assert_eq!(keys(&got), ["Needs you", "k8s", "Ready", "python"]);
        let got = list(&all, Tab::Available, "", "", &none);
        assert_eq!(keys(&got), ["For this project", "java", "Languages", "zig"]);
        let got = list(&all, Tab::Available, " ZI ", "", &none);
        assert_eq!(keys(&got), ["Languages", "zig"]);
        let folded = BTreeSet::from(["Languages".to_owned()]);
        let got = list(&all, Tab::Installed, "", "", &folded);
        assert_eq!(keys(&got), ["Needs you", "k8s", "Languages"]);
    }

    /// Catches: an extension that the user knows only by a file's ending, and cannot find by it.
    #[test]
    fn a_file_ending_finds_its_extension() {
        let all = [
            Language {
                endings: vec!["scm".to_owned()],
                ..language("query", Stands::Available, 0)
            },
            language("zig", Stands::Available, 0),
        ];
        let none = BTreeSet::new();
        for typed in [".scm", "scm", ".SCM"] {
            let got = list(&all, Tab::Available, typed, "", &none);
            assert_eq!(keys(&got), ["Languages", "query"], "{typed}");
        }
    }

    /// Catches: the list that ships names no ending for a language that the user knows only by it.
    #[test]
    fn the_shipped_list_is_found_by_a_file_ending() {
        let at = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../etc/extensions-list");
        saman::entry(|b| {
            let keys_of_ours = skald::signature::RELEASE_KEYS;
            let seen = skald::list::Seen::default();
            let taken = skald::store::open_list(b, &at, keys_of_ours, seen).unwrap();
            let all: Vec<Language> = taken
                .list
                .rows
                .iter()
                .map(|r| Language {
                    id: r.id.clone(),
                    name: r.name.clone(),
                    endings: r.endings.clone(),
                    ..Language::default()
                })
                .collect();
            let got = list(&all, Tab::Available, ".scm", "", &BTreeSet::new());
            assert_eq!(keys(&got), ["Languages", "query"]);
        })
        .unwrap();
    }

    /// Catches: an announced extension among ours, with a button that installs it, or with no address.
    #[test]
    fn an_announced_one_stands_under_ours_with_its_address() {
        let their = Language {
            address: "https://example.org/their".to_owned(),
            announced: true,
            ..language("their", Stands::Available, 0)
        };
        let all = [their, language("zig", Stands::Available, 0)];
        let none = BTreeSet::new();
        let got = list(&all, Tab::Available, "", "", &none);
        assert_eq!(
            keys(&got),
            ["Languages", "zig", "Not checked by drgnx", "their"]
        );
        let row = &got[3];
        assert_eq!(
            (row.button.as_str(), row.about.as_str(), row.signed),
            ("Add\u{2026}", "example.org/their", false)
        );
        let got = list(&all, Tab::Available, "thei", "", &none);
        assert_eq!(keys(&got), ["Not checked by drgnx", "their"]);
        let got = list(&all, Tab::Installed, "", "", &none);
        assert_eq!(got[0].kind, "none");
    }

    /// Catches: a row for each language more than once, or ids that two rows share in a long list.
    #[test]
    fn a_long_list_has_one_row_for_each_language() {
        let all: Vec<Language> = (0..5000)
            .map(|n| language(&format!("l{n}"), Stands::Available, n % 2))
            .collect();
        let got = list(&all, Tab::Available, "", "", &BTreeSet::new());
        assert_eq!(got.len(), 5002);
        let ids: BTreeSet<u64> = got.iter().map(|r| r.id).collect();
        assert_eq!(ids.len(), got.len());
    }
}
