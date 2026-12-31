//! What the card of a question can give for more than once, in words (docs/develop/coordination.md, "The card"). Each
//! rule is derived by the same reader and the same check that answers later, so the card says what will be so.

use std::path::{Path, PathBuf};

use fylgja::rules::{Behind, Place, Reach, Rule, Stored};
use runstav::methods::agents::{RuleCard, RuleOffer, RulePlace};

use super::past::{self, Past};
use super::{Bound, Kept, Listed, Reading, judge_command, list};

/// The second sentence of the project row: the rule is for each agent of the project.
const ALSO_WRITES: &str = "An agent with its own copy of the project can also change files there.";

/// The most parts that a card names.
const MOST: usize = 16;

/// The rules of the project of the card: those of this checkout and those of the other ones.
#[derive(Default)]
pub struct Rules {
    pub here: Vec<Kept>,
    pub elsewhere: Vec<Kept>,
    /// What the user answered here before.
    pub past: Past,
}

impl Rules {
    /// RULES parted by the checkout of BOUND.
    pub fn part(rules: Vec<Kept>, bound: &Bound) -> Rules {
        let (here, elsewhere) = rules
            .into_iter()
            .partition(|kept| kept.stored.checkout == bound.checkout);
        Rules {
            here,
            elsewhere,
            past: Past::default(),
        }
    }
}

/// A card with no rule of the project, and why.
pub fn off(why: &str) -> RuleCard {
    RuleCard {
        off: Some(why.to_owned()),
        ..RuleCard::default()
    }
}

