//! The `use` declarations of a Rust file, for `change imports`: add a name, remove one, and find those that nothing uses.
//! Only the declarations at the top level of the file change. The resolver reads no types, so a name that may be a trait
//! (a trait is used through its methods, with no mention of its name) is never proven unused.

use std::collections::BTreeSet;
use std::ops::Range;

use tree_sitter::Node;

use super::{ITEMS, Parsed, ResolveView, contains_word, flatten, walk};
use crate::chunk::ParserSet;

/// One name that a top-level `use` declaration of a file brings.
struct Leaf<'t> {
    path: Vec<String>,
    local: String,
    glob: bool,
    node: Node<'t>,
}

/// An import of a file that nothing in sight uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unused {
    /// The full path as written.
    pub item: String,
    /// The name it has in the file.
    pub name: String,
    pub line: u32,
    /// Whether it is proven that its removal changes nothing; else the name may be a trait.
    pub proven: bool,
}

fn parsed(b: &saman::Blocking, set: &ParserSet, path: &str, text: &str) -> villa::Result<Parsed> {
    if crate::files::classify(path, text.as_bytes()).0 != crate::files::Lang::RUST {
        return Err(villa::Error::invalid(format!(
            "{path}: only the imports of a Rust file can be changed"
        )));
    }
    Parsed::of(b, set, path, text)?
        .ok_or_else(|| villa::Error::invalid(format!("{path}: no Rust grammar is installed")))
}

/// The top-level `use` declarations of P.
fn declarations(p: &Parsed) -> Vec<Node<'_>> {
    let root = p.tree.root_node();
    let mut cursor = root.walk();
    root.named_children(&mut cursor)
        .filter(|n| n.kind() == "use_declaration")
        .collect()
}

fn has_child_of_kind(n: Node<'_>, kind: &str) -> bool {
    let mut cursor = n.walk();
    n.children(&mut cursor).any(|c| c.kind() == kind)
}

fn attributed(n: Node<'_>) -> bool {
    n.prev_named_sibling()
        .is_some_and(|s| s.kind() == "attribute_item")
}

/// The leaves of the argument ARG of a `use` declaration, with PREFIX before them. A loop: a `use` can nest deeper than
/// a stack holds.
fn leaves<'t>(p: &Parsed, arg: Node<'t>, prefix: &[String], out: &mut Vec<Leaf<'t>>) {
    let mut shared = prefix.to_vec();
    let mut todo = vec![(arg, shared.len())];
    while let Some((n, len)) = todo.pop() {
        shared.truncate(len);
        match n.kind() {
            "scoped_use_list" => {
                if let Some(path) = n.child_by_field_name("path") {
                    shared.extend(segments(p.src(path)));
                }
                if let Some(list) = n.child_by_field_name("list") {
                    todo.push((list, shared.len()));
                }
            }
            "use_list" => {
                let mut cursor = n.walk();
                let from = todo.len();
                todo.extend(n.named_children(&mut cursor).map(|c| (c, len)));
                // the first one comes off first: the leaves are in the order of the file
                todo[from..].reverse();
            }
            _ => {
                let mut found = Vec::new();
                flatten(p, n, &shared, &mut found);
                out.extend(found.into_iter().map(|i| Leaf {
                    path: i.path,
                    local: i.local,
                    glob: i.glob,
                    node: n,
                }));
            }
        }
    }
}

fn all_leaves<'t>(p: &Parsed, declaration: Node<'t>) -> Vec<Leaf<'t>> {
    let mut out = Vec::new();
    if let Some(arg) = declaration.child_by_field_name("argument") {
        leaves(p, arg, &[], &mut out);
    }
    out
}

