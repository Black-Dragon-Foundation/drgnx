//! Selector dialects: how a set of row names becomes the argv items that select them (docs/develop/forseti.md,
//! "Dialects"). A dialect is a plugin a toolchain preset names (`[units] dialect`); nothing here is a default. Pure.
//!
//! - `args`: one argv item per unit, from a template (`./{dir}/...`, `--filter={name}`). It is the only dialect: a
//!   tool's own selection syntax is a template in its preset (a tool's exact-match flag goes before `{rows}` in the
//!   stage's `run`). The old tool-named dialects are refused with a message that says so.
//!
//! A selector is always argv items, never shell text. Every row name is checked first ([`check_name`]): a name that
//! could be read as an option or break out of an expression is refused.

use std::collections::BTreeMap;

use crate::row::Row;

/// The longest row name a dialect renders.
pub const MAX_NAME: usize = 128;

/// How a dialect names a selection, so selections of one shape share a history ([`Dialect::class`]).
pub const CLASSES: &[&str] = &["all", "package", "test-set", "units", "other"];

/// A row name a dialect may render: `[A-Za-z0-9._:/+*?-]`, at most [`MAX_NAME`] bytes, no leading `-`, no `..` segment.
/// `*` and `?` make a glob (`conformance=GROUP/*`): a name is one argv item, never read by a shell, and an expression is
/// a different row ([`rows_of`]), so they break nothing out.
pub fn check_name(name: &str) -> villa::Result<()> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('-')
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'.' | b'_' | b':' | b'/' | b'+' | b'-' | b'*' | b'?')
        })
        && !name.split('/').any(|seg| seg == "..");
    if ok {
        Ok(())
    } else {
        Err(villa::Error::invalid(format!(
            "the row name {name:?} cannot go into a selector (letters, digits and . _ : / + - * ?, at most {MAX_NAME} bytes, \
             no leading -, no .. segment)"
        )))
    }
}

/// A selector dialect.
pub trait Dialect: Send + Sync {
    fn name(&self) -> &str;
    /// The argv items that select ROWS (never shell text).
    fn selector(&self, rows: &[String]) -> villa::Result<Vec<String>>;
    /// The argv items that select whole UNITS, each a `(name, dir)` (a pass record's units: a crate, a package, a
    /// module), never shell text. A dialect whose rows are its units uses [`Dialect::selector`] on the names.
    fn unit_selector(&self, _units: &[(String, String)]) -> villa::Result<Vec<String>> {
        Err(villa::Error::invalid(format!(
            "the dialect {} cannot select units",
            self.name()
        )))
    }
    /// The class of a selection in this dialect's own syntax: one of [`CLASSES`]; `all` when none is selected.
    fn class(&self, select: Option<&str>) -> &'static str;
}

/// What a preset names: a dialect by name, or the `args` template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialectSpec {
    Named(String),
    Args { template: String },
}

/// The dialect SPEC names; an unknown name is refused.
pub fn dialect(spec: &DialectSpec) -> villa::Result<Box<dyn Dialect>> {
    match spec {
        DialectSpec::Named(n) => Err(villa::Error::invalid(format!(
            "no selector dialect named {n:?} (the only one is `args:TEMPLATE`)"
        ))),
        DialectSpec::Args { template } => Ok(Box::new(Args::new(template)?)),
    }
}

/// The dialect a wire or settings string names: a plain name, or `args:TEMPLATE`.
pub fn by_name(s: &str) -> villa::Result<Box<dyn Dialect>> {
    match s.strip_prefix("args:") {
        Some(template) => dialect(&DialectSpec::Args {
            template: template.to_string(),
        }),
        None => dialect(&DialectSpec::Named(s.to_string())),
    }
}

/// The class of a selection SELECT of the dialect named DIALECT (none: no dialect: `all` or `other`), for a history
/// key: it needs no template, so it is a plain function of the names.
pub fn class_of(dialect: Option<&str>, select: Option<&str>) -> &'static str {
    if select.is_none() {
        return "all";
    }
    match dialect {
        Some("args") => "units",
        _ => "other",
    }
}

