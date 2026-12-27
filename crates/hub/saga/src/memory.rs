//! A memory's mirror (work tracking §5.12): `kb/memory/<name>.md` parsed into fields once, and rendered back as the
//! same bytes; `MEMORY.md` rendered as the short index, rules first.
//!
//! A file is a front matter (`name`, `description`, then a `metadata` block with `type` and what the harness keeps) and
//! a body. The body is text; the front matter lines are kept in order ([`Front`]), so a file that is read and rendered
//! again is byte-for-byte the same.

use crate::record::ParseProblem;

/// One line of a front matter. The three the record owns are fields; every other line is kept as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Front {
    /// `name: X`
    Name,
    /// `description: RAW`, RAW as written (it may be quoted).
    Description(String),
    /// `  type: X`, inside the metadata block.
    Type,
    /// Any other line.
    Raw(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryFields {
    pub name: String,
    pub description: String,
    /// `user`, `feedback`, `project` or `reference`.
    pub mem_type: String,
    pub body: String,
    /// The front matter's lines in order; empty for a memory that has no file yet (the render makes them).
    pub front: Vec<Front>,
    /// A line `metadata` keeps for a new memory: `originSessionId` and the like, each `key: value`.
    pub extra_metadata: Vec<String>,
}

/// The types a memory may have.
pub const TYPES: &[&str] = &["user", "feedback", "project", "reference"];

fn problem(path: &str, line: u32, message: impl Into<String>) -> ParseProblem {
    ParseProblem {
        file: path.to_owned(),
        task: None,
        line,
        message: message.into(),
    }
}

/// A YAML scalar as text: a double-quoted one unescaped, any other as it is.
fn unquote(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let mut out = String::new();
        let mut chars = t[1..t.len() - 1].chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some(o) => out.push(o),
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else {
        t.to_owned()
    }
}

/// TEXT as a double-quoted YAML scalar.
fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The file at PATH as a memory: its front matter and its body. A file with no front matter, no `name`, no
/// `description` or no valid `type` is a problem that names it.
pub fn parse_memory(text: &str, path: &str) -> Result<MemoryFields, Vec<ParseProblem>> {
    let Some(rest) = text.strip_prefix("---\n") else {
        return Err(vec![problem(
            path,
            1,
            "a memory file starts with a front matter (`---`, `name`, `description`, `metadata`, `---`)",
        )]);
    };
    let mut front = Vec::new();
    let (mut name, mut description, mut mem_type) = (None, None, None);
    let mut offset = 0;
    let mut closed = false;
    let mut lineno = 1_u32;
    for line in rest.split_inclusive('\n') {
        lineno += 1;
        offset += line.len();
        let bare = line.strip_suffix('\n').unwrap_or(line);
        if bare == "---" {
            closed = true;
            break;
        }
        if let Some(v) = bare.strip_prefix("name: ") {
            name = Some(v.trim().to_owned());
            front.push(Front::Name);
        } else if let Some(v) = bare.strip_prefix("description: ") {
            description = Some(unquote(v));
            front.push(Front::Description(v.to_owned()));
        } else if let Some(v) = bare.strip_prefix("  type: ") {
            mem_type = Some(v.trim().to_owned());
            front.push(Front::Type);
        } else {
            front.push(Front::Raw(bare.to_owned()));
        }
    }
    let mut problems = Vec::new();
    if !closed {
        problems.push(problem(
            path,
            lineno,
            "the front matter has no closing `---`",
        ));
    }
    if name.as_deref().is_none_or(str::is_empty) {
        problems.push(problem(path, 1, "the front matter has no `name`"));
    }
    if description.as_deref().is_none_or(str::is_empty) {
        problems.push(problem(path, 1, "the front matter has no `description`"));
    }
    match mem_type.as_deref() {
        Some(t) if TYPES.contains(&t) => {}
        other => problems.push(problem(
            path,
            1,
            format!(
                "the metadata's `type` is {other:?}: it is one of user, feedback, project or reference"
            ),
        )),
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(MemoryFields {
        name: name.unwrap_or_default(),
        description: description.unwrap_or_default(),
        mem_type: mem_type.unwrap_or_default(),
        body: rest[offset..].to_owned(),
        front,
        extra_metadata: Vec::new(),
    })
}

/// The memory as a file. Fields read from a file render as that file; a field that changed since (the name, the
/// description, the type) is written as it is now, and a new memory gets the lines a file has.
pub fn render_memory(m: &MemoryFields) -> String {
    let mut out = String::from("---\n");
    if m.front.is_empty() {
        out.push_str(&format!("name: {}\n", m.name));
        out.push_str(&format!("description: {}\n", quote(&m.description)));
        out.push_str("metadata:\n  node_type: memory\n");
        out.push_str(&format!("  type: {}\n", m.mem_type));
        for l in &m.extra_metadata {
            out.push_str(&format!("  {l}\n"));
        }
    } else {
        for l in &m.front {
            match l {
                Front::Name => out.push_str(&format!("name: {}\n", m.name)),
                Front::Description(raw) => {
                    if unquote(raw) == m.description {
                        out.push_str(&format!("description: {raw}\n"));
                    } else {
                        out.push_str(&format!("description: {}\n", quote(&m.description)));
                    }
                }
                Front::Type => out.push_str(&format!("  type: {}\n", m.mem_type)),
                Front::Raw(t) => {
                    out.push_str(t);
                    out.push('\n');
                }
            }
        }
    }
    out.push_str("---\n");
    out.push_str(&m.body);
    out
}

/// How much a memory outranks another in the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rank {
    Rule,
    Fact,
}

/// One line of the index.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexLine {
    pub name: String,
    pub description: String,
    pub rank: Rank,
    /// The section a fact is listed under.
    pub section: String,
    /// When the memory last changed (seconds since the epoch); newer first.
    pub at: f64,
}

