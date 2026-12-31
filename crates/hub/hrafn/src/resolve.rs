//! The resolver (agent workbench, spec §5.2 and §5.4): which uses of a name reach one definition. `change rename` and the
//! other change ops apply only to the sites that [`uses_of`] proves; the rest are listed as ambiguous, with the reason. `tx
//! check` asks [`unresolved`] for the names of a changed file that nothing defines.
//!
//! Rust first: a definition and the uses that reach it through `use` items, paths and the module tree (a file's module is its
//! path under `src`); another crate reaches it by the crate's name in `Cargo.toml`, and a `pub use` gives it another path
//! (`reach`). A file that is not Rust and holds the name is one ambiguous site for each line (`NoGrammar`).
//! The resolver reads syntax only: it has no types, so a method called on a value is proven only when no other type of the
//! view defines a method of that name.

use std::collections::{BTreeMap, BTreeSet};

use tree_sitter::{Node, Parser};

use crate::chunk::{ParserSet, bounds, on_parse_stack};
use crate::files::Lang;

mod reach;
use reach::{Package, Reach};
mod moving;
mod signature;
mod uses;
pub use moving::{Moved, binds, can_move, move_item};
pub use signature::{ParamEdit, Use, rewrite_call, rewrite_params, use_at};
pub use uses::{Unused, add_use, remove_use, unused_uses};

/// The definition that a resolver asks about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefRef {
    pub path: String,
    pub name: String,
    /// The type or trait that holds the definition (a method), when it has one.
    pub definer: Option<String>,
}

/// A use of a name, and what is known of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Site {
    /// The use reaches the definition: the grammar and the module tree prove it.
    Proven { path: String, line: u32, col: u32 },
    /// The use may reach the definition; WHY says what is missing.
    Ambiguous {
        path: String,
        line: u32,
        /// The column of the name; 0 in a file that is not Rust, where only the line is known.
        col: u32,
        why: AmbiguousWhy,
    },
}

/// Why a site is not proven.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AmbiguousWhy {
    /// Another type has a definition of the same name, and the receiver's type is not known.
    SameNameOtherType,
    /// The use is in the body of a macro.
    MacroBody,
    /// The name comes through a re-export that the resolver does not follow.
    ReExport,
    /// A glob import may bring the name.
    GlobImport,
    /// The file's language has no resolver.
    NoGrammar,
    /// The name is there, and no rule shows that it is this definition.
    Unproven,
    /// A method called on a value: the resolver reads no types.
    MethodCall,
    /// The function is used as a value: its calls are not at this place. Only `change signature` says so.
    AsValue,
    /// A language server was asked about the name at this place and said nothing: silence proves nothing.
    ServerSilent,
    /// A language server names the definition for this place and did not rename it.
    NotRenamed,
    /// The language server was not asked: the call asks about at most so many places.
    ServerLimit,
    /// No language server runs for the file, and its language has no other rules.
    NoServer,
    /// A string, a configuration or a document names the module of a definition that moves.
    Named,
}

/// The files of a view and their text.
pub trait ResolveView {
    /// Every file of the view, by path.
    fn files(&self) -> villa::Result<Vec<String>>;
    /// The text of PATH; none for a file that is not there.
    fn text(&self, path: &str) -> villa::Result<Option<String>>;
}

/// A view over texts that the caller holds: the overlay's texts, or the texts of a test.
#[derive(Clone, Debug, Default)]
pub struct Texts(pub BTreeMap<String, String>);

impl ResolveView for Texts {
    fn files(&self) -> villa::Result<Vec<String>> {
        Ok(self.0.keys().cloned().collect())
    }

    fn text(&self, path: &str) -> villa::Result<Option<String>> {
        Ok(self.0.get(path).cloned())
    }
}

/// A parsed Rust file.
struct Parsed {
    text: String,
    tree: tree_sitter::Tree,
}

/// TEXT's tree by LANGUAGE, parsed on a thread of its own; none when no tree came in time. The caller asked a parse
/// worker first ([`ParserSet::probe`]).
fn tree_of(
    b: &saman::Blocking,
    language: tree_sitter::Language,
    text: &str,
) -> Option<tree_sitter::Tree> {
    let text = text.to_owned();
    on_parse_stack(b, move || {
        let mut parser = Parser::new();
        parser.set_language(&language).ok()?;
        bounds::parse_deep(&mut parser, &text, bounds::Until::start()).ok()
    })?
}

impl Parsed {
    /// TEXT, the file PATH, parsed; none with no Rust grammar. `Err`: the grammar's worker did not read the file, so
    /// this process does not (task bl-x2trc), and the operation is refused.
    fn of(
        b: &saman::Blocking,
        set: &ParserSet,
        path: &str,
        text: &str,
    ) -> villa::Result<Option<Parsed>> {
        let Some(lang) = crate::structural::language(set, Lang::RUST) else {
            return Ok(None);
        };
        set.probe(b, Lang::RUST, text, false).map_err(|why| {
            villa::Error::invalid(format!(
                "{path}: it cannot be read: {why}. Nothing is changed"
            ))
        })?;
        Ok(tree_of(b, lang, text).map(|tree| Parsed {
            text: text.to_owned(),
            tree,
        }))
    }