/// The dialect a wire or settings string names, for rows whose parser reported a group: CLASSES maps a row's name to its
/// `classname` ([`Row::classname`], set only by the `junit` parser). A row in the map renders `{class}` as that group and
/// `{test}` as the name after `<class>::`; any other row has an empty `{class}` and the whole name as `{test}`. The
/// name is never split by guessing. (`{name}` is the whole row either way.)
pub fn by_name_for(s: &str, classes: &BTreeMap<String, String>) -> villa::Result<Box<dyn Dialect>> {
    match s.strip_prefix("args:") {
        Some(template) => Ok(Box::new(Args::new(template)?.with_classes(classes.clone()))),
        None => dialect(&DialectSpec::Named(s.to_string())),
    }
}

/// The rows a stage word's selector names (`STAGE=SELECTOR`): the names split at commas, or one expression whole (it may
/// hold commas, spaces, `|` and `(`): a selector that starts with `expr:`, or that holds a predicate call, a `(`, which no
/// test, unit or group name has (`nextest='test(/a|b/) & package(x)'` is a filterset as `cargo nextest run -E` reads it).
/// The expression is one argv item, never shell text.
pub fn rows_of(select: &str) -> Vec<String> {
    let s = select.trim();
    if s.starts_with(EXPR) {
        return vec![s.to_string()];
    }
    if s.contains('(') {
        return vec![format!("{EXPR}{s}")];
    }
    select
        .split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect()
}

/// The prefix of a row that is one expression, not a name.
const EXPR: &str = "expr:";

/// The longest expression a dialect renders.
pub const MAX_EXPR: usize = 1024;

/// An expression a dialect may pass as one argv item: not empty, at most [`MAX_EXPR`] bytes, no control character (a
/// newline included) and no leading `-`. The item is never read by a shell, so no other character is special here.
pub fn check_expr(expr: &str) -> villa::Result<()> {
    let ok = !expr.is_empty()
        && expr.len() <= MAX_EXPR
        && !expr.starts_with('-')
        && !expr.chars().any(char::is_control);
    if ok {
        Ok(())
    } else {
        Err(villa::Error::invalid(format!(
            "the expression {expr:?} cannot go into a selector (not empty, at most {MAX_EXPR} bytes, no control character, \
             no leading -)"
        )))
    }
}

