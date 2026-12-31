//! The short forms of the `code` tool's answers: the outline with its fields folded into their types, the counts and file
//! lists of a search for words, and the footers that are said only when something is not normal. Pure.

use std::collections::{BTreeMap, BTreeSet};

use runstav::methods::search as w;

use super::{Marks, Types, caution, handle_tail, nothing, notice_line, source_mark};

/// The most characters of a definition's doc line in a row.
pub(super) const DOC_SHOWN: usize = 80;
/// The most characters of a signature in a row.
const SIG_SHOWN: usize = 160;
/// An outline with more rows than this shows its impls, traits and modules closed.
const OUTLINE_ROWS: usize = 150;
/// The most characters of a matching line, and how many of them stand before the hit when it is cut.
const LINE_SHOWN: usize = 200;
const BEFORE_HIT: usize = 60;

/// TEXT, a matching line, with no leading spaces. A line of more than [`LINE_SHOWN`] characters is cut around the hit,
/// which starts at byte COL of TEXT: each cut side is marked with `…`.
pub(super) fn around(text: &str, col: u32) -> String {
    let trimmed = text.trim_start();
    let count = trimmed.chars().count();
    if count <= LINE_SHOWN {
        return trimmed.to_owned();
    }
    let at = (col as usize).saturating_sub(text.len() - trimmed.len());
    let hit = trimmed.char_indices().take_while(|(i, _)| *i < at).count();
    let from = hit.saturating_sub(BEFORE_HIT).min(count - LINE_SHOWN);
    let shown: String = trimmed.chars().skip(from).take(LINE_SHOWN).collect();
    format!(
        "{}{shown}{}",
        if from > 0 { "…" } else { "" },
        if from + LINE_SHOWN < count { "…" } else { "" }
    )
}

/// The line with PATH before the rows of its file, once for each run of them; none for the path NAMED, which the call
/// gave.
pub(super) fn heading<'a>(
    out: &mut String,
    last: &mut &'a str,
    path: &'a str,
    named: Option<&str>,
) {
    if *last != path {
        *last = path;
        if named != Some(path) {
            out.push_str(path);
            out.push('\n');
        }
    }
}

/// `LINE:text` of an exact hit, under the path line of its file.
pub(super) fn hit_row(e: &w::ExactHit) -> String {
    format!(
        "{}:{}{}\n",
        e.line,
        around(&e.text, e.col),
        source_mark(e.source)
    )
}

/// One name's head line and its using files.
pub(super) fn usage_lines(
    out: &mut String,
    name: &str,
    (defined, usages): (&[w::SymbolHit], &[w::Usage]),
    fresh: &w::Fresh,
    marks: Marks<'_>,
    types: &Types,
) {
    let defined = if defined.is_empty() {
        "no definition in the index".to_string()
    } else {
        let places: Vec<String> = defined
            .iter()
            .map(|d| format!("{}:{}-{}", d.path, d.line_start, d.line_end))
            .collect();
        format!("defined at {}", places.join(", "))
    };
    out.push_str(&format!("{name}: {defined}; {}\n", types.head()));
    if usages.is_empty() {
        out.push_str(&nothing(&fresh.view, "no usages"));
    }
    let mut last = "";
    for u in usages {
        if marks.is_none() && !u.text.is_empty() && u.text.len() == u.lines.len() {
            usage_rows(out, &mut last, u, name, types);
            continue;
        }
        let lines: Vec<String> = u.lines.iter().map(u32::to_string).collect();
        out.push_str(&format!(
            "{}:{}  in {}  ×{}  [lines {}]{}{}{}\n",
            u.path,
            u.line,
            u.enclosing.as_deref().unwrap_or("(top level)"),
            u.n,
            lines.join(", "),
            types.mark(&u.path, u.line),
            source_mark(u.source),
            handle_tail(marks, &u.path, None, u.line, u.line)
        ));
    }
}

