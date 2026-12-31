//! A language with a built-in grammar: top-level items from the pack's tree-sitter grammar and `queries/chunks.scm`, merged greedily and split at their members.

use super::Nws;
use super::bounds::{self, Refused, Until};
use super::engine::Spec;
use super::merge::{self, Form};
use super::parsers::ParserSet;
use super::refs;
use crate::files::Lang;
use skald::manifest::Helper;
use tree_sitter::Node;

/// A `/** … */` comment directly above `start` (at most one line break between), as `(first line, whole text)`.
pub(super) fn block_doc_before(text: &str, start: usize) -> Option<(String, String)> {
    let before = &text[..start];
    let t = before.trim_end();
    if !t.ends_with("*/") || before[t.len()..].matches('\n').count() > 1 {
        return None;
    }
    let open = t.rfind("/**")?;
    let body = t.get(open + 3..t.len() - 2)?;
    let lines: Vec<&str> = body
        .lines()
        .map(|l| l.trim().trim_start_matches('*').trim())
        .collect();
    let first = lines.iter().find(|l| !l.is_empty())?.to_string();
    Some((first, lines.join("\n").trim().to_string()))
}

/// A docstring's `(first line, whole text)`: the string node's text without its prefix and quotes.
pub(super) fn py_docstring_of(s: Node, text: &str) -> Option<(String, String)> {
    let raw = text_of(s, text)
        .trim_start_matches(|c: char| c.is_ascii_alphabetic())
        .trim_matches(|c| c == '"' || c == '\'');
    let lines: Vec<&str> = raw.lines().map(str::trim).collect();
    let first = lines.iter().find(|l| !l.is_empty())?.to_string();
    Some((first, lines.join("\n").trim().to_string()))
}

pub(super) fn text_of<'a>(n: Node, text: &'a str) -> &'a str {
    &text[n.start_byte()..n.end_byte()]
}

/// The comment lines directly above `start`, as `(first line, whole text)`.
pub(super) fn doc_before(text: &str, start: usize, marker: &str) -> Option<(String, String)> {
    let mut lines: Vec<&str> = Vec::new();
    let mut end = text[..start].rfind('\n')?; // the end of the line above the item's line
    loop {
        let ls = text[..end].rfind('\n').map_or(0, |i| i + 1);
        let line = text[ls..end].trim();
        if !line.starts_with(marker) || line.starts_with("#!") {
            break;
        }
        let body = line.trim_start_matches(marker);
        // `///` and `//!` are doc comments of the `//` languages (C, C++, Go, Java, JavaScript, Rust's own marker is `///`)
        let body = if marker == "//" {
            body.strip_prefix(['/', '!']).unwrap_or(body)
        } else {
            body
        };
        lines.push(body.trim());
        if ls == 0 {
            break;
        }
        end = ls - 1;
    }
    lines.reverse();
    let full = lines.join("\n");
    let first = lines.iter().find(|l| !l.is_empty())?.to_string();
    Some((first, full))
}

/// The name a C or C++ declarator ends in: an identifier, a destructor's `~Name`, an `operator+`, the last part of a
/// `Class::member`. A reference declarator (`T& f()`) has no `declarator` field: its first named child is the next.
pub(super) fn c_declarator_name<'a>(n: Node<'a>, text: &'a str) -> Option<&'a str> {
    let next = |n: Node<'a>| {
        n.child_by_field_name("declarator")
            .or_else(|| n.named_child(0))
    };
    let mut n = next(n)?;
    loop {
        match n.kind() {
            "identifier" | "field_identifier" | "type_identifier" | "destructor_name"
            | "operator_name" => return Some(text_of(n, text)),
            "qualified_identifier" | "template_function" => n = n.child_by_field_name("name")?,
            _ => n = next(n)?,
        }
    }
}