    fn src(&self, n: Node<'_>) -> &str {
        n.utf8_text(self.text.as_bytes()).unwrap_or_default()
    }
}

/// Every node of the tree under N, parent first. A loop, not a call of itself: a file can nest deeper than a stack holds.
fn walk<'t>(n: Node<'t>, f: &mut dyn FnMut(Node<'t>)) {
    let mut cursor = n.walk();
    loop {
        f(cursor.node());
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

/// The module path of the file PATH: `src/a/b.rs` and `src/a/b/mod.rs` are `crate::a::b`, `src/lib.rs` is `crate`.
fn module_of(path: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let from = parts.iter().rposition(|p| *p == "src").map_or(0, |i| i + 1);
    let mut mods: Vec<String> = parts[from..].iter().map(|p| (*p).to_owned()).collect();
    if let Some(last) = mods.pop() {
        let stem = last.strip_suffix(".rs").unwrap_or(&last).to_owned();
        if !matches!(stem.as_str(), "mod" | "lib" | "main") {
            mods.push(stem);
        }
    }
    let mut out = vec!["crate".to_owned()];
    out.extend(mods);
    out
}

/// One name that a `use` item brings, or a glob.
struct Import {
    /// The full path as written, the name last.
    path: Vec<String>,
    /// The name it has in the file (the alias, or the last segment).
    local: String,
    glob: bool,
    line: u32,
    col: u32,
    /// Whether the `use` item is `pub` in some form.
    public: bool,
}

/// The imports under the `use` argument ARG, with PREFIX before them. A loop over its own list, not a call of itself: a
/// `use` can nest deeper than a stack holds. One prefix that is cut back, not a copy at each level: the time grows with
/// the size of the `use`, not with the square of its depth.
fn flatten(p: &Parsed, arg: Node<'_>, prefix: &[String], out: &mut Vec<Import>) {
    let at = |n: Node<'_>| {
        (
            n.start_position().row as u32 + 1,
            n.start_position().column as u32 + 1,
        )
    };
    let segs = |n: Node<'_>| -> Vec<String> {
        p.src(n)
            .split("::")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect()
    };
    let mut shared = prefix.to_vec();
    // each node with how much of the shared prefix is its own
    let mut todo = vec![(arg, shared.len())];
    while let Some((n, len)) = todo.pop() {
        shared.truncate(len);
        match n.kind() {
            "identifier" | "self" | "crate" | "super" => {
                let mut path = shared.clone();
                let name = p.src(n).to_owned();
                if name != "self" || shared.is_empty() {
                    path.push(name.clone());
                }
                let (line, col) = at(n);
                let local = path.last().cloned().unwrap_or_default();
                out.push(Import {
                    path,
                    local,
                    glob: false,
                    line,
                    col,
                    public: false,
                });
            }
            "scoped_identifier" => {
                let mut path = shared.clone();
                path.extend(segs(n));
                let name_node = n.child_by_field_name("name").unwrap_or(n);
                let (line, col) = at(name_node);
                let local = path.last().cloned().unwrap_or_default();
                out.push(Import {
                    path,
                    local,
                    glob: false,
                    line,
                    col,
                    public: false,
                });
            }
            "use_as_clause" => {
                if let (Some(path), Some(alias)) = (
                    n.child_by_field_name("path"),
                    n.child_by_field_name("alias"),
                ) {
                    let mut full = shared.clone();
                    full.extend(segs(path));
                    // where the name itself stands: the alias is another name
                    let (line, col) = at(path.child_by_field_name("name").unwrap_or(path));
                    out.push(Import {
                        path: full,
                        local: p.src(alias).to_owned(),
                        glob: false,
                        line,
                        col,
                        public: false,
                    });
                }
            }
            "use_wildcard" => {
                let mut path = shared.clone();
                let inner = p.src(n).trim_end_matches('*').trim_end_matches("::");
                path.extend(
                    inner
                        .split("::")
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty()),
                );
                let (line, col) = at(n);
                out.push(Import {
                    path,
                    local: String::new(),
                    glob: true,
                    line,
                    col,
                    public: false,
                });
            }
            "scoped_use_list" => {
                if let Some(path) = n.child_by_field_name("path") {
                    shared.extend(segs(path));
                }
                if let Some(list) = n.child_by_field_name("list") {
                    todo.push((list, shared.len()));
                }
            }
            "use_list" => {
                let mut cursor = n.walk();
                let mut items: Vec<_> = n.named_children(&mut cursor).collect();
                // the last one first onto the stack: they come off in the order of the file
                items.reverse();
                todo.extend(items.into_iter().map(|c| (c, len)));
            }
            _ => {}
        }
    }
}

/// The imports of the file, and the ranges of its `use` items (their identifiers are not uses of a name).
fn imports(p: &Parsed) -> Vec<Import> {
    let mut out = Vec::new();
    walk(p.tree.root_node(), &mut |n| {
        if n.kind() == "use_declaration"
            && let Some(arg) = n.child_by_field_name("argument")
        {
            let from = out.len();
            flatten(p, arg, &[], &mut out);
            let public = n
                .children(&mut n.walk())
                .any(|c| c.kind() == "visibility_modifier");
            for import in &mut out[from..] {
                import.public = public;
            }
        }
    });
    out
}