/// TEMPLATE with each `{?P:TEXT:?}` part replaced by TEXT when the value of `{P}` (VALUES, by name) is not empty, and by
/// nothing when it is. A row no report has listed has no class, and a selector with an empty class term
/// (`binary_id(=)`) is one the tool refuses; an expression row has no test name. The template says what to leave out,
/// so the dialect knows no tool. A part with an unknown name or no end is the template's own text.
fn optional_parts(template: &str, values: &[(&str, &str)]) -> String {
    const OPEN: &str = "{?";
    const CLOSE: &str = ":?}";
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find(OPEN) {
        out.push_str(&rest[..at]);
        let after = &rest[at + OPEN.len()..];
        let part = after.split_once(':').and_then(|(name, body)| {
            let value = values.iter().find(|(n, _)| *n == name)?.1;
            let (text, tail) = body.split_once(CLOSE)?;
            Some((value, text, tail))
        });
        match part {
            Some((value, text, tail)) => {
                if !value.is_empty() {
                    out.push_str(text);
                }
                rest = tail;
            }
            None => {
                out.push_str(OPEN);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// One argv item per unit or row, from a template with `{name}` and `{dir}` (a unit's), or `{name}`, `{class}` and
/// `{test}` (a row's: see [`by_name_for`]).
pub struct Args {
    template: String,
    /// Row name to the group its parser reported ([`Row::classname`]).
    classes: BTreeMap<String, String>,
}

impl Args {
    /// A dialect over TEMPLATE, which must name `{name}`, `{dir}`, `{class}` or `{test}` and must not start with `{`
    /// followed by nothing that fixes it as a flag (an item that begins with `-` is the template's own text, never a
    /// row's).
    pub fn new(template: &str) -> villa::Result<Args> {
        if !["{name}", "{dir}", "{class}", "{test}", "{expr}"]
            .iter()
            .any(|p| template.contains(p))
        {
            return Err(villa::Error::invalid(format!(
                "the args template {template:?} names none of {{name}}, {{dir}}, {{class}}, {{test}} and {{expr}}"
            )));
        }
        Ok(Args {
            template: template.to_string(),
            classes: BTreeMap::new(),
        })
    }

    /// This dialect for rows with the groups CLASSES gives (row name to `classname`).
    pub fn with_classes(mut self, classes: BTreeMap<String, String>) -> Args {
        self.classes = classes;
        self
    }

    /// The items for ROWS: `{class}` is a row's reported group and `{test}` its name after it.
    pub fn render_rows(&self, rows: &[String]) -> villa::Result<Vec<String>> {
        rows.iter()
            .map(|row| {
                if let Some(expr) = row.strip_prefix(EXPR) {
                    // one expression: whole, with no class and no test name; only a template with `{expr}` takes it
                    if !self.template.contains("{expr}") {
                        return Err(villa::Error::invalid(format!(
                            "the stage's select template {:?} takes no expression (it has no {{expr}})",
                            self.template
                        )));
                    }
                    check_expr(expr)?;
                    let parts = [("expr", expr), ("class", ""), ("test", "")];
                    // `{expr}` last: the expression's own text is never read as a placeholder
                    return Ok(optional_parts(&self.template, &parts).replace("{expr}", expr));
                }
                check_name(row)?;
                let class = self.classes.get(row).map_or("", String::as_str);
                let test = if class.is_empty() {
                    row.as_str()
                } else {
                    row.strip_prefix(class)
                        .and_then(|t| t.strip_prefix("::"))
                        .unwrap_or(row)
                };
                let parts = [("expr", ""), ("class", class), ("test", test)];
                Ok(optional_parts(&self.template, &parts)
                    .replace("{name}", row)
                    .replace("{dir}", row)
                    .replace("{class}", class)
                    .replace("{test}", test)
                    .replace("{expr}", ""))
            })
            .collect()
    }

    /// The items for UNITS, each a `(name, dir)`.
    pub fn render(&self, units: &[(String, String)]) -> villa::Result<Vec<String>> {
        units
            .iter()
            .map(|(name, dir)| {
                check_name(name)?;
                check_name(dir.trim_start_matches("./"))?;
                Ok(self.template.replace("{name}", name).replace("{dir}", dir))
            })
            .collect()
    }
}

impl Dialect for Args {
    fn name(&self) -> &str {
        "args"
    }

    fn selector(&self, rows: &[String]) -> villa::Result<Vec<String>> {
        self.render_rows(rows)
    }

    fn unit_selector(&self, units: &[(String, String)]) -> villa::Result<Vec<String>> {
        self.render(units)
    }

    fn class(&self, select: Option<&str>) -> &'static str {
        if select.is_some() { "units" } else { "all" }
    }
}

/// ROWS' names, for a caller that holds parsed rows.
pub fn names(rows: &[Row]) -> Vec<String> {
    rows.iter().map(|r| r.name.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_retired_tool_name_is_a_name_like_any_other() {
        // [D] pure: no tool's name is special-cased; every name but `args:TEMPLATE` gets the one "no dialect named" error
        let shape = |n: &str| {
            let e = by_name(n).err().expect("refused").to_string();
            assert!(e.contains("no selector dialect named"), "{e}");
            e.replace(&format!("{n:?}"), "NAME")
        };
        assert_eq!(shape("libtest-exact"), shape("ert"));
        assert_eq!(shape("nextest"), shape("ert"));
        let e = dialect(&DialectSpec::Named("nextest".into()))
            .err()
            .expect("refused")
            .to_string();
        assert!(!e.contains("is gone"), "{e}");
        assert!(by_name("args:{name}").is_ok());
    }

    #[test]
    fn a_test_name_template_selects_each_name_whole() {
        // [D] pure: what a tool's exact-match selection becomes, the flag being in the stage's argv
        let exact = Args::new("{name}").unwrap();
        assert_eq!(
            exact.selector(&v(&["a", "b::c"])).unwrap(),
            v(&["a", "b::c"])
        );
    }

    #[test]
    fn a_rows_class_is_the_one_its_parser_reported_never_a_split_of_its_name() {
        // [D] pure: `{class}` is the row's reported group and `{test}` its name after it: a lib row, an integration
        // binary's row and a bin row, whose binary ids hold `::` or `/`; a row without a group has an empty class and the
        // whole name as its test; `{name}` is the whole row either way
        let t = "--filterset=binary_id(={class}) & test(={test}) # {name}";
        let classes: BTreeMap<String, String> = [
            ("pkg::mod::t", "pkg"),
            ("pkg::it::foo", "pkg::it"),
            ("pkg::bin/pkg::tests::foo", "pkg::bin/pkg"),
        ]
        .into_iter()
        .map(|(r, c)| (r.to_string(), c.to_string()))
        .collect();
        let d = by_name_for(&format!("args:{t}"), &classes).unwrap();
        assert_eq!(
            d.selector(&v(&[
                "pkg::mod::t",
                "pkg::it::foo",
                "pkg::bin/pkg::tests::foo",
                "bare::x"
            ]))
            .unwrap(),
            v(&[
                "--filterset=binary_id(=pkg) & test(=mod::t) # pkg::mod::t",
                "--filterset=binary_id(=pkg::it) & test(=foo) # pkg::it::foo",
                "--filterset=binary_id(=pkg::bin/pkg) & test(=tests::foo) # pkg::bin/pkg::tests::foo",
                "--filterset=binary_id(=) & test(=bare::x) # bare::x",
            ])
        );
        assert!(
            by_name_for("args:{class}::{test}", &classes)
                .unwrap()
                .selector(&v(&["a b"]))
                .is_err()
        );
    }

    #[test]
    fn a_row_with_no_known_class_selects_by_its_test_name_alone() {
        // [D] pure: the part `{?class:TEXT:?}` stays only when the row's class is known; a test no report has listed has
        // none, so its selector holds no class term (a selector with an empty class is one the tool refuses)
        let t = "--filterset={?class:binary_id(={class}) & :?}test(={test})";
        let classes: BTreeMap<String, String> = [("pkg::it::foo", "pkg::it")]
            .into_iter()
            .map(|(r, c)| (r.to_string(), c.to_string()))
            .collect();
        let d = by_name_for(&format!("args:{t}"), &classes).unwrap();
        assert_eq!(
            d.selector(&v(&["pkg::it::foo", "bare::x"])).unwrap(),
            v(&[
                "--filterset=binary_id(=pkg::it) & test(=foo)",
                "--filterset=test(=bare::x)",
            ])
        );
        // a template with no such part is unchanged
        let plain = Args::new("--filter={test}").unwrap();
        assert_eq!(plain.selector(&v(&["a"])).unwrap(), v(&["--filter=a"]));
    }

    #[test]
    fn a_row_may_be_one_expression_passed_as_one_item() {
        // [D] pure: `expr:EXPRESSION` is one row, never split at a comma and never read by a shell; its item holds the
        // expression whole; the template's `{?P:TEXT:?}` parts keep TEXT only when `{P}` is not empty, so one template
        // serves listed rows, unseen names and expressions
        let t =
            "--filterset={?expr:{expr}:?}{?class:binary_id(={class}) & :?}{?test:test(={test}):?}";
        let classes: BTreeMap<String, String> = [("pkg::it::foo", "pkg::it")]
            .into_iter()
            .map(|(r, c)| (r.to_string(), c.to_string()))
            .collect();
        let d = by_name_for(&format!("args:{t}"), &classes).unwrap();
        let e = "expr:test(~sched) | (package(=a) & test(/x,y/))";
        assert_eq!(
            d.selector(&v(&[e, "pkg::it::foo", "bare::x"])).unwrap(),
            v(&[
                "--filterset=test(~sched) | (package(=a) & test(/x,y/))",
                "--filterset=binary_id(=pkg::it) & test(=foo)",
                "--filterset=test(=bare::x)",
            ])
        );
        // one row, whole, whatever it holds
        assert_eq!(rows_of(e), v(&[e]));
        assert_eq!(rows_of("a, b,,c"), v(&["a", "b", "c"]));
        // a template with no `{expr}` takes no expression; a newline or a leading `-` never goes into an item
        let plain = by_name_for("args:--filterset=test(={test})", &classes).unwrap();
        assert!(plain.selector(&v(&[e])).is_err());
        assert!(d.selector(&v(&["expr:a\nb"])).is_err());
        assert!(d.selector(&v(&["expr:-x"])).is_err());
        assert!(d.selector(&v(&["expr:"])).is_err());
        // a plain name still refuses what could break out
        assert!(d.selector(&v(&["a)|test(=b"])).is_err());
    }

    #[test]
    fn a_stage_word_with_a_predicate_is_one_filterset_without_a_prefix() {
        // [D] pure: `nextest=FILTERSET` means what `cargo nextest run -E FILTERSET` means: a word that holds a predicate call
        // (a `(`: no test or unit name has one) is one expression, whole, never split at a comma; the item the template
        // makes of it is that text, one argv item. A list of names is split as before.
        let t =
            "--filterset={?expr:{expr}:?}{?class:binary_id(={class}) & :?}{?test:test(={test}):?}";
        let d = by_name_for(&format!("args:{t}"), &BTreeMap::new()).unwrap();
        for filterset in [
            "test(/a|b/) & package(x)",
            "package(leidangr) & test(=a_b)",
            "test(/frozen_move::|local_freeze::/)",
            "not test(~slow) | package(=a,b)",
        ] {
            let rows = rows_of(filterset);
            assert_eq!(rows, v(&[&format!("expr:{filterset}")]), "{filterset}");
            assert_eq!(
                d.selector(&rows).unwrap(),
                v(&[&format!("--filterset={filterset}")]),
                "{filterset}"
            );
        }
        assert_eq!(rows_of("a::b, c::d"), v(&["a::b", "c::d"]));
        // the explicit prefix still works, and it is not doubled
        assert_eq!(rows_of("expr:test(/a|b/)"), v(&["expr:test(/a|b/)"]));
    }

    #[test]
    fn a_glob_is_one_name_and_nothing_else_breaks_out() {
        // [D] pure: `conformance=GROUP/*` means the glob: `*` and `?` are no shell text here (one argv item, never read by a
        // shell, and no expression takes a name), while a space, a `;`, a `(`, a leading `-` and `..` stay refused
        let only = Args::new("--only={name}").unwrap();
        assert_eq!(
            only.selector(&v(&["runners/*", "work/a?b*"])).unwrap(),
            v(&["--only=runners/*", "--only=work/a?b*"])
        );
        for bad in ["a b", "a;b", "a(b", "-x", "../*", "a/../*"] {
            assert!(only.selector(&v(&[bad])).is_err(), "{bad}");
        }
    }

    #[test]
    fn args_dialect_renders_one_item_per_unit() {
        // [D] pure
        let go = Args::new("./{dir}/...").unwrap();
        assert_eq!(
            go.render(&[("a".into(), "pkg/a".into()), ("b".into(), "pkg/b".into())])
                .unwrap(),
            v(&["./pkg/a/...", "./pkg/b/..."])
        );
        let pnpm = Args::new("--filter={name}").unwrap();
        assert_eq!(
            pnpm.selector(&v(&["web", "api"])).unwrap(),
            v(&["--filter=web", "--filter=api"])
        );
        assert!(Args::new("no placeholder").is_err());
    }

    #[test]
    fn a_row_name_that_could_break_out_is_refused_by_every_dialect() {
        // [D] pure
        for bad in [
            "a b",
            "-x",
            "a)|test(=b",
            "../x",
            "a/../b",
            "",
            "a;b",
            &"x".repeat(MAX_NAME + 1),
        ] {
            assert!(
                Args::new("--filter={name}")
                    .unwrap()
                    .selector(&v(&[bad]))
                    .is_err(),
                "args {bad:?}"
            );
        }
    }

    #[test]
    fn selection_classes_are_the_dialects_own() {
        // [D] pure
        assert_eq!(Args::new("{name}").unwrap().class(None), "all");
        assert_eq!(Args::new("{name}").unwrap().class(Some("x")), "units");
        for c in ["all", "package", "test-set", "units", "other"] {
            assert!(CLASSES.contains(&c));
        }
    }

    #[test]
    fn two_dialects_never_share_a_key() {
        // [D] pure: the same selection text in two dialects is two classes' worth of history, and the key names the
        // dialect: see `history::tests`
        assert_ne!(
            class_of(Some("args"), Some("--exact a")),
            class_of(Some("other"), Some("--exact a"))
        );
        assert_eq!(class_of(None, None), "all");
        assert!(dialect(&DialectSpec::Named("ert".into())).is_err());
    }
}
