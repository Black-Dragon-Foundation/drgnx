//! References: the names a file uses, from the tree the chunker already parsed (no second parse).
//!
//! - **tree-sitter languages** run the pack's `queries/tags.scm` and keep the matches with a `@reference.*` capture,
//!   whose `@name` is the name: the grammar's own tags query for Rust, Python, JavaScript, Go and Java; TypeScript's
//!   (types, `new`) with the calls added; small ones of our own for C (calls; its query has definitions only) and
//!   shell (commands; bash ships none). Rust's adds calls through a path or inside a macro's tokens, fields (read, set,
//!   matched), upper-case constants and types (named as a type, or as a capitalised path's qualifier), and every
//!   segment of a path, called or not (`Params::Variant` in a pattern uses both). A name node two patterns match counts
//!   once. A Rust name reached through a path counts a second time as `Q::name`, Q the path's
//!   last segment ([`qualifier`]).
//! - **Emacs Lisp** takes the symbol atoms of each top-level form, minus the name the form defines, keywords, `&`
//!   markers, `t`, `nil` and the special forms and core macros ([`LISP_SKIP`]).
//! - Org, Markdown and text have none. A name shorter than 2 characters is dropped.

use super::definers;
use super::ts::Kind;
use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;
use tree_sitter::{CaptureQuantifier, Node, Query, QueryCursor, StreamingIterator, Tree};

/// How many first lines a reference keeps.
pub const LINES: usize = 8;

/// One name a file uses: how often, and the first [`LINES`] lines (from 1) it is used on.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Ref {
    pub name: String,
    pub n: u32,
    pub lines: Vec<u32>,
}

/// Special forms and core macros, which a Lisp form uses but no project defines.
const LISP_SKIP: &[&str] = &[
    "and",
    "catch",
    "cond",
    "condition-case",
    "dolist",
    "dotimes",
    "function",
    "if",
    "interactive",
    "lambda",
    "let",
    "let*",
    "or",
    "pcase",
    "prog1",
    "prog2",
    "progn",
    "quote",
    "save-current-buffer",
    "save-excursion",
    "save-restriction",
    "setq",
    "setq-default",
    "unless",
    "unwind-protect",
    "when",
    "while",
];

/// KIND's pack's `queries/tags.scm`, compiled into the hub.
pub(super) fn tags_source(kind: Kind) -> &'static str {
    macro_rules! tags {
        ($p:literal) => {
            include_str!(concat!("../../../../../packs/", $p, "/queries/tags.scm"))
        };
    }
    match kind {
        Kind::Rust => tags!("rust"),
        Kind::C => tags!("c"),
        Kind::Cpp => tags!("cpp"),
        Kind::Shell => tags!("shell"),
        Kind::Python => tags!("python"),
        Kind::JavaScript => tags!("javascript"),
        Kind::TypeScript => tags!("typescript"),
        Kind::Tsx => tags!("tsx"),
        Kind::Go => tags!("go"),
        Kind::Java => tags!("java"),
        Kind::Csharp => tags!("csharp"),
    }
}

/// KIND's reference query on its pack's grammar, compiled on first use; none while the grammar is not built or when
/// the query does not compile against it (a test pins that each one does). Only a built one is kept.
fn compile(kind: Kind) -> Option<Query> {
    compile_tags(&super::registry::language(kind)?, tags_source(kind))
}

/// SOURCE (a `tags.scm`) against LANGUAGE with only its reference patterns left on.
pub(super) fn compile_tags(language: &tree_sitter::Language, source: &str) -> Option<Query> {
    let mut q = Query::new(language, source).ok()?;
    // the tags queries also match definitions (some with doc predicates): only references run
    let refs: Vec<usize> = q
        .capture_names()
        .iter()
        .enumerate()
        .filter(|(_, c)| c.starts_with("reference"))
        .map(|(i, _)| i)
        .collect();
    for p in 0..q.pattern_count() {
        let used = q.capture_quantifiers(p);
        if !refs.iter().any(|&i| used[i] != CaptureQuantifier::Zero) {
            q.disable_pattern(p);
        }
    }
    Some(q)
}

pub(super) fn query(kind: Kind) -> Option<&'static Query> {
    static QUERIES: Mutex<Vec<(Kind, &'static Query)>> = Mutex::new(Vec::new());
    let mut all = saman::lock(&QUERIES);
    if let Some((_, q)) = all.iter().find(|(k, _)| *k == kind) {
        return Some(q);
    }
    let q: &'static Query = Box::leak(Box::new(compile(kind)?));
    all.push((kind, q));
    Some(q)
}