/// The path of an import written in the file whose module is M, as a path from the crate's root.
fn absolute(m: &[String], path: &[String]) -> Vec<String> {
    let mut base: Vec<String> = Vec::new();
    let mut rest = path;
    match path.first().map(String::as_str) {
        Some("crate") => {
            base.push("crate".to_owned());
            rest = &path[1..];
        }
        Some("self") => {
            base = m.to_vec();
            rest = &path[1..];
        }
        Some("super") => {
            base = m.to_vec();
            while rest.first().map(String::as_str) == Some("super") {
                if base.len() > 1 {
                    base.pop();
                }
                rest = &rest[1..];
            }
        }
        _ => {
            base = vec!["crate".to_owned()];
        }
    }
    base.extend(rest.iter().cloned());
    base
}

/// Whether the path as written in a file of module M names TARGET: from the crate's root, or from the file's own module.
fn names(m: &[String], path: &[String], target: &[String]) -> bool {
    if absolute(m, path) == target {
        return true;
    }
    if !matches!(
        path.first().map(String::as_str),
        Some("crate" | "self" | "super")
    ) {
        let mut own = m.to_vec();
        own.extend(path.iter().cloned());
        return own == target;
    }
    false
}

/// The type that the `impl` around N is for, when N is a method.
fn definer_of(p: &Parsed, n: Node<'_>) -> Option<String> {
    let mut at = n.parent();
    while let Some(a) = at {
        if a.kind() == "impl_item" {
            let ty = a.child_by_field_name("type")?;
            let text = p.src(ty);
            let name: String = text
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            return Some(name);
        }
        if a.kind() == "trait_item" {
            return a.child_by_field_name("name").map(|x| p.src(x).to_owned());
        }
        at = a.parent();
    }
    None
}

/// The folder of the crate that holds PATH: what stands before its last `src`. A file outside any `src` is its own.
fn crate_root(path: &str) -> &str {
    match path.rfind("/src/") {
        Some(at) => &path[..at],
        None if path.starts_with("src/") => "",
        None => path,
    }
}

/// Whether N stands in an `impl` of the type NAME that implements no trait: there `self` and `Self` are that type, and
/// its own methods come first.
fn in_own_impl(p: &Parsed, n: Node<'_>, name: &str) -> bool {
    std::iter::successors(n.parent(), |a| a.parent())
        .find(|a| a.kind() == "impl_item")
        .is_some_and(|a| {
            a.child_by_field_name("trait").is_none() && definer_of(p, n).as_deref() == Some(name)
        })
}

/// The items whose name a definition is.
const ITEMS: [&str; 9] = [
    "function_item",
    "function_signature_item",
    "struct_item",
    "enum_item",
    "union_item",
    "type_item",
    "trait_item",
    "const_item",
    "static_item",
];

/// The other nodes whose `name` declares something and uses nothing.
const DECLARES: [&str; 3] = ["mod_item", "enum_variant", "macro_definition"];

/// The line and column (from 1, the column in bytes) where N begins.
fn spot(n: Node<'_>) -> (u32, u32) {
    (
        n.start_position().row as u32 + 1,
        n.start_position().column as u32 + 1,
    )
}

/// Why the definition ITEM cannot be resolved where it is, if so.
fn unresolvable(item: Node<'_>) -> Option<&'static str> {
    let mut at = item.parent();
    while let Some(a) = at {
        match a.kind() {
            "mod_item" => return Some("a definition in an inline module cannot be resolved"),
            "function_item" => return Some("a definition inside a function cannot be resolved"),
            _ => at = a.parent(),
        }
    }
    None
}

/// The parse of TEXT, the file PATH, when its definitions can be resolved; else why not.
fn rust(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    text: &str,
) -> villa::Result<Result<Parsed, &'static str>> {
    if crate::files::classify(path, text.as_bytes()).0 != Lang::RUST {
        return Ok(Err("only a Rust definition can be resolved"));
    }
    Ok(Parsed::of(b, set, path, text)?.ok_or("no Rust grammar is installed"))
}

/// One definition that [`def_at`] takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Defined {
    pub name: String,
    /// The line of the name.
    pub line: u32,
    /// The first and the last line of the definition itself, as `symbols` and `outline` give them (its attributes and
    /// doc comments are not in them).
    pub start: u32,
    pub end: u32,
}

