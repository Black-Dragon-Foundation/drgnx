//! The packages a nextest filterset can select, so a check builds only those (docs/develop/ci.md, "Build scope"). Pure.
//!
//! [`packages`] reads an expression as `cargo nextest run -E` does (`&`, `|`, `-`, `!`, `and`, `or`, `not`, brackets)
//! and says which packages it can select, or none when it cannot say. The rule is sound, never guessed:
//!
//! - `package(=X)` and `package(X)` (a bare name with no glob character) select exactly package X.
//! - A conjunction is limited by each part that has a scope (the intersection); a part with none (`test(/x/)`,
//!   `binary(y)`) only narrows it more. So `package(a) & !test(/x/)` has the scope {a}.
//! - A disjunction has a scope only when each side has one (the union): `package(a) | test(/x/)` has none.
//! - A negation has none: `!package(a)` selects every other package.
//! - `package(~X)`, `package(/re/)`, `package(#glob)`, `deps(…)` and `rdeps(…)` have none: they name no exact package,
//!   and the hub never reads a `Cargo.toml` to find the rest.
//! - An expression this reader does not understand has none: the whole workspace builds, as it did before.

/// The packages EXPR selects at most (sorted, no duplicate), or none when the whole workspace may be selected or the
/// expression is not understood.
pub fn packages(expr: &str) -> Option<Vec<String>> {
    let toks = lex(expr)?;
    let mut p = Parser { toks: &toks, at: 0 };
    let ast = p.or()?;
    if p.at != toks.len() {
        return None;
    }
    let set = scope(&ast)?;
    if set.is_empty() {
        None
    } else {
        Some(set.into_iter().collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Open,
    Close,
    And,
    Or,
    Minus,
    Not,
    /// `name(ARG)`: the predicate's name and its argument text.
    Call(String, String),
}

fn lex(s: &str) -> Option<Vec<Tok>> {
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = vec![];
    while i < b.len() {
        let c = b[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '(' {
            out.push(Tok::Open);
            i += 1;
        } else if c == ')' {
            out.push(Tok::Close);
            i += 1;
        } else if c == '!' {
            out.push(Tok::Not);
            i += 1;
        } else if c == '+' {
            out.push(Tok::Or);
            i += 1;
        } else if c == '-' {
            out.push(Tok::Minus);
            i += 1;
        } else if c == '&' {
            out.push(Tok::And);
            i += if b.get(i + 1) == Some(&'&') { 2 } else { 1 };
        } else if c == '|' {
            out.push(Tok::Or);
            i += if b.get(i + 1) == Some(&'|') { 2 } else { 1 };
        } else if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == '_') {
                i += 1;
            }
            let word: String = b[start..i].iter().collect();
            if b.get(i) == Some(&'(') {
                i += 1;
                let (arg, next) = arg_of(&b, i)?;
                i = next;
                out.push(Tok::Call(word, arg));
            } else {
                match word.as_str() {
                    "and" => out.push(Tok::And),
                    "or" => out.push(Tok::Or),
                    "not" => out.push(Tok::Not),
                    _ => return None,
                }
            }
        } else {
            return None;
        }
    }
    Some(out)
}

/// The argument of a call whose `(` is just before AT, and the index after its `)`. A `/regex/` argument may hold `)`.
fn arg_of(b: &[char], at: usize) -> Option<(String, usize)> {
    let mut i = at;
    while b.get(i).is_some_and(|c| c.is_whitespace()) {
        i += 1;
    }
    let start = i;
    if b.get(i) == Some(&'/') {
        i += 1;
        while i < b.len() && b[i] != '/' {
            if b[i] == '\\' {
                i += 1;
            }
            i += 1;
        }
        i += 1;
        while b.get(i).is_some_and(|c| c.is_whitespace()) {
            i += 1;
        }
        if b.get(i) != Some(&')') {
            return None;
        }
        return Some((
            b[start..i].iter().collect::<String>().trim().to_string(),
            i + 1,
        ));
    }
    while i < b.len() && b[i] != ')' {
        i += 1;
    }
    if i >= b.len() {
        return None;
    }
    Some((
        b[start..i].iter().collect::<String>().trim().to_string(),
        i + 1,
    ))
}

#[derive(Debug)]
enum Ast {
    Or(Vec<Ast>),
    And(Vec<Ast>),
    /// A negation: its operand is parsed but never read, because a negated part selects nothing in particular (no scope).
    Not,
    Call(String, String),
}

struct Parser<'a> {
    toks: &'a [Tok],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    fn or(&mut self) -> Option<Ast> {
        let mut parts = vec![self.and()?];
        while self.peek() == Some(&Tok::Or) {
            self.at += 1;
            parts.push(self.and()?);
        }
        Some(if parts.len() == 1 {
            parts.remove(0)
        } else {
            Ast::Or(parts)
        })
    }

    /// `a & b` and `a - b` (which is `a & !b`).
    fn and(&mut self) -> Option<Ast> {
        let mut parts = vec![self.not()?];
        loop {
            match self.peek() {
                Some(Tok::And) => {
                    self.at += 1;
                    parts.push(self.not()?);
                }
                Some(Tok::Minus) => {
                    self.at += 1;
                    self.not()?;
                    parts.push(Ast::Not);
                }
                _ => break,
            }
        }
        Some(if parts.len() == 1 {
            parts.remove(0)
        } else {
            Ast::And(parts)
        })
    }

    fn not(&mut self) -> Option<Ast> {
        if self.peek() == Some(&Tok::Not) {
            self.at += 1;
            self.not()?;
            return Some(Ast::Not);
        }
        match self.toks.get(self.at)? {
            Tok::Open => {
                self.at += 1;
                let inner = self.or()?;
                if self.peek() != Some(&Tok::Close) {
                    return None;
                }
                self.at += 1;
                Some(inner)
            }
            Tok::Call(n, a) => {
                self.at += 1;
                Some(Ast::Call(n.clone(), a.clone()))
            }
            _ => None,
        }
    }
}