fn name_of(bound: &Bound) -> String {
    let path = &bound.checkout.path;
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

fn base(bound: &Bound) -> RuleCard {
    RuleCard {
        project: name_of(bound),
        folder: bound.folder.display().to_string(),
        ..RuleCard::default()
    }
}

pub(super) fn wheres(bound: &Bound) -> String {
    format!(
        "Where: any folder of {} and of its worktrees.",
        bound.checkout.path.display()
    )
}

/// The offer of RULE with what it runs too and what still asks, each as the reader that decides says it.
fn offer(
    b: &saman::Blocking,
    bound: &Bound,
    (rule, files): (&Rule, &[Behind]),
    as_session: (bool, Reach),
    listed: &Listed,
) -> RuleOffer {
    let mut covers = rule.says();
    covers.push(wheres(bound));
    let kept = Kept {
        id: "offer".into(),
        stored: Stored {
            rule: rule.clone(),
            reach: as_session.1,
            behind: files.to_vec(),
            checkout: bound.checkout.clone(),
            at: 0.0,
        },
    };
    let (mut also_runs, mut still_asks) = list::examples(b, bound, &kept, as_session, listed);
    also_runs.truncate(1);
    still_asks.truncate(1);
    RuleOffer {
        title: rule.title(),
        covers,
        also_runs,
        still_asks,
    }
}

/// The card of COMMAND in BOUND, for a session as AS_SESSION (the folder is trusted, its reach).
pub fn of_command(
    b: &saman::Blocking,
    bound: &Bound,
    command: &str,
    as_session: (bool, Reach),
    listed: &Listed,
    rules: &Rules,
) -> RuleCard {
    let reading = judge_command(b, bound, command, as_session, listed, &rules.here);
    let mut card = base(bound);
    card.command = Some(command.to_owned());
    card.seen = reading.seen();
    card.runs = reading.parts.iter().any(|part| part.runs);
    card.before = before(b, bound, command, as_session, listed, rules, &reading);
    if !reading.readable || reading.parts.is_empty() || reading.parts.len() > MOST {
        card.off =
            Some("drgnx cannot read all of it, so it cannot say what it would allow.".into());
        return card;
    }
    if let Some(why) = reading.parts.iter().find_map(|part| part.why) {
        card.off = Some(format!("For a part of it {}.", super::why(why)));
        return card;
    }
    // a proposal never covers a command that the user denied: it is then the exact words, and no rule at all when
    // those were denied
    let mut narrowed: Vec<Option<Rule>> = Vec::new();
    for part in &reading.parts {
        let denied = |rule: &Rule| {
            rules
                .past
                .denied()
                .any(|command| past::touches(b, bound, rule, command, as_session.0, listed))
        };
        let rule = match &part.proposal {
            Some(rule) if denied(rule) => {
                let exact = Rule::Exact {
                    words: part.words.clone(),
                };
                if denied(&exact) {
                    card.off = Some(format!(
                        "You said no to this in the last {} days.",
                        rules.past.days()
                    ));
                    return card;
                }
                Some(exact)
            }
            rule => rule.clone(),
        };
        narrowed.push(rule);
    }
    let mut proposed: Vec<&Rule> = Vec::new();
    let mut files: Vec<&[Behind]> = Vec::new();
    let mut exact: Vec<String> = Vec::new();
    let mut behind: Vec<&str> = Vec::new();
    let mut wider = false;
    for (part, rule) in reading.parts.iter().zip(&narrowed) {
        let Some(rule) = rule else {
            continue;
        };
        if !proposed.contains(&rule) {
            proposed.push(rule);
            files.push(&part.behind);
        }
        wider |= !matches!(rule, Rule::Exact { .. });
        exact.extend(
            Rule::Exact {
                words: part.words.clone(),
            }
            .says(),
        );
        for file in &part.behind {
            if file.hash.is_some() && !behind.contains(&file.path.as_str()) {
                behind.push(&file.path);
            }
        }
    }
    if proposed.is_empty() {
        card.off = Some("There is no part of it that a rule can add to.".into());
        return card;
    }
    card.rules = proposed
        .iter()
        .zip(&files)
        .map(|(rule, files)| offer(b, bound, (rule, files), as_session, listed))
        .collect();
    let asked = rules.past.asked();
    let (covered, commands) = rules
        .past
        .covered(b, bound, &proposed, as_session.0, listed);
    card.asked = u32::try_from(asked).unwrap_or(u32::MAX);
    card.covered = u32::try_from(covered).unwrap_or(u32::MAX);
    card.commands = commands;
    if wider {
        exact.push(wheres(bound));
        card.only_this = exact;
    }
    card.notes.push(ALSO_WRITES.into());
    if !behind.is_empty() {
        card.notes.push(format!(
            "It runs what {} says. Files that it calls can change with no question.",
            behind.join(" and ")
        ));
    }
    for rule in proposed {
        for warn in rule.warns() {
            if !card.notes.iter().any(|note| note == warn) {
                card.notes.push(warn.into());
            }
        }
    }
    card
}

/// What the user allowed before that does not answer this time: a file behind the rule changed, or the yes was given in
/// another copy.
fn before(
    b: &saman::Blocking,
    bound: &Bound,
    command: &str,
    as_session: (bool, Reach),
    listed: &Listed,
    rules: &Rules,
    reading: &Reading,
) -> Option<String> {
    if let Some(part) = reading.parts.iter().find(|part| !part.changed.is_empty()) {
        return Some(format!(
            "You allow \u{201c}{}\u{201d} in this project, but {} changed since your yes.",
            part.words.join(" "),
            part.changed.join(" and ")
        ));
    }
    judge_command(b, bound, command, as_session, listed, &rules.elsewhere)
        .answered_by()
        .map(|_| elsewhere(bound))
}

fn elsewhere(bound: &Bound) -> String {
    format!("You allow this in {}. Also in this copy?", name_of(bound))
}

/// The card of a change of PATHS (full names) in BOUND, a move with MOVES.
pub fn of_change(
    b: &saman::Blocking,
    bound: &Bound,
    (paths, moves): (&[String], bool),
    reach: Reach,
    listed: &Listed,
    rules: &Rules,
) -> RuleCard {
    let refusal = |path: &Path| listed(b, path);
    let place = Place {
        root: &bound.top,
        folder: &bound.top,
        listed: &refusal,
    };
    let mut card = base(bound);
    let changed: Option<Vec<PathBuf>> = paths.iter().map(|path| place.changed(b, path)).collect();
    let Some(changed) = changed.filter(|c| !c.is_empty() && !(moves && c.len() < 2)) else {
        card.off = Some(
            "A rule never covers this change: it leaves the project, or names a private file or one that \
             starts programs."
                .into(),
        );
        return card;
    };
    let dir = common_folder(&changed);
    if changed.len() == 1
        && !moves
        && let Some(file) = changed.first()
    {
        card.places.push(place_of(bound, file, false, "This file"));
        card.place = 1;
    }
    for folder in [Some(dir.as_path()), dir.parent()].into_iter().flatten() {
        // a folder that is not there would be kept as a file
        if !folder.as_os_str().is_empty() && !eitri::fs::is_dir(b, bound.top.join(folder)) {
            continue;
        }
        let label = match folder.to_str() {
            Some("") | None => "The whole project".to_owned(),
            Some(at) => format!("{at}/"),
        };
        card.places.push(place_of(bound, folder, true, &label));
    }
    card.place = card.place.min(
        u32::try_from(card.places.len())
            .unwrap_or(1)
            .saturating_sub(1),
    );
    card.notes
        .push("After it, the change is in the review, with its undo.".into());
    card.notes.push(ALSO_WRITES.into());
    let covered = rules.elsewhere.iter().any(|kept| {
        kept.stored.reach >= reach && kept.stored.rule.covers_change(b, &place, paths, moves)
    });
    card.before = covered.then(|| elsewhere(bound));
    card
}

/// The folder that holds each of FILES, from the top of the work tree.
fn common_folder(files: &[PathBuf]) -> PathBuf {
    let mut dir = files
        .first()
        .and_then(|file| file.parent())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    while !files.iter().all(|file| file.starts_with(&dir)) {
        if !dir.pop() {
            break;
        }
    }
    dir
}

/// The place AT, a folder with all in it or a file, with the words of its button.
pub(super) fn place_of(bound: &Bound, at: &Path, folder: bool, label: &str) -> RulePlace {
    let path = at.to_string_lossy().into_owned();
    let rule = Rule::Files {
        at: path.clone(),
        folder,
    };
    let mut covers = rule.says();
    covers.push("Not files that start programs, and not private files.".into());
    if folder && path.is_empty() {
        covers.push("Code that you run yourself is not in the sandbox.".into());
    }
    covers.push(wheres(bound));
    RulePlace {
        path,
        label: label.to_owned(),
        covers,
    }
}