/// The definitions of a file of another language than Rust, as the definitions query of its language pack lists them:
/// their lines are those of `symbols` and `outline`, so a handle names the same range. A file with no such list is
/// refused: nothing says what its lines define.
fn listed_defs(
    b: &saman::Blocking,
    set: &ParserSet,
    (path, lang): (&str, Lang),
    text: &str,
    (start, end): (u32, u32),
) -> villa::Result<Vec<Defined>> {
    let budget = crate::chunk::BUDGET;
    let (_, symbols, _) = crate::chunk::chunk_file_refs(b, set, path, lang, false, text, budget);
    if symbols.is_empty() {
        return Err(villa::Error::invalid(format!(
            "{path}:{start}: no definition is known in this file: its language has no installed pack with a \
             definitions query, or the file has no definition"
        )));
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let lines: Vec<&str> = text.lines().collect();
    let names = |line: u32, name: &str| {
        let line = lines.get((line as usize).saturating_sub(1));
        line.is_some_and(|l| l.split(|c| !word(c)).any(|w| w == name))
    };
    let mut found: Vec<Defined> = Vec::new();
    for s in &symbols {
        let Some(line) = (s.line_start..=s.line_end).find(|&n| names(n, &s.name)) else {
            continue;
        };
        let seen = found.iter().any(|d| d.line == line && d.name == s.name);
        if (start..=end).contains(&line) && !seen {
            found.push(Defined {
                name: s.name.clone(),
                line,
                start: s.line_start,
                end: s.line_end,
            });
        }
    }
    Ok(found)
}

/// The definitions whose name is on one of the lines START to END of TEXT, the file PATH. Rust is read by the resolver's
/// own rules (with no grammar it is refused for the reason that [`def_at`] gives), another language by the definitions
/// query of its pack.
pub fn defs_in(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    text: &str,
    start: u32,
    end: u32,
) -> villa::Result<Vec<Defined>> {
    let lang = crate::files::classify(path, text.as_bytes()).0;
    if lang != Lang::RUST {
        return listed_defs(b, set, (path, lang), text, (start, end));
    }
    let p = rust(b, set, path, text)?.map_err(|why| {
        let to = if end == start {
            String::new()
        } else {
            format!("-{end}")
        };
        villa::Error::invalid(format!("{path}:{start}{to}: {why}"))
    })?;
    let mut found = Vec::new();
    walk(p.tree.root_node(), &mut |n| {
        if ITEMS.contains(&n.kind())
            && let Some(name) = n.child_by_field_name("name")
            && (start..=end).contains(&spot(name).0)
            && unresolvable(n).is_none()
        {
            found.push(Defined {
                name: p.src(name).to_owned(),
                line: spot(name).0,
                start: spot(n).0,
                end: n.end_position().row as u32 + 1,
            });
        }
    });
    Ok(found)
}

/// Whether the lines START to END of TEXT are those of an `impl` or `extern` block. [`def_at`] takes no such block, and
/// the definitions in it are not what its lines name.
pub fn is_block(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    text: &str,
    start: u32,
    end: u32,
) -> villa::Result<bool> {
    let mut found = false;
    if let Some(p) = Parsed::of(b, set, path, text)? {
        walk(p.tree.root_node(), &mut |n| {
            found |= matches!(n.kind(), "impl_item" | "foreign_mod_item")
                && spot(n).0 == start
                && n.end_position().row as u32 + 1 == end;
        });
    }
    Ok(found)
}

/// The definition whose name begins on LINE of TEXT, the file PATH, and the column of the name; NAME and END (its last
/// line) say which one of several on the line, else the outer one.
pub fn def_at(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    text: &str,
    line: u32,
    wanted: Option<&str>,
    end: Option<u32>,
) -> villa::Result<(DefRef, u32)> {
    let refuse = |why: &str| Err(villa::Error::invalid(format!("{path}:{line}: {why}")));
    let p = match rust(b, set, path, text)? {
        Ok(p) => p,
        Err(why) => return refuse(why),
    };
    let mut found: Option<(Node<'_>, Node<'_>)> = None;
    walk(p.tree.root_node(), &mut |n| {
        if found.is_none()
            && ITEMS.contains(&n.kind())
            && let Some(name) = n.child_by_field_name("name")
            && spot(name).0 == line
            && wanted.is_none_or(|w| p.src(name) == w)
            && end.is_none_or(|end| n.end_position().row as u32 + 1 == end)
        {
            found = Some((n, name));
        }
    });
    let Some((item, name)) = found else {
        return refuse("no function, type, constant or static has its name on this line");
    };
    if let Some(why) = unresolvable(item) {
        return refuse(why);
    }
    let def = DefRef {
        path: path.to_owned(),
        name: p.src(name).to_owned(),
        definer: definer_of(&p, item),
    };
    Ok((def, spot(name).1))
}

/// The names that a pattern of the file binds: parameters, `let`s, loop and match bindings.
fn bindings(p: &Parsed) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut idents = |n: Node<'_>| {
        walk(n, &mut |x| {
            if x.kind() == "identifier" {
                out.insert(p.src(x).to_owned());
            }
        });
    };
    walk(p.tree.root_node(), &mut |n| match n.kind() {
        "let_declaration" | "parameter" | "for_expression" | "let_condition" | "match_arm" => {
            if let Some(pat) = n.child_by_field_name("pattern") {
                idents(pat);
            }
        }
        "closure_parameters" => idents(n),
        _ => {}
    });
    out
}

/// What the file holds of the definition's name, for the occurrences that no rule of [`uses_of`] has listed.
struct Scope<'a> {
    /// The paths of the file that reach the definition, and the definition's paths.
    reach: Reach<'a>,
    targets: &'a [Vec<String>],
    imports: &'a [Import],
    /// Whether a bare use of the name reaches the definition: the file is its own, or imports it.
    in_sight: bool,
    /// Whether a local or another item of the file may hide it.
    hidden: bool,
    /// The type whose `impl` in this file makes `self` and `Self` name it: the definer of a method of an inherent
    /// `impl`, in the definition's own file.
    own_type: Option<&'a str>,
}

