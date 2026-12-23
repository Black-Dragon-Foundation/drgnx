//! What a placeholder is in a string of a job's command or environment: the one rule of the pack reader, which refuses an
//! unknown one at its line, and of the runner, which expands them (docs/develop/forseti.md, "Placeholders"). Pure.
//!
//! - `{NAME}` where NAME is a word of lower-case letters and `-`, then optionally `:` or `.` and a name. A `$` before it
//!   changes nothing.
//! - `{{` and `}}` are a literal brace.
//! - Any other brace (`{}`, `${HOME}`, `{1,2}`) is text and stays.

/// A piece of a string: text as the command gets it, or the name of a placeholder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part<'a> {
    Text(String),
    Name(&'a str),
}

/// A brace pair's content is a placeholder word: lowercase letters and `-`, then optionally `:` or `.` and a name.
fn is_word(s: &str) -> bool {
    let (head, tail) = match s.find([':', '.']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    !head.is_empty()
        && head.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        && tail.is_none_or(|t| !t.is_empty())
}

/// The pieces of S, in order.
pub fn parts(s: &str) -> Vec<Part<'_>> {
    let mut out: Vec<Part<'_>> = vec![];
    let mut text = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'{' if b.get(i + 1) == Some(&b'{') => {
                text.push('{');
                i += 2;
            }
            b'}' if b.get(i + 1) == Some(&b'}') => {
                text.push('}');
                i += 2;
            }
            b'{' => match s[i + 1..].find('}') {
                Some(n) if is_word(&s[i + 1..i + 1 + n]) => {
                    if !text.is_empty() {
                        out.push(Part::Text(std::mem::take(&mut text)));
                    }
                    out.push(Part::Name(&s[i + 1..i + 1 + n]));
                    i += n + 2;
                }
                _ => {
                    text.push('{');
                    i += 1;
                }
            },
            _ => {
                let ch = s[i..].chars().next().unwrap_or_default();
                text.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    if !text.is_empty() {
        out.push(Part::Text(text));
    }
    out
}

/// The names of the placeholders in S, in order.
pub fn names(s: &str) -> Vec<&str> {
    parts(s)
        .into_iter()
        .filter_map(|p| match p {
            Part::Name(n) => Some(n),
            Part::Text(_) => None,
        })
        .collect()
}

/// What an error for the unknown placeholder NAME says to an author who meant the braces as text.
pub fn literal_way(name: &str) -> String {
    format!("write a literal `{{{name}}}` as `{{{{{name}}}}}`")
}
