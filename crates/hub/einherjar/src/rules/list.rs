//! The list of a project's rules in words (docs/develop/coordination.md, "Rules of a project"): what each runs too and
//! what still asks, as the reader that decides says it, and what the user can change it to.

use std::path::{Path, PathBuf};

use fylgja::rules::{NoRule, Reach, Rule};
use runstav::methods::agents::{ProjectRule, RuleChange, RuleKind, RuleList, RuleWide};

use super::{Bound, Kept, Listed, Reading, card, judge_command, proposed, standing};

/// The most rules of one answer.
const MOST: usize = 256;

/// The sentence of the row "It can" of a command that runs code.
const RUNS: &str = "Run code of the project, which agents can change. The sandbox holds it.";

/// The commands that are kinds of each program that takes subcommands.
const KINDS: [(&str, &[&str]); 4] = [
    ("git", &["git status", "git add ."]),
    (
        "cargo",
        &["cargo test", "cargo check", "cargo clippy", "cargo fmt"],
    ),
    ("go", &["go test ./..."]),
    ("npm", &["npm test"]),
];

/// The commands, each of which a rule of its own words alone would not stop: run, and still asks.
fn candidates(rule: &Rule) -> (Vec<String>, Vec<(String, String)>) {
    let Some(words) = rule.words() else {
        return (Vec::new(), Vec::new());
    };
    // a word with a space would be read as two
    if words.iter().any(|w| w.contains(char::is_whitespace)) {
        return (Vec::new(), Vec::new());
    }
    let line = words.join(" ");
    let same = |command: &str| (command.to_owned(), command.to_owned());
    let config = (
        format!("{line} --config x=1"),
        format!("{line} --config \u{2026}"),
    );
    match rule {
        Rule::Exact { .. } | Rule::File { .. } => {
            (Vec::new(), vec![same(&format!("{line} --force"))])
        }
        Rule::Plain { forms } => match forms.as_slice() {
            [form] => {
                let flag = |f: &str| form.flags.iter().any(|x| x == f);
                let mut also = Vec::new();
                if flag("--lib") {
                    also.push(format!("{line} --lib"));
                }
                if flag("-p") {
                    also.push(format!("{line} -p core"));
                }
                if words.first().is_some_and(|w| w == "cargo")
                    && words.get(1).is_some_and(|w| w == "test")
                {
                    also.push(format!("{line} parser"));
                }
                also.push(format!("{line} ./..."));
                also.extend(form.flags.iter().map(|f| format!("{line} {f}")));
                let other = match words.first().map(String::as_str) {
                    Some("cargo") => same("cargo run"),
                    _ => same("git push"),
                };
                (also, vec![config, other])
            }
            _ => (
                vec!["git diff".into(), "git log --oneline".into()],
                vec![same("git push"), same("git reset --hard")],
            ),
        },
        Rule::Files { .. } => (Vec::new(), Vec::new()),
    }
}

/// Commands that KEPT runs too and commands that still ask, at most two of each. None when the files behind it changed.
pub fn examples(
    b: &saman::Blocking,
    bound: &Bound,
    kept: &Kept,
    as_session: (bool, Reach),
    listed: &Listed,
) -> (Vec<String>, Vec<String>) {
    let (folder, changed) = standing(b, bound, &kept.stored);
    if !changed.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let at = Bound {
        folder,
        ..bound.clone()
    };
    let rules = std::slice::from_ref(kept);
    let runs = |command: &str| {
        judge_command(b, &at, command, as_session, listed, rules)
            .answered_by()
            .is_some()
    };
    let title = kept.stored.rule.title();
    let (also, still) = candidates(&kept.stored.rule);
    let also = also
        .into_iter()
        .filter(|command| *command != title && runs(command))
        .take(2)
        .collect();
    let still = still
        .into_iter()
        .filter(|(command, _)| !runs(command))
        .map(|(_, shown)| shown)
        .take(2)
        .collect();
    (also, still)
}

/// What a rule for the program alone would allow too, and the kinds of the program that can have a rule; none unless
/// READING is such a program.
pub fn too_wide(
    b: &saman::Blocking,
    bound: &Bound,
    reading: &Reading,
    as_session: (bool, Reach),
    listed: &Listed,
) -> Option<RuleWide> {
    let [part] = reading.parts.as_slice() else {
        return None;
    };
    let program = part
        .words
        .first()
        .filter(|_| part.why == Some(NoRule::Wide))?;
    let kinds = KINDS
        .iter()
        .find(|(name, _)| name == program)?
        .1
        .iter()
        .filter_map(|command| {
            let reading = judge_command(b, bound, command, as_session, listed, &[]);
            let rule = reading.parts.first()?.proposal.as_ref()?;
            let (chips, holes) = rule.shape();
            Some(RuleKind {
                chips,
                holes: holes.into_iter().map(str::to_owned).collect(),
                command: (*command).to_owned(),
            })
        })
        .collect();
    let why = match program.as_str() {
        "git" => "It would also allow git push and git reset --hard.",
        _ => "It would also allow commands that always ask.",
    };
    Some(RuleWide {
        program: program.clone(),
        why: why.to_owned(),
        kinds,
    })
}

