//! TOML: the tables and the keys of a file as symbols, so that `outline` and `symbols` answer for a config file.
//!
//! A table (`[a.b]`, `[[a]]`; kind `table`) runs to the line before the next table. A key (`name = …`; kind `key`) runs
//! to the end of its value, which may run over lines (a multi-line string, an array or an inline table that is open).
//! A key nests under its table by the spans (the outline's rule), so root keys come first at depth 0. The scan is by
//! line and reads no more TOML than that: a file that is not valid TOML still has the tables and keys it shows. The
//! chunks are the plain text ones.

use super::{Chunk, Lines, Symbol};

/// The longest signature kept, in characters.
const SIG_MAX: usize = 200;

/// One table or key found: where its line starts, what it is called and how its first line reads.
struct Item {
    start: usize,
    table: bool,
    name: String,
    sig: String,
}

/// How many more brackets and braces S opens than it closes, outside quoted text and after no `#` comment.
fn open_delta(s: &str) -> i32 {
    let (mut delta, mut quote, mut escaped) = (0, None::<char>, false);
    for c in s.chars() {
        match quote {
            Some(q) => {
                if escaped {
                    escaped = false;
                } else if c == '\\' && q == '"' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => quote = Some(c),
                '[' | '{' => delta += 1,
                ']' | '}' => delta -= 1,
                '#' => break,
                _ => {}
            },
        }
    }
    delta
}

/// The tables and keys of TEXT as symbols; CHUNKS (the file's chunks) say which chunk holds each.
pub(super) fn symbols(text: &str, chunks: &[Chunk]) -> Vec<Symbol> {
    // every line: where it starts, where it ends (after its newline) and whether it has content (not blank, not a comment)
    let mut lines: Vec<(usize, usize, bool)> = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    let (mut multi, mut depth, mut at) = (None::<&str>, 0i32, 0usize);
    for line in text.split_inclusive('\n') {
        let (start, end) = (at, at + line.len());
        at = end;
        let t = line.trim();
        if let Some(delim) = multi {
            lines.push((start, end, true));
            if t.contains(delim) {
                multi = None;
            }
            continue;
        }
        if depth > 0 {
            lines.push((start, end, true));
            depth += open_delta(t);
            continue;
        }
        if t.is_empty() || t.starts_with('#') {
            lines.push((start, end, false));
            continue;
        }
        lines.push((start, end, true));
        if t.starts_with('[') {
            let (open, close) = if t.starts_with("[[") {
                ("[[", "]]")
            } else {
                ("[", "]")
            };
            let (name, sig) = match t[open.len()..].find(close) {
                Some(i) => (
                    t[open.len()..open.len() + i].trim(),
                    &t[..open.len() + i + close.len()],
                ),
                None => (t[open.len()..].trim(), t),
            };
            items.push(Item {
                start,
                table: true,
                name: name.to_string(),
                sig: sig.to_string(),
            });
        } else if let Some(eq) = t.find('=') {
            let name = t[..eq].trim().trim_matches(|c| c == '"' || c == '\'');
            let value = t[eq + 1..].trim();
            if let Some(delim) = ["\"\"\"", "'''"].into_iter().find(|d| value.starts_with(d)) {
                // a multi-line string, unless it closes on its own line
                if !value[3..].contains(delim) {
                    multi = Some(delim);
                }
            } else {
                depth = open_delta(value).max(0);
            }
            if !name.is_empty() {
                items.push(Item {
                    start,
                    table: false,
                    name: name.to_string(),
                    sig: t.chars().take(SIG_MAX).collect(),
                });
            }
        }
    }
    let index = Lines::new(text);
    let mut out = Vec::with_capacity(items.len());
    for (k, item) in items.iter().enumerate() {
        // a table ends before the next table, a key before the next table or key
        let bound = items[k + 1..]
            .iter()
            .find(|n| n.table || !item.table)
            .map(|n| n.start);
        let from = lines.partition_point(|l| l.0 < item.start);
        let upto = bound.map_or(lines.len(), |b| lines.partition_point(|l| l.0 < b));
        let end = lines[from..upto.max(from)]
            .iter()
            .rev()
            .find(|l| l.2)
            .map_or(item.start, |l| l.1);
        let chunk = chunks
            .iter()
            .rposition(|c| c.start as usize <= item.start)
            .unwrap_or(0);
        let kind = if item.table { "table" } else { "key" };
        out.push(Symbol {
            name: item.name.clone(),
            kind: kind.into(),
            start: item.start as u32,
            end: end as u32,
            chunk: chunk as u32,
            definer: kind.into(),
            doc1: None,
            line_start: index.line_of(item.start),
            line_end: index.line_of(end.saturating_sub(1).max(item.start)),
            sig: item.sig.clone(),
        });
    }
    out
}
