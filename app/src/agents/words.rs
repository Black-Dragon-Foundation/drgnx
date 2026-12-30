//! What an agent said, as the parts that a list draws one under the other: its Markdown as paragraphs, rows of a list,
//! pieces of code and lines. A part has a size of its own at most, so a long text is many rows and only those in view are
//! laid out. Pure.

use mynd::Ink;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

/// The letters of a part at most, about: a longer paragraph goes on in the next part.
const LETTERS: usize = 2000;

/// The lines of code in a part at most.
const LINES: usize = 40;

/// Words, each run in its look.
pub(super) type Runs = Vec<(Ink, String)>;

/// A part of a text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Part {
    /// A paragraph, a heading, or what stands beside the mark of a row in a list (empty: the row goes on), DEEP lists
    /// inside.
    Words {
        runs: Runs,
        mark: Option<String>,
        deep: u32,
    },
    Code(Vec<String>),
    Rule,
}

impl Part {
    fn plain(text: &str) -> Part {
        Part::Words {
            runs: vec![(Ink::Plain, text.to_owned())],
            mark: None,
            deep: 0,
        }
    }

    /// Whether it is a row of a list that starts with its mark.
    pub(super) fn starts_row(&self) -> bool {
        matches!(self, Part::Words { mark: Some(m), .. } if !m.is_empty())
    }
}

/// TEXT, which is no Markdown, in parts: what the user said.
pub(super) fn plain(text: &str) -> Vec<Part> {
    all_in(Ink::Plain, text)
}

/// TEXT in parts that stand out: what a finding comes to.
pub(super) fn strong(text: &str) -> Vec<Part> {
    all_in(Ink::Strong, text)
}

fn all_in(ink: Ink, text: &str) -> Vec<Part> {
    let runs = vec![(ink, text.trim_end().to_owned())];
    let cut = cut_runs(runs);
    cut.into_iter()
        .map(|runs| Part::Words {
            runs,
            mark: None,
            deep: 0,
        })
        .collect()
}

/// RUNS in pieces of about [`LETTERS`], each cut at a blank.
fn cut_runs(runs: Runs) -> Vec<Runs> {
    let mut out = Vec::new();
    let mut now: Runs = Vec::new();
    let mut n = 0;
    for (ink, text) in runs {
        let mut rest = text.as_str();
        loop {
            let room = LETTERS.saturating_sub(n);
            // the first blank after the room, so a word is whole
            let over = rest.char_indices().nth(room).map(|(at, _)| at);
            let at = over.and_then(|at| {
                let blank = rest[at..].find(char::is_whitespace)?;
                Some(at + blank)
            });
            let Some(at) = at else {
                n += rest.chars().count();
                if !rest.is_empty() {
                    now.push((ink, rest.to_owned()));
                }
                break;
            };
            now.push((ink, rest[..at].to_owned()));
            out.push(std::mem::take(&mut now));
            n = 0;
            rest = rest[at..].trim_start();
        }
    }
    if now.iter().any(|(_, t)| !t.trim().is_empty()) {
        out.push(now);
    }
    out
}

/// What is read of a text so far.
#[derive(Default)]
struct Reads {
    parts: Vec<Part>,
    runs: Runs,
    strong: u32,
    italic: u32,
    link: u32,
    gone: u32,
    /// The next number of each open list; none: it has dots.
    lists: Vec<Option<u64>>,
    /// The mark of the row that no part has yet.
    mark: Option<String>,
    code: Option<String>,
    table: Option<Vec<Vec<String>>>,
}

impl Reads {
    fn ink(&self) -> Ink {
        if self.strong > 0 {
            Ink::Strong
        } else if self.link > 0 {
            Ink::Link
        } else if self.italic > 0 {
            Ink::Italic
        } else if self.gone > 0 {
            Ink::Gone
        } else {
            Ink::Plain
        }
    }

    fn say(&mut self, ink: Ink, text: &str) {
        if let Some(cell) = self.table.as_mut().and_then(|t| t.last_mut()?.last_mut()) {
            cell.push_str(text);
            return;
        }
        match self.runs.last_mut() {
            Some((last, said)) if *last == ink => said.push_str(text),
            _ => self.runs.push((ink, text.to_owned())),
        }
    }

    /// What was said is a part.
    fn end(&mut self) {
        let runs = std::mem::take(&mut self.runs);
        let deep = self.lists.len().saturating_sub(1) as u32;
        for runs in cut_runs(runs) {
            let inside = !self.lists.is_empty();
            let mark = self.mark.take().or(inside.then(String::new));
            self.parts.push(Part::Words { runs, mark, deep });
        }
    }

    fn code(&mut self, text: &str) {
        let lines: Vec<String> = text.trim_end().split('\n').map(shown).collect();
        for some in lines.chunks(LINES) {
            self.parts.push(Part::Code(some.to_vec()));
        }
    }