/// The places that a rule of changes of AT can be for: itself, each folder above it and the whole project.
fn places(bound: &Bound, at: &str, folder: bool) -> Vec<RuleChange> {
    let mut places: Vec<(PathBuf, bool, String)> = Vec::new();
    let own = Path::new(at);
    if !at.is_empty() {
        let label = match folder {
            true => format!("{at}/"),
            false => "This file".into(),
        };
        places.push((own.to_path_buf(), folder, label));
        // two folders above it at most: the whole project stands for the rest
        for above in own
            .ancestors()
            .skip(1)
            .filter(|a| !a.as_os_str().is_empty())
            .take(2)
        {
            places.push((above.to_path_buf(), true, format!("{}/", above.display())));
        }
    }
    places.push((PathBuf::new(), true, "The whole project".into()));
    places
        .into_iter()
        .map(|(path, is_folder, label)| {
            let place = card::place_of(bound, &path, is_folder, &label);
            RuleChange {
                label,
                current: place.path == at && is_folder == (folder || at.is_empty()),
                files: Some(place.path),
                only_this: false,
                covers: place.covers,
            }
        })
        .collect()
}

fn of_width(bound: &Bound, label: &str, rule: &Rule, only_this: bool, current: bool) -> RuleChange {
    let mut covers = rule.says();
    covers.push(card::wheres(bound));
    RuleChange {
        label: label.to_owned(),
        files: None,
        only_this,
        covers,
        current,
    }
}

/// What KEPT can be changed to; empty when there is no choice.
fn changes(
    b: &saman::Blocking,
    bound: &Bound,
    (kept, folder): (&Kept, &Path),
    git_ok: bool,
    listed: &Listed,
) -> Vec<RuleChange> {
    const ALL: &str = "All of these";
    const ONE: &str = "Only this command";
    let rule = &kept.stored.rule;
    let changes = match rule {
        Rule::Files { at, folder } => places(bound, at, *folder),
        Rule::Plain { forms } => match forms.as_slice() {
            [form] => {
                let exact = Rule::Exact {
                    words: form.words.clone(),
                };
                vec![
                    of_width(bound, ALL, rule, false, true),
                    of_width(bound, ONE, &exact, true, false),
                ]
            }
            _ => Vec::new(),
        },
        Rule::Exact { words } => match proposed(b, bound, folder, words, git_ok, listed) {
            Ok(wider) if !matches!(wider, Rule::Exact { .. }) => vec![
                of_width(bound, ALL, &wider, false, false),
                of_width(bound, ONE, rule, true, true),
            ],
            _ => Vec::new(),
        },
        Rule::File { .. } => Vec::new(),
    };
    match changes.len() {
        0 | 1 => Vec::new(),
        _ => changes,
    }
}

/// Whether KEPT runs code of the project.
fn runs(
    b: &saman::Blocking,
    bound: &Bound,
    kept: &Kept,
    as_session: (bool, Reach),
    listed: &Listed,
) -> bool {
    kept.stored.behind.iter().any(|file| file.hash.is_some())
        || kept.stored.rule.words().is_some_and(|words| {
            judge_command(b, bound, &words.join(" "), as_session, listed, &[])
                .parts
                .iter()
                .any(|part| part.runs)
        })
}

/// The rules KEPT of BOUND's checkout as the list shows them, the oldest first.
pub fn listed(
    b: &saman::Blocking,
    bound: &Bound,
    mut kept: Vec<Kept>,
    as_session: (bool, Reach),
    listed: &Listed,
) -> RuleList {
    kept.sort_by(|a, b| a.stored.at.total_cmp(&b.stored.at).then(a.id.cmp(&b.id)));
    let rules = kept
        .into_iter()
        .take(MOST)
        .map(|kept| {
            let rule = &kept.stored.rule;
            let (folder, changed) = standing(b, bound, &kept.stored);
            let at = Bound {
                folder: folder.clone(),
                ..bound.clone()
            };
            let (also_runs, still_asks) = examples(b, bound, &kept, as_session, listed);
            let mut can = Vec::new();
            if runs(b, &at, &kept, as_session, listed) {
                can.push(RUNS.to_owned());
            }
            can.extend(rule.warns().into_iter().map(str::to_owned));
            let changes = changes(b, bound, (&kept, &folder), as_session.0, listed);
            let (chips, holes) = rule.shape();
            ProjectRule {
                title: rule.title(),
                exact: matches!(rule, Rule::Exact { .. }),
                path: kept.stored.checkout.path.display().to_string(),
                at: kept.stored.at,
                files: matches!(rule, Rule::Files { .. }),
                chips,
                holes: holes.into_iter().map(str::to_owned).collect(),
                also_runs,
                still_asks,
                can,
                changed,
                changes,
                id: kept.id,
            }
        })
        .collect();
    RuleList {
        again: Vec::new(),
        answers: 0,
        days: 0,
        rules,
        added: Vec::new(),
    }
}
