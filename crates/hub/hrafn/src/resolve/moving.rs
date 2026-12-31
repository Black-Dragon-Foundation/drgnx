//! The text side of `change move`: an item of one Rust file goes to another file of the same crate, with the imports
//! that it needs, and each use that the resolver proves ([`super::uses_of`]) names its new place. The resolver reads no
//! types, so what only the types can show (a trait that the item uses through its methods, a private field) is said in
//! the answer and left to `tx check` and the type check.

use std::collections::{BTreeMap, BTreeSet};

use tree_sitter::{Node, Point};

use super::uses::{add_use, below, remove_use, unused_uses};
use super::{
    DefRef, ITEMS, Import, Parsed, ResolveView, absolute, crate_root, imports, module_of, walk,
};
use crate::chunk::ParserSet;

/// What a move changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moved {
    /// The new text of each file that changes.
    pub texts: BTreeMap<String, String>,
    /// What the agent has to look at, because nothing proves it.
    pub notes: Vec<String>,
}

fn invalid(why: impl std::fmt::Display) -> villa::Error {
    villa::Error::invalid(format!("{why}. Nothing is changed"))
}

fn parsed(b: &saman::Blocking, set: &ParserSet, path: &str, text: &str) -> villa::Result<Parsed> {
    Parsed::of(b, set, path, text)?
        .ok_or_else(|| invalid(format!("{path}: no Rust grammar is installed")))
}

fn top(p: &Parsed) -> Vec<Node<'_>> {
    let root = p.tree.root_node();
    let mut cursor = root.walk();
    root.named_children(&mut cursor).collect()
}

/// The names that the file declares at its top, each with its item.
fn declared(p: &Parsed) -> Vec<(&str, Node<'_>)> {
    top(p)
        .into_iter()
        .filter(|n| {
            ITEMS.contains(&n.kind()) || matches!(n.kind(), "mod_item" | "macro_definition")
        })
        .filter_map(|n| n.child_by_field_name("name").map(|name| (p.src(name), n)))
        .collect()
}

fn visibility(item: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = item.walk();
    item.children(&mut cursor)
        .find(|c| c.kind() == "visibility_modifier")
}

/// Whether every place of the crate sees what has the visibility of ITEM: `pub` or `pub(crate)`. Each other form, and
/// none, names a set of modules that depends on where the item stands.
fn seen_from_anywhere(p: &Parsed, item: Node<'_>) -> bool {
    visibility(item).is_some_and(|v| matches!(p.src(v), "pub" | "pub(crate)"))
}

/// Whether N is the `super` or the `self` of a path, in code or in the tokens of a macro. The `super` of a visibility is
/// none: it says who sees the item.
fn relative_path(n: Node<'_>) -> bool {
    let of_a_path = match n.kind() {
        "super" => true,
        "self" => n.next_sibling().is_some_and(|s| s.kind() == "::"),
        _ => false,
    };
    of_a_path
        && !std::iter::successors(n.parent(), |a| a.parent())
            .any(|a| a.kind() == "visibility_modifier")
}

/// Whether the file of TEXT declares or imports NAME at its top.
pub fn binds(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    text: &str,
    name: &str,
) -> villa::Result<bool> {
    Ok(Parsed::of(b, set, path, text)?.is_some_and(|p| {
        declared(&p).iter().any(|(n, _)| *n == name) || imports(&p).iter().any(|i| i.local == name)
    }))
}

/// The bytes of ITEM with its doc comments and attributes, in whole lines.
fn whole(p: &Parsed, item: Node<'_>) -> std::ops::Range<usize> {
    let mut first = item;
    while let Some(before) = first.prev_named_sibling().filter(|s| {
        s.kind() == "attribute_item"
            || (s.kind().ends_with("comment")
                && ["///", "/**"].iter().any(|d| p.src(*s).starts_with(d)))
    }) {
        first = before;
    }
    let from = p.text[..first.start_byte()]
        .rfind('\n')
        .map_or(0, |i| i + 1);
    let end = item.end_byte();
    let to = p.text[end..]
        .find('\n')
        .map_or(p.text.len(), |i| end + i + 1);
    from..to
}