fn segments(path: &str) -> Vec<String> {
    path.split("::")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// ITEM as the agent writes it (`a::b::C`, `a::b::C as D`): its segments and the name it has in the file.
fn item_of(item: &str) -> villa::Result<(Vec<String>, String)> {
    let (path, alias) = match item.split_once(" as ") {
        Some((path, alias)) => (path.trim(), Some(alias.trim())),
        None => (item.trim(), None),
    };
    let word = |s: &str| {
        let s = s.strip_prefix("r#").unwrap_or(s);
        !s.is_empty()
            && !s.starts_with(|c: char| c.is_ascii_digit())
            && s.chars().all(|c| c.is_alphanumeric() || c == '_')
    };
    let path = segments(path);
    let local = alias.map(str::to_owned).or_else(|| path.last().cloned());
    match local {
        Some(local) if path.iter().all(|s| word(s)) && word(&local) => Ok((path, local)),
        _ => Err(villa::Error::invalid(format!(
            "`{item}` is no import: write a path such as `a::b::C` or `a::b::C as D`"
        ))),
    }
}

/// TEXT with the bytes of RANGE made into NEW.
fn spliced(text: &str, range: Range<usize>, new: &str) -> String {
    format!("{}{new}{}", &text[..range.start], &text[range.end..])
}

/// Where a new declaration goes: after the last top-level `use`, else after the file's inner doc comments and attributes.
fn new_line_at(p: &Parsed) -> usize {
    let after = |n: Node<'_>| {
        let end = n.end_byte();
        if p.text[..end].ends_with('\n') {
            end
        } else {
            p.text[end..]
                .find('\n')
                .map_or(p.text.len(), |at| end + at + 1)
        }
    };
    if let Some(last) = declarations(p).last() {
        return after(*last);
    }
    let root = p.tree.root_node();
    let mut cursor = root.walk();
    root.named_children(&mut cursor)
        .take_while(|n| {
            let src = p.src(*n);
            n.kind() == "inner_attribute_item" || src.starts_with("//!") || src.starts_with("/*!")
        })
        .last()
        .map_or(0, after)
}

/// TEXT with NAME in the group of a `use` of PARENT, when a plain declaration of the file can take it.
fn joined(p: &Parsed, parent: &[String], name: &str) -> Option<String> {
    for declaration in declarations(p) {
        if has_child_of_kind(declaration, "visibility_modifier") || attributed(declaration) {
            continue;
        }
        let Some(arg) = declaration.child_by_field_name("argument") else {
            continue;
        };
        match arg.kind() {
            "scoped_use_list" => {
                let path = arg.child_by_field_name("path")?;
                if segments(p.src(path)) != parent {
                    continue;
                }
                let list = arg.child_by_field_name("list")?;
                let mut cursor = list.walk();
                let last = list.named_children(&mut cursor).last()?;
                let comma = last.next_sibling().filter(|s| s.kind() == ",");
                let at = comma.map_or(last.end_byte(), |c| c.end_byte());
                // a group over several lines keeps one name on each
                let added = if p.src(list).contains('\n') {
                    let line = p.text[..last.start_byte()].rfind('\n').map_or(0, |i| i + 1);
                    let indent: String = p.text[line..]
                        .chars()
                        .take_while(|c| *c == ' ' || *c == '\t')
                        .collect();
                    let comma = if comma.is_some() { "" } else { "," };
                    format!("{comma}\n{indent}{name},")
                } else {
                    let comma = if comma.is_some() { "" } else { "," };
                    format!("{comma} {name}")
                };
                return Some(spliced(&p.text, at..at, &added));
            }
            "scoped_identifier" | "use_as_clause" => {
                let mut found = Vec::new();
                leaves(p, arg, &[], &mut found);
                let leaf = found.first()?;
                let (last, before) = leaf.path.split_last()?;
                if before != parent {
                    continue;
                }
                let old = match leaf.local == *last {
                    true => last.clone(),
                    false => format!("{last} as {}", leaf.local),
                };
                let new = format!("{}::{{{old}, {name}}}", parent.join("::"));
                return Some(spliced(&p.text, arg.byte_range(), &new));
            }
            _ => {}
        }
    }
    None
}

