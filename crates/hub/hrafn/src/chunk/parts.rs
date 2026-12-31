//! The parameter list of a definition and the argument list of a call, as a grammar names them: the fields `parameters`
//! (also through a declarator) and `arguments`. No language is named here: a grammar with these fields has both, one
//! without them has neither.

use serde::{Deserialize, Serialize};
use tree_sitter::{Language, Node, Tree};

use super::ParserSet;
use crate::files::Lang;

/// Which list is asked for at the place of a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Want {
    Params,
    Args,
    /// The top-level statement that holds the name, with the comments right above it: its bytes, its names, and why
    /// it cannot be taken out alone.
    Unit,
    /// The names and strings inside the imports of the whole text.
    Imports,
    /// The string or comment that holds the place, if one does.
    Quiet,
}

/// A list of parameters or arguments, in bytes of the text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    /// The list with its brackets.
    pub start: usize,
    pub end: usize,
    pub items: Vec<(usize, usize)>,
    /// Of a definition: it stands in a class. Of a call: it is made on something (`a.f()`).
    pub member: bool,
    /// Why the entries cannot be told apart by their places alone, when they cannot.
    pub unfit: Option<String>,
}

/// What the grammar says at a place.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Looked {
    pub part: Option<Part>,
    /// The grammar names such a list at all.
    pub named: bool,
    /// The place stands in an import.
    pub import: bool,
}

/// The fields that hold a definition's name.
const DEF_NAMES: [&str; 2] = ["name", "declarator"];
/// The fields that hold what a call calls.
const CALLEES: [&str; 5] = ["function", "name", "method", "constructor", "type"];
/// How far above the name its definition or call stands at most.
const UP_MOST: usize = 4;

fn is_import(kind: &str) -> bool {
    kind.contains("import")
        || kind.starts_with("use_")
        || kind.starts_with("using")
        || kind == "preproc_include"
}