/// Every other occurrence of the name of DEF in P: proven where the module tree shows it, else listed with a reason. So a
/// use that no rule knows is never left out without a word.
fn remaining(
    p: &Parsed,
    scope: &Scope<'_>,
    def: &DefRef,
    is_type: bool,
    mut add: impl FnMut((u32, u32), Option<AmbiguousWhy>),
) {
    walk(p.tree.root_node(), &mut |n| {
        let kind = n.kind();
        let field = matches!(kind, "field_identifier" | "shorthand_field_identifier");
        let named = matches!(kind, "identifier" | "type_identifier");
        if !(field || named) || p.src(n) != def.name {
            return;
        }
        // a field is no use of a free item, and a type of this name is none of a value
        if (field && def.definer.is_none()) || (kind == "type_identifier" && !is_type) {
            return;
        }
        let Some(parent) = n.parent() else {
            return;
        };
        let is_name = parent.child_by_field_name("name") == Some(n);
        if parent.kind() == "token_tree" || (field && parent.kind() == "field_declaration") {
            return;
        }
        if is_name && (ITEMS.contains(&parent.kind()) || DECLARES.contains(&parent.kind())) {
            // the method of an `impl` of the trait is the trait's method; any other declaration is its own thing
            let of_trait = std::iter::successors(Some(parent), |a| a.parent())
                .find(|a| a.kind() == "impl_item")
                .and_then(|a| a.child_by_field_name("trait"))
                .is_some_and(|t| def.definer.as_deref() == Some(p.src(t)));
            if of_trait {
                add(spot(n), Some(AmbiguousWhy::Unproven));
            }
            return;
        }
        // Rust names no method through `value.name` without a call: any other field of the name is another thing
        if field {
            let called = parent.kind() == "field_expression"
                && parent
                    .parent()
                    .is_some_and(|g| matches!(g.kind(), "call_expression" | "generic_function"));
            if called {
                add(spot(n), Some(AmbiguousWhy::MethodCall));
            }
            return;
        }
        if is_name
            && matches!(
                parent.kind(),
                "scoped_identifier" | "scoped_type_identifier"
            )
        {
            let mut full: Vec<String> = p
                .src(parent)
                .split("::")
                .map(|s| s.trim().to_owned())
                .collect();
            let reached = if full.len() == 2
                && full[0] == "Self"
                && let Some(own) = scope.own_type
            {
                in_own_impl(p, n, own)
            } else {
                // `alias::name`, with a `use` bringing the alias
                if let Some(first) = full.first()
                    && let Some(imp) = scope.imports.iter().find(|i| !i.glob && &i.local == first)
                {
                    let rest = full.split_off(1);
                    full = imp.path.clone();
                    full.extend(rest);
                }
                scope.reach.hits(&full, scope.targets)
            };
            add(spot(n), (!reached).then_some(AmbiguousWhy::Unproven));
            return;
        }
        // nor through a bare name: a method is reached by a receiver or a path
        if def.definer.is_some() {
            return;
        }
        let proven = scope.in_sight && !scope.hidden;
        add(spot(n), (!proven).then_some(AmbiguousWhy::Unproven));
    });
}

