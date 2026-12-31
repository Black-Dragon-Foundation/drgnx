//! The lines of a conversation: what each block of it says, and what is inside a step that the user opened. Pure: the
//! blocks go in, and the lines that [`super::talk`] draws come out, each with a number that it keeps while its block does.

use std::collections::BTreeMap;
use std::sync::Arc;

use mynd::Ink;
use runstav::methods::agent_talk::{BlockBody, Inside, InsideDiff, InsideStep};

use super::rows;
use super::talk::{Look, Mark, Step};
use super::talks::{Held, Known, Talk};
use super::words::{self, Part, Runs};

/// Each block has this many numbers for its lines; what is inside of it has the second half of them.
const LINES: u64 = 1 << 20;
const INSIDE: u64 = LINES / 2;

/// The numbers of the lines that are of no block.
pub(super) const EARLY: u64 = u64::MAX;
const STOPPED: u64 = u64::MAX - 1;

/// The room above a block, and between the rows of a list in one.
pub(super) const BLOCK: u32 = 8;
const ROW: u32 = 4;

/// How much of an opened step shows.
#[derive(Clone, Copy)]
pub(super) struct Shows {
    /// The equal lines that a comparison shows round what changed (`agents.panel.change-lines`).
    pub around: usize,
    /// The lines of a comparison or an output that show at a time (`agents.panel.output-lines`).
    pub shown: usize,
}

/// The lines in one piece.
const PIECE: usize = 40;

/// A line of a conversation: its number, what it shows, and the room above it.
pub(super) type Line = (u64, Look, u32);

/// The block of the line NUMBER; none for a line of no block.
pub(super) fn block_of(number: u64) -> Option<u64> {
    (number < STOPPED).then_some(number / LINES)
}

/// The number of the first line of BLOCK.
pub(super) fn first_of(block: u64) -> u64 {
    block * LINES
}

/// The last number of BLOCK: a line with it stands after all of the block.
pub(super) fn last_of(block: u64) -> u64 {
    first_of(block) + LINES - 1
}

/// What is inside a block that the user opened.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Content {
    steps: Vec<Step>,
    /// The whole text of a block that came cut.
    text: Option<Vec<Arc<Part>>>,
    code: Vec<Arc<Vec<Runs>>>,
    /// The tool call whose output goes on, and the first byte that is not here.
    pub more: Option<(String, u64)>,
}

impl Content {
    /// What the hub said is INSIDE. YOU: the user said the text of the block, which is no Markdown.
    pub(super) fn of(inside: &Inside, you: bool, shows: Shows) -> Content {
        Content {
            steps: inside.steps.iter().map(inner).collect(),
            text: inside.text.as_deref().map(|t| {
                let parts = if you {
                    words::plain(t)
                } else {
                    words::parts(t)
                };
                parts.into_iter().map(Arc::new).collect()
            }),
            code: pieces(
                &inside
                    .diffs
                    .iter()
                    .flat_map(|d| compared(d, shows))
                    .collect::<Vec<_>>(),
            ),
            more: None,
        }
    }

    /// The part TEXT of the output of the tool call CALL, which starts at byte FROM, comes under what is here. GOES: there
    /// is more after it.
    pub(super) fn add_output(
        &mut self,
        call: &str,
        from: u64,
        text: &str,
        goes: bool,
        shown: usize,
    ) {
        let mut taken = 0;
        let mut lines: Vec<Runs> = Vec::new();
        for line in text.split_inclusive('\n').take(shown) {
            taken += line.len();
            let line = line.trim_end_matches(['\n', '\r']);
            lines.push(vec![(Ink::Plain, printed(line))]);
        }
        self.code.extend(pieces(&lines));
        let goes = taken > 0 && (goes || taken < text.len());
        self.more = goes.then(|| (call.to_owned(), from + taken as u64));
    }
}

/// What a click on a block brought.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Within {
    Reads,
    Here(Content),
    Failed(String),
}