/// Where the first inline test module of the file starts, with its attributes. A moved item goes before it: clippy
/// refuses an item after one (`items_after_test_module`), and not after a `mod tests;`.
fn tests_start(p: &Parsed) -> Option<usize> {
    top(p)
        .into_iter()
        .filter(|n| n.kind() == "mod_item" && n.child_by_field_name("body").is_some())
        .find(|n| {
            std::iter::successors(n.prev_sibling(), Node::prev_sibling)
                .take_while(|s| s.kind() == "attribute_item" || s.kind().ends_with("comment"))
                .filter_map(|s| s.named_child(0))
                .any(|a| {
                    a.named_child(0).is_some_and(|name| p.src(name) == "cfg")
                        && a.child_by_field_name("arguments")
                            .is_some_and(|c| asks_for_test(p, c))
                })
        })
        .map(|n| whole(p, n).start)
}

/// Whether the condition CONDITION holds `test` other than under `not`.
fn asks_for_test(p: &Parsed, condition: Node<'_>) -> bool {
    // a loop over its own list, not a call of itself: a condition can nest deeper than a stack holds
    let mut todo = vec![condition];
    while let Some(condition) = todo.pop() {
        let mut at = condition.walk();
        let mut before = "";
        for part in condition.children(&mut at) {
            match part.kind() {
                "identifier" if p.src(part) == "test" => return true,
                "token_tree" if before != "not" => todo.push(part),
                _ => {}
            }
            before = p.src(part);
        }
    }
    false
}

/// The names that stand in ITEM, but for a field or a method after a `.`, and for the part of a path after its `::`.
fn mentioned<'t>(p: &'t Parsed, item: Node<'t>) -> BTreeSet<&'t str> {
    let mut out = BTreeSet::new();
    walk(item, &mut |n| {
        if !matches!(n.kind(), "identifier" | "type_identifier") {
            return;
        }
        let qualified = n.parent().is_some_and(|parent| {
            matches!(
                parent.kind(),
                "scoped_identifier" | "scoped_type_identifier"
            ) && parent.child_by_field_name("name") == Some(n)
        });
        if !qualified {
            out.insert(p.src(n));
        }
    });
    out
}

/// The fields and methods that the code under NODE names: after a `.`, or in a struct's braces.
fn fields_named<'t>(p: &'t Parsed, node: Node<'t>) -> BTreeSet<&'t str> {
    let mut out = BTreeSet::new();
    walk(node, &mut |n| match n.kind() {
        "field_identifier" | "shorthand_field_identifier" => {
            let declaration = n
                .parent()
                .is_some_and(|parent| parent.kind() == "field_declaration");
            if !declaration {
                out.insert(p.src(n));
            }
        }
        // `value.0`
        "integer_literal"
            if n.parent()
                .is_some_and(|parent| parent.child_by_field_name("field") == Some(n)) =>
        {
            out.insert(p.src(n));
        }
        _ => {}
    });
    out
}

/// The private fields of the struct or union ITEM by name, and whether it is a tuple with a private one.
fn private_fields<'t>(p: &'t Parsed, item: Node<'t>) -> (BTreeSet<&'t str>, bool) {
    let mut named = BTreeSet::new();
    let mut tuple = false;
    let Some(body) = item.child_by_field_name("body") else {
        return (named, tuple);
    };
    let mut cursor = body.walk();
    if body.kind() == "ordered_field_declaration_list" {
        let mut public = false;
        for child in body.named_children(&mut cursor) {
            match child.kind() {
                "visibility_modifier" => public = matches!(p.src(child), "pub" | "pub(crate)"),
                "attribute_item" | "line_comment" | "block_comment" => {}
                _ => {
                    tuple |= !public;
                    public = false;
                }
            }
        }
    } else {
        for field in body.named_children(&mut cursor) {
            if field.kind() == "field_declaration"
                && !seen_from_anywhere(p, field)
                && let Some(name) = field.child_by_field_name("name")
            {
                named.insert(p.src(name));
            }
        }
    }
    (named, tuple)
}

