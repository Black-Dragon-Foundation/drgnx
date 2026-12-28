//! Record statuses: the graph's vocabulary (`open running needs-input in-review blocked waiting done dropped accepted
//! parked superseded`) against
//! the words the record files use (a DEFERRED row's free text, an Org keyword, a plan task's ticks).  [`normalize`]
//! maps a file's word to the graph's; [`status_of`] reads a piece's status from its text; [`with_status`] writes a
//! graph status back into a piece's text, so a graph-only change reaches the view (Task 14b).  The raw text stays in
//! the piece's body: nothing here is lossy for a piece whose status did not change.

use crate::table;

/// The graph's statuses.
pub const STATUSES: [&str; 11] = [
    "open",
    "running",
    "needs-input",
    "in-review",
    "blocked",
    "waiting",
    "done",
    "dropped",
    "accepted",
    "parked",
    "superseded",
];

/// A plan task's `**Status:** <state> — <reason>` line: the first non-blank line under its heading.
pub(crate) struct Line {
    /// The line with its terminator.
    pub(crate) start: usize,
    end: usize,
    /// The state as written, and the reason after the dash (empty when none).
    pub(crate) word: String,
    pub(crate) reason: String,
}

const LABEL: &str = "**Status:**";

/// The status line of the task piece RAW (its heading, then its body), when it has one.
pub(crate) fn status_line(raw: &str) -> Option<Line> {
    let mut at = 0;
    for (i, l) in raw.split_inclusive('\n').enumerate() {
        let end = at + l.len();
        if i > 0 && !l.trim().is_empty() {
            let rest = l.trim_end().strip_prefix(LABEL)?.trim();
            let (word, reason) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let reason = reason
                .trim()
                .trim_start_matches(['—', '–', '-'])
                .trim()
                .to_owned();
            return Some(Line {
                start: at,
                end,
                word: word.to_owned(),
                reason,
            });
        }
        at = end;
    }
    None
}

/// The reason after the dash on the status line of the task piece RAW (`**Status:** blocked — on task:x` →
/// `on task:x`), when it has one.
pub fn status_reason(raw: &str) -> Option<String> {
    status_line(raw).map(|l| l.reason).filter(|r| !r.is_empty())
}

/// The tasks of the plan TEXT whose status line holds a word that is no status: (task number, the word).  Their text
/// stays as it is and the ticks decide; the import reports them.
pub fn unknown_status_words(text: &str) -> Vec<(String, String)> {
    crate::plan::parse(text)
        .tasks
        .iter()
        .filter_map(|t| {
            let l = status_line(&format!("{}{}", t.heading, t.body))?;
            adopt_status(&l.word)
                .is_err()
                .then(|| (t.number.clone(), l.word))
        })
        .collect()
}

/// RAW with its status line set to WORD and REASON, or removed (`None`).  A new line goes right under the heading,
/// and ends as RAW's lines end.
pub(crate) fn with_line(raw: &str, to: Option<(&str, &str)>) -> String {
    let eol = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let text = to.map(|(w, r)| {
        if r.is_empty() {
            format!("{LABEL} {w}{eol}")
        } else {
            format!("{LABEL} {w} — {r}{eol}")
        }
    });
    match (status_line(raw), text) {
        (Some(l), Some(t)) => format!("{}{t}{}", &raw[..l.start], &raw[l.end..]),
        (Some(l), None) => format!("{}{}", &raw[..l.start], &raw[l.end..]),
        (None, Some(t)) => {
            let at = raw.find('\n').map_or(raw.len(), |i| i + 1);
            let (head, tail) = raw.split_at(at);
            let nl = if head.ends_with('\n') { "" } else { eol };
            let gap = if tail.is_empty() || tail.starts_with('\n') || tail.starts_with("\r\n") {
                ""
            } else {
                eol
            };
            format!("{head}{nl}{t}{gap}{tail}")
        }
        (None, None) => raw.to_owned(),
    }
}

/// The end of the reason of the status line L of RAW: a reason wraps onto the lines after it, up to a blank line or a
/// line that starts something else.
fn reason_end(raw: &str, l: &Line) -> usize {
    if l.reason.is_empty() {
        return l.end;
    }
    let more: usize = raw[l.end..]
        .split_inclusive('\n')
        .take_while(|x| {
            let x = x.trim_start();
            // of the numbered lists, only one that starts at 1 can end a paragraph
            let starts = [
                "**", "- ", "* ", "+ ", "1. ", "1) ", "#", "```", "~~~", "|", ">",
            ];
            !x.is_empty() && !starts.iter().any(|s| x.starts_with(s))
        })
        .map(str::len)
        .sum();
    l.end + more
}

