//! What a rule of a project keeps, which part of a command it covers, and the rule that a question proposes
//! (docs/develop/coordination.md, "Rules of a project"). A rule is not a text pattern: it has fixed words and holes
//! with a type. It stores what it covers as it was at the user's yes, and a command must fit both that and the table of
//! today.

use serde::{Deserialize, Serialize};

use super::asks::part_asks;
use super::path::Place;
use super::read::Part;
use super::table::{self, Call, Entry, Kind, Looked};

/// One form of a command of the table: its fixed words, and the flags and kinds of holes it had at the user's yes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Form {
    pub words: Vec<String>,
    pub flags: Vec<String>,
    pub after: Vec<String>,
    pub values: Vec<Kind>,
}

/// What a rule covers. A form that this version does not know does not parse, and so is no rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Rule {
    /// Only these words.
    Exact { words: Vec<String> },
    /// These words, with any file of the project at AT.
    File { words: Vec<String>, at: usize },
    /// A kind of command of the table.
    Plain { forms: Vec<Form> },
    /// Changes of the file AT, or with FOLDER of all in it (AT empty: the whole project). It covers no command.
    Files { at: String, folder: bool },
}

/// Why a part of a command can have no rule of a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoRule {
    /// It is on the list that always asks.
    AlwaysAsks,
    /// A flag or a word that is not plain.
    Flag,
    /// A path that leaves the checkout, or names a private file.
    Path,
    /// Git in a folder that the user did not trust.
    Untrusted,
    /// A file that says what it does cannot be followed.
    Behind,
    /// A program that takes subcommands, with no subcommand: a rule for it would allow what always asks.
    Wide,
}

/// A part of a command that may have a rule.
#[derive(Clone)]
pub struct Judged {
    pub words: Vec<String>,
    /// It reads only the text of the part before it: it needs no rule.
    pub free: bool,
    /// Words that git must know as commits: they name no file.
    pub commits: Vec<String>,
    call: Option<Call>,
}

impl Judged {
    /// Whether the table says that this program runs code of the project. A git command of the table does not count: what
    /// it runs, its repository's settings name.
    pub fn runs_code(&self) -> bool {
        self.call
            .as_ref()
            .is_some_and(|call| call.entry.runs && !call.entry.git)
    }
}

/// PART checked at PLACE; GIT_OK when the user trusted the folder.
pub fn judge(
    b: &saman::Blocking,
    place: &Place,
    part: &Part,
    git_ok: bool,
) -> Result<Judged, NoRule> {
    let words = part.texts();
    if part_asks(&words) {
        return Err(NoRule::AlwaysAsks);
    }
    if let [one] = words.as_slice()
        && table::WITH_SUBCOMMANDS.contains(&one.as_str())
    {
        return Err(NoRule::Wide);
    }
    let glob = |word: &str| part.words.iter().any(|w| w.glob && w.text == word);
    let call = match table::look(&words) {
        Looked::Is(call) => Some(call),
        Looked::Unknown => None,
        // the one exception: `npm test -- WORDS`, for the same words only
        Looked::Bad if words.get(..3).is_some_and(|w| w == ["npm", "test", "--"]) => None,
        Looked::Bad => return Err(NoRule::Flag),
    };
    let mut commits = Vec::new();
    let mut free = false;
    if let Some(call) = &call {
        if call.entry.git && !git_ok {
            return Err(NoRule::Untrusted);
        }
        let adds = call.entry.words == ["git", "add"];
        for (kind, value) in &call.values {
            let path = match kind {
                Kind::Path | Kind::Commit => value.as_str(),
                Kind::PytestPath => value.split("::").next().unwrap_or(value),
                Kind::GoPath => value.strip_suffix("/...").unwrap_or(value),
                _ => continue,
            };
            if !place.word(b, path, glob(value)) {
                return Err(NoRule::Path);
            }
            if adds
                && place
                    .name(b, path)
                    .is_some_and(|p| eitri::fs::is_dir(b, &p) && place.holds_private(b, &p))
            {
                return Err(NoRule::Path);
            }
            if *kind == Kind::Commit && !place.there(b, value) {
                commits.push(value.clone());
            }
        }
        free = part.after_pipe
            && matches!(part.program(), "head" | "tail" | "wc" | "grep" | "cat")
            && call.values.iter().all(|(kind, _)| *kind != Kind::Path);
    } else {
        for (at, word) in words.iter().enumerate() {
            let value = match word.split_once('=') {
                Some((_, value)) if word.starts_with('-') => value,
                _ if word.starts_with('-') => continue,
                _ => word,
            };
            let names = value.contains('/') || value.starts_with('.') || place.there(b, value);
            if names && (at > 0 || value.contains('/')) && !place.word(b, value, glob(word)) {
                return Err(NoRule::Path);
            }
        }
    }
    Ok(Judged {
        words,
        free,
        commits,
        call,
    })
}