/// Names and their lines, counted.
#[derive(Default)]
struct Tally(BTreeMap<String, (u32, Vec<u32>)>);

impl Tally {
    fn add(&mut self, name: &str, line: u32) {
        if name.chars().count() < 2 {
            return;
        }
        // a name seen before is found without allocating its key again
        if !self.0.contains_key(name) {
            self.0.insert(name.to_string(), (0, Vec::new()));
        }
        let (n, lines) = self.0.get_mut(name).expect("inserted above");
        *n += 1;
        if lines.len() < LINES && !lines.contains(&line) {
            lines.push(line);
        }
    }

    fn done(self) -> Vec<Ref> {
        self.0
            .into_iter()
            .map(|(name, (n, lines))| Ref { name, n, lines })
            .collect()
    }
}

fn line_of(n: Node) -> u32 {
    n.start_position().row as u32 + 1
}

/// The references of TREE under the compiled reference query Q.
pub(super) fn of_tree_with(q: &Query, tree: &Tree, text: &str) -> Vec<Ref> {
    let Some(name_ix) = q.capture_index_for_name("name") else {
        return Vec::new();
    };
    let is_ref: Vec<bool> = q
        .capture_names()
        .iter()
        .map(|c| c.starts_with("reference"))
        .collect();
    let mut tally = Tally::default();
    // a name node that two patterns match (a method call is also a field expression) is one use
    let mut seen: HashSet<usize> = HashSet::new();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(q, tree.root_node(), text.as_bytes());
    while let Some(m) = matches.next() {
        if !m.captures().iter().any(|c| is_ref[c.index as usize]) {
            continue;
        }
        for c in m.captures().iter().filter(|c| c.index == name_ix) {
            if !seen.insert(c.node.id()) {
                continue;
            }
            if let Ok(name) = c.node.utf8_text(text.as_bytes()) {
                tally.add(name, line_of(c.node));
                if let Some(q) = qualifier(c.node, text) {
                    tally.add(&format!("{q}::{name}"), line_of(c.node));
                }
            }
        }
    }
    tally.done()
}

/// The last segment of the path a name node N is reached through, when N is the name of a Rust path
/// (`TreeSpec::main`, `crate::flakes::on_hold`: `TreeSpec`, `flakes`): the qualified name `Q::name` is a reference of
/// its own, which `find_usages` asks for by `Type::name`. `self`, `Self`, `super` and `crate` qualify nothing.
fn qualifier<'t>(n: Node, text: &'t str) -> Option<&'t str> {
    let parent = n.parent()?;
    if parent.kind() != "scoped_identifier" || parent.child_by_field_name("name")? != n {
        return None;
    }
    let path = parent.child_by_field_name("path")?;
    let last = match path.kind() {
        "identifier" => path,
        "scoped_identifier" => path.child_by_field_name("name")?,
        _ => return None,
    };
    let q = last.utf8_text(text.as_bytes()).ok()?;
    (!matches!(q, "self" | "Self" | "super" | "crate")).then_some(q)
}

/// The references of an Emacs Lisp file: TREE is its parse of TEXT.
pub(super) fn of_lisp(tree: &Tree, text: &str) -> Vec<Ref> {
    let mut tally = Tally::default();
    let root = tree.root_node();
    let mut forms = root.walk();
    for form in root.children(&mut forms) {
        let head = definers::atoms(text, form.start_byte(), form.end_byte(), 2);
        let own = match head.as_slice() {
            [h, name, ..] if definers::definer(&text[h.start..h.end]).is_some() => {
                Some(&text[name.start..name.end])
            }
            _ => None,
        };
        let mut stack = vec![form];
        while let Some(n) = stack.pop() {
            if n.kind() == "symbol" {
                let s = &text[n.start_byte()..n.end_byte()];
                let skip = s.starts_with(':')
                    || s.starts_with('&')
                    || matches!(s, "t" | "nil")
                    || Some(s) == own
                    || LISP_SKIP.contains(&s)
                    || definers::definer(s).is_some();
                if !skip {
                    tally.add(s, line_of(n));
                }
                continue;
            }
            let mut c = n.walk();
            // reversed, so the stack hands them out in source order
            let kids: Vec<Node> = n.named_children(&mut c).collect();
            stack.extend(kids.into_iter().rev());
        }
    }
    tally.done()
}
