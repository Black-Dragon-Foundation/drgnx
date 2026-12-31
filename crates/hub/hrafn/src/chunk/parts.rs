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

fn field_of(want: Want) -> &'static str {
    match want {
        Want::Params => "parameters",
        Want::Args => "arguments",
    }
}

/// What LANGUAGE says of the name at byte AT of TEXT, whose tree is TREE.
pub fn of_tree(language: &Language, tree: &Tree, text: &str, at: usize, want: Want) -> Looked {
    let field = field_of(want);
    let mut looked = Looked {
        named: language.field_id_for_name(field).is_some(),
        ..Looked::default()
    };
    let Some(name) = tree.root_node().named_descendant_for_byte_range(at, at + 1) else {
        return looked;
    };
    looked.import = std::iter::successors(Some(name), Node::parent).any(|n| {
        let kind = n.kind();
        kind.contains("import") || kind.starts_with("use_") || kind == "preproc_include"
    });
    let holds = |n: Node<'_>| n.start_byte() <= at && at < n.end_byte();
    let above = std::iter::successors(name.parent(), Node::parent);
    for node in above.take(UP_MOST) {
        let fields: &[&str] = match want {
            Want::Params => &DEF_NAMES,
            Want::Args => &CALLEES,
        };
        let mut held = fields.iter().filter_map(|f| node.child_by_field_name(f));
        let Some(head) = held.find(|n| holds(*n)) else {
            continue;
        };
        // `f = function(a) ...`: the list is the value's
        let value = match want {
            Want::Params => node.child_by_field_name("value"),
            Want::Args => None,
        };
        let list = [Some(node), value]
            .into_iter()
            .flatten()
            .find_map(|n| n.child_by_field_name(field));
        let Some(list) = list else {
            continue;
        };
        let member = match want {
            Want::Params => std::iter::successors(node.parent(), Node::parent)
                .any(|n| n.kind().contains("class")),
            Want::Args => {
                head != name
                    || ["object", "receiver"]
                        .iter()
                        .any(|f| node.child_by_field_name(f).is_some())
            }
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
            for name in ["shell", "json", "yaml", "toml", "markdown", "dockerfile"] {
                assert_eq!(has(name), (false, false), "{name}");
            }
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
        })
        .unwrap();
    }
}
