//! The text side of `change signature`: the parameter list of a Rust function and the argument lists of its calls. The
//! resolver ([`super::uses_of`]) says where the uses are; this says what each one is and rewrites its list.

use tree_sitter::{Node, Point};

use super::{Parsed, contains_word, walk};
use crate::chunk::ParserSet;

/// One edit of a parameter list. Positions count from 0 and leave out `self`; the edits apply in order, each on the list
/// that the one before made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParamEdit {
    /// A new parameter DECL (`name: Type`) at AT; every call gets VALUE there.
    Add {
        at: usize,
        decl: String,
        value: String,
    },
    Remove {
        at: usize,
    },
    Move {
        from: usize,
        to: usize,
    },
}

/// What stands at a site of the function's name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Use {
    Call,
    /// A `use` item: it names the function and nothing changes.
    Import,
    /// A function value: its calls cannot be found.
    Value,
}

/// The parameter list after the edits, by where each entry comes from.
enum Slot<'a> {
    Old(usize),
    New { decl: &'a str, value: &'a str },
}

fn slots(edits: &[ParamEdit], count: usize) -> villa::Result<Vec<Slot<'_>>> {
    let mut out: Vec<Slot<'_>> = (0..count).map(Slot::Old).collect();
    let outside = |at: usize, len: usize| {
        villa::Error::invalid(format!(
            "there is no parameter {at}: the list has {len}. Nothing is changed"
        ))
    };
    for edit in edits {
        let len = out.len();
        match edit {
            ParamEdit::Add { at, decl, value } => {
                if *at > len {
                    return Err(outside(*at, len));
                }
                out.insert(*at, Slot::New { decl, value });
            }
            ParamEdit::Remove { at } => {
                if *at >= len {
                    return Err(outside(*at, len));
                }
                out.remove(*at);
            }
            ParamEdit::Move { from, to } => {
                if *from >= len || *to >= len {
                    return Err(outside(*from.max(to), len));
                }
                let slot = out.remove(*from);
                out.insert(*to, slot);
            }
        }
    }
    Ok(out)
}

fn invalid(path: &str, line: u32, why: &str) -> villa::Error {
    villa::Error::invalid(format!("{path}:{line}: {why}. Nothing is changed"))
}

fn parsed(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    line: u32,
    text: &str,
) -> villa::Result<Parsed> {
    Parsed::of(b, set, path, text)?
        .ok_or_else(|| invalid(path, line, "no Rust grammar is installed"))
}

/// The smallest node that begins at LINE and COL (from 1, the column in bytes).
fn at(p: &Parsed, line: u32, col: u32) -> Option<Node<'_>> {
    let start = Point::new(line as usize - 1, col as usize - 1);
    let end = Point::new(start.row, start.column + 1);
    p.tree.root_node().descendant_for_point_range(start, end)
}

/// The entries of the list node LIST; a comment in it would be lost, so it is refused.
fn entries<'t>(list: Node<'t>, path: &str, line: u32) -> villa::Result<Vec<Node<'t>>> {
    let mut cursor = list.walk();
    let all: Vec<Node<'t>> = list.named_children(&mut cursor).collect();
    if all.iter().any(|n| n.kind().ends_with("comment")) {
        return Err(invalid(
            path,
            line,
            "the list has a comment: edit it by hand",
        ));
    }
    if all.iter().any(|n| n.kind() == "attribute_item") {
        return Err(invalid(
            path,
            line,
            "the list has an attribute: edit it by hand",
        ));
    }
    Ok(all)
}

/// The text of P with what stands between the parentheses of LIST made into ITEMS.
fn rewritten(p: &Parsed, list: Node<'_>, items: &[&str]) -> String {
    format!(
        "{}{}{}",
        &p.text[..list.start_byte() + 1],
        items.join(", "),
        &p.text[list.end_byte() - 1..]
    )
}