/// What a harness loads of `MEMORY.md`: 200 lines or 25 KB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexCap {
    pub lines: usize,
    pub bytes: usize,
}

impl Default for IndexCap {
    fn default() -> Self {
        IndexCap {
            lines: 200,
            bytes: 25_600,
        }
    }
}

fn index_text(lines: &[&IndexLine], left_out: usize) -> String {
    let mut out = String::from("# Memory index\n");
    let entry = |l: &IndexLine| format!("- [{n}]({n}.md) — {d}\n", n = l.name, d = l.description);
    let mut rules: Vec<&&IndexLine> = lines.iter().filter(|l| l.rank == Rank::Rule).collect();
    rules.sort_by(|a, b| b.at.total_cmp(&a.at).then(a.name.cmp(&b.name)));
    if !rules.is_empty() {
        out.push_str("\n## Rules\n");
        for l in rules {
            out.push_str(&entry(l));
        }
    }
    let mut sections: Vec<(&str, f64)> = Vec::new();
    for l in lines.iter().filter(|l| l.rank == Rank::Fact) {
        match sections.iter_mut().find(|(s, _)| *s == l.section) {
            Some((_, at)) => *at = at.max(l.at),
            None => sections.push((&l.section, l.at)),
        }
    }
    sections.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
    for (s, _) in sections {
        out.push_str(&format!("\n## {s}\n"));
        let mut facts: Vec<&&IndexLine> = lines
            .iter()
            .filter(|l| l.rank == Rank::Fact && l.section == s)
            .collect();
        facts.sort_by(|a, b| b.at.total_cmp(&a.at).then(a.name.cmp(&b.name)));
        for l in facts {
            out.push_str(&entry(l));
        }
    }
    if left_out > 0 {
        out.push_str(&format!(
            "\n{left_out} more facts are not listed here: ask `memory op=recall`.\n"
        ));
    }
    out
}

/// `MEMORY.md` from LINES: every rule first, then the facts by section, newest first. When the text is over CAP, the
/// oldest facts are left out until it fits, and the last line says how many; a rule is never left out.
pub fn render_memory_index(lines: &[IndexLine], cap: IndexCap) -> String {
    let mut kept: Vec<&IndexLine> = lines.iter().collect();
    // facts, oldest first: these go first
    let mut order: Vec<usize> = (0..kept.len())
        .filter(|i| kept[*i].rank == Rank::Fact)
        .collect();
    order.sort_by(|a, b| {
        kept[*a]
            .at
            .total_cmp(&kept[*b].at)
            .then(kept[*b].name.cmp(&kept[*a].name))
    });
    let fits = |t: &str| t.lines().count() <= cap.lines && t.len() <= cap.bytes;
    let mut text = index_text(&kept, 0);
    let mut dropped = 0;
    let mut gone: Vec<usize> = Vec::new();
    for i in order {
        if fits(&text) {
            break;
        }
        gone.push(i);
        dropped += 1;
        let now: Vec<&IndexLine> = kept
            .iter()
            .enumerate()
            .filter(|(j, _)| !gone.contains(j))
            .map(|(_, l)| *l)
            .collect();
        text = index_text(&now, dropped);
    }
    if dropped > 0 {
        kept = kept
            .into_iter()
            .enumerate()
            .filter(|(j, _)| !gone.contains(j))
            .map(|(_, l)| l)
            .collect();
        text = index_text(&kept, dropped);
    }
    text
}
