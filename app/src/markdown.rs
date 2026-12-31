//! The one reader of Markdown in the editor, for what an agent said and for the page of a file (docs/develop/markdown.md):
//! rows, each with the lines of the source that it came from. A row has a size of its own at most, so a long text is
//! many rows and only those in view are laid out. Nothing is loaded and nothing is run: a picture and a link are words
//! and an address. Pure.

mod links;
pub(crate) mod page;
pub(crate) mod pictures;

use mynd::Ink;
use pulldown_cmark::{BlockQuoteKind, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// The letters of a row at most, about: a longer paragraph goes on in the next row.
pub(crate) const LETTERS: usize = 2000;

/// The lines of code or of HTML in a row at most.
const LINES: usize = 40;

/// The lists inside each other that still move to the right.
const DEEPEST: u32 = 8;

/// Words, each run in its look.
pub(crate) type Runs = Vec<(Ink, String)>;

/// What a row is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Block {
    /// A paragraph, a heading of the level HEAD (0: none), or what stands beside the mark of a row in a list (empty: the
    /// row goes on), DEEP lists inside. LINKS are the targets of the runs that are links, by the run.
    Words {
        head: u8,
        runs: Runs,
        links: Vec<(usize, String)>,
        mark: Option<String>,
        task: Option<bool>,
        deep: u32,
    },
    /// FIRST: the block's first row (a long block is several rows); the copy button stands there.
    Code {
        language: String,
        lines: Vec<String>,
        first: bool,
    },
    Table(Vec<Vec<Cell>>),
    /// HTML of the file as its own text: nothing in a file is hidden from the reader.
    Html(Vec<String>),
    Picture {
        alt: String,
        target: String,
    },
    Rule,
}

/// One cell of a table: its words, and the targets of the runs that are links, by the run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Cell {
    pub runs: Runs,
    pub links: Vec<(usize, String)>,
}

impl Cell {
    /// The words of the cell.
    pub(crate) fn words(&self) -> String {
        self.runs.iter().map(|(_, t)| t.as_str()).collect()
    }
}

/// TEXT goes to RUNS in the look INK, joined to the last run when its look and its TARGET are the same.
fn add(
    runs: &mut Runs,
    links: &mut Vec<(usize, String)>,
    ink: Ink,
    text: &str,
    target: Option<String>,
) {
    let goes_on = links.last().filter(|(n, _)| *n + 1 == runs.len());
    let same_target = goes_on.map(|(_, t)| t) == target.as_ref();
    match runs.last_mut() {
        Some((last, said)) if *last == ink && same_target => said.push_str(text),
        _ => {
            if let Some(target) = target {
                links.push((runs.len(), target));
            }
            runs.push((ink, text.to_owned()));
        }
    }
}

/// One row and the lines of the source that it came from, from 0; `to` is after the last one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Row {
    pub block: Block,
    pub from: u32,
    pub to: u32,
    /// The quotes around it, and the word of the outermost one that has one.
    pub quote: u8,
    pub note: Option<&'static str>,
}

/// RUNS in pieces of about [`LETTERS`], each cut at a blank.
pub(crate) fn cut_runs(runs: Runs) -> Vec<Runs> {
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

/// TEXT in pieces, each with whether it is a web address that stands bare in it.
fn pieces(text: &str) -> Vec<(bool, &str)> {
    let mut out = Vec::new();
    let (mut rest, mut from) = (text, 0);
    while let Some(found) = rest[from..].find("http") {
        let at = from + found;
        let tail = &rest[at..];
        let scheme = ["https://", "http://"]
            .iter()
            .find(|s| tail.starts_with(*s));
        let before = rest[..at].chars().next_back();
        let starts = before.is_none_or(|c| c.is_whitespace() || c == '(');
        let end = tail
            .find(|c: char| c.is_whitespace() || c == '<')
            .unwrap_or(tail.len());
        let address = tail[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '\'', '"']);
        match scheme {
            Some(s) if starts && address.len() > s.len() => {
                if at > 0 {
                    out.push((false, &rest[..at]));
                }
                out.push((true, address));
                rest = &rest[at + address.len()..];
                from = 0;
            }
            _ => from = at + 4,
        }
    }
    if !rest.is_empty() {
        out.push((false, rest));
    }
    out
}

/// LINE of code as it is drawn.
pub(crate) fn shown(line: &str) -> String {
    line.trim_end_matches('\r').replace('\t', "    ")
}