/// TEXT, the file PATH, with the parameter list of the function named at LINE and COL after EDITS, and whether the
/// function takes `self`. A method of a trait or of its `impl` is refused: its other forms need the types.
pub fn rewrite_params(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    text: &str,
    (line, col): (u32, u32),
    edits: &[ParamEdit],
) -> villa::Result<(String, bool)> {
    let p = parsed(b, set, path, line, text)?;
    let Some(function) = at(&p, line, col)
        .and_then(|n| n.parent())
        .filter(|f| matches!(f.kind(), "function_item" | "function_signature_item"))
    else {
        return Err(invalid(path, line, "no function has its name here"));
    };
    let of_trait = std::iter::successors(function.parent(), |a| a.parent()).any(|a| {
        a.kind() == "trait_item"
            || (a.kind() == "impl_item" && a.child_by_field_name("trait").is_some())
    });
    if of_trait {
        return Err(invalid(
            path,
            line,
            "the signature of a trait's method is not proven without types: change it by hand",
        ));
    }
    let Some(list) = function.child_by_field_name("parameters") else {
        return Err(invalid(path, line, "the function has no parameter list"));
    };
    let mut params = entries(list, path, line)?;
    let receiver = params
        .first()
        .is_some_and(|n| n.kind() == "self_parameter")
        .then(|| params.remove(0));
    let slots = slots(edits, params.len())?;
    // a removed parameter that the body names would leave the body broken
    let kept: Vec<usize> = slots
        .iter()
        .filter_map(|s| match s {
            Slot::Old(i) => Some(*i),
            Slot::New { .. } => None,
        })
        .collect();
    let body = function.child_by_field_name("body").map(|b| p.src(b));
    for (i, param) in params.iter().enumerate() {
        if kept.contains(&i) {
            continue;
        }
        let mut names = Vec::new();
        if let Some(pattern) = param.child_by_field_name("pattern") {
            walk(pattern, &mut |n| {
                if n.kind() == "identifier" {
                    names.push(p.src(n));
                }
            });
        }
        if let Some(name) = names
            .into_iter()
            .find(|name| body.is_some_and(|b| contains_word(b, name)))
        {
            return Err(invalid(
                path,
                line,
                &format!("the body names `{name}`: change the body first"),
            ));
        }
    }
    let mut items: Vec<&str> = receiver.iter().map(|r| p.src(*r)).collect();
    items.extend(slots.iter().map(|s| match s {
        Slot::Old(i) => p.src(params[*i]),
        Slot::New { decl, .. } => decl,
    }));
    Ok((rewritten(&p, list, &items), receiver.is_some()))
}

/// The call that the name node NAME is the function of, and whether it is called on a value.
fn call_of(name: Node<'_>) -> Option<(Node<'_>, bool)> {
    let mut callee = name;
    let mut method = false;
    loop {
        let parent = callee.parent()?;
        let is = |field: &str| parent.child_by_field_name(field) == Some(callee);
        match parent.kind() {
            "scoped_identifier" if is("name") => {}
            "field_expression" if is("field") => method = true,
            "generic_function" if is("function") => {}
            "call_expression" if is("function") => return Some((parent, method)),
            _ => return None,
        }
        callee = parent;
    }
}

/// What stands at LINE and COL of TEXT, a use of the function.
pub fn use_at(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    text: &str,
    (line, col): (u32, u32),
) -> villa::Result<Use> {
    let p = parsed(b, set, path, line, text)?;
    let Some(name) = at(&p, line, col) else {
        return Err(invalid(path, line, "no name is there"));
    };
    if call_of(name).is_some() {
        return Ok(Use::Call);
    }
    let imported =
        std::iter::successors(Some(name), |a| a.parent()).any(|a| a.kind() == "use_declaration");
    Ok(if imported { Use::Import } else { Use::Value })
}

/// TEXT, the file PATH, with the argument list of the call of the name at LINE and COL after EDITS; RECEIVER says
/// whether the function takes `self`, which a call by path gives as its first argument.
pub fn rewrite_call(
    b: &saman::Blocking,
    set: &ParserSet,
    path: &str,
    text: &str,
    (line, col): (u32, u32),
    edits: &[ParamEdit],
    receiver: bool,
) -> villa::Result<(String, Vec<String>)> {
    let p = parsed(b, set, path, line, text)?;
    let Some((call, method)) = at(&p, line, col).and_then(call_of) else {
        return Err(invalid(
            path,
            line,
            "no call that the tool can rewrite is there: put it in `skip` and edit it by hand",
        ));
    };
    let Some(list) = call.child_by_field_name("arguments") else {
        return Err(invalid(path, line, "the call has no argument list"));
    };
    let args = entries(list, path, line)?;
    let skip = usize::from(receiver && !method);
    let Some(count) = args.len().checked_sub(skip) else {
        return Err(invalid(path, line, "the call gives no receiver"));
    };
    let slots = slots(edits, count)?;
    let mut items: Vec<&str> = args[..skip].iter().map(|a| p.src(*a)).collect();
    items.extend(slots.iter().map(|s| match s {
        Slot::Old(i) => p.src(args[skip + i]),
        Slot::New { value, .. } => value,
    }));
    // an argument that goes with its parameter and can do something (the text of each, for the caller to name)
    let gone = args[skip..]
        .iter()
        .enumerate()
        .filter(|(i, _)| !slots.iter().any(|s| matches!(s, Slot::Old(o) if o == i)))
        .filter(|(_, a)| does_something(**a))
        .map(|(_, a)| p.src(*a).to_owned())
        .collect();
    Ok((rewritten(&p, list, &items), gone))
}

/// Whether the expression NODE can have an effect: a call, a macro, a `?`, an `.await` or an assignment in it.
fn does_something(node: Node<'_>) -> bool {
    let mut found = false;
    walk(node, &mut |n| {
        found |= matches!(
            n.kind(),
            "call_expression"
                | "macro_invocation"
                | "try_expression"
                | "await_expression"
                | "assignment_expression"
                | "compound_assignment_expr"
        );
    });
    found
}
