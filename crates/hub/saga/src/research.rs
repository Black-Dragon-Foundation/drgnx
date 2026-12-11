//! A research's mirror (work tracking §5.15): `docs/research/<repo>/<file>.md` parsed once into its text, its numbered
//! sources and its claims, and rendered back as the same bytes.
//!
//! The text up to the sources list (`head`) and after it (`tail`) is kept as written. The list is `- S<n> <line>`
//! items under a `Sources` heading. A claim is a numbered list item (`1. …`) at the margin that cites sources as
//! `[S3, S6]`; a claim the parser cannot tie to a source stays in the text.

use crate::record::ParseProblem;

/// One item of the sources list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceItem {
    pub n: u32,
    /// The line after `- S<n> `, as written.
    pub rest: String,
}

/// A numbered claim that cites sources.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    /// The list number (`3.`).
    pub number: u32,
    /// The claim's text, the citations taken out.
    pub text: String,
    /// The numbers of the sources it cites.
    pub cites: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResearchFields {
    /// The first heading's text.
    pub title: String,
    /// The text up to the first source item, as written.
    pub head: String,
    pub sources: Vec<SourceItem>,
    /// The text after the last source item, as written.
    pub tail: String,
    /// The file ends right after the last source item, with no newline.
    pub no_final_newline: bool,
    pub claims: Vec<Claim>,
}

fn problem(path: &str, line: u32, message: impl Into<String>) -> ParseProblem {
    ParseProblem {
        file: path.to_owned(),
        task: None,
        line,
        message: message.into(),
    }
}

/// `- S12 rest` as (12, rest).
fn source_item(line: &str) -> Option<SourceItem> {
    let r = line.strip_prefix("- S")?;
    let digits: String = r.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let rest = r[digits.len()..].strip_prefix(' ')?;
    Some(SourceItem {
        n: digits.parse().ok()?,
        rest: rest.to_owned(),
    })
}

/// The source numbers a `[S3, S6]` group names, when every word of the group is one.
fn group(inner: &str) -> Option<Vec<u32>> {
    let mut out = Vec::new();
    for w in inner.split([',', ';']) {
        let w = w.trim();
        let n = w.strip_prefix('S')?;
        if n.is_empty() || !n.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        out.push(n.parse().ok()?);
    }
    (!out.is_empty()).then_some(out)
}

/// TEXT without its `[S…]` groups, and the numbers they cite.
fn citations(text: &str) -> (String, Vec<u32>) {
    let mut out = String::new();
    let mut cites = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find('[') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after
            .find(']')
            .and_then(|j| group(&after[..j]).map(|g| (j, g)))
        {
            Some((j, g)) => {
                for n in g {
                    if !cites.contains(&n) {
                        cites.push(n);
                    }
                }
                rest = &after[j + 1..];
            }
            None => {
                out.push('[');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    let cleaned = out
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(" .", ".")
        .replace(" ,", ",");
    (cleaned, cites)
}

fn claims_of(head: &str) -> Vec<Claim> {
    let mut claims: Vec<Claim> = Vec::new();
    let mut open: Option<(u32, String)> = None;
    let flush = |open: &mut Option<(u32, String)>, claims: &mut Vec<Claim>| {
        if let Some((number, text)) = open.take() {
            let (text, cites) = citations(&text);
            if !cites.is_empty() {
                claims.push(Claim {
                    number,
                    text,
                    cites,
                });
            }
        }
    };
    for line in head.lines() {
        let digits: String = line.chars().take_while(char::is_ascii_digit).collect();
        let numbered = (!digits.is_empty())
            .then(|| line[digits.len()..].strip_prefix(". "))
            .flatten();
        if let Some(t) = numbered {
            flush(&mut open, &mut claims);
            open = Some((digits.parse().unwrap_or(0), t.to_owned()));
        } else if line.starts_with(' ') && !line.trim().is_empty() {
            if let Some((_, text)) = &mut open {
                text.push(' ');
                text.push_str(line.trim());
            }
        } else {
            flush(&mut open, &mut claims);
        }
    }
    flush(&mut open, &mut claims);
    claims
}

/// The file at PATH as a research. A file with no text or no first heading is a problem that names it.
pub fn parse_research(text: &str, path: &str) -> Result<ResearchFields, Vec<ParseProblem>> {
    let Some(title) = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .and_then(|l| l.strip_prefix("# "))
        .map(|t| t.trim().to_owned())
    else {
        return Err(vec![problem(
            path,
            1,
            "a research file starts with a `# Title` heading",
        )]);
    };
    let mut offset = 0;
    let mut in_sources = false;
    let mut list_start = None;
    let mut sources: Vec<SourceItem> = Vec::new();
    let mut list_end = 0;
    let mut no_final_newline = false;
    for line in text.split_inclusive('\n') {
        let bare = line.strip_suffix('\n').unwrap_or(line);
        if in_sources {
            if let Some(item) = source_item(bare) {
                list_start.get_or_insert(offset);
                sources.push(item);
                list_end = offset + line.len();
                no_final_newline = !line.ends_with('\n');
            } else if list_start.is_some() {
                break;
            }
        } else if bare.trim_end().trim_start_matches('#').trim() == "Sources"
            && bare.starts_with('#')
        {
            in_sources = true;
        }
        offset += line.len();
    }
    let (head, tail) = match list_start {
        Some(s) => (text[..s].to_owned(), text[list_end..].to_owned()),
        None => (text.to_owned(), String::new()),
    };
    Ok(ResearchFields {
        title,
        claims: claims_of(&head),
        head,
        sources,
        tail,
        no_final_newline,
    })
}

/// The research as a file: the head, the list as `- S<n> <line>`, the tail.
pub fn render_research(r: &ResearchFields) -> String {
    let mut out = r.head.clone();
    for (i, s) in r.sources.iter().enumerate() {
        out.push_str(&format!("- S{} {}", s.n, s.rest));
        if !(r.no_final_newline && i + 1 == r.sources.len()) {
            out.push('\n');
        }
    }
    out.push_str(&r.tail);
    out
}

/// TEXT with each `[S<n>]` made a link to the source's anchor under BASE (`<BASE>#s<n>`): a spec's citation reaches
/// the source record's mirror.
pub fn cite_links(text: &str, base: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("[S") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let digits: String = after[1..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        let tail = &after[1 + digits.len()..];
        if !digits.is_empty() && tail.starts_with(']') && !tail[1..].starts_with('(') {
            out.push_str(&format!("[S{digits}]({base}#s{digits})"));
            rest = &tail[1..];
        } else {
            out.push('[');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}