/// The words of the status line L when they are no state and words after it: the first is no status and no dash parts
/// it from the rest (`not started`).  All of them are then the reason.
fn phrase<'a>(raw: &'a str, l: &Line) -> Option<&'a str> {
    let rest = raw[l.start + LABEL.len()..l.end].trim();
    let (word, more) = rest.split_once(char::is_whitespace)?;
    let dashed = more.trim_start().starts_with(['—', '–', '-']);
    (adopt_status(word).is_err() && !dashed).then_some(rest)
}

/// What a rewrite of the status line L keeps as its reason (its first line).
fn kept_reason(raw: &str, l: &Line) -> String {
    phrase(raw, l).map_or_else(|| l.reason.clone(), str::to_owned)
}

/// The whole reason of the status line of the task piece RAW, its wrapped lines joined; `None` when it has none.
pub fn full_reason(raw: &str) -> Option<String> {
    let l = status_line(raw)?;
    let mut out = kept_reason(raw, &l);
    for more in raw[l.end..reason_end(raw, &l)].lines() {
        out.push(' ');
        out.push_str(more.trim());
    }
    (!out.is_empty()).then_some(out)
}

/// RAW with its status line saying WORD and REASON.  When REASON is the line's own, only the word changes, so a
/// wrapped reason stays as written; else the line and the lines its reason wraps onto are written again.
fn reworded(raw: &str, word: &str, reason: &str) -> String {
    let Some(l) = status_line(raw) else {
        return with_line(raw, Some((word, reason)));
    };
    // words that begin with no state stay, and the state goes before them
    if phrase(raw, &l) == Some(reason)
        && let Some(at) = raw[l.start..l.end].find(reason)
    {
        let at = l.start + at;
        return format!("{}{word} — {}", &raw[..at], raw.split_at(at).1);
    }
    if l.reason == reason && !l.word.is_empty() {
        let after = l.start + LABEL.len();
        if let Some(at) = raw[after..l.end].find(&l.word) {
            let at = after + at;
            return format!("{}{word}{}", &raw[..at], &raw[at + l.word.len()..]);
        }
    }
    let rest = raw.split_at(reason_end(raw, &l)).1;
    with_line(&format!("{}{rest}", &raw[..l.end]), Some((word, reason)))
}

/// RAW's lines, each with its box when it is a step: a box in a code block is text, never a step.
fn boxes(raw: &str) -> impl Iterator<Item = (&str, Option<bool>)> {
    raw.split_inclusive('\n')
        .zip(crate::plan::plain_lines(raw))
        .map(|(line, plain)| (line, is_step_line(plain)))
}

/// Where the task's own text ends in the task piece RAW: the sections after it are in its record, and none of their
/// boxes is the task's.
fn own_end(raw: &str) -> usize {
    crate::plan::parse(raw)
        .tasks
        .first()
        .map_or(raw.len(), |t| t.body_span.end)
}

/// RAW with every step of the task's own text ticked (DONE) or unticked.
fn with_ticks(raw: &str, done: bool) -> String {
    let (own, after) = raw.split_at(own_end(raw));
    let mut out: String = boxes(own)
        .map(|(l, step)| match step {
            Some(d) if d != done => {
                // the byte in the box: a step line's first `[` is its box
                let at = l.find('[').map_or(0, |i| i + 1);
                let mark = if done { 'x' } else { ' ' };
                format!("{}{mark}{}", &l[..at], &l[at + 1..])
            }
            _ => l.to_string(),
        })
        .collect();
    out.push_str(after);
    out
}

/// A word a file uses that is no status of the graph's and no synonym of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownStatus {
    pub word: String,
}

impl std::fmt::Display for UnknownStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} is no status (the statuses: {})",
            self.word,
            STATUSES.join(" ")
        )
    }
}

/// WORD (a plan task's status line, a spec's status) as one of [`STATUSES`] when adopting a file: a status as it is,
/// a synonym as its status (`review` is `in-review`, [`normalize`]'s words); any other word is an error, never `open`.
pub fn adopt_status(word: &str) -> Result<&'static str, UnknownStatus> {
    let t = word.trim().to_lowercase();
    STATUSES
        .iter()
        .find(|s| **s == t)
        .copied()
        .or_else(|| synonym(word))
        .ok_or_else(|| UnknownStatus {
            word: word.to_owned(),
        })
}