/// What is read of a text so far.
#[derive(Default)]
struct Reads {
    rows: Vec<Row>,
    runs: Runs,
    links: Vec<(usize, String)>,
    /// The first and the last source line of what is in `runs`.
    at: Option<(u32, u32)>,
    head: u8,
    strong: u32,
    italic: u32,
    link: Vec<String>,
    gone: u32,
    quotes: Vec<Option<&'static str>>,
    /// The next number of each open list; none: it has dots.
    lists: Vec<Option<u64>>,
    /// The mark of the row that no row has yet.
    mark: Option<String>,
    task: Option<bool>,
    /// The open code or HTML block: its language, its text and its first line.
    code: Option<(Option<String>, String, u32)>,
    table: Option<(Vec<Vec<Cell>>, u32)>,
    picture: Option<(String, String, u32)>,
}

impl Reads {
    fn ink(&self) -> Ink {
        // a link looks like one, also in strong words, headings and tables
        if self.link.last().is_some_and(|t| links::followable(t)) {
            Ink::Link
        } else if self.strong > 0 {
            Ink::Strong
        } else if self.italic > 0 {
            Ink::Italic
        } else if self.gone > 0 {
            Ink::Gone
        } else {
            Ink::Plain
        }
    }

    fn say(&mut self, ink: Ink, text: &str, (from, to): (u32, u32)) {
        if let Some((alt, _, _)) = &mut self.picture {
            alt.push_str(text);
            return;
        }
        let target = self.link.last().filter(|t| links::followable(t)).cloned();
        if let Some((rows, _)) = &mut self.table
            && let Some(cell) = rows.last_mut().and_then(|r| r.last_mut())
        {
            add(&mut cell.runs, &mut cell.links, ink, text, target);
            return;
        }
        let at = self.at.get_or_insert((from, to));
        at.1 = at.1.max(to);
        add(&mut self.runs, &mut self.links, ink, text, target);
    }

    fn push(&mut self, block: Block, from: u32, to: u32) {
        let note = self.quotes.iter().find_map(|q| *q);
        let quote = u8::try_from(self.quotes.len()).unwrap_or(u8::MAX);
        self.rows.push(Row {
            block,
            from,
            to,
            quote,
            note,
        });
    }

    /// What was said is a row.
    fn end(&mut self) {
        let runs = std::mem::take(&mut self.runs);
        let links = std::mem::take(&mut self.links);
        let (from, to) = self.at.take().unwrap_or_default();
        let deep = (self.lists.len().saturating_sub(1) as u32).min(DEEPEST);
        let mut first = 0;
        for runs in cut_runs(runs) {
            let inside = !self.lists.is_empty();
            let mark = self.mark.take().or(inside.then(String::new));
            let of_piece = links
                .iter()
                .filter(|(n, _)| (first..first + runs.len()).contains(n))
                .map(|(n, t)| (n - first, t.clone()))
                .collect();
            first += runs.len();
            let block = Block::Words {
                head: self.head,
                runs,
                links: of_piece,
                mark,
                task: self.task.take(),
                deep,
            };
            self.push(block, from, to);
        }
    }

    /// The lines of a code or HTML block, in rows.
    fn block_of_lines(&mut self, language: Option<String>, text: &str, from: u32, fence: u32) {
        let lines: Vec<String> = text.trim_end().split('\n').map(shown).collect();
        let mut at = from + fence;
        for (n, some) in lines.chunks(LINES).enumerate() {
            let to = at + some.len() as u32;
            let block = match &language {
                Some(language) => Block::Code {
                    language: language.clone(),
                    lines: some.to_vec(),
                    first: n == 0,
                },
                None => Block::Html(some.to_vec()),
            };
            self.push(block, at, to);
            at = to;
        }
    }