/// Programs that run files or targets: a word of one of them is never a hole.
const RUNNERS: [&str; 22] = [
    "sh", "bash", "zsh", "dash", "fish", "ksh", "nu", "pwsh", "node", "perl", "ruby", "deno",
    "make", "just", "task", "rake", "npm", "pnpm", "yarn", "bun", "mise", "cargo",
];

/// The fewest commands that differ in one word before that word can be a hole.
const HOLE_AFTER: usize = 3;

fn form(entry: &Entry, words: &[String]) -> Form {
    let mut flags: Vec<String> = entry.flags.iter().map(|(f, _)| (*f).to_owned()).collect();
    flags.extend(entry.count.then(|| "-N".to_owned()));
    let after = entry.after.as_ref();
    let mut values: Vec<Kind> = entry.positional.to_vec();
    values.extend(entry.flags.iter().filter_map(|(_, kind)| *kind));
    if let Some(after) = after {
        values.extend(after.positional);
        values.extend(after.flags.iter().filter_map(|(_, kind)| *kind));
    }
    let mut kinds: Vec<Kind> = Vec::new();
    for kind in values {
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    Form {
        words: words.to_vec(),
        flags,
        after: after
            .map(|a| a.flags.iter().map(|(f, _)| (*f).to_owned()).collect())
            .unwrap_or_default(),
        values: kinds,
    }
}

impl Rule {
    /// Whether this rule covers PART.
    pub fn covers(&self, b: &saman::Blocking, place: &Place, part: &Judged) -> bool {
        match self {
            Rule::Exact { words } => *words == part.words,
            Rule::File { words, at } => {
                words.len() == part.words.len()
                    && words
                        .iter()
                        .zip(&part.words)
                        .enumerate()
                        .all(|(i, (rule, word))| i == *at || rule == word)
                    && part
                        .words
                        .get(*at)
                        .is_some_and(|word| place.file_of_project(b, word))
            }
            Rule::Plain { forms } => part.call.as_ref().is_some_and(|call| {
                forms.iter().any(|form| {
                    form.words == call.words
                        && call.flags.iter().all(|f| form.flags.contains(f))
                        && call.after.iter().all(|f| form.after.contains(f))
                        && call.values.iter().all(|(k, _)| form.values.contains(k))
                })
            }),
            Rule::Files { .. } => false,
        }
    }

    /// Whether this rule covers a change of PATHS. A move (MOVES) names both of its ends; a change that names no path
    /// is never covered, and neither is a file that starts programs.
    pub fn covers_change(
        &self,
        b: &saman::Blocking,
        place: &Place,
        paths: &[String],
        moves: bool,
    ) -> bool {
        let Rule::Files { at, folder } = self else {
            return false;
        };
        !paths.is_empty()
            && !(moves && paths.len() < 2)
            && paths.iter().all(|path| {
                place.changed(b, path).is_some_and(|rel| {
                    if *folder {
                        at.is_empty() || rel.starts_with(at)
                    } else {
                        rel == std::path::Path::new(at)
                    }
                })
            })
    }

    /// What the rule covers, one sentence a line: what can change beyond the words of its title. The card shows the title
    /// and these, so they say all that [`Rule::covers`] lets through.
    pub fn says(&self) -> Vec<String> {
        match self {
            Rule::Exact { words } => vec![format!("Only these words: {}.", words.join(" "))],
            Rule::File { .. } => vec!["The file can be any file of the project.".into()],
            Rule::Plain { forms } => plain_says(forms),
            Rule::Files { at, folder } => vec![match (at.as_str(), folder) {
                ("", _) => "Changes of all files of the project.".into(),
                (at, true) => format!("Changes of all files in {at}/ and below."),
                (at, false) => format!("Changes of the file {at}."),
            }],
        }
    }

    /// What the user has to know of a command that this rule covers: git runs programs of the repository, and some
    /// commands can show private text.
    pub fn warns(&self) -> Vec<&'static str> {
        let starts: Vec<Vec<&str>> = match self {
            Rule::Exact { words } | Rule::File { words, .. } => {
                vec![words.iter().map(String::as_str).collect()]
            }
            Rule::Plain { forms } => forms
                .iter()
                .map(|f| f.words.iter().map(String::as_str).collect())
                .collect(),
            Rule::Files { .. } => Vec::new(),
        };
        let mut warns = Vec::new();
        if starts.iter().any(|w| w.first() == Some(&"git")) {
            warns.push("It reads, and runs programs that this repository's git settings name.");
        }
        if starts.iter().any(|w| {
            w.first() == Some(&"git")
                && w.get(1)
                    .is_some_and(|c| matches!(*c, "diff" | "log" | "show"))
        }) {
            warns.push("It can also show text of private files that are in git's history.");
        }
        // on Linux a chat reads the folder through a view that keeps private files back; elsewhere nothing does yet
        if !cfg!(target_os = "linux") && starts.iter().any(|w| w.first() == Some(&"rg")) {
            warns.push("It can also show text of private files that git does not ignore.");
        }
        warns
    }

    /// The words of the command that the rule is for; none for a rule of files.
    pub fn words(&self) -> Option<&[String]> {
        match self {
            Rule::Exact { words } | Rule::File { words, .. } => Some(words),
            Rule::Plain { forms } => forms.first().map(|f| f.words.as_slice()),
            Rule::Files { .. } => None,
        }
    }

    /// The rule as the list shows it: its fixed words, and in words what can change.
    pub fn shape(&self) -> (Vec<String>, Vec<&'static str>) {
        match self {
            Rule::Exact { .. } => (vec![self.title()], Vec::new()),
            Rule::File { .. } => (vec![self.title()], vec!["any file of the project"]),
            Rule::Plain { forms } => match forms.as_slice() {
                [one] => (vec![one.words.join(" ")], can_change(one)),
                _ => (
                    forms
                        .iter()
                        .enumerate()
                        .map(|(i, f)| match i {
                            0 => f.words.join(" "),
                            _ => f.words.get(1..).unwrap_or_default().join(" "),
                        })
                        .collect(),
                    vec!["only read"],
                ),
            },
            Rule::Files { at, folder } => match (at.as_str(), folder) {
                ("", _) => (vec!["all files".into()], Vec::new()),
                (at, true) => (vec![format!("{at}/")], vec!["all files in it"]),
                (at, false) => (vec![at.to_owned()], Vec::new()),
            },
        }
    }

    /// The rule in one sentence, with what can change.
    pub fn named(&self) -> String {
        let holes = match self {
            Rule::Plain { .. } => self.shape().1,
            Rule::Exact { .. } | Rule::File { .. } | Rule::Files { .. } => Vec::new(),
        };
        let mut named = self.title();
        for hole in holes {
            named.push_str(", ");
            named.push_str(hole);
        }
        named
    }

    /// The rule in one line.
    pub fn title(&self) -> String {
        match self {
            Rule::Exact { words } => words.join(" "),
            Rule::File { words, at } => {
                let mut words = words.clone();
                if let Some(word) = words.get_mut(*at) {
                    *word = "<a file of the project>".into();
                }
                words.join(" ")
            }
            Rule::Plain { forms } => match forms.as_slice() {
                [one] => one.words.join(" "),
                _ => "read git".into(),
            },
            Rule::Files { at, folder } => match (at.as_str(), folder) {
                ("", _) => "change files of the project".into(),
                (at, true) => format!("change files in {at}/"),
                (at, false) => format!("change {at}"),
            },
        }
    }

    /// The rule that a question about PART proposes. ALLOWED are the commands that the user allowed before and DENIED
    /// the ones denied in the last days, each as its words; a proposal never covers one of DENIED.
    pub fn propose(
        b: &saman::Blocking,
        place: &Place,
        part: &Judged,
        allowed: &[Vec<String>],
        denied: &[Vec<String>],
    ) -> Rule {
        let exact = Rule::Exact {
            words: part.words.clone(),
        };
        let wider = match &part.call {
            Some(call) if call.entry.git && !call.entry.runs => Some(Rule::Plain {
                forms: table::TABLE
                    .iter()
                    .filter(|e| e.git && !e.runs)
                    .map(|e| {
                        let words: Vec<String> = e.words.iter().map(|w| (*w).to_owned()).collect();
                        form(e, &words)
                    })
                    .collect(),
            }),
            Some(call) => Some(Rule::Plain {
                forms: vec![form(call.entry, &call.words)],
            }),
            None => file_hole(b, place, &part.words, allowed),
        };
        let denied_inside = |rule: &Rule| {
            denied.iter().any(|words| {
                let call = match table::look(words) {
                    Looked::Is(call) => Some(call),
                    _ => None,
                };
                rule.covers(
                    b,
                    place,
                    &Judged {
                        words: words.clone(),
                        free: false,
                        commits: Vec::new(),
                        call,
                    },
                )
            })
        };
        wider.filter(|rule| !denied_inside(rule)).unwrap_or(exact)
    }
}

