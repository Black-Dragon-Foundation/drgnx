//! Selector dialects: how a set of row names becomes the argv items that select them (docs/develop/forseti.md,
//! "Dialects"). A dialect is a plugin a toolchain preset names (`[units] dialect`); nothing here is a default. Pure.
//!
//! - `args`: one argv item per unit, from a template (`./{dir}/...`, `--filter={name}`). It is the only dialect: a
//!   tool's own selection syntax is a template in its preset (a tool's exact-match flag goes before `{rows}` in the
//!   stage's `run`). The old tool-named dialects are refused with a message that says so.
//!
//! A selector is always argv items, never shell text. Every row name is checked first ([`check_name`]): a name that
//! could be read as an option or break out of an expression is refused.

use crate::row::Row;

/// The longest row name a dialect renders.
pub const MAX_NAME: usize = 128;

/// How a dialect names a selection, so selections of one shape share a history ([`Dialect::class`]).
pub const CLASSES: &[&str] = &["all", "package", "test-set", "units", "other"];

/// A row name a dialect may render: `[A-Za-z0-9._:/+-]`, at most [`MAX_NAME`] bytes, no leading `-`, no `..` segment.
pub fn check_name(name: &str) -> villa::Result<()> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('-')
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'+' | b'-')
        })
        && !name.split('/').any(|seg| seg == "..");
    if ok {
        Ok(())
    } else {
        Err(villa::Error::invalid(format!(
            "the row name {name:?} cannot go into a selector (letters, digits and . _ : / + -, at most {MAX_NAME} bytes, \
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
        DialectSpec::Named(n) if matches!(n.as_str(), "libtest-exact" | "nextest") => {
            Err(villa::Error::invalid(format!(
                "the selector dialect {n:?} is gone: a selection is an `args:TEMPLATE`, one argv item per row \
                 (`args:{{name}}` with the tool's own exact-match flag before `{{rows}}`)"
            )))
        }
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

/// The dialect a wire or settings string names, for rows a parser of PARSER read: with `junit`, a row `class::test` is
/// split at its first `::` into `{class}` and `{test}`; with any other parser `{class}` is empty and `{test}` is the whole
/// name. (`{name}` is the whole row either way.)
pub fn by_name_for(s: &str, parser: &str) -> villa::Result<Box<dyn Dialect>> {
    match s.strip_prefix("args:") {
        Some(template) => Ok(Box::new(Args::new(template)?.for_parser(parser))),
        None => dialect(&DialectSpec::Named(s.to_string())),
    }
}

/// One argv item per unit or row, from a template with `{name}` and `{dir}` (a unit's), or `{name}`, `{class}` and
/// `{test}` (a row's: see [`by_name_for`]).
pub struct Args {
    template: String,
    junit: bool,
}

impl Args {
    /// A dialect over TEMPLATE, which must name `{name}`, `{dir}`, `{class}` or `{test}` and must not start with `{`
    /// followed by nothing that fixes it as a flag (an item that begins with `-` is the template's own text, never a
    /// row's).
    pub fn new(template: &str) -> villa::Result<Args> {
        if !["{name}", "{dir}", "{class}", "{test}"]
            .iter()
            .any(|p| template.contains(p))
        {
            return Err(villa::Error::invalid(format!(
                "the args template {template:?} names none of {{name}}, {{dir}}, {{class}} and {{test}}"
            )));
        }
        Ok(Args {
            template: template.to_string(),
            junit: false,
        })
    }

    /// This dialect for rows of PARSER (`junit` rows split into `{class}` and `{test}`).
    pub fn for_parser(mut self, parser: &str) -> Args {
        self.junit = parser == "junit";
        self
    }

    /// The items for ROWS: `{class}` and `{test}` from each row's parts.
    pub fn render_rows(&self, rows: &[String]) -> villa::Result<Vec<String>> {
        rows.iter()
            .map(|row| {
                check_name(row)?;
                let (class, test) = match row.split_once("::") {
                    Some((c, t)) if self.junit => (c, t),
                    _ => ("", row.as_str()),
                };
                Ok(self
                    .template
                    .replace("{name}", row)
                    .replace("{dir}", row)
                    .replace("{class}", class)
                    .replace("{test}", test))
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
    fn the_old_tool_named_dialects_are_refused_with_their_replacement() {
        // [D] pure (Task B4)
        for old in ["libtest-exact", "nextest"] {
            for r in [by_name(old), dialect(&DialectSpec::Named(old.into()))] {
                let e = r.err().expect("refused").to_string();
                assert!(e.contains(old) && e.contains("args:"), "{e}");
            }
        }
        assert!(by_name("args:{name}").is_ok());
        assert!(by_name("ert").is_err());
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
    fn a_junit_row_splits_at_its_first_separator_and_any_other_row_has_no_class() {
        // [D] pure: `{class}` and `{test}` are the row's parts for the junit parser; for tap or lines rows the class is
        // empty and the test is the whole name; `{name}` is the whole row either way
        let t = "--filterset=binary_id(={class}) & test(={test}) # {name}";
        let junit = Args::new(t).unwrap().for_parser("junit");
        assert_eq!(
            junit.selector(&v(&["pkg::mod::t", "bare"])).unwrap(),
            v(&[
                "--filterset=binary_id(=pkg) & test(=mod::t) # pkg::mod::t",
                "--filterset=binary_id(=) & test(=bare) # bare",
            ])
        );
        let tap = Args::new(t).unwrap().for_parser("tap");
        assert_eq!(
            tap.selector(&v(&["pkg::mod::t"])).unwrap(),
            v(&["--filterset=binary_id(=) & test(=pkg::mod::t) # pkg::mod::t"])
        );
        assert!(
            by_name_for("args:{class}::{test}", "junit")
                .unwrap()
                .selector(&v(&["a b"]))
                .is_err()
        );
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