    fn start(&mut self, tag: &Tag, (from, _): (u32, u32)) {
        match tag {
            Tag::Strong => self.strong += 1,
            Tag::Heading { level, .. } => {
                self.end();
                self.head = *level as u8;
                self.strong += 1;
            }
            Tag::Emphasis => self.italic += 1,
            Tag::Strikethrough => self.gone += 1,
            Tag::Link { dest_url, .. } => self.link.push(dest_url.to_string()),
            Tag::Image { dest_url, .. } => {
                self.end();
                self.picture = Some((String::new(), dest_url.to_string(), from));
            }
            Tag::BlockQuote(kind) => {
                self.end();
                self.quotes.push(kind.map(|k| match k {
                    BlockQuoteKind::Note => "Note",
                    BlockQuoteKind::Tip => "Tip",
                    BlockQuoteKind::Important => "Important",
                    BlockQuoteKind::Warning => "Warning",
                    BlockQuoteKind::Caution => "Caution",
                }));
            }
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
            Tag::CodeBlock(kind) => {
                self.end();
                let language = match kind {
                    CodeBlockKind::Fenced(l) => l.split_whitespace().next().unwrap_or_default(),
                    CodeBlockKind::Indented => "",
                };
                self.code = Some((Some(language.to_owned()), String::new(), from));
            }
            Tag::HtmlBlock => {
                self.end();
                self.code = Some((None, String::new(), from));
            }
            Tag::Table(_) => {
                self.end();
                self.table = Some((Vec::new(), from));
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some((rows, _)) = &mut self.table {
                    rows.push(Vec::new());
                }
            }
            Tag::TableCell => {
                if let Some(row) = self.table.as_mut().and_then(|t| t.0.last_mut()) {
                    row.push(Cell::default());
                }
            }
            Tag::FootnoteDefinition(label) => {
                self.end();
                self.mark = Some(format!("[{label}]"));
            }
            _ => {}
        }
    }

    fn close(&mut self, tag: TagEnd, (from, to): (u32, u32)) {
        let less = |n: &mut u32| *n = n.saturating_sub(1);
        match tag {
            TagEnd::Strong => less(&mut self.strong),
            TagEnd::Heading(_) => {
                self.end();
                less(&mut self.strong);
                self.head = 0;
            }
            TagEnd::Emphasis => less(&mut self.italic),
            TagEnd::Strikethrough => less(&mut self.gone),
            TagEnd::Link => {
                // a link that drgnx does not follow is words, with the address that it names
                if let Some(target) = self.link.pop()
                    && !links::followable(&target)
                {
                    let said = self.runs.last().map(|(_, t)| t.as_str());
                    if said.is_none_or(|t| !t.ends_with(&target)) {
                        self.say(self.ink(), &format!(" ({target})"), (from, to));
                    }
                }
            }
            TagEnd::Image => {
                if let Some((alt, target, from)) = self.picture.take() {
                    self.push(Block::Picture { alt, target }, from, to);
                }
            }
            TagEnd::BlockQuote(_) => {
                self.end();
                self.quotes.pop();
            }
            TagEnd::Paragraph | TagEnd::FootnoteDefinition => self.end(),
            TagEnd::Item => {
                self.end();
                // a row with no words has its mark
                if let Some(mark) = self.mark.take() {
                    let block = Block::Words {
                        head: 0,
                        runs: Vec::new(),
                        links: Vec::new(),
                        mark: Some(mark),
                        task: self.task.take(),
                        deep: (self.lists.len().saturating_sub(1) as u32).min(DEEPEST),
                    };
                    self.push(block, from, to);
                }
            }
            TagEnd::List(_) => {
                self.end();
                self.lists.pop();
            }
            TagEnd::CodeBlock | TagEnd::HtmlBlock => {
                if let Some((language, text, first)) = self.code.take() {
                    // a fence has a line of its own above its text
                    let fence =
                        u32::from(language.is_some() && to > first + text.lines().count() as u32);
                    self.block_of_lines(language, &text, first, fence);
                }
            }
            TagEnd::Table => {
                if let Some((rows, first)) = self.table.take() {
                    self.push(Block::Table(rows), first, to);
                }
            }
            _ => {}
        }
    }
}