/// RAW (a file's status word or phrase) as one of [`STATUSES`].  Unknown words are `open`.
pub fn normalize(raw: &str) -> String {
    synonym(raw).unwrap_or("open").to_string()
}

/// The status RAW (a file's word or phrase) means, when it is one [`normalize`] knows.
fn synonym(raw: &str) -> Option<&'static str> {
    let t = raw
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    let has = |ws: &[&str]| ws.iter().any(|w| t.starts_with(w));
    let s = if t == "open" || t == "todo" {
        "open"
    } else if has(&[
        "done", "closed", "complete", "fixed", "merged", "resolved", "shipped", "landed",
    ]) {
        "done"
    } else if has(&[
        "dropped",
        "cancel",
        "wontfix",
        "won't",
        "superseded",
        "rejected",
        "obsolete",
        "abandon",
    ]) {
        "dropped"
    } else if has(&["blocked"]) {
        "blocked"
    } else if has(&["waiting", "hold", "on hold", "paused"]) {
        "waiting"
    } else if has(&["in review", "in-review", "review"]) {
        "in-review"
    } else if has(&["needs", "need ", "input"]) {
        "needs-input"
    } else if has(&[
        "in progress",
        "in-progress",
        "started",
        "running",
        "doing",
        "wip",
        "active",
        "partial",
    ]) {
        "running"
    } else {
        return None;
    };
    Some(s)
}

/// RAW (the first word of a DEFERRED row's status cell or entry bullet) as one of [`STATUSES`]: `open` is open;
/// `fixed closed done decided mitigated` are done; `dropped moot` dropped; any other word is open (an item is never
/// hidden by a word this does not know).
pub fn normalize_deferred(raw: &str) -> String {
    let w = raw
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    match w.as_str() {
        "fixed" | "closed" | "done" | "decided" | "mitigated" => "done",
        "dropped" | "moot" => "dropped",
        _ => "open",
    }
    .to_string()
}

fn is_step_line(l: &str) -> Option<bool> {
    let t = l.trim_start();
    let t = t.strip_prefix(['-', '*', '+'])?.strip_prefix(' ')?;
    if t.starts_with("[ ]") {
        Some(false)
    } else if t.starts_with("[x]") || t.starts_with("[X]") {
        Some(true)
    } else {
        None
    }
}

/// The status PIECE (an entity of KIND with ROLE and raw text BODY) says in its text, when the text says one.
pub fn status_of(kind: &str, role: &str, body: &str) -> Option<String> {
    match (kind, role) {
        ("todo", "row") => {
            let first: String = body.lines().next().unwrap_or("").into();
            // a row of several lines: the cells of the lines joined
            let joined = body.replace('\n', " ");
            let cells = table::split_cells(if first.trim_end().ends_with('|') {
                &first
            } else {
                &joined
            });
            cells.get(3).map(|c| normalize_deferred(c))
        }
        ("todo", "entry") => {
            let w = crate::deferred::status_word(body).map_or("", |r| &body[r]);
            Some(normalize_deferred(w))
        }
        ("task", "item") => {
            let line = body.lines().next().unwrap_or("");
            let rest = line.trim_start_matches('*').trim_start();
            let word = rest.split_whitespace().next()?;
            crate::org::is_default_keyword(word).then(|| normalize(word))
        }
        ("spec" | "decision", "head") => crate::spec::parse(body)
            .status
            .map(|w| crate::import::spec_status(&w)),
        ("task", "task") => {
            // the status line wins over the ticks (`review` is `in-review`); a word that is no status stays text and
            // the ticks decide
            if let Some(l) = status_line(body)
                && let Ok(s) = adopt_status(&l.word)
            {
                return Some(s.to_owned());
            }
            let steps: Vec<bool> = boxes(&body[..own_end(body)])
                .filter_map(|(_, step)| step)
                .collect();
            Some(if !steps.is_empty() && steps.iter().all(|d| *d) {
                "done".into()
            } else {
                "open".into()
            })
        }
        _ => None,
    }
}

fn org_keyword(status: &str) -> &'static str {
    match status {
        "done" => "DONE",
        "dropped" => "CANCELLED",
        "running" => "STARTED",
        "waiting" | "blocked" | "needs-input" => "WAITING",
        "in-review" => "REVIEW",
        _ => "TODO",
    }
}