/// The uses of DEF in the files of VIEW, parsed with SET, in path and line order.
pub fn uses_of(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    def: &DefRef,
) -> villa::Result<Vec<Site>> {
    let target_module = module_of(&def.path);
    let mut files = view.files()?;
    files.sort();
    // the definition's paths: its own and its re-exports'; a method's are those of its type
    let item = def.definer.as_deref().unwrap_or(&def.name);
    let mut targets = reach::paths_of(b, set, view, &files, &def.path, item)?;
    if def.definer.is_some() {
        for t in &mut targets {
            t.push(def.name.clone());
        }
    }
    let package = Package::of(view, &def.path)?;
    // a method: whether another definer of the same name is in the view
    let mut others = false;
    let mut parsed: Vec<(String, Parsed)> = Vec::new();
    // the files that are not Rust and hold the name: one ambiguous site for each line
    let mut foreign: Vec<(String, String)> = Vec::new();
    for path in &files {
        let Some(text) = view.text(path)? else {
            continue;
        };
        // a file that does not hold the name has no use of it, and is not parsed
        if !contains_word(&text, &def.name) {
            continue;
        }
        let (lang, _) = crate::files::classify(path, text.as_bytes());
        if lang == Lang::RUST {
            if let Some(p) = Parsed::of(b, set, path, &text)? {
                parsed.push((path.clone(), p));
            }
        } else {
            foreign.push((path.clone(), text));
        }
    }
    if def.definer.is_some() {
        for (path, p) in &parsed {
            walk(p.tree.root_node(), &mut |n| {
                if n.kind() == "function_item"
                    && n.child_by_field_name("name").map(|x| p.src(x)) == Some(def.name.as_str())
                {
                    let there = definer_of(p, n);
                    if !(path == &def.path && there == def.definer) {
                        others = true;
                    }
                }
            });
        }
    }
    // whether the definition is a type: then its name in a type position is a use
    let is_type = parsed.iter().any(|(path, p)| {
        let mut found = false;
        walk(p.tree.root_node(), &mut |n| {
            found |= path == &def.path
                && matches!(
                    n.kind(),
                    "struct_item" | "enum_item" | "union_item" | "type_item" | "trait_item"
                )
                && n.child_by_field_name("name").map(|x| p.src(x)) == Some(def.name.as_str());
        });
        found
    });
    let mut sites: BTreeSet<(String, u32, u32, Option<AmbiguousWhy>)> = BTreeSet::new();
    for (path, text) in &foreign {
        for (i, line) in text.lines().enumerate() {
            if contains_word(line, &def.name) {
                sites.insert((path.clone(), i as u32 + 1, 0, Some(AmbiguousWhy::NoGrammar)));
            }
        }
    }
    // a method of an inherent `impl`: `self` and `Self` in the definition's file can name its type
    let inherent = def.definer.as_deref().filter(|definer| {
        parsed.iter().any(|(path, p)| {
            let mut found = false;
            walk(p.tree.root_node(), &mut |n| {
                found |= path == &def.path
                    && n.kind() == "function_item"
                    && n.child_by_field_name("name").map(|x| p.src(x)) == Some(def.name.as_str())
                    && in_own_impl(p, n, definer);
            });
            found
        })
    });
    for (path, p) in &parsed {
        let m = module_of(path);
        let imps = imports(p);
        // `crate::` of another crate is that crate: from there, only the crate's name leads here
        let reach = Reach {
            module: &m,
            same_crate: crate_root(path) == crate_root(&def.path),
            ext: match &package {
                Some(package) => package.name_in(view, path)?,
                None => None,
            },
        };
        let own_type = inherent.filter(|_| path == &def.path);
        let mut local: BTreeSet<String> = BTreeSet::new();
        let mut other_glob = false;
        let mut module_glob = false;
        if def.definer.is_none() {
            for i in &imps {
                if i.glob {
                    if reach.hits(&i.path, std::slice::from_ref(&target_module)) {
                        module_glob = true;
                    } else {
                        other_glob = true;
                    }
                } else if reach.hits(&i.path, &targets) {
                    // under another name, the file's uses are of that name and not of this one
                    if i.local == def.name {
                        local.insert(i.local.clone());
                    }
                    sites.insert((path.clone(), i.line, i.col, None));
                }
            }
        }
        let own_file = *path == def.path;
        // a local, or another item of the name in this file, may hide the definition
        let mut hidden = bindings(p).contains(&def.name);
        walk(p.tree.root_node(), &mut |n| {
            hidden |= !own_file
                && ITEMS.contains(&n.kind())
                && n.child_by_field_name("name").map(|x| p.src(x)) == Some(def.name.as_str());
        });
        let in_sight = own_file || module_glob || local.contains(&def.name);
        walk(p.tree.root_node(), &mut |n| {
            match n.kind() {
                "call_expression" => {
                    let Some(f) = n.child_by_field_name("function") else {
                        return;
                    };
                    match f.kind() {
                        "identifier" if def.definer.is_none() => {
                            let name = p.src(f);
                            let (l, c) = (
                                f.start_position().row as u32 + 1,
                                f.start_position().column as u32 + 1,
                            );
                            if name != def.name {
                                return;
                            }
                            if in_sight {
                                let why = hidden.then_some(AmbiguousWhy::Unproven);
                                sites.insert((path.clone(), l, c, why));
                            } else if other_glob {
                                sites.insert((path.clone(), l, c, Some(AmbiguousWhy::GlobImport)));
                            }
                        }
                        // the resolver reads no types: a method on a value is proven for `self` in the
                        // type's own `impl`, and for nothing else
                        "field_expression" if def.definer.is_some() => {
                            let Some(field) = f.child_by_field_name("field") else {
                                return;
                            };
                            if p.src(field) == def.name {
                                let own = f.child_by_field_name("value").is_some_and(|v| {
                                    v.kind() == "self"
                                        && own_type.is_some_and(|own| in_own_impl(p, v, own))
                                });
                                let why = (!own).then_some(if others {
                                    AmbiguousWhy::SameNameOtherType
                                } else {
                                    AmbiguousWhy::MethodCall
                                });
                                sites.insert((
                                    path.clone(),
                                    field.start_position().row as u32 + 1,
                                    field.start_position().column as u32 + 1,
                                    why,
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                "token_tree" => {
                    let mut cursor = n.walk();
                    for c in n.children(&mut cursor) {
                        if c.kind() == "identifier" && p.src(c) == def.name {
                            // a method is reached by a receiver or a path, in the tokens of a macro too
                            let before = c.prev_sibling().map(|x| x.kind());
                            let called = c.next_sibling().is_some_and(|x| {
                                x.kind() == "token_tree" && p.src(x).starts_with('(')
                            });
                            let method = before == Some("::") || (before == Some(".") && called);
                            let item = before != Some(".");
                            if !(if def.definer.is_some() { method } else { item }) {
                                continue;
                            }
                            sites.insert((
                                path.clone(),
                                c.start_position().row as u32 + 1,
                                c.start_position().column as u32 + 1,
                                Some(AmbiguousWhy::MacroBody),
                            ));
                        }
                    }
                }
                _ => {}
            }
        });
        let listed: BTreeSet<(u32, u32)> = sites
            .iter()
            .filter(|s| &s.0 == path)
            .map(|s| (s.1, s.2))
            .collect();
        let scope = Scope {
            reach,
            targets: &targets,
            imports: &imps,
            in_sight,
            hidden,
            own_type,
        };
        remaining(p, &scope, def, is_type, |(l, c), why| {
            if !listed.contains(&(l, c)) {
                sites.insert((path.clone(), l, c, why));
            }
        });
    }
    Ok(sites
        .into_iter()
        .map(|(path, line, col, why)| match why {
            None => Site::Proven { path, line, col },
            Some(why) => Site::Ambiguous {
                path,
                line,
                col,
                why,
            },
        })
        .collect())
}

/// One place where the tree of a file has an error or a missing token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseFault {
    /// The line (from 1) where the parser saw it. For a brace too few or too many it can be far from the edit that made it.
    pub line: u32,
    /// The punctuation that the parser put in to go on (`}`); none: text that it could not read.
    pub missing: Option<String>,
}

/// The faults of the tree of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Faults {
    /// The faults of the tree, in its order.
    pub list: Vec<ParseFault>,
    /// The Rust parser reads the whole text: `list` is only what the grammar does not know.
    pub accepted: bool,
    /// The first bracket of a Rust text that has no partner, its line (from 1) and itself; none: they all pair.
    pub unbalanced: Option<(u32, char)>,
    /// Why the Rust parser did not say whether `list` is only what the grammar does not know; none: it said so, or it
    /// had nothing to say.
    pub unconfirmed: Option<&'static str>,
}

impl Faults {
    /// The faults that are errors of the text.
    pub fn errors(&self) -> &[ParseFault] {
        if self.accepted { &[] } else { &self.list }
    }
}

/// The deepest [`nesting`] of a file that `syn` is given. `syn` calls itself once per level. Measured on 2026-12-29 over
/// 37 kinds of nesting, the most stack that one level of tree-sitter's nesting takes is 36 KB in a debug build and 3.3 KB
/// in a release build (`fn() -> fn() -> …` in both). This limit so needs at most 29 MB of [`SYN_STACK`] in debug.
const SYN_NESTING_MAX: usize = 800;
/// The stack of the thread that runs `syn`: its own, so that the limit does not hang on the stack of the caller.
const SYN_STACK: usize = 64 << 20;

/// How deep a parser that calls itself once per level can have to go in the tree under ROOT: its deepest node, and every
/// node under an error, because a tree with an error can lie flat where the text nests.
fn nesting(root: Node<'_>) -> usize {
    let mut cursor = root.walk();
    let (mut level, mut deepest, mut flat) = (0, 0, 0);
    loop {
        let n = cursor.node();
        deepest = deepest.max(level);
        if n.is_error() {
            flat += n.descendant_count();
        } else if cursor.goto_first_child() {
            level += 1;
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return deepest + flat;
            }
            level -= 1;
        }
    }
}

/// The first bracket under ROOT that has no partner. Only the grammar's bracket tokens count, so one in a string or a
/// comment is none. A loop: a file can nest deeper than a stack holds.
fn unbalanced(root: Node<'_>) -> Option<(u32, char)> {
    let mut cursor = root.walk();
    let mut open: Vec<(u32, char)> = Vec::new();
    loop {
        let n = cursor.node();
        if cursor.goto_first_child() {
            continue;
        }
        if !n.is_missing() {
            let line = n.start_position().row as u32 + 1;
            let closes = match n.kind() {
                "(" => Err('('),
                "[" => Err('['),
                "{" => Err('{'),
                ")" => Ok(('(', ')')),
                "]" => Ok(('[', ']')),
                "}" => Ok(('{', '}')),
                _ => Ok((' ', ' ')),
            };
            match closes {
                Err(opener) => open.push((line, opener)),
                Ok((' ', _)) => {}
                Ok((opener, closer)) => match open.pop() {
                    Some((_, o)) if o == opener => {}
                    // the opener that another bracket closes has no partner
                    other => return Some(other.unwrap_or((line, closer))),
                },
            }
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return open.pop();
            }
        }
    }
}

/// Whether `syn` reads TEXT, on a thread of its own; none: the system gave no thread, or `syn` panicked.
fn rust_reads(b: &saman::Blocking, text: &str) -> Option<bool> {
    let text = text.to_owned();
    let thread = saman::spawn_thread_with_stack("rust-parse", Some(SYN_STACK), move |_| {
        syn::parse_file(&text).is_ok()
    });
    saman::join(b, thread.ok()?).ok()
}

/// The nodes under ROOT that have an error or are missing. A loop: a file can nest deeper than a stack holds.
fn faults_of(root: Node<'_>) -> Vec<ParseFault> {
    let mut out = Vec::new();
    let mut cursor = root.walk();
    loop {
        let n = cursor.node();
        let fault = |missing| ParseFault {
            line: n.start_position().row as u32 + 1,
            missing,
        };
        let mut below = false;
        if n.is_missing() {
            out.push(fault((!n.is_named()).then(|| n.kind().to_owned())));
        } else if n.is_error() {
            out.push(fault(None));
        } else if n.has_error() {
            let mut children = n.walk();
            below = n
                .children(&mut children)
                .any(|c| c.has_error() || c.is_missing());
            // a fault with no node of its own is still a fault
            if !below {
                out.push(fault(None));
            }
        }
        if below && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return out;
            }
        }
    }
}