/// The body of a JavaScript or TypeScript statement that has none of its own: the last callback's in the call it holds
/// (`describe("…", function () { … })`), looked for a few levels down.
fn callback_body(n: Node) -> Option<Node> {
    let mut level = vec![n];
    for _ in 0..5 {
        let mut next = Vec::new();
        for m in level {
            let mut cursor = m.walk();
            next.extend(m.named_children(&mut cursor));
        }
        let found = next.iter().rev().find_map(|c| {
            matches!(
                c.kind(),
                "arrow_function" | "function_expression" | "function"
            )
            .then(|| c.child_by_field_name("body"))
            .flatten()
            .filter(|b| b.kind() == "statement_block")
        });
        if found.is_some() {
            return found;
        }
        level = next;
    }
    None
}

/// An oversized item is cut before the members of its body (a wrapper's declaration's body; in JavaScript and
/// TypeScript, a callback's body when the statement has none), and inside a member that is over the budget itself, or
/// that does not begin a line (Go's `statement_list`, a `{` on the header's line), before the forms nested in it.
fn cuts(
    helpers: &[Helper],
    spec: &Spec,
    root: Node,
    n: Node,
    text: &str,
    nws: &Nws,
    budget: usize,
) -> Vec<(usize, usize)> {
    let inner = spec.inner(root, n, text);
    let body = match inner.child_by_field_name("body") {
        Some(b) => Some(b),
        // a Lisp form has no body field: its own child forms are the members
        None if helpers.contains(&Helper::LispForms) => Some(inner),
        None if helpers.contains(&Helper::JsCallbackBody) => callback_body(n),
        None => None,
    };
    let mut out = Vec::new();
    if let Some(body) = body {
        nested_cuts(body, text, nws, budget, &mut out);
    }
    out
}

/// The cut points inside ROOT: each child that begins a line and fits the budget, the cut points inside the others. A
/// loop: a file can nest deeper than a stack holds.
fn nested_cuts(root: Node, text: &str, nws: &Nws, budget: usize, out: &mut Vec<(usize, usize)>) {
    // the children of N, the first on top: the cuts are in the order of the file
    fn below<'t>(n: Node<'t>, todo: &mut Vec<Node<'t>>) {
        let mut cursor = n.walk();
        let from = todo.len();
        todo.extend(
            n.named_children(&mut cursor)
                .filter(|c| !c.kind().contains("comment")),
        );
        todo[from..].reverse();
    }
    let mut todo = Vec::new();
    below(root, &mut todo);
    while let Some(c) = todo.pop() {
        let (s, e) = (c.start_byte(), c.end_byte());
        // only the white space before it is read: a whole line can hold the file
        let before = text[..s].trim_end_matches(|c: char| c != '\n' && c.is_whitespace());
        let begins_line = before.is_empty() || before.ends_with('\n');
        if begins_line && (nws.count(s, e) <= budget || c.named_child_count() == 0) {
            out.push((s, e));
        } else {
            below(c, &mut todo);
        }
    }
}

pub(super) fn chunk(
    b: &saman::Blocking,
    set: &ParserSet,
    lang: Lang,
    path: &str,
    generated: bool,
    text: &str,
    budget: usize,
) -> Result<Option<super::worker::Chunked>, String> {
    // the hub's set: the grammar parses in its own process
    let cut = set.with_worker(b, lang, |w| {
        let done = w.chunk(b, path, generated, text, budget);
        (w.pack().to_owned(), done)
    });
    if let Some((pack, done)) = cut {
        use super::Unavailable;
        use super::worker::WorkerError;
        return match done {
            Ok(done) => Ok(Some(done)),
            Err(WorkerError::Dead(why)) => {
                set.say(&pack, Unavailable::Worker(why));
                Ok(None)
            }
            Err(e) => Err(e.to_string()),
        };
    }
    let (Some(spec), Some(language)) = (set.spec(lang), set.language(lang)) else {
        return Ok(None);
    };
    match chunk_with(
        set.kinds().helpers(lang),
        spec,
        language,
        set.refs(lang),
        path,
        generated,
        text,
        budget,
    ) {
        Ok(done) => Ok(Some(done)),
        Err(why) => Err(why.to_string()),
    }
}