/// The private fields and inherent methods of the types of the file, but for the item MOVED.
fn private_members<'t>(p: &'t Parsed, moved: &str) -> BTreeSet<&'t str> {
    let mut out = BTreeSet::new();
    for node in top(p) {
        let named = node.child_by_field_name("name").map(|n| p.src(n));
        match node.kind() {
            "struct_item" | "union_item" if named != Some(moved) => {
                let (fields, tuple) = private_fields(p, node);
                out.extend(fields);
                if tuple {
                    out.insert("0");
                }
            }
            "impl_item" if node.child_by_field_name("trait").is_none() => {
                walk(node, &mut |n| {
                    if n.kind() == "function_item"
                        && !seen_from_anywhere(p, n)
                        && let Some(name) = n.child_by_field_name("name")
                    {
                        out.insert(p.src(name));
                    }
                });
            }
            _ => {}
        }
    }
    out
}

/// The path of the import I of the file with the module MODULE and the own modules OWN, as another file can write it.
fn from_anywhere(module: &[String], own: &BTreeSet<&str>, i: &Import) -> String {
    let first = i.path.first().map(String::as_str).unwrap_or_default();
    let path = match first {
        "self" | "super" => absolute(module, &i.path),
        _ if own.contains(first) => {
            let mut full = module.to_vec();
            full.extend(i.path.iter().cloned());
            full
        }
        _ => i.path.clone(),
    };
    path.join("::")
}

/// Whether TEXT holds a use of NAME that no path qualifies, outside the `use` declarations: it needs the name in sight.
fn bare(p: &Parsed, name: &str) -> bool {
    let mut found = false;
    walk(p.tree.root_node(), &mut |n| {
        if found || !matches!(n.kind(), "identifier" | "type_identifier") || p.src(n) != name {
            return;
        }
        let Some(parent) = n.parent() else {
            return;
        };
        let named = parent.child_by_field_name("name") == Some(n);
        let qualified = named
            && matches!(
                parent.kind(),
                "scoped_identifier" | "scoped_type_identifier"
            );
        let declaration = named && ITEMS.contains(&parent.kind());
        let imported =
            std::iter::successors(Some(n), |a| a.parent()).any(|a| a.kind() == "use_declaration");
        found = !qualified && !declaration && !imported;
    });
    found
}

/// What one use of the item in a file that stays needs: its path rewritten, or its import taken out.
fn repoint(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    text: &str,
    (line, col): (u32, u32),
    new_module: &str,
    again: &mut Vec<(String, String)>,
) -> villa::Result<String> {
    let p = parsed(b, set, path, text)?;
    let start = Point::new(line as usize - 1, col as usize - 1);
    let Some(name) = p
        .tree
        .root_node()
        .descendant_for_point_range(start, Point::new(start.row, start.column + 1))
    else {
        return Err(invalid(format!("{path}:{line}: no name is there")));
    };
    let declaration =
        std::iter::successors(Some(name), |a| a.parent()).find(|a| a.kind() == "use_declaration");
    if let Some(declaration) = declaration {
        let at = imports(&p)
            .into_iter()
            .find(|i| (i.line, i.col) == (line, col));
        let Some(import) = at else {
            return Err(invalid(format!(
                "{path}:{line}: this `use` cannot be read: move by hand"
            )));
        };
        let vis = visibility(declaration).map(|v| p.src(v).to_owned());
        let item = format!("{} as {}", import.path.join("::"), import.local);
        let Some(new) = remove_use(b, set, path, text, &item)? else {
            return Err(invalid(format!(
                "{path}:{line}: the `use` is not at the top of the file: move by hand"
            )));
        };
        let target = import.path.last().cloned().unwrap_or_default();
        let mut line = format!("{new_module}::{target}");
        if import.local != target {
            line.push_str(&format!(" as {}", import.local));
        }
        again.push((vis.unwrap_or_default(), line));
        return Ok(new);
    }
    // `a::b::name`: what stands before the name is the old module
    let qualifier = name
        .parent()
        .filter(|parent| {
            matches!(
                parent.kind(),
                "scoped_identifier" | "scoped_type_identifier"
            ) && parent.child_by_field_name("name") == Some(name)
        })
        .and_then(|parent| parent.child_by_field_name("path"));
    Ok(match qualifier {
        Some(q) if p.src(q) != "Self" => format!(
            "{}{new_module}{}",
            &text[..q.start_byte()],
            &text[q.end_byte()..]
        ),
        _ => text.to_owned(),
    })
}