/// The plan task piece RAW with its status set to STATUS and, when REASON is given, the line's reason; `None`: the text
/// already says it, or STATUS is no graph status.  A status a tick cannot say goes into the line; `open` and `done`
/// (with steps to tick) go back to the ticks.  A line with a reason is never taken out: only its word changes, and
/// only REASON replaces its reason.
pub fn task_with_status(raw: &str, status: &str, reason: Option<&str>) -> Option<String> {
    if !STATUSES.contains(&status)
        || (reason.is_none() && status_of("task", "task", raw).as_deref() == Some(status))
    {
        return None;
    }
    let old = status_line(raw).map_or_else(String::new, |l| kept_reason(raw, &l));
    let reason = reason.unwrap_or(&old);
    let steps: Vec<bool> = boxes(raw.split_at(own_end(raw)).0)
        .filter_map(|(_, step)| step)
        .collect();
    let out = match status {
        // a line with a reason keeps it: a word that is no state is rewritten to the state it means
        "open" if !reason.is_empty() => reworded(raw, "open", reason),
        "open" => {
            let bare = with_line(raw, None);
            if !steps.is_empty() && steps.iter().all(|d| *d) {
                with_ticks(&bare, false)
            } else {
                bare
            }
        }
        "done" if !steps.is_empty() && reason.is_empty() => with_ticks(&with_line(raw, None), true),
        "done" if !steps.is_empty() => with_ticks(&reworded(raw, "done", reason), true),
        s => reworded(raw, s, reason),
    };
    (out != raw).then_some(out)
}

/// BODY with its status set to STATUS, when the piece's text can say it (a DEFERRED row's status cell, an Org
/// keyword, a plan task's ticks) and the text does not already.  `None`: nothing to change.
pub fn with_status(kind: &str, role: &str, body: &str, status: &str) -> Option<String> {
    if status_of(kind, role, body).as_deref() == Some(status) {
        return None;
    }
    match (kind, role) {
        ("todo", "row") => {
            if body.lines().count() != 1 {
                return None;
            }
            let (text, nl) = match body.strip_suffix('\n') {
                Some(t) => (t, "\n"),
                None => (body, ""),
            };
            let trimmed = text.trim_end();
            let tail = &text[trimmed.len()..];
            let inner = trimmed.strip_suffix('|').unwrap_or(trimmed);
            let closed = inner.len() != trimmed.len();
            // the last unescaped pipe before the status cell
            let mut cut = None;
            let mut esc = false;
            for (i, c) in inner.char_indices() {
                if c == '|' && !esc {
                    cut = Some(i);
                }
                esc = c == '\\' && !esc;
            }
            let cut = cut?;
            Some(format!(
                "{}| {status}{}{tail}{nl}",
                &inner[..cut],
                if closed { " |" } else { "" }
            ))
        }
        ("todo", "entry") => {
            let r = crate::deferred::status_word(body)?;
            Some(format!("{}{status}{}", &body[..r.start], &body[r.end..]))
        }
        ("task", "item") => {
            let (first, rest) = match body.split_once('\n') {
                Some((f, r)) => (f, format!("\n{r}")),
                None => (body, String::new()),
            };
            let stars = first.len() - first.trim_start_matches('*').len();
            let after = first[stars..].trim_start();
            let has_kw = after
                .split_whitespace()
                .next()
                .is_some_and(crate::org::is_default_keyword);
            // a keyword of the file's own (`#+TODO: … BLOCKED`) is not ours to rewrite
            if !has_kw
                && after
                    .split_whitespace()
                    .next()
                    .is_some_and(|w| w.len() > 1 && w.chars().all(|c| c.is_ascii_uppercase()))
            {
                return None;
            }
            let title = if has_kw {
                after.split_once(char::is_whitespace).map_or("", |x| x.1)
            } else {
                after
            };
            let kw = org_keyword(status);
            let sp = if title.is_empty() { "" } else { " " };
            Some(format!("{} {kw}{sp}{title}{rest}", &first[..stars]))
        }
        ("spec" | "decision", "head") => {
            // a head with no status line of its own (front matter, or none) is left alone
            if !crate::spec::has_status_line(body) {
                return None;
            }
            let word = match (status, kind) {
                ("done", "spec") => "approved",
                ("done", _) => "accepted",
                ("dropped", _) => "superseded",
                _ => "proposed",
            };
            Some(crate::spec::with_status(body, word))
        }
        ("task", "task") => task_with_status(body, status, None),
        _ => None,
    }
}