/// [`Rule::says`] of the forms of a kind of command.
fn plain_says(forms: &[Form]) -> Vec<String> {
    let names: Vec<String> = forms.iter().map(|f| f.words.join(" ")).collect();
    // the one form is the title of the rule: the card shows it
    let mut lines = match names.as_slice() {
        [_] => Vec::new(),
        _ => vec![format!(
            "One of these, and its words stay: {}.",
            names.join(", ")
        )],
    };
    let (mut values, mut flags, mut after) = (Vec::new(), Vec::new(), Vec::new());
    for form in forms {
        for words in can_change(form) {
            if !values.contains(&words) {
                values.push(words);
            }
        }
        for flag in &form.flags {
            if !flags.contains(&flag.as_str()) {
                flags.push(flag.as_str());
            }
        }
        for flag in &form.after {
            if !after.contains(&flag.as_str()) {
                after.push(flag.as_str());
            }
        }
    }
    lines.push(match values.is_empty() {
        true => "No other words can change.".into(),
        false => format!("Can change: {}.", values.join(", ")),
    });
    let mut flag_words = Vec::new();
    if !flags.is_empty() {
        flag_words.push(format!("Flags: {}", flags.join(" ")));
    }
    if !after.is_empty() {
        flag_words.push(format!("behind --: {}", after.join(" ")));
    }
    if !flag_words.is_empty() {
        lines.push(format!("{}.", flag_words.join("; ")));
    }
    lines
}