/// TEXT, the file PATH, with ITEM imported; none when it is so already. A name that the file has for another thing is
/// refused.
pub fn add_use(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    text: &str,
    item: &str,
) -> villa::Result<Option<String>> {
    let p = parsed(b, set, path, text)?;
    let (full, local) = item_of(item)?;
    let Some((last, parent)) = full.split_last() else {
        return Ok(None);
    };
    let taken = || {
        villa::Error::invalid(format!(
            "{path}: the name `{local}` is there for another thing"
        ))
    };
    for declaration in declarations(&p) {
        for leaf in all_leaves(&p, declaration) {
            if !leaf.glob && leaf.local == local {
                return if leaf.path == full {
                    Ok(None)
                } else {
                    Err(taken())
                };
            }
        }
    }
    let root = p.tree.root_node();
    let mut cursor = root.walk();
    let declared = root.named_children(&mut cursor).any(|n| {
        ITEMS.contains(&n.kind())
            && n.child_by_field_name("name")
                .is_some_and(|name| p.src(name) == local)
    });
    if declared {
        return Err(taken());
    }
    let name = match local == *last {
        true => local.clone(),
        false => format!("{last} as {local}"),
    };
    if !parent.is_empty()
        && let Some(new) = joined(&p, parent, &name)
    {
        return Ok(Some(new));
    }
    let at = new_line_at(&p);
    let mut line = match parent.is_empty() {
        true => format!("use {name};\n"),
        false => format!("use {}::{name};\n", parent.join("::")),
    };
    if at > 0 && !p.text[..at].ends_with('\n') {
        line.insert(0, '\n');
    }
    Ok(Some(spliced(&p.text, at..at, &line)))
}

/// The nodes from ROOT down to NODE, found once: `Node::parent` walks from the root at each call.
fn path_to<'t>(root: Node<'t>, node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = root.walk();
    let mut path = vec![root];
    while cursor.node() != node
        && cursor
            .goto_first_child_for_byte(node.start_byte())
            .is_some()
    {
        path.push(cursor.node());
    }
    path
}

/// TEXT without the leaf NODE of a `use` tree: its declaration goes when nothing is left of it. A loop up the tree: a
/// `use` can nest deeper than a stack holds.
fn without(p: &Parsed, node: Node<'_>) -> String {
    let text = &p.text;
    let mut above = path_to(p.tree.root_node(), node);
    let mut node = above.pop().unwrap_or(node);
    let (parent, members) = loop {
        let Some(parent) = above.pop() else {
            return text.clone();
        };
        if parent.kind() == "use_declaration" {
            // the whole lines of the declaration, with its attributes
            let mut first = parent;
            while let Some(before) = first
                .prev_named_sibling()
                .filter(|s| s.kind() == "attribute_item")
            {
                first = before;
            }
            let line = text[..first.start_byte()].rfind('\n').map_or(0, |i| i + 1);
            let from = match text[line..first.start_byte()].trim().is_empty() {
                true => line,
                false => first.start_byte(),
            };
            let mut to = parent.end_byte();
            if !text[..to].ends_with('\n') && text[to..].starts_with('\n') {
                to += 1;
            }
            return spliced(text, from..to, "");
        }
        let mut cursor = parent.walk();
        let members: Vec<Node<'_>> = parent.named_children(&mut cursor).collect();
        if parent.kind() == "use_list" && !members.iter().all(|m| m.id() == node.id()) {
            break (parent, members);
        }
        // an emptied group goes, and its own group after it
        node = match above.last() {
            Some(&group) if parent.kind() == "use_list" && group.kind() == "scoped_use_list" => {
                above.pop();
                group
            }
            _ => parent,
        };
    };
    // one name is left: it needs no braces
    let rest: Vec<Node<'_>> = members
        .iter()
        .copied()
        .filter(|m| m.id() != node.id())
        .collect();
    let commented =
        has_child_of_kind(parent, "line_comment") || has_child_of_kind(parent, "block_comment");
    if let [only] = rest.as_slice()
        && !commented
        && let Some(&group) = above.last()
        && group.kind() == "scoped_use_list"
        && let Some(path) = group.child_by_field_name("path")
    {
        let new = match p.src(*only) {
            "self" => p.src(path).to_owned(),
            one => format!("{}::{one}", p.src(path)),
        };
        return spliced(text, group.byte_range(), &new);
    }
    let range = match members.iter().position(|m| m.id() == node.id()) {
        Some(at) if at + 1 < members.len() => node.start_byte()..members[at + 1].start_byte(),
        Some(at) if at > 0 => members[at - 1].end_byte()..node.end_byte(),
        _ => node.byte_range(),
    };
    spliced(text, range, "")
}

/// TEXT, the file PATH, without the import ITEM (a full path, or the name it has in the file); none when no top-level
/// declaration brings it.
pub fn remove_use(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    text: &str,
    item: &str,
) -> villa::Result<Option<String>> {
    let p = parsed(b, set, path, text)?;
    let (full, local) = item_of(item)?;
    let by_name = full.len() == 1;
    let mut found = declarations(&p)
        .into_iter()
        .flat_map(|d| all_leaves(&p, d))
        .filter(|l| !l.glob && l.local == local && (by_name || l.path == full));
    let Some(leaf) = found.next() else {
        return Ok(None);
    };
    Ok(Some(without(&p, leaf.node)))
}