    fn start(&mut self, tag: &Tag) {
        match tag {
            Tag::Strong | Tag::Heading { .. } => self.strong += 1,
            Tag::Emphasis => self.italic += 1,
            Tag::Strikethrough => self.gone += 1,
            Tag::Link { .. } => self.link += 1,
            Tag::List(first) => {
                self.end();
                self.lists.push(*first);
            }
            Tag::Item => {
                let mark = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}.", *n - 1)
                    }
                    _ => "\u{2022}".to_owned(),
                };
                self.mark = Some(mark);
            }
            Tag::CodeBlock(_) => {
                self.end();
                self.code = Some(String::new());
            }
            Tag::Table(_) => self.table = Some(Vec::new()),
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.push(Vec::new());
                }
            }
            Tag::TableCell => {
                if let Some(row) = self.table.as_mut().and_then(|t| t.last_mut()) {
                    row.push(String::new());
                }
            }
            _ => {}
        }
    }

    fn close(&mut self, tag: TagEnd) {
        let less = |n: &mut u32| *n = n.saturating_sub(1);
        match tag {
            TagEnd::Strong => less(&mut self.strong),
            TagEnd::Heading(_) => {
                self.end();
                less(&mut self.strong);
            }
            TagEnd::Emphasis => less(&mut self.italic),
            TagEnd::Strikethrough => less(&mut self.gone),
            TagEnd::Link => less(&mut self.link),
            TagEnd::Paragraph | TagEnd::HtmlBlock => self.end(),
            TagEnd::Item => {
                self.end();
                // a row with no words has its mark
                if let Some(mark) = self.mark.take() {
                    self.parts.push(Part::Words {
                        runs: Vec::new(),
                        mark: Some(mark),
                        deep: self.lists.len().saturating_sub(1) as u32,
                    });
                }
            }
            TagEnd::List(_) => {
                self.lists.pop();
            }
            TagEnd::CodeBlock => {
                if let Some(text) = self.code.take() {
                    self.code(&text);
                }
            }
            TagEnd::Table => {
                if let Some(rows) = self.table.take() {
                    self.code(&in_columns(&rows));
                }
            }
            _ => {}
        }
    }
}

/// LINE of code as it is drawn.
pub(super) fn shown(line: &str) -> String {
    line.trim_end_matches('\r').replace('\t', "    ")
}

/// ROWS of a table as lines of code: each column is as wide as its widest cell.
fn in_columns(rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let wide = |c: usize| {
        let cells = rows.iter().filter_map(|r| r.get(c));
        cells.map(|t| t.chars().count()).max().unwrap_or(0)
    };
    let wide: Vec<usize> = (0..columns).map(wide).collect();
    let mut out = String::new();
    for row in rows {
        for (cell, wide) in row.iter().zip(&wide) {
            out.push_str(cell);
            let rest = wide + 2 - cell.chars().count();
            out.extend(std::iter::repeat_n(' ', rest));
        }
        out.truncate(out.trim_end_matches(' ').len());
        out.push('\n');
    }
    out
}

/// The Markdown TEXT in parts.
pub(super) fn parts(text: &str) -> Vec<Part> {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut r = Reads::default();
    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(tag) => r.start(&tag),
            Event::End(tag) => r.close(tag),
            Event::Text(t) => match &mut r.code {
                Some(code) => code.push_str(&t),
                None => r.say(r.ink(), &t),
            },
            Event::Html(t) | Event::InlineHtml(t) => r.say(Ink::Plain, &t),
            Event::Code(t) => r.say(Ink::Code, &t),
            Event::SoftBreak => r.say(r.ink(), " "),
            Event::HardBreak => r.say(r.ink(), "\n"),
            Event::Rule => r.parts.push(Part::Rule),
            _ => {}
        }
    }
    r.end();
    if r.parts.is_empty() && !text.trim().is_empty() {
        r.parts.push(Part::plain(text.trim()));
    }
    r.parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(part: &Part) -> String {
        match part {
            Part::Words { runs, mark, deep } => {
                let said: String = runs.iter().map(|(_, t)| t.as_str()).collect();
                format!("{deep}{}|{said}", mark.as_deref().unwrap_or(""))
            }
            Part::Code(lines) => lines.join("/"),
            Part::Rule => "---".to_owned(),
        }
    }

    #[test]
    fn markdown_is_a_part_for_each_paragraph_row_and_piece_of_code() {
        let text = "# Why\nThe count\nstarts in `Retry`, **always**.\n\n1. one\n2. two\n   - deep\n\n---\n```rust\nlet a;\n\tlet b;\n```\n";
        let parts = parts(text);
        let said: Vec<String> = parts.iter().map(words).collect();
        assert_eq!(
            said,
            [
                "0|Why",
                "0|The count starts in Retry, always.",
                "01.|one",
                "02.|two",
                "1\u{2022}|deep",
                "---",
                "let a;/    let b;",
            ]
        );
        let Part::Words { runs, .. } = &parts[1] else {
            panic!("{parts:?}");
        };
        let inks: Vec<Ink> = runs.iter().map(|(i, _)| *i).collect();
        assert_eq!(
            inks,
            [Ink::Plain, Ink::Code, Ink::Plain, Ink::Strong, Ink::Plain]
        );
    }

    #[test]
    fn a_table_is_columns_and_half_a_fence_is_code() {
        let table = parts("| a | long |\n|---|---|\n| bcd | e |\n");
        assert_eq!(
            table,
            [Part::Code(vec!["a    long".into(), "bcd  e".into()])]
        );
        assert_eq!(parts("```\nstill"), [Part::Code(vec!["still".into()])]);
    }

    #[test]
    fn a_long_text_is_many_parts_and_no_word_is_lost_or_cut() {
        let text = "word ".repeat(3000);
        for parts in [parts(&text), plain(&text)] {
            assert!(parts.len() > 5, "{}", parts.len());
            let mut n = 0;
            for p in &parts {
                let Part::Words { runs, .. } = p else {
                    panic!("{p:?}");
                };
                let said: String = runs.iter().map(|(_, t)| t.as_str()).collect();
                assert!(said.len() < LETTERS + 20);
                assert!(said.split_whitespace().all(|w| w == "word"));
                n += said.split_whitespace().count();
            }
            assert_eq!(n, 3000);
        }
        let code = format!("```\n{}```", "x\n".repeat(100));
        assert_eq!(parts(&code).len(), 3);
    }
}