/// The faults of the tree of TEXT, a file of LANG: none when LANG has no grammar in SET. `Err`: the grammar's worker
/// did not read the text, so this process does not.
pub fn parse_faults(
    b: &saman::Blocking,
    set: &ParserSet,
    lang: Lang,
    text: &str,
) -> villa::Result<Option<Faults>> {
    let Some(language) = crate::structural::language(set, lang) else {
        return Ok(None);
    };
    set.probe(b, lang, text, false)
        .map_err(|why| villa::Error::invalid(format!("it cannot be read: {why}")))?;
    let Some(tree) = tree_of(b, language, text) else {
        return Ok(None);
    };
    let root = tree.root_node();
    let mut unconfirmed = None;
    let mut accepted = false;
    let mut bracket = None;
    // The grammar does not know all of Rust (`&raw.field`, `unsafe extern`): a text that the language's own parser reads
    // has no parse error. A bracket too few or too many never passes that parser, so such a text is not given to it.
    if lang == Lang::RUST && root.has_error() {
        bracket = unbalanced(root);
        if bracket.is_some() {
            // an error of the text, whatever else the grammar says
        } else if nesting(root) > SYN_NESTING_MAX {
            unconfirmed = Some("too deep or too broken to confirm");
        } else {
            match rust_reads(b, text) {
                Some(true) => accepted = true,
                Some(false) => {}
                None => unconfirmed = Some("it did not run"),
            }
        }
    }
    Ok(Some(Faults {
        list: faults_of(root),
        accepted,
        unbalanced: bracket,
        unconfirmed,
    }))
}

