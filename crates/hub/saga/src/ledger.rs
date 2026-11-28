//! Ledgers (`<plan>.ledger.md`): a header and `##` sections, each tied to a task when its heading names one
//! (`## Task 0 (manager)`, `## Library evaluation (Task 5 step 1)`).  Byte-exact like plans.

use crate::md;
use crate::plan::split;

/// `heading` is the raw heading line with its terminator, `body` everything after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerSection {
    pub task: Option<String>,
    pub heading: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerDoc {
    /// Everything before the first section (the title and intro, level-1 headings included).
    pub header: String,
    pub sections: Vec<LedgerSection>,
}

pub fn parse(text: &str) -> LedgerDoc {
    let mut cuts = split(text, |t| md::task_heading(t).is_some());
    let leading = cuts.iter().take_while(|(h, _)| h.level == 1).count();
    cuts.drain(..leading);
    let header_end = cuts.first().map_or(text.len(), |(h, _)| h.start);
    let sections = cuts
        .into_iter()
        .map(|(h, span)| LedgerSection {
            task: md::task_mentioned(&h.text).map(str::to_string),
            heading: text[h.start..h.line_end].to_string(),
            body: text[h.line_end..span.end].to_string(),
        })
        .collect();
    LedgerDoc {
        header: text[..header_end].to_string(),
        sections,
    }
}

pub fn render(doc: &LedgerDoc) -> String {
    let mut out = doc.header.clone();
    for s in &doc.sections {
        out.push_str(&s.heading);
        out.push_str(&s.body);
    }
    out
}

/// One file a ledger's moved-file map moved: `from` to `to` in WAVE (the `## Wave …` section it is under; empty
/// outside one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub from: String,
    pub to: String,
    pub wave: String,
}

/// The files TEXT's moved-file maps move: in every bullet that starts with `Moved` (and the bullets under it), each
/// run of backticked paths before `->` or `→` goes to the backticked path after it (a folder, ending in `/`, keeps
/// each file's name).  A span with a brace or `::` in it is no path and is skipped.
pub fn moves(text: &str) -> Vec<Moved> {
    let mut out = Vec::new();
    let mut wave = String::new();
    // the bullets: (indent, text joined over its continuation lines)
    let mut bullets: Vec<(usize, String, String)> = Vec::new();
    for line in text.lines() {
        let indent = line.len() - line.trim_start().len();
        let t = line.trim();
        if let Some(h) = t.strip_prefix("## ") {
            wave = h
                .strip_prefix("Wave ")
                .map(|w| {
                    let end = [" —", " –", " (", ":"]
                        .iter()
                        .filter_map(|m| w.find(m))
                        .min()
                        .unwrap_or(w.len());
                    format!("Wave {}", w[..end].trim())
                })
                .unwrap_or_default();
            continue;
        }
        if let Some(b) = t.strip_prefix("- ") {
            bullets.push((indent, b.to_owned(), wave.clone()));
        } else if !t.is_empty()
            && indent > 0
            && let Some(last) = bullets.last_mut()
        {
            last.1.push(' ');
            last.1.push_str(t);
        } else if t.is_empty() {
            // a blank line ends the bullet list's continuation
            bullets.push((0, String::new(), wave.clone()));
        }
    }
    let mut moved_at: Option<usize> = None;
    for (indent, b, w) in &bullets {
        if moved_at.is_some_and(|m| *indent <= m) || b.is_empty() {
            moved_at = None;
        }
        if b.starts_with("Moved") {
            moved_at = Some(*indent);
        }
        if moved_at.is_some() {
            out.extend(moves_in(b, w));
        }
    }
    out
}

/// The moves one bullet's text B names.
fn moves_in(b: &str, wave: &str) -> Vec<Moved> {
    // the backticked spans and the text between them
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while let Some(s) = b[at..].find('`') {
        let start = at + s + 1;
        let Some(e) = b[start..].find('`') else { break };
        spans.push((start, start + e));
        at = start + e + 1;
    }
    let text = |i: usize| &b[spans[i].0..spans[i].1];
    let gap = |i: usize| &b[spans[i - 1].1 + 1..spans[i].0 - 1];
    let path = |s: &str| !s.is_empty() && !s.contains(['{', '}', ' ']) && !s.contains("::");
    let mut out = Vec::new();
    for i in 1..spans.len() {
        if !matches!(gap(i).trim(), "->" | "→") || !path(text(i)) {
            continue;
        }
        let to = text(i);
        let mut group = Vec::new();
        let mut j = i - 1;
        loop {
            let from = text(j);
            if path(from) {
                let to = if to.ends_with('/') {
                    format!("{to}{}", from.rsplit('/').next().unwrap_or(from))
                } else {
                    to.to_owned()
                };
                group.push(Moved {
                    from: from.to_owned(),
                    to,
                    wave: wave.to_owned(),
                });
            }
            if j == 0 || !matches!(gap(j).trim(), "," | "and" | ", and") {
                break;
            }
            j -= 1;
        }
        out.extend(group.into_iter().rev());
    }
    out
}

/// A line of a ledger that says tasks are done: `Task 7: complete (commits a1b2c3d..e4f5a6b, tests: ...)`,
/// `Task 3-5: complete (commit 1234567 ...)`, `Task 22b: complete`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoneMark {
    /// The task numbers it covers, in order (`3-5` → 3, 4, 5; `22b` → one).
    pub tasks: Vec<String>,
    /// The commits it names, as written: a range's two ends, or the one commit.
    pub commits: Vec<String>,
}

/// The tasks a ledger's text marks complete.
pub fn done_marks(text: &str) -> Vec<DoneMark> {
    text.lines().filter_map(done_mark).collect()
}

fn is_sha(s: &str) -> bool {
    (4..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn done_mark(line: &str) -> Option<DoneMark> {
    let rest = line.strip_prefix("Task ")?;
    let (head, tail) = rest.split_once(": complete")?;
    let tasks = match head.split_once('-') {
        Some((a, b))
            if a.bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit()) =>
        {
            let (a, b): (u32, u32) = (a.parse().ok()?, b.parse().ok()?);
            (a..=b.max(a)).map(|n| n.to_string()).collect()
        }
        _ if !head.is_empty() && head.bytes().all(|c| c.is_ascii_alphanumeric()) => {
            vec![head.to_string()]
        }
        _ => return None,
    };
    let mut commits = Vec::new();
    if let Some(at) = tail.find("commit") {
        let after = tail[at..].trim_start_matches(|c: char| c.is_ascii_alphabetic());
        let word: String = after
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_hexdigit() || *c == '.')
            .collect();
        commits.extend(word.split("..").filter(|s| is_sha(s)).map(str::to_string));
    }
    Some(DoneMark { tasks, commits })
}
