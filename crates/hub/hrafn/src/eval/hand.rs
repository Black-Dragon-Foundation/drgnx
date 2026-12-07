//! The hand-written set: 50 questions over drgnx's own code, written by a person and never made from commit subjects, so
//! a change is not tuned to how commits are worded (one-engine design §3 Layer 3, item 7). The set is frozen: its text is
//! `eval/drgnx/hand.jsonl` (the rows of the history sets, so `ratatoskr search eval run --set hand` runs it with the
//! same runner and gate), and a question is changed only by a new id.
//!
//! Each question names no file or folder; its target is the file that answers it (any chunk of it). All 50 are one
//! stratum, `hand`, so the gate's per-stratum floor applies to it.

use super::EvalRow;

/// The set's rows, as the history sets' files hold them.
const SET: &str = include_str!("../../eval/drgnx/hand.jsonl");

/// How many questions the frozen set holds.
pub const COUNT: usize = 50;

/// The stratum every question is in.
pub const STRATUM: &str = "hand";

/// The 50 questions.
pub fn questions() -> villa::Result<Vec<EvalRow>> {
    SET.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            serde_json::from_str(l).map_err(|e| {
                villa::Error::invalid("The hand-written eval set is not valid.")
                    .with_detail(e.to_string())
            })
        })
        .collect()
}