/// Whether TEXT holds NAME as a whole word.
fn contains_word(text: &str, name: &str) -> bool {
    text.match_indices(name).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + name.len()..].chars().next();
        let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        !word(before) && !word(after)
    })
}

/// The names that TEXT (the file PATH of VIEW) calls with no definition in sight: not defined in the file, not imported, not
/// brought by a glob import, and not defined in any file of the view. A pair is the line and the name.
pub fn unresolved(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    path: &str,
    text: &str,
) -> villa::Result<Vec<(u32, String)>> {
    let (lang, _) = crate::files::classify(path, text.as_bytes());
    if lang != Lang::RUST {
        return Ok(Vec::new());
    }
    let Some(p) = Parsed::of(b, set, path, text)? else {
        return Ok(Vec::new());
    };
    let imps = imports(&p);
    if imps.iter().any(|i| i.glob) {
        // a glob import may bring any name: nothing can be called unresolved
        return Ok(Vec::new());
    }
    let mut known: BTreeSet<String> = imps.into_iter().map(|i| i.local).collect();
    known.insert("drop".to_owned());
    // the names the file declares: items, parameters and bindings
    walk(p.tree.root_node(), &mut |n| match n.kind() {
        "function_item"
        | "function_signature_item"
        | "macro_definition"
        | "const_item"
        | "static_item"
        | "struct_item"
        | "enum_item"
        | "union_item"
        | "type_item"
        | "trait_item"
        | "mod_item" => {
            if let Some(name) = n.child_by_field_name("name") {
                known.insert(p.src(name).to_owned());
            }
        }
        "let_declaration" | "parameter" | "for_expression" | "let_condition" | "match_pattern" => {
            if let Some(pat) = n.child_by_field_name("pattern") {
                walk(pat, &mut |x| {
                    if x.kind() == "identifier" {
                        known.insert(p.src(x).to_owned());
                    }
                });
            }
        }
        "closure_parameters" => walk(n, &mut |x| {
            if x.kind() == "identifier" {
                known.insert(p.src(x).to_owned());
            }
        }),
        _ => {}
    });
    // the names the other files of the view define at the top: functions of one word
    let mut calls: Vec<(u32, String)> = Vec::new();
    walk(p.tree.root_node(), &mut |n| {
        if n.kind() == "call_expression"
            && let Some(f) = n.child_by_field_name("function")
            && f.kind() == "identifier"
        {
            let name = p.src(f);
            if !known.contains(name) && !name.starts_with(char::is_uppercase) {
                calls.push((f.start_position().row as u32 + 1, name.to_owned()));
            }
        }
    });
    let mut out: Vec<(u32, String)> = Vec::new();
    for (line, name) in calls {
        if out.contains(&(line, name.clone())) {
            continue;
        }
        let mut defined = false;
        for other in view.files()? {
            if other == path {
                continue;
            }
            let Some(t) = view.text(&other)? else {
                continue;
            };
            if t.contains(&format!("fn {name}")) {
                defined = true;
                break;
            }
        }
        if !defined {
            out.push((line, name));
        }
    }
    out.sort();
    Ok(out)
}