/// The rows of the uses of NAME in one file under its path line: `LINE:text`, the definition around the first of them,
/// and how many uses there are beyond the lines shown.
pub(super) fn usage_rows<'a>(
    out: &mut String,
    last: &mut &'a str,
    u: &'a w::Usage,
    name: &str,
    types: &Types,
) {
    heading(out, last, &u.path, None);
    let mut of = u.enclosing.as_deref();
    for (line, text) in u.lines.iter().zip(&u.text) {
        let col = text.find(name).unwrap_or(0) as u32;
        out.push_str(&format!(
            "{line}:{}{}{}",
            around(text, col),
            types.mark(&u.path, *line),
            source_mark(u.source)
        ));
        if let Some(of) = of.take() {
            out.push_str(&format!("  in {of}"));
        }
        out.push('\n');
    }
    let rest = (u.n as usize).saturating_sub(u.lines.len());
    if rest > 0 {
        // the step to them, once in an answer
        let step = match out.contains("more uses in this file:") {
            true => String::new(),
            false => format!(
                ": code op=search {{text: \"{name}\", path: \"{}\"}}",
                u.path
            ),
        };
        out.push_str(&format!("… {rest} more uses in this file{step}\n"));
    }
}

/// Whether SIG says what KIND it is.
fn says_kind(sig: &str, kind: &str) -> bool {
    let words: &[&str] = match kind {
        "function" | "method" => &["fn", "def", "func", "function"],
        "module" => &["mod", "module", "namespace"],
        "constant" => &["const", "static"],
        "macro" => &["macro_rules!", "macro"],
        // a Markdown heading shows its `#`
        "heading" if sig.starts_with('#') => return true,
        other => {
            return sig
                .split(|c: char| !c.is_alphanumeric())
                .any(|w| w == other);
        }
    };
    sig.split(|c: char| !(c.is_alphanumeric() || c == '!' || c == '_'))
        .any(|w| words.contains(&w))
}

/// S, cut to MOST characters with `…` when it is longer.
pub(super) fn cut_to(s: &str, most: usize) -> String {
    match s.char_indices().nth(most) {
        None => s.to_owned(),
        Some(_) => {
            let end = s.char_indices().nth(most - 1).map_or(s.len(), |(i, _)| i);
            format!("{}…", &s[..end])
        }
    }
}

/// Whether the view of an answer says something that is not normal: it lags, it answers in place of the worktree, or
/// the editor has a text that no one can read.
fn view_to_say(view: &w::QueryView) -> bool {
    !view.lags.is_empty() || view.unplaced != 0 || view.in_place_of().is_some()
}

/// The footer about the view of a search answer; nothing when it is normal.
pub(super) fn view_footer(view: &w::QueryView) -> String {
    if view_to_say(view) {
        view.line()
    } else {
        String::new()
    }
}

/// The footer about the vectors; nothing for `vectors: current (…)` with no notice.
pub(super) fn vectors_footer(line: &str) -> &str {
    if line.starts_with("vectors: current (") && !line.contains("); ") {
        ""
    } else {
        line
    }
}

/// The last line of a structural answer of the user's CLI: the view line (the commits, and `exact` or what lags), then
/// the files tier 1 still has to index, if any.
pub fn fresh_line(f: &w::Fresh) -> String {
    let view = f.view.line();
    let view = match f.overlay_files {
        0 => view,
        1 => format!("{view}; 1 overlay file: no vectors"),
        n => format!("{view}; {n} overlay files: no vectors"),
    };
    match f.files_pending {
        0 => view,
        n => format!("{view}; index: {n} files waiting to be indexed"),
    }
}

/// Adds the footer line and then the NOTICE to a structural answer. The user's answer (FULL) always has the line; an
/// agent's has it only when the view says something that is not normal or files wait to be indexed.
pub(super) fn end_structural(out: &mut String, fresh: &w::Fresh, notice: Option<&str>, full: bool) {
    if full || view_to_say(&fresh.view) || fresh.files_pending != 0 {
        out.push('\n');
        out.push_str(&fresh_line(fresh));
        out.push('\n');
    }
    out.push_str(&notice_line(notice));
}

/// What of an outline is shown.
#[derive(Clone, Copy, Debug, Default)]
pub struct OutlineView<'a> {
    /// Fields, variants and imports as rows of their own.
    pub members: bool,
    /// Only the definition of this name and what is in it.
    pub within: Option<&'a str>,
}

/// Whether KIND is a part of a type or a list that a row says as a count.
fn part(kind: &str) -> bool {
    matches!(
        kind,
        "field"
            | "variant"
            | "enum_variant"
            | "enum_member"
            | "property"
            | "member"
            | "import"
            | "use"
    )
}