/// The named leaves of NODE that name something, and with STRINGS its strings.
fn words(node: Node<'_>, strings: bool, out: &mut Vec<(usize, usize)>) {
    let kind = node.kind();
    if strings && node.is_named() && kind.contains("string") {
        out.push((node.start_byte(), node.end_byte()));
        return;
    }
    if node.is_named() && node.named_child_count() == 0 {
        if kind.contains("identifier") || kind == "name" || kind == "symbol" {
            out.push((node.start_byte(), node.end_byte()));
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        words(child, strings, out);
    }
}

fn imports_of(node: Node<'_>, out: &mut Vec<(usize, usize)>) {
    if node.is_named() && is_import(node.kind()) {
        words(node, true, out);
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        imports_of(child, out);
    }
}

/// How many names the statement CORE declares: its own declarators, and its children that have a name.
fn declared(core: Node<'_>) -> usize {
    let mut cursor = core.walk();
    let declarators = core
        .children_by_field_name("declarator", &mut cursor)
        .count();
    let mut cursor = core.walk();
    let named = core
        .named_children(&mut cursor)
        .filter(|c| c.child_by_field_name("name").is_some())
        .count();
    declarators.max(named + usize::from(core.child_by_field_name("name").is_some()))
}

/// [`Want::Unit`] for the name node NAME.
fn unit(name: Node<'_>, text: &str) -> Part {
    let mut top = name;
    let mut nested = false;
    while let Some(parent) = top.parent() {
        if parent.parent().is_none() {
            break;
        }
        nested |= parent.child_by_field_name("body") == Some(top);
        top = parent;
    }
    let mut core = top;
    while let Some(inner) = ["declaration", "definition"]
        .iter()
        .find_map(|f| core.child_by_field_name(f))
    {
        core = inner;
    }
    let mut first = top;
    while let Some(above) = first.prev_sibling() {
        if !above.kind().contains("comment") {
            break;
        }
        let between = text
            .get(above.end_byte()..first.start_byte())
            .unwrap_or_default();
        let held = text.get(above.byte_range()).unwrap_or_default();
        let lines = between.matches('\n').count() + usize::from(held.ends_with('\n'));
        if lines > 1 {
            break;
        }
        first = above;
    }
    let start = text[..first.start_byte()].rfind('\n').map_or(0, |i| i + 1);
    let last = text[..top.end_byte()].trim_end_matches('\n').len();
    let end = text[last..].find('\n').map_or(text.len(), |i| last + i + 1);
    let before = text[start..first.start_byte()].trim();
    let after = text[last..end].trim();
    let unfit = if nested {
        Some("it is not at the top level of its file")
    } else if declared(core) > 1 {
        Some("its statement defines more than one name")
    } else if !before.is_empty() || !matches!(after, "" | ";") {
        Some("other text stands on its lines")
    } else {
        None
    };
    let mut items = Vec::new();
    words(top, false, &mut items);
    Part {
        start,
        end,
        items,
        member: false,
        unfit: unfit.map(str::to_owned),
    }
}

/// [`Want::Imports`] of the whole tree under ROOT.
fn imports(language: &Language, root: Node<'_>, text: &str) -> Part {
    let marked = (0..language.node_kind_count() as u16)
        .filter(|&id| language.node_kind_is_named(id))
        .any(|id| language.node_kind_for_id(id).is_some_and(is_import));
    let mut items = Vec::new();
    imports_of(root, &mut items);
    Part {
        start: 0,
        end: text.len(),
        items,
        member: false,
        unfit: (!marked).then(|| "its grammar names no import".to_owned()),
    }
}

/// [`Want::Quiet`] of the node AT: none for code, also code that stands inside a string.
fn quiet(at: Node<'_>) -> Option<Part> {
    for node in std::iter::successors(Some(at), Node::parent) {
        let kind = node.kind();
        if kind.contains("interpolation") || kind.contains("substitution") {
            return None;
        }
        if node.is_named() && (kind.contains("comment") || kind.contains("string")) {
            return Some(Part {
                start: node.start_byte(),
                end: node.end_byte(),
                items: Vec::new(),
                member: kind.contains("comment"),
                unfit: None,
            });
        }
    }
    None
}

/// What LANGUAGE says of the name at byte AT of TEXT, whose tree is TREE.
pub fn of_tree(language: &Language, tree: &Tree, text: &str, at: usize, want: Want) -> Looked {
    if want == Want::Imports {
        return Looked {
            part: Some(imports(language, tree.root_node(), text)),
            named: true,
            import: false,
        };
    }
    let field = if want == Want::Params {
        "parameters"
    } else {
        "arguments"
    };
    let mut looked = Looked {
        named: language.field_id_for_name(field).is_some(),
        ..Looked::default()
    };
    let Some(name) = tree.root_node().named_descendant_for_byte_range(at, at + 1) else {
        return looked;
    };
    looked.import = std::iter::successors(Some(name), Node::parent).any(|n| is_import(n.kind()));
    let found = match want {
        Want::Unit => Some(unit(name, text)),
        Want::Quiet => quiet(name),
        _ => None,
    };
    if matches!(want, Want::Unit | Want::Quiet) {
        looked.named = true;
        looked.part = found;
        return looked;
    }
    let holds = |n: Node<'_>| n.start_byte() <= at && at < n.end_byte();
    let above = std::iter::successors(name.parent(), Node::parent);
    for node in above.take(UP_MOST) {
        let fields: &[&str] = if want == Want::Params {
            &DEF_NAMES
        } else {
            &CALLEES
        };
        let mut held = fields.iter().filter_map(|f| node.child_by_field_name(f));
        let Some(head) = held.find(|n| holds(*n)) else {
            continue;
        };
        // `f = function(a) ...`: the list is the value's
        let value = (want == Want::Params)
            .then(|| node.child_by_field_name("value"))
            .flatten();
        let list = [Some(node), value]
            .into_iter()
            .flatten()
            .find_map(|n| n.child_by_field_name(field));
        let Some(list) = list else {
            continue;
        };
        let member = if want == Want::Params {
            std::iter::successors(node.parent(), Node::parent).any(|n| n.kind().contains("class"))
        } else {
            head != name
                || ["object", "receiver"]
                    .iter()
                    .any(|f| node.child_by_field_name(f).is_some())
        };
        looked.part = Some(part_of(list, text, member, want));
        break;
    }
    looked
}

fn part_of(list: Node<'_>, text: &str, member: bool, want: Want) -> Part {
    let mut cursor = list.walk();
    let all: Vec<Node<'_>> = list.named_children(&mut cursor).collect();
    let mut unfit = None;
    if !text[list.byte_range()].starts_with('(') {
        unfit = Some("the list has no brackets");
    }
    let mut items: Vec<(usize, usize)> = Vec::new();
    for node in &all {
        let kind = node.kind();
        if kind.contains("comment") {
            unfit = Some("the list has a comment");
            continue;
        }
        let by_name = ["keyword", "splat", "spread"];
        if want == Want::Args
            && (by_name.iter().any(|k| kind.contains(k))
                || node.child_by_field_name("value").is_some()
                    && node.child_by_field_name("name").is_some())
        {
            unfit = Some("it names or spreads an argument");
        }
        let mut names = node.walk();
        if want == Want::Params && node.children_by_field_name("name", &mut names).count() > 1 {
            unfit = Some("one entry declares several names");
        }
        if let Some((_, end)) = items.last()
            && !text[*end..node.start_byte()].contains(',')
        {
            unfit = Some("the entries are not divided by commas");
        }
        items.push((node.start_byte(), node.end_byte()));
    }
    // `(void)` of C declares nothing
    if let [(from, to)] = items.as_slice()
        && &text[*from..*to] == "void"
    {
        items.clear();
    }
    Part {
        start: list.start_byte(),
        end: list.end_byte(),
        items,
        member,
        unfit: unfit.map(str::to_owned),
    }
}

/// [`of_tree`] for TEXT, the file PATH, by the parse worker of its grammar where the set has workers. None: no grammar
/// reads the file.
pub fn of_file(
    b: &saman::Blocking,
    set: &ParserSet,
    (path, lang): (&str, Lang),
    text: &str,
    at: usize,
    want: Want,
) -> Option<Looked> {
    if lang == Lang::TEXT {
        return set.claims(path)?.part(b, text, at, want).ok();
    }
    if let Some(found) = set.with_worker(b, lang, |w| w.part(b, text, at, want)) {
        return found.ok();
    }
    let language = set.language(lang)?;
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(language).ok()?;
    let tree = super::bounds::parse(&mut parser, text, super::bounds::Until::start()).ok()?;
    Some(of_tree(language, &tree, text, at, want))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Proves: which grammars name a parameter list and an argument list, so that no page claims more.
    #[test]
    fn each_grammar_says_whether_it_names_the_lists() {
        saman::entry(|b| {
            let set = crate::chunk::parsers::set_from_env(b);
            let has = |name: &str| {
                let lang = Lang::parse(name);
                let language = set.language(lang).unwrap_or_else(|| panic!("{name}"));
                let named = |f: &str| language.field_id_for_name(f).is_some();
                (named("parameters"), named("arguments"))
            };
            let both = [
                "rust",
                "c",
                "cpp",
                "python",
                "javascript",
                "typescript",
                "tsx",
                "go",
                "java",
                "csharp",
                "luau",
            ];
            for name in both {
                assert_eq!(has(name), (true, true), "{name}");
            }
            assert_eq!(has("elisp"), (true, false));
            // JSON, YAML, TOML, Markdown and Dockerfile have no `[hrafn]` language: this set holds no grammar of theirs
            assert_eq!(has("shell"), (false, false));
        })
        .unwrap();
    }

    // Proves: a move takes a top-level definition with its comment and decorator, refuses a nested one and a statement
    // of two names, and a grammar with no import node says so.
    #[test]
    fn the_unit_the_imports_and_the_quiet_places() {
        saman::entry(|b| {
            let set = crate::chunk::parsers::set_from_env(b);
            let look = |path: &str, lang: &str, text: &str, at: &str, want| {
                let at = text.find(at).unwrap();
                let lang = (path, Lang::parse(lang));
                of_file(b, &set, lang, text, at, want).unwrap().part
            };
            let py = "import os\n\n# the area\n@cached\ndef area(r):\n    return r\nclass A:\n    def f(self):\n        pass\n";
            let unit = look("a.py", "python", py, "area(r", Want::Unit).unwrap();
            assert_eq!(
                &py[unit.start..unit.end],
                "# the area\n@cached\ndef area(r):\n    return r\n"
            );
            assert_eq!(unit.unfit, None);
            let nested = look("a.py", "python", py, "f(self", Want::Unit).unwrap();
            assert!(nested.unfit.unwrap().contains("top level"));
            let js = "const a = 1, b = 2;\nexport const c = 3, d = 4;\n";
            for name in ["a =", "c ="] {
                let two = look("a.js", "javascript", js, name, Want::Unit).unwrap();
                assert!(two.unfit.unwrap().contains("more than one"), "{name}");
            }
            let held = look("a.py", "python", py, "os", Want::Imports).unwrap();
            assert_eq!((held.items.len(), held.unfit), (1, None));
            let shell = look("a.sh", "shell", "a=1\n", "a", Want::Imports).unwrap();
            assert!(shell.unfit.is_some());
            let s = "x = \"area\"\ny = f\"{area}\"\n";
            assert!(look("a.py", "python", s, "area", Want::Quiet).is_some());
            assert!(look("a.py", "python", s, "area}", Want::Quiet).is_none());
        })
        .unwrap();
    }

    // Proves: the list of a definition and of a call are found at the name, also through a declarator, and a call with
    // a named argument says that its places do not count.
    #[test]
    fn the_lists_stand_at_the_name() {
        saman::entry(|b| {
            let set = crate::chunk::parsers::set_from_env(b);
            let items = |path: &str, lang: &str, text: &str, at: &str, want| {
                let at = text.find(at).unwrap();
                let lang = (path, Lang::parse(lang));
                let part = of_file(b, &set, lang, text, at, want).unwrap().part;
                let part = part.unwrap_or_else(|| panic!("{text}"));
                let items: Vec<String> = part
                    .items
                    .iter()
                    .map(|&(a, z)| text[a..z].to_owned())
                    .collect();
                (items, part.unfit.is_some())
            };
            let c = "int add(int a, int b) { return a; }\n";
            let found = items("a.c", "c", c, "add", Want::Params);
            assert_eq!(found.0, ["int a", "int b"]);
            let py = "def f(a, b):\n    pass\no.f(1, b=2)\n";
            let found = items("a.py", "python", py, "f(a", Want::Params);
            assert_eq!(found, (vec!["a".to_owned(), "b".to_owned()], false));
            assert!(items("a.py", "python", py, "f(1", Want::Args).1);
            // the text that the signature test of a list with no comma gives the grammar: two entries, nothing between
            let none = "area(1 2)\n";
            let found = items("a.py", "python", none, "area", Want::Args);
            assert_eq!(found, (vec!["1".to_owned(), "2".to_owned()], true));
        })
        .unwrap();
    }
}