/// LINE of an output with nothing in it that no font can draw.
fn printed(line: &str) -> String {
    let line = words::shown(line);
    line.chars().filter(|c| !c.is_control()).collect()
}

fn pieces(lines: &[Runs]) -> Vec<Arc<Vec<Runs>>> {
    let pieces = lines.chunks(PIECE);
    pieces.map(|some| Arc::new(some.to_vec())).collect()
}

/// The comparison D as lines: what went, then what came, with the equal lines next to them.
fn compared(d: &InsideDiff, shows: Shows) -> Vec<Runs> {
    let Shows { around, shown } = shows;
    let old: Vec<&str> = d.old.lines().collect();
    let new: Vec<&str> = d.new.lines().collect();
    let most = old.len().min(new.len());
    let head = (0..most).take_while(|i| old[*i] == new[*i]).count();
    let tail = (0..most - head)
        .take_while(|i| old[old.len() - 1 - i] == new[new.len() - 1 - i])
        .count();
    let after = new.len() - tail;
    let line = |ink: Ink, mark: &str, text: &str| -> Runs {
        vec![(ink, format!("{mark} {}", words::shown(text)))]
    };
    let same = |lines: &[&str]| -> Vec<Runs> {
        let lines = lines.iter();
        lines.map(|l| line(Ink::Plain, " ", l)).collect()
    };
    let mut out = same(&old[head.saturating_sub(around)..head]);
    let gone = old[head..old.len() - tail].iter();
    out.extend(gone.map(|l| line(Ink::Gone, "\u{2212}", l)));
    let came = new[head..after].iter();
    out.extend(came.map(|l| line(Ink::Added, "+", l)));
    out.extend(same(&new[after..(after + around).min(new.len())]));
    let over = out.len().saturating_sub(shown);
    if over > 0 || d.more {
        out.truncate(shown);
        let words = if d.more {
            "The rest is in the file".to_owned()
        } else {
            format!("{over} more lines are in the file")
        };
        out.push(vec![(Ink::Italic, words)]);
    }
    out
}

/// How long SECS are; empty for less than one.
fn took(secs: u32) -> String {
    match secs {
        0 => String::new(),
        1..60 => format!("{secs}s"),
        _ => format!("{}m {}s", secs / 60, secs % 60),
    }
}

fn many(n: u32, one: &str, more: &str) -> Option<String> {
    (n > 0).then(|| format!("{n} {}", if n == 1 { one } else { more }))
}

/// The mark of a step with STATUS (the agent's word). WORKS: its turn runs, so a step that has not ended goes on.
fn mark(status: &str, works: bool) -> Mark {
    match status {
        "completed" | "" => Mark::Done,
        "failed" => Mark::Failed,
        _ if works => Mark::Runs,
        _ => Mark::Off,
    }
}