/// The Markdown TEXT in rows.
pub(crate) fn rows(text: &str) -> Vec<Row> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_GFM;
    let ends: Vec<usize> = text.match_indices('\n').map(|(at, _)| at).collect();
    let line = |at: usize| ends.partition_point(|end| *end < at) as u32;
    let mut r = Reads::default();
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        let at = (
            line(range.start),
            line(range.end.saturating_sub(1).max(range.start)) + 1,
        );
        match event {
            Event::Start(tag) => r.start(&tag, at),
            Event::End(tag) => r.close(tag, at),
            Event::Text(t) | Event::Html(t) if r.code.is_some() => {
                if let Some((_, code, _)) = &mut r.code {
                    code.push_str(&t);
                }
            }
            Event::Text(t) if r.link.is_empty() => {
                for (address, piece) in pieces(&t) {
                    if address {
                        r.link.push(piece.to_owned());
                    }
                    r.say(r.ink(), piece, at);
                    if address {
                        r.link.pop();
                    }
                }
            }
            Event::Text(t) => r.say(r.ink(), &t, at),
            Event::Html(t) | Event::InlineHtml(t) => r.say(Ink::Plain, &t, at),
            Event::Code(t) => r.say(Ink::Code, &t, at),
            Event::SoftBreak => r.say(r.ink(), " ", at),
            Event::HardBreak => r.say(r.ink(), "\n", at),
            Event::FootnoteReference(label) => r.say(Ink::Link, &format!("[{label}]"), at),
            Event::TaskListMarker(done) => r.task = Some(done),
            Event::Rule => {
                r.end();
                r.push(Block::Rule, at.0, at.1);
            }
            _ => {}
        }
    }
    r.end();
    r.rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(rows: &[Row]) -> Vec<(u32, u32)> {
        rows.iter().map(|r| (r.from, r.to)).collect()
    }

    #[test]
    fn each_row_knows_its_source_lines_and_its_level() {
        let rows = rows("# One\n\ntwo\nthree\n\n```rust\nfn a() {}\n```\n");
        assert_eq!(lines(&rows), [(0, 1), (2, 4), (6, 7)]);
        assert!(matches!(&rows[0].block, Block::Words { head: 1, .. }));
        assert!(matches!(&rows[2].block, Block::Code { language, .. } if language == "rust"));
    }

    #[test]
    fn a_link_keeps_its_target_and_a_picture_its_address() {
        let rows = rows("see [here](a.md) now\n\n![a badge](https://x.test/b.png)\n");
        let Block::Words { runs, links, .. } = &rows[0].block else {
            panic!("{rows:?}");
        };
        assert_eq!(links, &[(1, "a.md".to_owned())]);
        assert_eq!(runs[1], (Ink::Link, "here".to_owned()));
        let picture = Block::Picture {
            alt: "a badge".to_owned(),
            target: "https://x.test/b.png".to_owned(),
        };
        assert_eq!(rows[1].block, picture);
    }

    #[test]
    fn a_bare_web_address_is_a_link_and_an_address_that_is_not_followed_is_words() {
        let rows = rows("at https://a.example/x, or [a file](file:///etc/hosts)\n");
        let Block::Words { runs, links, .. } = &rows[0].block else {
            panic!("{rows:?}");
        };
        assert_eq!(links, &[(1, "https://a.example/x".to_owned())]);
        assert_eq!(runs[1], (Ink::Link, "https://a.example/x".to_owned()));
        let said: String = runs.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(
            said,
            "at https://a.example/x, or a file (file:///etc/hosts)"
        );
        assert!(
            runs[2..].iter().all(|(ink, _)| *ink == Ink::Plain),
            "{runs:?}"
        );
    }

    /// [D] pure: HTML, a link to a file of the machine and a picture of the web are words and addresses of the page:
    /// no block of it is anything that loads or runs.
    #[test]
    fn hostile_text_is_only_words_and_addresses() {
        let rows = rows(
            "<script>alert(1)</script>\n\n<img src=x onerror=alert(1)>\n\n\
             [f](file:///etc/passwd)\n\n![p](https://example.org/t.png)\n",
        );
        let mut picture = 0;
        let mut html = 0;
        for row in &rows {
            match &row.block {
                Block::Picture { target, .. } => {
                    assert_eq!(target, "https://example.org/t.png");
                    picture += 1;
                }
                Block::Html(_) => html += 1,
                Block::Words { runs, .. } => {
                    let said: String = runs.iter().map(|(_, t)| t.as_str()).collect();
                    assert!(!said.contains("<script"), "{said}");
                }
                Block::Code { .. } | Block::Table(_) | Block::Rule => {
                    panic!("no such block is written")
                }
            }
        }
        assert_eq!((picture, html > 0), (1, true));
    }

    #[test]
    fn tasks_tables_notes_and_html_are_their_own() {
        let text = "- [x] done\n\n|a|b|\n|-|-|\n|1|2|\n\n> [!WARNING]\n> hot\n\n<div>\n</div>\n";
        let rows = rows(text);
        assert!(matches!(
            &rows[0].block,
            Block::Words {
                task: Some(true),
                ..
            }
        ));
        assert!(matches!(&rows[1].block, Block::Table(t) if t.len() == 2));
        assert_eq!((rows[2].quote, rows[2].note), (1, Some("Warning")));
        assert!(matches!(&rows[3].block, Block::Html(l) if l.len() == 2));
    }
}