/// A file chunked by SPEC on LANGUAGE (a built-in pack's, or the one a worker was given), its references by TAGS.
#[allow(clippy::too_many_arguments)]
pub(super) fn chunk_with(
    helpers: &[Helper],
    spec: &Spec,
    language: &tree_sitter::Language,
    tags: Option<&tree_sitter::Query>,
    path: &str,
    generated: bool,
    text: &str,
    budget: usize,
) -> Result<super::worker::Chunked, Refused> {
    let until = Until::start();
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(language).map_err(|_| Refused::NoTree)?;
    let tree = bounds::parse(&mut parser, text, until)?;
    let root = tree.root_node();
    let mut cursor = root.walk();
    // a body that stands beside its head is one form with it
    let tails = spec.tails(root, root, text);
    let joined: std::collections::HashSet<usize> = tails.values().map(|t| t.id()).collect();
    let nodes: Vec<Node> = root
        .children(&mut cursor)
        .filter(|n| !n.kind().contains("comment") && !joined.contains(&n.id()))
        .collect();
    let end_of = |n: &Node| tails.get(&n.id()).map_or(n.end_byte(), |t| t.end_byte());
    let nws = Nws::new(text);
    let node_at = |start: usize| {
        nodes
            .binary_search_by_key(&start, |n| n.start_byte())
            .ok()
            .map(|i| nodes[i])
    };
    let (chunks, symbols) = merge::assemble(merge::Input {
        path,
        generated,
        text,
        budget,
        title: None,
        spans: nodes.iter().map(|n| (n.start_byte(), end_of(n))).collect(),
        // past the file's time the walk goes on with plain forms, and its result is not used
        analyse: &|s, e| match node_at(s).filter(|_| !until.passed()) {
            Some(n) => Form {
                end: e,
                ..analyse(spec, root, n, text)
            },
            None => Form::plain(s, e),
        },
        heading: &|_, _| None,
        cuts: &|f| {
            node_at(f.start)
                .filter(|_| !until.passed())
                .map(|n| match tails.get(&n.id()) {
                    Some(tail) => {
                        let mut out = Vec::new();
                        nested_cuts(*tail, text, &nws, budget, &mut out);
                        out
                    }
                    None => cuts(helpers, spec, root, n, text, &nws, budget),
                })
                .unwrap_or_default()
        },
    });
    let refs = tags.map_or_else(Vec::new, |q| refs::of_tree_with(q, &tree, text, until));
    if until.passed() {
        return Err(Refused::Slow);
    }
    Ok((chunks, symbols, refs))
}

/// What the engine finds in the top-level node N of the tree rooted at ROOT (the pack's `chunks.scm`).
fn analyse(spec: &Spec, root: Node, n: Node, text: &str) -> Form {
    let mut form = Form::plain(n.start_byte(), n.end_byte());
    form.head = n.kind().to_string();
    let (defs, doc) = spec.analyse(root, n, text);
    form.defs = defs;
    form.doc = doc;
    form
}

#[cfg(test)]
mod tests {
    /// The grammar a kind asks the registry for is the first one its pack owns: the pack is the one place the name lives.
    #[test]
    fn a_kinds_grammar_is_its_packs() {
        let kinds = crate::chunk::Kinds::opened();
        for &k in kinds.langs() {
            let m = skald::builtin::get(kinds.pack_name(&k)).expect("a built-in pack");
            let first = m
                .grammars
                .iter()
                .find(|g| g.repo.is_some())
                .expect("it owns one");
            assert_eq!(first.name, kinds.grammar_name(&k));
        }
    }

    #[test]
    fn every_pack_queries_compile_against_its_grammar() {
        saman::entry(|b| {
            let set = super::super::parsers::set_from_env(b);
            for (pack, r) in set.check_queries() {
                assert!(r.is_ok(), "{pack}: {r:?}");
            }
        })
        .unwrap();
    }
}