/// Whether KIND holds other definitions that a long outline closes.
fn holder(kind: &str) -> bool {
    matches!(
        kind,
        "impl" | "trait" | "module" | "class" | "namespace" | "interface" | "object" | "extension"
    )
}

/// `5 fields, 1 import` of COUNTS.
fn counted(counts: &BTreeMap<&str, usize>) -> String {
    counts
        .iter()
        .map(|(kind, n)| {
            let kind = kind.replace('_', " ");
            match (*n, kind.strip_suffix('y')) {
                (1, _) => format!("1 {kind}"),
                (n, Some(stem)) => format!("{n} {stem}ies"),
                (n, None) => format!("{n} {kind}s"),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The place of the definition around each entry: the nearest one before it with a smaller depth.
fn parents(entries: &[w::OutlineEntry]) -> Vec<Option<usize>> {
    let mut open: Vec<usize> = Vec::new();
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            while open.last().is_some_and(|&p| entries[p].depth >= e.depth) {
                open.pop();
            }
            let parent = open.last().copied();
            open.push(i);
            parent
        })
        .collect()
}

/// Whether the entry at I, or a definition around it, has the name NAME.
fn inside(entries: &[w::OutlineEntry], parent: &[Option<usize>], i: usize, name: &str) -> bool {
    std::iter::successors(Some(i), |&i| parent[i]).any(|i| entries[i].name == name)
}

/// `search/outline`'s text answer: the path and language once, then a line per definition, indented by its depth. The
/// fields, variants and imports are counts in the row of the definition around them (unless VIEW asks for them), a long
/// outline shows its impls, traits and modules closed, and VIEW can open one.
pub fn render_outline_view(
    a: &w::OutlineAnswer,
    marks: Marks<'_>,
    view: OutlineView<'_>,
) -> String {
    let head = format!("{} ({}){}\n", a.path, a.lang, source_mark(a.source));
    let mut out = if a.entries.is_empty() {
        head + &nothing(&a.fresh.view, "no definitions")
    } else {
        caution(&a.fresh.view) + &head
    };
    let entries = &a.entries;
    let parent = parents(entries);
    let members = view.members || view.within.is_some();
    // the entries that can be rows, and the counts of the parts that are not
    let mut rows = Vec::new();
    let mut counts: BTreeMap<Option<usize>, BTreeMap<&str, usize>> = BTreeMap::new();
    for (i, e) in entries.iter().enumerate() {
        if view
            .within
            .is_some_and(|name| !inside(entries, &parent, i, name))
        {
            continue;
        }
        if !members && part(&e.kind) {
            let of =
                std::iter::successors(parent[i], |&p| parent[p]).find(|&p| !part(&entries[p].kind));
            *counts.entry(of).or_default().entry(&e.kind).or_default() += 1;
        } else {
            rows.push(i);
        }
    }
    // a long outline: what is in an impl, a trait or a module is a count in its row
    let mut closed = BTreeSet::new();
    if view.within.is_none() && rows.len() > OUTLINE_ROWS {
        rows.retain(|&i| {
            let around = std::iter::successors(parent[i], |&p| parent[p])
                .filter(|&p| holder(&entries[p].kind))
                .last();
            match around {
                Some(p) => {
                    closed.insert(p);
                    if parent[i] == Some(p) {
                        *counts
                            .entry(Some(p))
                            .or_default()
                            .entry(&entries[i].kind)
                            .or_default() += 1;
                    }
                    false
                }
                None => true,
            }
        });
    }
    for i in rows {
        let e = &entries[i];
        let shown = cut_to(if e.sig.is_empty() { &e.name } else { &e.sig }, SIG_SHOWN);
        let kind = match says_kind(&shown, &e.kind) {
            true => String::new(),
            false => format!("{} ", e.kind),
        };
        let end = match e.line_end > e.line_start {
            true => format!("-{}", e.line_end),
            false => String::new(),
        };
        out.push_str(&format!(
            "{}{}{end} {kind}{shown}{}{}{}\n",
            " ".repeat(e.depth as usize),
            e.line_start,
            counts
                .get(&Some(i))
                .map_or(String::new(), |c| format!(" ({})", counted(c))),
            e.doc1
                .as_ref()
                .map_or(String::new(), |d| format!("  — {}", cut_to(d, DOC_SHOWN))),
            handle_tail(marks, &a.path, Some(&e.name), e.line_start, e.line_end)
        ));
    }
    if let Some(c) = counts.get(&None) {
        out.push_str(&format!(
            "and {} (`members: true` lists them)\n",
            counted(c)
        ));
    }
    if let Some(p) = closed.first() {
        out.push_str(&format!(
            "a long outline: inside {} impls, traits or modules are counts only; `within: \"{}\"` opens one\n",
            closed.len(),
            entries[*p].name
        ));
    }
    if let Some(name) = view.within
        && !a.entries.is_empty()
        && !a.entries.iter().any(|e| e.name == name)
    {
        out.push_str(&format!("no definition named {name} in this file\n"));
    }
    end_structural(&mut out, &a.fresh, a.notice.as_deref(), false);
    out
}

/// What a search for words answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Wanted {
    Lines,
    Files,
    Count,
}

/// The most matching lines of one word that are listed.
const WORD_LINES: usize = 200;

/// The answer of a search for each of WORDS in turn (each with its exact matches), as WANTED says: the matching lines,
/// the files with their count of matching lines, or the counts alone. The lines of one file stand under one line with its
/// path (none for the path NAMED); PLACE, for a caller that needs a proof on each line, writes each line's whole place
/// instead. A text that is not the disk's is named in each form, and an answer that is not complete says so.
pub fn render_words(
    words: &[(String, w::QueryAnswer)],
    wanted: Wanted,
    place: Option<&dyn Fn(&w::ExactHit) -> String>,
    named: Option<&str>,
) -> String {
    let mut out = String::new();
    for (_, a) in words {
        add_once(&mut out, &caution(&a.view));
    }
    let several = words.len() > 1;
    for (word, a) in words {
        // one match of a line, in path and line order as the group is
        let mut seen = BTreeSet::new();
        let lines: Vec<&w::ExactHit> = a
            .exact
            .iter()
            .filter(|e| seen.insert((e.path.as_str(), e.line)))
            .collect();
        // each file with its count and the marks of its lines
        let mut files: Vec<(&str, usize, BTreeSet<&str>)> = Vec::new();
        for e in &lines {
            if files.last().is_none_or(|(path, ..)| *path != e.path) {
                files.push((&e.path, 0, BTreeSet::new()));
            }
            if let Some((_, n, marks)) = files.last_mut() {
                *n += 1;
                marks.extend(Some(source_mark(e.source)).filter(|m| !m.is_empty()));
            }
        }
        let floor = if a.complete { "" } else { "at least " };
        if wanted == Wanted::Count {
            if several {
                out.push_str(&format!("{word}: "));
            }
            if lines.is_empty() {
                out.push_str(&empty_line(a, "0 lines in 0 files"));
            } else {
                let marks: BTreeSet<&str> =
                    files.iter().flat_map(|f| f.2.iter().copied()).collect();
                out.push_str(&format!(
                    "{floor}{} lines in {} files{}\n",
                    lines.len(),
                    files.len(),
                    marks.into_iter().collect::<String>()
                ));
            }
        } else {
            if several {
                out.push_str(&format!("== {word}\n"));
            }
            if lines.is_empty() {
                out.push_str(&empty_line(a, "no results"));
            } else if wanted == Wanted::Files {
                for (path, n, marks) in &files {
                    let marks: String = marks.iter().copied().collect();
                    out.push_str(&format!("{path}:{n}{marks}\n"));
                }
            } else {
                let mut last = "";
                for e in lines.iter().take(WORD_LINES) {
                    match place {
                        Some(place) => out.push_str(&format!(
                            "{}: {}{}\n",
                            place(e),
                            e.text,
                            source_mark(e.source)
                        )),
                        None => {
                            heading(&mut out, &mut last, &e.path, named);
                            out.push_str(&hit_row(e));
                        }
                    }
                }
                if lines.len() > WORD_LINES {
                    let rest = &lines[WORD_LINES..];
                    let of: BTreeSet<&str> = rest.iter().map(|e| e.path.as_str()).collect();
                    out.push_str(&format!(
                        "… {} more matching lines in {} files (`answer: \"files\"` lists them)\n",
                        rest.len(),
                        of.len()
                    ));
                }
            }
        }
        if !a.complete && !lines.is_empty() {
            let why = w::not_known(&a.view.lags);
            out.push_str(&format!(
                "not complete: {}\n",
                why.as_deref()
                    .unwrap_or("there can be more matches than these; narrow `path`")
            ));
        }
    }
    let mut moved: BTreeSet<&str> = BTreeSet::new();
    moved.extend(
        words
            .iter()
            .flat_map(|(_, a)| a.moved.iter().map(String::as_str)),
    );
    if !moved.is_empty() {
        out.push_str(&format!(
            "changed since the index read them, past the read budget, not searched: {}\n",
            moved.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    // each word's answer has its own view and notices: each is said once
    let mut footers = String::new();
    for (_, a) in words {
        for line in left_out_lines(&a.left_out).split_inclusive('\n') {
            add_once(&mut footers, line);
        }
        add_once(&mut footers, &unmatched_line(&a.unmatched));
        let view = view_footer(&a.view);
        if !view.is_empty() {
            add_once(&mut footers, &format!("{view}\n"));
        }
        for n in a.notices.iter().filter(|n| n.kind == "deny-list") {
            add_once(&mut footers, &notice_line(Some(&n.detail)));
        }
    }
    out + &footers
}

/// The line of a search's answer with nothing in it: [`nothing`] with PLAIN, or that the path matches no file, which is
/// not the same as a text that is not there.
pub(super) fn empty_line(a: &w::QueryAnswer, plain: &str) -> String {
    if a.left_out.contains(&w::LeftOut::NoFile) {
        "no file of the index matches the path: nothing was searched\n".to_owned()
    } else {
        nothing(&a.view, plain)
    }
}

/// The lines that say what a search did not read ([`w::QueryAnswer::left_out`]): none for an answer that says nothing.
pub(super) fn left_out_lines(left_out: &[w::LeftOut]) -> String {
    left_out
        .iter()
        .map(|l| match l {
            // the first line of the answer says it ([`empty_line`])
            w::LeftOut::NoFile => "",
            w::LeftOut::Rules => {
                "not searched: files that rules leave out (`why` on a path names the rule)\n"
            }
            w::LeftOut::Ignored => {
                "not searched: dot paths and gitignored files (`include_ignored: true` searches them)\n"
            }
        })
        .collect()
}

/// The line that names the alternatives of a path with no file, none when each has one: what was found is of the others.
pub(super) fn unmatched_line(names: &[String]) -> String {
    if names.is_empty() {
        return String::new();
    }
    let names: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
    format!(
        "no file of the index matches {}: not searched\n",
        names.join(", ")
    )
}

/// Adds LINE to OUT when OUT does not hold it.
fn add_once(out: &mut String, line: &str) {
    if !out.contains(line) {
        out.push_str(line);
    }
}

/// `search/outline`'s text answer of the user's CLI: the path and language, then a line per definition, indented by its
/// depth.
pub fn render_outline(a: &w::OutlineAnswer) -> String {
    let head = format!("{} ({}){}\n", a.path, a.lang, source_mark(a.source));
    let mut out = if a.entries.is_empty() {
        head + &nothing(&a.fresh.view, "no definitions")
    } else {
        caution(&a.fresh.view) + &head
    };
    for e in &a.entries {
        out.push_str(&format!(
            "{}{}-{}  {}  {}{}\n",
            "  ".repeat(e.depth as usize),
            e.line_start,
            e.line_end,
            e.kind,
            if e.sig.is_empty() { &e.name } else { &e.sig },
            e.doc1
                .as_ref()
                .map_or(String::new(), |d| format!("  — {d}")),
        ));
    }
    end_structural(&mut out, &a.fresh, a.notice.as_deref(), true);
    out
}

#[cfg(test)]
mod cut_tests {
    #[test]
    fn a_cut_line_always_shows_the_hit() {
        for hit in [0, 70, 300, 640] {
            let text = format!("   {}HIT{}", "a".repeat(hit), "b".repeat(700 - hit));
            let shown = super::around(&text, hit as u32 + 3);
            assert!(shown.contains("HIT"), "at {hit}: {shown}");
            assert!(shown.chars().count() <= super::LINE_SHOWN + 2, "{shown}");
        }
    }
}
