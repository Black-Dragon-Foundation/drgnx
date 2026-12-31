//! A snippet of a language server (LSP 3.17, "Snippet Syntax") as plain text and the places that Tab goes to.

use std::collections::{BTreeSet, HashMap};

use serde::Serialize;

/// The most places of one snippet, and how deep a place may stand in another one.
const PLACES_MOST: usize = 256;
const DEPTH_MOST: usize = 8;

/// One place of a snippet: Tab goes to the stops in the order 1, 2, ..., 0. At and len are characters of the plain
/// text. Places with the same stop get the same letters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Stop {
    pub stop: u32,
    pub at: u32,
    pub len: u32,
}

enum Node {
    Text(String),
    Stop(u32, Vec<Node>),
}

struct Reader<'a> {
    rest: std::iter::Peekable<std::str::Chars<'a>>,
}

impl Reader<'_> {
    fn name(&mut self) -> String {
        let mut out = String::new();
        while let Some(c) = self
            .rest
            .next_if(|c| c.is_ascii_alphanumeric() || *c == '_')
        {
            out.push(c);
        }
        out
    }

    /// The nodes up to the `}` that ends a place (DEPTH above 0), or to the end of the text.
    fn body(&mut self, depth: usize) -> Option<Vec<Node>> {
        let (mut out, mut text) = (Vec::new(), String::new());
        loop {
            let Some(c) = self.rest.next() else {
                // a place that does not end
                if depth > 0 {
                    return None;
                }
                break;
            };
            match c {
                '}' if depth > 0 => break,
                '\\' => match self.rest.next_if(|c| matches!(c, '$' | '}' | '\\')) {
                    Some(c) => text.push(c),
                    None => text.push('\\'),
                },
                '$' => match self.place(depth)? {
                    Some(node) => {
                        out.push(Node::Text(std::mem::take(&mut text)));
                        out.push(node);
                    }
                    None => text.push('$'),
                },
                c => text.push(c),
            }
        }
        out.push(Node::Text(text));
        Some(out)
    }

    /// What stands after a `$`; `Some(None)` when it is a plain `$`, none when drgnx cannot read it.
    fn place(&mut self, depth: usize) -> Option<Option<Node>> {
        if self.rest.next_if_eq(&'{').is_none() {
            let name = self.name();
            if name.is_empty() {
                return Some(None);
            }
            // a variable that drgnx has no value for is empty
            return Some(Some(match name.parse() {
                Ok(n) => Node::Stop(n, Vec::new()),
                Err(_) => Node::Text(String::new()),
            }));
        }
        let name = self.name();
        if depth >= DEPTH_MOST || name.is_empty() {
            return None;
        }
        let number: Option<u32> = name.parse().ok();
        match (self.rest.next()?, number) {
            ('}', Some(n)) => Some(Some(Node::Stop(n, Vec::new()))),
            ('}', None) => Some(Some(Node::Text(String::new()))),
            (':', number) => {
                let inner = self.body(depth + 1)?;
                Some(Some(match number {
                    Some(n) => Node::Stop(n, inner),
                    // the default of a variable
                    None => Node::Text(plain_of(&inner)),
                }))
            }
            ('|', Some(n)) => {
                let first = self.choices()?;
                Some(Some(Node::Stop(n, vec![Node::Text(first)])))
            }
            // a transform, or no snippet at all
            _ => None,
        }
    }

    /// The first of the choices, after `${1|`; the text is read up to `|}`.
    fn choices(&mut self) -> Option<String> {
        let (mut first, mut more) = (String::new(), false);
        loop {
            match self.rest.next()? {
                '|' => {
                    self.rest.next_if_eq(&'}')?;
                    return Some(first);
                }
                ',' => more = true,
                '\\' => {
                    let c = self.rest.next()?;
                    if !more {
                        first.push(c);
                    }
                }
                c if !more => first.push(c),
                _ => {}
            }
        }
    }
}

fn plain_of(nodes: &[Node]) -> String {
    let mut out = String::new();
    for node in nodes {
        match node {
            Node::Text(t) => out.push_str(t),
            Node::Stop(_, inner) => out.push_str(&plain_of(inner)),
        }
    }
    out
}

/// The first default text of each stop.
fn defaults_of(nodes: &[Node], out: &mut HashMap<u32, String>) {
    for node in nodes {
        if let Node::Stop(n, inner) = node {
            let text = plain_of(inner);
            if !text.is_empty() {
                out.entry(*n).or_insert(text);
            }
            defaults_of(inner, out);
        }
    }
}

