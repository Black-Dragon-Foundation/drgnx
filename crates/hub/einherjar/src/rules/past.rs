//! What the user answered before, as the rules see it: how much of it a rule of a card would have covered, what a "no"
//! keeps out of a proposal, and what the user says yes to again and again. Nothing is kept here: each look reads the rows
//! of the store (`norn::read::cards::answers`).

use std::path::Path;

use fylgja::rules::{Judged, Place, Rule, judge, read};
use norn::read::cards::Answer;
use norn::store::CoordDb;
use runstav::methods::agents::RuleAgain;
use runstav::wire::Error;
use stofn::errors::internal;

use super::{Bound, Kept, Listed, judge_command};

const DAY: f64 = 86_400.0;
/// The days of "you answered N commands here", and of the yeses that make a command one of "again and again".
const WEEK: f64 = 7.0 * DAY;
/// The fewest days that an answer is kept, and that a "no" keeps a command out of a proposal; `retention.answer-days`
/// can make it longer.
const DAYS_LEAST: u64 = 30;
/// The yeses, with no "no", that make a command one of "again and again".
const AGAIN: usize = 5;
/// The most commands that one answer names.
const MOST: usize = 50;

/// The days that the hub keeps an answer: SETTING, never under 30.
fn kept_days(setting: u64) -> u64 {
    setting.max(DAYS_LEAST)
}

/// The answers of one checkout that the hub keeps, the newest first.
#[derive(Clone, Debug, Default)]
pub struct Past {
    answers: Vec<Answer>,
    now: f64,
    days: u64,
}

impl Past {
    /// ANSWERS of the project parted to the checkout of BOUND, as at NOW, when the hub keeps them for DAYS.
    pub fn of(mut answers: Vec<Answer>, bound: &Bound, now: f64, days: u64) -> Past {
        let here = bound.checkout.path.to_string_lossy().into_owned();
        let days = kept_days(days);
        answers.retain(|a| a.checkout == here && a.at >= now - days as f64 * DAY);
        Past { answers, now, days }
    }

    /// The days that an answer is kept.
    pub fn days(&self) -> u64 {
        self.days
    }

    fn week(&self) -> impl Iterator<Item = &Answer> {
        let since = self.now - WEEK;
        self.answers.iter().filter(move |a| a.at >= since)
    }

    /// The commands that the user denied in the days that the hub keeps.
    pub(super) fn denied(&self) -> impl Iterator<Item = &str> {
        self.answers
            .iter()
            .filter(|a| !a.yes)
            .map(|a| a.command.as_str())
    }

    /// How many answers there are.
    pub fn kept(&self) -> usize {
        self.answers.len()
    }

    /// How many questions about a command the user answered here in the last 7 days.
    pub(super) fn asked(&self) -> usize {
        self.week().count()
    }

    /// Those of them that RULES would have answered, each command once, the newest first.
    pub(super) fn covered(
        &self,
        b: &saman::Blocking,
        bound: &Bound,
        rules: &[&Rule],
        git_ok: bool,
        listed: &Listed,
    ) -> (usize, Vec<String>) {
        let mut n = 0;
        let mut named: Vec<String> = Vec::new();
        for answer in self.week() {
            if answered_by(b, bound, rules, &answer.command, git_ok, listed) {
                n += 1;
                if named.len() < MOST && !named.contains(&answer.command) {
                    named.push(answer.command.clone());
                }
            }
        }
        (n, named)
    }
}

/// Each part of COMMAND as the reader judges it from BOUND's folder; none when it is not read. A part that cannot be
/// judged is `None`.
fn parts(
    b: &saman::Blocking,
    bound: &Bound,
    command: &str,
    git_ok: bool,
    listed: &Listed,
) -> Vec<Option<Judged>> {
    let Some(reading) = read(command) else {
        return Vec::new();
    };
    let refusal = |path: &Path| listed(b, path);
    let place = Place {
        root: &bound.top,
        folder: &bound.folder,
        listed: &refusal,
    };
    reading
        .parts
        .iter()
        .map(|part| judge(b, &place, part, git_ok).ok())
        .collect()
}

fn covers(b: &saman::Blocking, bound: &Bound, rule: &Rule, part: &Judged, listed: &Listed) -> bool {
    let refusal = |path: &Path| listed(b, path);
    let place = Place {
        root: &bound.top,
        folder: &bound.folder,
        listed: &refusal,
    };
    rule.covers(b, &place, part)
}

/// Whether RULE covers a part of COMMAND: a proposal that does so for a denied command is not made.
pub(super) fn touches(
    b: &saman::Blocking,
    bound: &Bound,
    rule: &Rule,
    command: &str,
    git_ok: bool,
    listed: &Listed,
) -> bool {
    parts(b, bound, command, git_ok, listed)
        .iter()
        .flatten()
        .any(|part| !part.free && covers(b, bound, rule, part, listed))
}

/// Whether RULES answer each part of COMMAND.
fn answered_by(
    b: &saman::Blocking,
    bound: &Bound,
    rules: &[&Rule],
    command: &str,
    git_ok: bool,
    listed: &Listed,
) -> bool {
    let parts = parts(b, bound, command, git_ok, listed);
    !parts.is_empty()
        && parts.iter().all(|part| {
            part.as_ref().is_some_and(|part| {
                part.free
                    || rules
                        .iter()
                        .any(|rule| covers(b, bound, rule, part, listed))
            })
        })
}

/// The commands that the user said yes to at least 5 times and never no in the last 7 days, which no rule of KEPT
/// answers and which can have a rule.
pub fn again(
    b: &saman::Blocking,
    bound: &Bound,
    kept: &[Kept],
    past: &Past,
    as_session: (bool, fylgja::rules::Reach),
    listed: &Listed,
) -> Vec<RuleAgain> {
    let mut counts: Vec<(&str, usize, bool)> = Vec::new();
    for answer in past.week() {
        let command = answer.command.as_str();
        match counts.iter_mut().find(|(c, ..)| *c == command) {
            Some((_, yes, no)) => {
                *yes += usize::from(answer.yes);
                *no |= !answer.yes;
            }
            None => counts.push((command, usize::from(answer.yes), !answer.yes)),
        }
    }
    let mut out: Vec<RuleAgain> = counts
        .into_iter()
        .filter(|(_, yes, no)| *yes >= AGAIN && !no)
        .filter_map(|(command, yes, _)| {
            let reading = judge_command(b, bound, command, as_session, listed, kept);
            if !reading.readable
                || reading.answered_by().is_some()
                || reading.parts.iter().any(|part| part.why.is_some())
            {
                return None;
            }
            let rule = reading
                .parts
                .iter()
                .find_map(|part| part.proposal.as_ref())?;
            let (chips, holes) = rule.shape();
            Some(RuleAgain {
                command: command.to_owned(),
                times: u32::try_from(yes).unwrap_or(u32::MAX),
                chips,
                holes: holes.into_iter().map(str::to_owned).collect(),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.times
            .cmp(&a.times)
            .then_with(|| a.command.cmp(&b.command))
    });
    out.truncate(MOST);
    out
}

/// The answers of BOUND's checkout that the hub keeps, with `retention.answer-days` DAYS.
pub async fn of_store(db: &CoordDb, bound: &Bound, days: u64) -> Result<Past, Error> {
    let (project, now) = (bound.project, crate::wake::now());
    let since = now - kept_days(days) as f64 * DAY;
    let answers = db
        .read(move |c| norn::read::cards::answers(c, project, since))
        .await
        .map_err(|e| internal(format!("the answers of the project: {e}")))?;
    Ok(Past::of(answers, bound, now, days))
}