/// TEXT with the declaration `VIS use ITEM;` on its own line, after the file's `use` declarations.
fn with_line(p: &Parsed, vis: &str, item: &str) -> String {
    let at = top(p)
        .into_iter()
        .rfind(|n| n.kind() == "use_declaration")
        .map_or(0, |n| {
            p.text[n.end_byte()..]
                .find('\n')
                .map_or(p.text.len(), |i| n.end_byte() + i + 1)
        });
    format!("{}{vis} use {item};\n{}", &p.text[..at], &p.text[at..])
}

fn text_of(view: &impl ResolveView, path: &str) -> villa::Result<String> {
    view.text(path)?
        .ok_or_else(|| invalid(format!("{path}: no such file (`change edit` creates one)")))
}

/// Whether the item of DEF can go to the file TO at all, whatever its uses are: the refusals that come before any
/// question about a use.
pub fn can_move(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    def: &DefRef,
    to: &str,
) -> villa::Result<()> {
    let from = def.path.as_str();
    if def.definer.is_some() {
        return Err(invalid("a method goes with its type: move the type"));
    }
    if from == to {
        return Err(invalid(format!("{to} holds it now")));
    }
    if !to.ends_with(".rs") || crate_root(from) != crate_root(to) {
        return Err(invalid(format!(
            "{to}: an item moves between the files of one crate"
        )));
    }
    let new_text = text_of(view, to)?;
    let new = parsed(b, set, to, &new_text)?;
    let name = def.name.as_str();
    let mut target = module_of(from);
    target.push(name.to_owned());
    let dest_module = module_of(to);
    let another = imports(&new)
        .iter()
        .any(|i| i.local == name && absolute(&dest_module, &i.path) != target);
    if another || declared(&new).iter().any(|(n, _)| *n == name) {
        return Err(invalid(format!("{to} has a `{name}`")));
    }
    Ok(())
}