/// What can change in FORM, in plain words: the name of a package is "any package". A kind of the form that no flag and
/// no word of the table explains is named by itself, so nothing that makes the rule wider is left out.
fn can_change(form: &Form) -> Vec<&'static str> {
    let entry = table::TABLE.iter().find(|e| {
        form.words.len() >= e.words.len() && e.words.iter().zip(&form.words).all(|(a, b)| a == b)
    });
    let mut out = Vec::new();
    let mut told: Vec<Kind> = Vec::new();
    let mut say = |words: &'static str, kind: Kind| {
        if !out.contains(&words) {
            out.push(words);
        }
        told.push(kind);
    };
    if let Some(entry) = entry {
        let tests = entry.words == ["cargo", "test"];
        let after = entry.after.as_ref();
        // the flags that name a package come first, then the words
        let flags = entry
            .flags
            .iter()
            .filter(|(flag, _)| form.flags.iter().any(|f| f == flag));
        let behind = after
            .into_iter()
            .flat_map(|a| a.flags)
            .filter(|(flag, _)| form.after.iter().any(|f| f == flag));
        if flags.clone().any(|(flag, _)| *flag == "-p") {
            say("any package", Kind::Name);
        }
        for kind in entry
            .positional
            .iter()
            .chain(after.and_then(|a| a.positional.as_ref()))
        {
            say(if tests { "any test" } else { any_of(*kind) }, *kind);
        }
        for (flag, kind) in flags.chain(behind) {
            let Some(kind) = kind else {
                continue;
            };
            say(
                match *flag {
                    "-p" => "any package",
                    "--test" | "--skip" => "any test",
                    "--features" => "any feature",
                    _ => any_of(*kind),
                },
                *kind,
            );
        }
    }
    for kind in &form.values {
        if !told.contains(kind) && !out.contains(&any_of(*kind)) {
            out.push(any_of(*kind));
        }
    }
    out
}

/// A value of KIND, any one of them.
fn any_of(kind: Kind) -> &'static str {
    match kind {
        Kind::Number => "any number",
        Kind::Name => "any name",
        Kind::Lint => "any lint",
        Kind::Range => "any line range",
        Kind::Lines => "any range of lines",
        Kind::Text => "any text",
        Kind::Commit => "any commit or file of the project",
        Kind::Path => "any file or folder of the project",
        Kind::GoPath => "any package path of the project",
        Kind::PytestPath => "any test file of the project, also with ::name",
        Kind::FileType => "f or d",
    }
}

/// The rule with a hole for a file, when ALLOWED and WORDS differ in one word that is a file of the project each time.
/// Never the program, and never for a program that runs files.
fn file_hole(
    b: &saman::Blocking,
    place: &Place,
    words: &[String],
    allowed: &[Vec<String>],
) -> Option<Rule> {
    let program = words.first()?.as_str();
    let in_table = table::TABLE
        .iter()
        .any(|e| e.words.first() == Some(&program));
    if in_table
        || program.contains('/')
        || program.starts_with("python")
        || RUNNERS.contains(&program)
    {
        return None;
    }
    (1..words.len()).find_map(|at| {
        let mut seen = vec![words[at].as_str()];
        for other in allowed {
            let same = other.len() == words.len()
                && other
                    .iter()
                    .zip(words)
                    .enumerate()
                    .all(|(i, (a, w))| i == at || a == w);
            if same && !seen.contains(&other[at].as_str()) {
                seen.push(&other[at]);
            }
        }
        (seen.len() >= HOLE_AFTER && seen.iter().all(|w| place.file_of_project(b, w))).then(|| {
            Rule::File {
                words: words.to_vec(),
                at,
            }
        })
    })
}