/// What a step of the kind TOOL is called while it goes on, and after it; and the words with which an agent's own title
/// of such a step can start.
fn verbs(tool: &str) -> Option<([&'static str; 2], &'static [&'static str])> {
    Some(match tool {
        "read" => (["Reading", "Read"], &["read", "reading"]),
        "search" => (
            ["Searching", "Searched"],
            &["search", "searching", "searched"],
        ),
        "edit" => (
            ["Editing", "Edited"],
            &["edit", "editing", "edited", "write", "writing"],
        ),
        "delete" => (["Deleting", "Deleted"], &["delete", "deleting", "deleted"]),
        "move" => (["Moving", "Moved"], &["move", "moving", "moved"]),
        "execute" => (["Running", "Ran"], &["run", "running", "ran", "execute"]),
        "fetch" => (["Fetching", "Fetched"], &["fetch", "fetching", "fetched"]),
        _ => return None,
    })
}

/// A step with the agent's TITLE.
fn titled(title: &str, tool: &str, status: &str, works: bool) -> Step {
    let mark = mark(status, works);
    let title = rows::plain(title);
    let (verb, name) = match verbs(tool) {
        Some((verb, starts)) => {
            let rest = title.split_once(' ').filter(|(first, rest)| {
                starts.contains(&first.to_lowercase().as_str()) && !rest.trim().is_empty()
            });
            let name = rest.map_or(title.as_str(), |(_, rest)| rest);
            let verb = verb[usize::from(mark != Mark::Runs)];
            (verb.to_owned(), rows::plain(name))
        }
        None if title.is_empty() => ("A step".to_owned(), String::new()),
        None => (title, String::new()),
    };
    Step {
        mark,
        verb,
        name,
        after: if mark == Mark::Failed {
            "\u{b7} failed".to_owned()
        } else {
            String::new()
        },
        plus: 0,
        minus: 0,
        time: String::new(),
        opens: false,
        file: false,
        ruled: false,
    }
}

/// A step inside another one.
fn inner(s: &InsideStep) -> Step {
    let mut step = titled(&s.title, &s.tool, &s.status, false);
    if s.private {
        private(&mut step);
    }
    step
}

fn private(step: &mut Step) {
    step.mark = Mark::Private;
    step.after = "\u{b7} private file, text not kept".to_owned();
}

/// What the agent did in the block BODY; none when the block is no step. WORKS: its turn runs.
fn step_of(body: &BlockBody, works: bool) -> Option<Step> {
    let mut step = match body {
        BlockBody::Explored {
            reads,
            searches,
            secs,
            status,
            ..
        } => {
            let what = [
                many(*reads, "file", "files"),
                many(*searches, "search", "searches"),
            ];
            let what: Vec<String> = what.into_iter().flatten().collect();
            let verb = match mark(status, works) {
                Mark::Runs => "Exploring",
                _ => "Explored",
            };
            Step {
                verb: format!("{verb} \u{b7} {}", what.join(", ")),
                time: took(*secs),
                ..titled("", "", status, works)
            }
        }
        BlockBody::Edit {
            path,
            plus,
            minus,
            secs,
            status,
            ruled,
        } => Step {
            ruled: !ruled.is_empty(),
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            plus: *plus,
            minus: *minus,
            time: took(*secs),
            file: true,
            ..titled("", "edit", status, works)
        },
        BlockBody::Step {
            title,
            tool,
            status,
            private: kept_out,
            secs,
            ruled,
        } => {
            let mut step = titled(title, tool, status, works);
            step.time = took(*secs);
            step.ruled = !ruled.is_empty();
            if *kept_out {
                private(&mut step);
                return Some(step);
            }
            step
        }
        BlockBody::Subagent { title, steps } => Step {
            mark: Mark::Bot,
            verb: "Subagent".to_owned(),
            name: rows::plain(title),
            after: many(*steps, "step", "steps")
                .map_or_else(String::new, |s| format!("\u{b7} {s}")),
            ..titled("", "", "", works)
        },
        BlockBody::You { .. }
        | BlockBody::Text { .. }
        | BlockBody::Finding { .. }
        | BlockBody::Answered { .. }
        | BlockBody::Notice { .. }
        | BlockBody::Cut { .. }
        | BlockBody::Lost => return None,
    };
    if step.mark == Mark::Runs {
        step.time.clear();
    }
    step.opens = true;
    Some(step)
}

/// The lines of the conversation TALK of the agent NAME. WORKS: a turn runs; OPENED is what the user opened.
pub(super) fn lines(
    talk: &Talk,
    opened: &BTreeMap<u64, Within>,
    name: &str,
    works: bool,
) -> Vec<Line> {
    if talk.known != Known::Here {
        return Vec::new();
    }
    let mut out = Vec::new();
    if talk.earlier && !talk.blocks.is_empty() {
        out.push((EARLY, Look::Early(talk.earlier_failed()), BLOCK));
    }
    for held in &talk.blocks {
        let within = opened.get(&held.id);
        let first = first_of(held.id);
        // the room above a block is always the same: what stands above it can come later
        let mut gap = BLOCK;
        for (at, (look, next)) in (first..).zip(looks(held, within, name, works)) {
            out.push((at, look, gap));
            gap = next;
        }
        let inside = (first + INSIDE..).zip(inside(within));
        out.extend(inside.map(|(at, look)| (at, look, ROW)));
    }
    out
}

/// The looks of the block HELD, each with the room below it in the block.
fn looks(held: &Held, within: Option<&Within>, name: &str, works: bool) -> Vec<(Look, u32)> {
    if let Some(step) = step_of(&held.body, works) {
        let mut out = vec![(Look::Step(step), BLOCK)];
        // the rule's own words, only under a step that the user opened
        if let BlockBody::Edit { ruled, .. } | BlockBody::Step { ruled, .. } = held.body.as_ref()
            && within.is_some()
            && !ruled.is_empty()
        {
            out.push((Look::Ruled(ruled_words(ruled)), BLOCK));
        }
        return out;
    }
    let look = match held.body.as_ref() {
        BlockBody::You { more, .. } | BlockBody::Text { more, .. } => {
            let you = matches!(held.body.as_ref(), BlockBody::You { .. });
            let whole = match within {
                Some(Within::Here(Content { text: Some(t), .. })) => Some(t),
                _ => None,
            };
            let mut out = parted(whole.unwrap_or(&held.parts), you);
            if *more && whole.is_none() {
                out.push((Look::More("Show the whole text".to_owned()), BLOCK));
            }
            return out;
        }
        BlockBody::Finding { .. } => return parted(&held.parts, false),
        // a yes of a rule that has no step line of its own
        BlockBody::Answered { by, named, .. } if by == "rule" => Look::Ruled(ruled_words(named)),
        BlockBody::Answered {
            title, answer, by, ..
        } => {
            let denied = answer == "denied";
            let who = if by == "rules" { "The rules" } else { "You" };
            let did = if denied { "denied" } else { "allowed" };
            Look::Step(Step {
                mark: if denied { Mark::Off } else { Mark::Check },
                // "chat": the grant that the user gave with the button of this name
                verb: if by == "chat" {
                    "Allowed in this chat".to_owned()
                } else {
                    format!("{who} {did}")
                },
                name: rows::plain(title),
                ..titled("", "", "", works)
            })
        }
        BlockBody::Notice { text, error } => {
            let text = rows::plain(text);
            Look::Notice {
                words: if *error {
                    format!("{name} stopped. It says: \u{201c}{text}\u{201d}.")
                } else {
                    text.clone()
                },
                error: *error,
                sign_in: *error && asks_to_sign_in(&text),
            }
        }
        BlockBody::Cut { at } => Look::Parting(match rows::clock(*at) {
            at if at.is_empty() => "You went back".to_owned(),
            at => format!("You went back to {at}"),
        }),
        BlockBody::Lost => said("A part of the conversation could not be read.".to_owned()),
        BlockBody::Explored { .. }
        | BlockBody::Edit { .. }
        | BlockBody::Step { .. }
        | BlockBody::Subagent { .. } => return Vec::new(),
    };
    vec![(look, BLOCK)]
}

fn ruled_words(names: &[String]) -> String {
    match names {
        [] => "Allowed by your rule.".to_owned(),
        names => format!("Allowed by your rule {}.", names.join(" and ")),
    }
}

fn said(words: String) -> Look {
    Look::Notice {
        words,
        error: false,
        sign_in: false,
    }
}

/// Whether WORDS, an agent's own, say that nobody is signed in to it. No agent has a field for it: this looks for the words
/// that they use, and with none of them no link is shown.
pub(super) fn asks_to_sign_in(words: &str) -> bool {
    const SAYS: [&str; 10] = [
        "login",
        "log in",
        "logged out",
        "not logged in",
        "sign in",
        "signed in",
        "authenticat",
        "unauthorized",
        "credentials",
        "api key",
    ];
    let words = words.to_lowercase();
    SAYS.iter().any(|s| words.contains(s))
}

/// PARTS as looks: the rows of a list stand nearer together than the paragraphs.
fn parted(parts: &[Arc<Part>], you: bool) -> Vec<(Look, u32)> {
    let looks = parts.iter().enumerate().map(|(i, part)| {
        let next = parts.get(i + 1).is_some_and(|p| p.starts_row());
        let look = if you {
            Look::You(Arc::clone(part))
        } else {
            Look::Part(Arc::clone(part))
        };
        (
            look,
            if next && part.starts_row() {
                ROW
            } else {
                BLOCK
            },
        )
    });
    looks.collect()
}

fn inside(within: Option<&Within>) -> Vec<Look> {
    let content = match within {
        None => return Vec::new(),
        Some(Within::Reads) => return vec![said("Reading\u{2026}".to_owned())],
        Some(Within::Failed(why)) => {
            return vec![said(format!("What is inside was not read. {why}"))];
        }
        Some(Within::Here(c)) => c,
    };
    let mut out: Vec<Look> = content.steps.iter().cloned().map(Look::Step).collect();
    out.extend(content.code.iter().cloned().map(Look::Code));
    if content.more.is_some() {
        out.push(Look::More("Show more".to_owned()));
    }
    if out.is_empty() && content.text.is_none() {
        out.push(said("There is nothing more to show.".to_owned()));
    }
    out
}

/// The last steps of TALK since the user said something, for the place under the list of agents. STOPPED says that the
/// user stopped the turn, and whether the step that runs ends first.
pub(super) fn last(talk: &Talk, works: bool, stopped: Option<bool>, most: usize) -> Vec<Line> {
    let back = talk.blocks.iter().rev();
    let now = back.take_while(|b| !matches!(b.body.as_ref(), BlockBody::You { .. }));
    let mut steps: Vec<(u64, Step)> = now
        .filter_map(|b| Some((b.id, short(&b.body, works)?)))
        .collect();
    let n = u32::try_from(steps.len()).unwrap_or(u32::MAX);
    steps.truncate(most);
    let steps = steps.into_iter().rev();
    let mut out: Vec<Line> = steps
        .map(|(id, s)| (first_of(id), Look::Step(s), 0))
        .collect();
    if let Some(pauses) = stopped {
        if !pauses {
            // it did nothing after them: how many there were says all
            out.clear();
        }
        let words = match many(n, "step", "steps") {
            _ if pauses => "It stops after this step".to_owned(),
            Some(n) => format!("You stopped it after {n}"),
            None => "You stopped it".to_owned(),
        };
        let step = Step {
            mark: Mark::Square,
            verb: words,
            ..titled("", "", "", works)
        };
        out.push((STOPPED, Look::Step(step), 0));
    }
    out
}

/// [`step_of`] for the few lines under the list of agents.
fn short(body: &BlockBody, works: bool) -> Option<Step> {
    let mut step = step_of(body, works)?;
    if let BlockBody::Explored { names, .. } = body
        && !names.is_empty()
    {
        let runs = step.mark == Mark::Runs;
        step.verb = if runs { "Reading" } else { "Read" }.to_owned();
        step.name = names.join(", ");
    }
    step.mark = match step.mark {
        Mark::Done => Mark::Check,
        Mark::Runs if matches!(body, BlockBody::Edit { .. }) => Mark::File,
        other => other,
    };
    // it opens in the conversation
    (step.opens, step.file) = (false, false);
    step.time.clear();
    Some(step)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &Step) -> String {
        let all = [&s.verb, &s.name, &s.after, &s.time];
        let all = all.into_iter().filter(|w| !w.is_empty());
        all.cloned().collect::<Vec<_>>().join("|")
    }

    fn step(title: &str, tool: &str, status: &str) -> BlockBody {
        BlockBody::Step {
            title: title.to_owned(),
            tool: tool.to_owned(),
            status: status.to_owned(),
            private: false,
            secs: 69,
            ruled: Vec::new(),
        }
    }

    fn say(body: &BlockBody, works: bool) -> (Mark, String) {
        let s = step_of(body, works).expect("a step");
        (s.mark, words(&s))
    }

    #[test]
    fn a_step_says_what_was_done_in_one_form() {
        let run = |status| step("`cargo test`", "execute", status);
        assert_eq!(
            say(&run("completed"), true),
            (Mark::Done, "Ran|cargo test|1m 9s".to_owned())
        );
        assert_eq!(
            say(&run("in_progress"), true),
            (Mark::Runs, "Running|cargo test".to_owned())
        );
        // the turn ended and nobody said how the step did
        assert_eq!(say(&run("in_progress"), false).0, Mark::Off);
        assert_eq!(
            say(&run("failed"), true),
            (
                Mark::Failed,
                "Ran|cargo test|\u{b7} failed|1m 9s".to_owned()
            )
        );
        // the title has the verb already
        assert_eq!(
            say(&step("Read a.rs", "read", "completed"), true).1,
            "Read|a.rs|1m 9s"
        );
        assert_eq!(
            say(&step("Think", "think", "completed"), true).1,
            "Think|1m 9s"
        );
        let explored = BlockBody::Explored {
            reads: 6,
            searches: 1,
            secs: 0,
            names: vec!["a.rs".to_owned(), "b.rs".to_owned()],
            status: "completed".to_owned(),
        };
        assert_eq!(say(&explored, true).1, "Explored \u{b7} 6 files, 1 search");
        let few = short(&explored, true).expect("a step");
        assert_eq!(
            (few.mark, words(&few)),
            (Mark::Check, "Read|a.rs, b.rs".to_owned())
        );
    }

    #[test]
    fn a_step_on_a_private_file_says_so_and_does_not_open() {
        let body = BlockBody::Step {
            title: "Read local.env".to_owned(),
            tool: "read".to_owned(),
            status: "completed".to_owned(),
            private: true,
            secs: 1,
            ruled: Vec::new(),
        };
        let s = step_of(&body, true).expect("a step");
        assert_eq!((s.mark, s.opens), (Mark::Private, false));
        assert_eq!(
            words(&s),
            "Read|local.env|\u{b7} private file, text not kept|1s"
        );
    }

    #[test]
    fn a_comparison_has_what_changed_and_two_lines_round_it() {
        let d = InsideDiff {
            path: "a.rs".to_owned(),
            old: "1\n2\n3\n4\nold\n5\n6\n7\n".to_owned(),
            new: "1\n2\n3\n4\nnew\nmore\n5\n6\n7\n".to_owned(),
            more: false,
        };
        let usual = Shows {
            around: 2,
            shown: 200,
        };
        let said: Vec<String> = compared(&d, usual).iter().map(|r| r[0].1.clone()).collect();
        assert_eq!(
            said,
            [
                "  3",
                "  4",
                "\u{2212} old",
                "+ new",
                "+ more",
                "  5",
                "  6"
            ]
        );
        // a new file, and a text that is the same
        let d = InsideDiff {
            old: String::new(),
            new: "x\n".repeat(500),
            ..d
        };
        let long = compared(&d, usual);
        assert_eq!(long.len(), usual.shown + 1);
        assert_eq!(long[usual.shown][0].1, "300 more lines are in the file");
        let d = InsideDiff {
            old: d.new.clone(),
            ..d
        };
        assert!(compared(&d, usual).len() <= usual.around);
    }

    #[test]
    fn an_output_goes_on_from_the_byte_where_it_stopped() {
        let shown = 200;
        let text = "\u{e4}bc\n".repeat(shown + 10);
        let mut c = Content::default();
        c.add_output("call", 0, &text, false, shown);
        let (call, from) = c.more.clone().expect("more");
        assert_eq!((call.as_str(), from), ("call", 5 * shown as u64));
        c.add_output("call", from, &text[from as usize..], false, shown);
        assert_eq!(c.more, None);
        let n: usize = c.code.iter().map(|p| p.len()).sum();
        assert_eq!(n, shown + 10);
    }
}