/// The move of DEF, the item whose name begins at LINE, to the file TO of VIEW. SITES are the uses that the move applies
/// to, by file, line and column.
pub fn move_item(
    b: &saman::Blocking,
    set: &ParserSet,
    view: &impl ResolveView,
    def: &DefRef,
    line: u32,
    to: &str,
    sites: &BTreeMap<String, BTreeSet<(u32, u32)>>,
) -> villa::Result<Moved> {
    can_move(b, set, view, def, to)?;
    let from = def.path.as_str();
    let (old_text, new_text) = (text_of(view, from)?, text_of(view, to)?);
    let old = parsed(b, set, from, &old_text)?;
    let name = def.name.as_str();
    let mut target = module_of(from);
    target.push(name.to_owned());
    let (old_module, new_module) = (module_of(from), module_of(to).join("::"));
    let new_path = format!("{new_module}::{name}");
    let item_at = |p: &Parsed| {
        declared(p)
            .into_iter()
            .find(|(n, node)| *n == name && ITEMS.contains(&node.kind()))
            .map(|(_, node)| whole(p, node))
    };
    let mut done = Moved::default();

    // each file but the destination: what points at the old place, and in the old file the item itself
    let mut files: BTreeSet<&str> = sites.keys().map(String::as_str).collect();
    files.insert(from);
    let empty = BTreeSet::new();
    let mut moved_text = String::new();
    let mut used_elsewhere = false;
    for path in files.iter().copied().filter(|p| *p != to) {
        if crate_root(path) != crate_root(from) {
            return Err(invalid(format!(
                "{path} is of another crate and uses `{name}`: move by hand"
            )));
        }
        let mut text = if path == from {
            old_text.clone()
        } else {
            text_of(view, path)?
        };
        let mut again = Vec::new();
        for &spot in sites.get(path).unwrap_or(&empty).iter().rev() {
            text = repoint(b, set, path, &text, spot, &new_module, &mut again)?;
        }
        if path == from {
            let p = parsed(b, set, path, &text)?;
            let Some(range) = item_at(&p) else {
                return Err(invalid(format!(
                    "{from}:{line}: `{name}` is not a top-level item"
                )));
            };
            moved_text = p.text[range.clone()].to_owned();
            // one blank line goes with it
            let mut rest = p.text[range.end..].to_owned();
            let mut head = p.text[..range.start].to_owned();
            if rest.starts_with('\n') && (head.is_empty() || head.ends_with("\n\n")) {
                rest.remove(0);
            } else if rest.is_empty() && head.ends_with("\n\n") {
                head.pop();
            }
            text = head + &rest;
        }
        let p = parsed(b, set, path, &text)?;
        if bare(&p, name) {
            used_elsewhere = true;
            if let Some(added) = add_use(b, set, path, &text, &new_path)? {
                text = added;
            }
        }
        for (vis, item) in again {
            used_elsewhere = true;
            text = if vis.is_empty() {
                add_use(b, set, path, &text, &item)?.unwrap_or(text)
            } else {
                with_line(&parsed(b, set, path, &text)?, &vis, &item)
            };
        }
        used_elsewhere |= sites.contains_key(path) && path != from;
        done.texts.insert(path.to_owned(), text);
    }

    // the destination: its own uses of the old place, then the item and what it needs
    let mut dest = new_text.clone();
    let mut again = Vec::new();
    for &spot in sites.get(to).unwrap_or(&empty).iter().rev() {
        dest = repoint(b, set, to, &dest, spot, &new_module, &mut again)?;
    }
    if again.iter().any(|(vis, _)| !vis.is_empty()) {
        return Err(invalid(format!(
            "{to} re-exports `{name}`: remove the `pub use` first"
        )));
    }

    let alone = parsed(b, set, from, &moved_text)?;
    let Some(item) = top(&alone).into_iter().find(|n| ITEMS.contains(&n.kind())) else {
        return Err(invalid(format!("{from}:{line}: the item does not parse")));
    };
    // a private item is seen only from its own module and below: the users elsewhere need it
    let seen_by = visibility(item).map(|v| alone.src(v).to_owned());
    if used_elsewhere
        && seen_by.as_deref() != Some("pub")
        && seen_by.as_deref() != Some("pub(crate)")
    {
        match visibility(item) {
            Some(v) => moved_text.replace_range(v.byte_range(), "pub(crate)"),
            None => moved_text.insert_str(item.start_byte(), "pub(crate) "),
        }
    }
    if walk_has(item, &alone, |n, _| relative_path(n)) {
        return Err(invalid(format!(
            "`{name}` holds a `self::` or `super::` path, which would mean another place: write it from `crate` first"
        )));
    }

    let names = mentioned(&alone, item);
    let siblings = declared(&old);
    let own: BTreeSet<&str> = siblings
        .iter()
        .filter(|(_, n)| n.kind() == "mod_item")
        .map(|(name, _)| *name)
        .collect();
    let mut needed: Vec<String> = Vec::new();
    for (sibling, node) in &siblings {
        if *sibling == name || !names.contains(sibling) {
            continue;
        }
        if visibility(*node).is_none() {
            return Err(invalid(format!(
                "`{name}` uses `{sibling}`, which is private in {from}: make it `pub(crate)` first, or move it too"
            )));
        }
        needed.push(format!("{}::{sibling}", old_module.join("::")));
    }
    let mut maybe_traits = Vec::new();
    let calls_methods = walk_has(item, &alone, |n, _| n.kind() == "field_expression");
    for i in imports(&old) {
        if i.glob {
            done.notes.push(format!(
                "{from} has a glob import `{}::*`: a name of `{name}` can come from it",
                i.path.join("::")
            ));
            continue;
        }
        let full = from_anywhere(&old_module, &own, &i);
        if names.contains(i.local.as_str()) {
            let here = format!("{new_module}::{}", i.local);
            if full != here && full != new_path {
                needed.push(format!("{full} as {}", i.local));
            }
        } else if calls_methods && i.local.starts_with(char::is_uppercase) {
            maybe_traits.push(full);
        }
    }
    for import in needed {
        if let Some(added) = add_use(b, set, to, &dest, &import)? {
            dest = added;
        }
    }
    if !maybe_traits.is_empty() {
        done.notes.push(format!(
            "`{name}` calls methods, and {from} imports these, which can be their traits: {} (`change imports` adds one)",
            maybe_traits.join(", ")
        ));
    }
    let at = tests_start(&parsed(b, set, to, &dest)?);
    let tests = at.map(|at| dest.split_off(at));
    if !dest.is_empty() {
        if !dest.ends_with('\n') {
            dest.push('\n');
        }
        if !dest.ends_with("\n\n") {
            dest.push('\n');
        }
    }
    dest.push_str(&moved_text);
    if let Some(tests) = tests {
        if !dest.ends_with('\n') {
            dest.push('\n');
        }
        dest.push('\n');
        dest.push_str(&tests);
    }
    done.texts.insert(to.to_owned(), dest);

    // what a private field or method allowed only because of the old place
    let mut stays = vec![(
        from.to_owned(),
        done.texts.get(from).cloned().unwrap_or_default(),
    )];
    let under = below(from);
    for path in view.files()? {
        if path != from
            && path != to
            && path.starts_with(&under)
            && path.ends_with(".rs")
            && let Some(text) = done.texts.get(&path).cloned().or(view.text(&path)?)
        {
            stays.push((path, text));
        }
    }
    let mut own_fields = BTreeSet::new();
    let mut own_tuple = false;
    if matches!(item.kind(), "struct_item" | "union_item") {
        (own_fields, own_tuple) = private_fields(&alone, item);
    }
    for (path, text) in &stays {
        let p = parsed(b, set, path, text)?;
        let mut read: BTreeSet<&str> = fields_named(&p, p.tree.root_node())
            .into_iter()
            .filter(|f| own_fields.contains(f))
            .collect();
        if own_tuple && mentioned(&p, p.tree.root_node()).contains(name) {
            read.insert("0");
        }
        if !read.is_empty() {
            done.notes.push(format!(
                "not proven: `{name}` has private fields, and {path} may read or build them (`{}`): make them `pub(crate)`",
                read.into_iter().collect::<Vec<_>>().join("`, `")
            ));
        }
    }
    // a child of the old module still sees its private members
    if !to.starts_with(&under) {
        let hidden = private_members(&old, name);
        let read: Vec<&str> = fields_named(&alone, item)
            .into_iter()
            .filter(|f| hidden.contains(f))
            .collect();
        if !read.is_empty() {
            done.notes.push(format!(
                "not proven: `{name}` may use what is private in {from} (`{}`), which {to} cannot see: make it `pub(crate)`",
                read.join("`, `")
            ));
        }
    }

    // the imports of the old file that only the item used
    let unused_before: BTreeSet<String> = unused_uses(b, set, view, from, &old_text)?
        .into_iter()
        .map(|u| u.item)
        .collect();
    if let Some(text) = done.texts.get_mut(from) {
        loop {
            let unused = unused_uses(b, set, view, from, text)?;
            let Some(one) = unused
                .iter()
                .find(|u| u.proven && !unused_before.contains(&u.item))
            else {
                let kept: Vec<&str> = unused
                    .iter()
                    .filter(|u| !unused_before.contains(&u.item))
                    .map(|u| u.name.as_str())
                    .collect();
                if !kept.is_empty() {
                    done.notes.push(format!(
                        "{from}: kept `{}`, which may be a trait that the rest uses",
                        kept.join("`, `")
                    ));
                }
                break;
            };
            let item = format!("{} as {}", one.item, one.name);
            let Some(new) = remove_use(b, set, from, text, &item)? else {
                break;
            };
            *text = new;
        }
    }
    Ok(done)
}

/// Whether a node under ITEM of P is as TEST says.
fn walk_has(item: Node<'_>, p: &Parsed, test: impl Fn(Node<'_>, &str) -> bool) -> bool {
    let mut found = false;
    walk(item, &mut |n| found |= test(n, p.src(n)));
    found
}