use std::collections::BTreeSet;

/// The packages the tree selects at most; none when it may select any.
fn scope(a: &Ast) -> Option<BTreeSet<String>> {
    match a {
        Ast::Not => None,
        Ast::Call(n, arg) => exact_package(n, arg).map(|p| BTreeSet::from([p])),
        Ast::Or(parts) => {
            let mut all = BTreeSet::new();
            for p in parts {
                all.extend(scope(p)?);
            }
            Some(all)
        }
        Ast::And(parts) => {
            let mut have: Option<BTreeSet<String>> = None;
            for s in parts.iter().filter_map(scope) {
                have = Some(match have {
                    None => s,
                    Some(h) => h.intersection(&s).cloned().collect(),
                });
            }
            have
        }
    }
}

/// The package a `package(ARG)` call names exactly: `=X`, or a bare name with no glob character.
fn exact_package(name: &str, arg: &str) -> Option<String> {
    if name != "package" {
        return None;
    }
    let n = arg.strip_prefix('=').unwrap_or(arg).trim();
    let ok = !n.is_empty()
        && !n.starts_with('-')
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    ok.then(|| n.to_string())
}

#[cfg(test)]
mod tests {
    use super::packages;

    fn p(e: &str) -> Option<Vec<String>> {
        packages(e)
    }

    fn names(l: &[&str]) -> Option<Vec<String>> {
        Some(l.iter().map(|s| s.to_string()).collect())
    }

    // [D] pure: a package term, bare or exact, is a scope; a union of such terms is the set of them
    #[test]
    fn a_package_term_is_a_scope_and_a_union_of_them_is_their_set() {
        assert_eq!(p("package(sleipnir)"), names(&["sleipnir"]));
        assert_eq!(p("package(=sleipnir)"), names(&["sleipnir"]));
        assert_eq!(
            p("package(b) | package(=a) or package(b)"),
            names(&["a", "b"])
        );
        assert_eq!(p("(package(a))"), names(&["a"]));
    }

    // [D] pure: a conjunction takes the scope of the parts that have one; the others only narrow it
    #[test]
    fn a_conjunction_is_limited_by_each_part_that_has_a_scope() {
        assert_eq!(p("package(a) & !test(/x/)"), names(&["a"]));
        assert_eq!(p("package(a) & test(/x/)"), names(&["a"]));
        assert_eq!(p("package(a) - test(foo)"), names(&["a"]));
        assert_eq!(
            p("(package(a) | package(b)) & test(~x)"),
            names(&["a", "b"])
        );
        assert_eq!(p("(package(a) | package(b)) & package(b)"), names(&["b"]));
        assert_eq!(p("binary(x) & package(=a)"), names(&["a"]));
    }

    // [D] pure: a disjunction with a side that may select any package, a negation and a loose matcher give none
    #[test]
    fn a_term_that_may_select_any_package_gives_no_scope() {
        for e in [
            "package(a) | test(/x/)",
            "test(/x/) | package(a)",
            "!package(a)",
            "not package(a)",
            "package(a) | !package(b)",
            "test(/x/)",
            "binary(x)",
            "package(~sleip)",
            "package(/sleip.*/)",
            "package(#sl*)",
            "package(sl*)",
            "rdeps(sleipnir)",
            "deps(sleipnir)",
            "package(a) & package(b)",
            "all()",
            "package(a",
            "package(a) &",
            "foo",
            "",
        ] {
            assert_eq!(p(e), None, "{e:?}");
        }
    }

    // [D] pure: a regex argument may hold a `)` and a `|`
    #[test]
    fn a_regex_argument_may_hold_a_bracket_and_a_bar() {
        assert_eq!(p("package(a) & test(/x(y)|z/)"), names(&["a"]));
        assert_eq!(p("test(/(a|b)/) | package(a)"), None);
    }
}
