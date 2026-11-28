//! The history eval (Hrafn Task 27f): questions to a project's commits, each with the shas that answer it, scored as
//! recall at [`HISTORY_K`]. The set of drgnx's own history is `eval/drgnx/history.jsonl`; its shas and subjects are
//! checked against the checkout by the crate's tests.
//!
//! - A question's `kind` says where its answer lives: `subject` (the subject line), `body` (only the message body says
//!   it), `diff` (a changed function or file the subject does not name) or `series` (several commits of one piece of
//!   work: any `need` of the listed shas count).
//! - A question passes when at least `need` of its shas are among the first [`HISTORY_K`] commits of the answer (a sha
//!   matches by prefix, so the set's short shas match the answer's full ones).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, BufRead};
use std::path::Path;

/// How many commits a question looks at.
pub const HISTORY_K: usize = 5;
/// The least recall at [`HISTORY_K`] that passes the ship check (the plan's 27f).
pub const HISTORY_FLOOR: f64 = 0.8;
/// The kinds a question may have.
pub const KINDS: [&str; 4] = ["subject", "body", "diff", "series"];

/// One question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryQuestion {
    pub id: String,
    /// One of [`KINDS`].
    pub kind: String,
    pub query: String,
    /// The commits that answer it (short shas).
    pub shas: Vec<String>,
    /// How many of SHAS must be in the first [`HISTORY_K`].
    pub need: usize,
    /// Each sha's subject, as the set's author read it (the tests compare it with git's).
    pub subjects: Vec<String>,
}

/// A run's scores.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HistoryReport {
    /// Per kind: the questions that passed and the questions asked.
    pub kinds: BTreeMap<String, (usize, usize)>,
    /// The ids of the questions that did not pass.
    pub misses: Vec<String>,
}

impl HistoryReport {
    /// The share of all questions that passed.
    pub fn recall(&self) -> f64 {
        0.0
    }
}

/// The set at PATH.
pub fn read_history(path: &Path) -> io::Result<Vec<HistoryQuestion>> {
    let lines = std::io::BufReader::new(std::fs::File::open(path)?).lines();
    drop(lines);
    Ok(Vec::new())
}

/// Whether Q passes, given the answer's shas in order.
pub fn passes(_q: &HistoryQuestion, _answer: &[String]) -> bool {
    false
}

/// The scores of QUESTIONS, each answered by ANSWERS (by id; a question with no answer is a miss).
pub fn score(
    _questions: &[HistoryQuestion],
    _answers: &BTreeMap<String, Vec<String>>,
) -> HistoryReport {
    HistoryReport::default()
}