/// TEXT of P with its `use` declarations and its plain comments blank: where a name must stand to be used.
fn used_text(p: &Parsed) -> String {
    let mut out = p.text.clone().into_bytes();
    walk(p.tree.root_node(), &mut |n| {
        let plain_comment = matches!(n.kind(), "line_comment" | "block_comment") && {
            // a doc comment's link to a name uses the import
            let s = p.src(n);
            !["///", "//!", "/**", "/*!"]
                .iter()
                .any(|d| s.starts_with(d))
        };
        if plain_comment || n.kind() == "use_declaration" {
            out[n.byte_range()].fill(b' ');
        }
    });
    String::from_utf8_lossy(&out).into_owned()
}

/// The folder that holds the files of the child modules of PATH, with its `/`.
pub(super) fn below(path: &str) -> String {
    let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
    let under = match file {
        "lib.rs" | "main.rs" | "mod.rs" => folder.to_owned(),
        _ => path.strip_suffix(".rs").unwrap_or(path).to_owned(),
    };
    match under.is_empty() {
        true => under,
        false => format!("{under}/"),
    }
}

/// Whether a file under the module of PATH may name the import through its parent: a private `use` is in sight there.
fn used_below(view: &impl ResolveView, path: &str, name: &str) -> villa::Result<bool> {
    let under = below(path);
    for other in view.files()? {
        if other == path || !other.starts_with(&under) || !other.ends_with(".rs") {
            continue;
        }
        if let Some(text) = view.text(&other)?
            && text.contains("super::")
            && contains_word(&text, name)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The kinds of item that the files of VIEW declare with the name NAME.
fn declared_as(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    name: &str,
) -> villa::Result<BTreeSet<&'static str>> {
    let mut kinds = BTreeSet::new();
    for path in view.files()? {
        if !path.ends_with(".rs") {
            continue;
        }
        let Some(text) = view.text(&path)? else {
            continue;
        };
        if !contains_word(&text, name) {
            continue;
        }
        let Some(p) = Parsed::of(b, set, &path, &text)? else {
            continue;
        };
        walk(p.tree.root_node(), &mut |n| {
            if let Some(kind) = ITEMS.iter().find(|k| **k == n.kind())
                && n.child_by_field_name("name").map(|x| p.src(x)) == Some(name)
            {
                kinds.insert(*kind);
            }
        });
    }
    Ok(kinds)
}

/// Whether an unused import of LOCAL from FULL is surely no trait: the convention gives a module, a function, a macro or a
/// constant, or the view declares the name in this workspace as a type or a value.
fn no_trait(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    full: &[String],
    local: &str,
) -> villa::Result<bool> {
    let name = full.last().map_or(local, String::as_str);
    if !name.chars().any(|c| c.is_lowercase()) || name.starts_with(char::is_lowercase) {
        return Ok(true);
    }
    if !matches!(
        full.first().map(String::as_str),
        Some("crate" | "self" | "super")
    ) {
        return Ok(false);
    }
    let kinds = declared_as(b, set, view, name)?;
    Ok(!kinds.is_empty() && !kinds.contains("trait_item"))
}

/// The imports of the file PATH of VIEW, with the text TEXT, that nothing uses. A `pub use`, a glob, `as _` and a
/// declaration with an attribute are never listed.
pub fn unused_uses(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    path: &str,
    text: &str,
) -> villa::Result<Vec<Unused>> {
    let p = parsed(b, set, path, text)?;
    let used = used_text(&p);
    let mut out = Vec::new();
    for declaration in declarations(&p) {
        if has_child_of_kind(declaration, "visibility_modifier") || attributed(declaration) {
            continue;
        }
        for leaf in all_leaves(&p, declaration) {
            if leaf.glob
                || leaf.local == "_"
                || contains_word(&used, &leaf.local)
                || used_below(view, path, &leaf.local)?
            {
                continue;
            }
            out.push(Unused {
                proven: no_trait(b, set, view, &leaf.path, &leaf.local)?,
                item: leaf.path.join("::"),
                name: leaf.local,
                line: leaf.node.start_position().row as u32 + 1,
            });
        }
    }
    Ok(out)
}