struct Out<'a> {
    text: String,
    chars: u32,
    indent: &'a str,
    defaults: HashMap<u32, String>,
    stops: Vec<Stop>,
}

impl Out<'_> {
    fn push(&mut self, text: &str) {
        for c in text.chars() {
            self.text.push(c);
            self.chars = self.chars.saturating_add(1);
            // the lines after the first stand under the line that the snippet goes into
            if c == '\n' {
                self.text.push_str(self.indent);
                let more = u32::try_from(self.indent.chars().count()).unwrap_or(u32::MAX);
                self.chars = self.chars.saturating_add(more);
            }
        }
    }

    fn render(&mut self, nodes: &[Node]) -> Option<()> {
        for node in nodes {
            match node {
                Node::Text(t) => self.push(t),
                Node::Stop(n, inner) => {
                    if self.stops.len() >= PLACES_MOST {
                        return None;
                    }
                    let (slot, at) = (self.stops.len(), self.chars);
                    self.stops.push(Stop {
                        stop: *n,
                        at,
                        len: 0,
                    });
                    if inner.is_empty() {
                        // a mirror has the letters of the place that has a default
                        let same = self.defaults.get(n).cloned().unwrap_or_default();
                        self.push(&same);
                    } else {
                        self.render(inner)?;
                    }
                    self.stops[slot].len = self.chars - at;
                }
            }
        }
        Some(())
    }
}

/// SNIPPET as plain text, with INDENT before each of its lines after the first, and its places in the order of Tab;
/// none when drgnx cannot read it. A snippet with places ends in stop 0, at the end when it names none.
pub fn read(snippet: &str, indent: &str) -> Option<(String, Vec<Stop>)> {
    let mut reader = Reader {
        rest: snippet.chars().peekable(),
    };
    let nodes = reader.body(0)?;
    let mut defaults = HashMap::new();
    defaults_of(&nodes, &mut defaults);
    let mut out = Out {
        text: String::new(),
        chars: 0,
        indent,
        defaults,
        stops: Vec::new(),
    };
    out.render(&nodes)?;
    let mut stops = out.stops;
    let numbers: BTreeSet<u32> = stops.iter().map(|s| s.stop).collect();
    if !numbers.is_empty() && !numbers.contains(&0) {
        stops.push(Stop {
            stop: 0,
            at: out.chars,
            len: 0,
        });
    }
    stops.sort_by_key(|s| (s.stop == 0, s.stop, s.at));
    Some((out.text, stops))
}

#[cfg(test)]
mod tests {
    //! test-pattern: unit

    use super::*;

    fn stop(stop: u32, at: u32, len: u32) -> Stop {
        Stop { stop, at, len }
    }

    /// Proves: places come in the order of Tab, 0 last, with their characters; a mirror has the default.
    #[test]
    fn a_snippet_gives_plain_text_and_places() {
        let (text, stops) = read("for ${1:é} in ${2:0..10} { $1$0 }", "").unwrap();
        assert_eq!(text, "for é in 0..10 { é }");
        let want = [stop(1, 4, 1), stop(1, 17, 1), stop(2, 9, 5), stop(0, 18, 0)];
        assert_eq!(stops, want);
        let (text, stops) = read("f(${1:a}, ${2|x,y|})", "").unwrap();
        assert_eq!(text, "f(a, x)");
        assert_eq!(stops, [stop(1, 2, 1), stop(2, 5, 1), stop(0, 7, 0)]);
    }

    /// Proves: the lines after the first get the indent, and the places count it.
    #[test]
    fn the_lines_of_a_snippet_stand_under_its_line() {
        let (text, stops) = read("if $1 {\n\t$0\n}", "  ").unwrap();
        assert_eq!(text, "if  {\n  \t\n  }");
        assert_eq!(stops, [stop(1, 3, 0), stop(0, 9, 0)]);
    }

    /// Proves: what drgnx cannot read is refused whole, and a lone dollar is a dollar.
    #[test]
    fn a_snippet_that_cannot_be_read_is_refused() {
        assert_eq!(read("${1/(.*)/$1/}", ""), None);
        assert_eq!(read("${1:open", ""), None);
        let plain = read("a $ b \\$1 ${TM_X}", "");
        assert_eq!(plain, Some(("a $ b $1 ".to_owned(), Vec::new())));
    }
}
