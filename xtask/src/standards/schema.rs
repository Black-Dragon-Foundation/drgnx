//! The schema chains' rules (schema-and-install design §4.7): every `urdr::Schema` has a store row, its dumps and a
//! gap-free chain; a step lives only in a store's migration module. The dumps (`<crate>/schema/<slug>/<N>.sql`, written by
//! the owner's `schema_tests!`) are also where the store map's Schema column comes from.
//!
//! The scan is static (xtask links no hub crate): a `Schema { file, base, steps, create, .. }` literal is read with `syn`.
//! A field that is not a literal (work.db's `base` is a shared constant) is unknown, and the rules that need it are
//! skipped for that literal; the owner's generated dump test covers them (`the_committed_dump_is_what_the_code_makes`,
//! which also catches a changed `create` without a new step).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::Finding;
use super::stores::Store;

/// A database kind as one folder name (`urdr::Schema::slug`): no `<` or `>`, `/` as `_`.
pub fn slug(db: &str) -> String {
    db.chars()
        .filter(|c| !matches!(c, '<' | '>'))
        .map(|c| if c == '/' { '_' } else { c })
        .collect()
}

/// The folders under DIR that hold source, without the build output and the repository's own.
fn walk(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let name = e.file_name();
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            if matches!(name.to_str(), Some("target" | ".git" | "node_modules")) {
                continue;
            }
            walk(b, &p, out);
        } else {
            out.push(p);
        }
    }
}

fn crates_files(b: &saman::Blocking, root: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    walk(b, &root.join("crates"), &mut all);
    all
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).display().to_string()
}

/// The dump files: (crate dir, slug, number, path).
fn dumps(
    b: &saman::Blocking,
    root: &Path,
    files: &[PathBuf],
) -> Vec<(PathBuf, String, u32, PathBuf)> {
    let mut out = Vec::new();
    for f in files {
        if f.extension().is_none_or(|x| x != "sql") {
            continue;
        }
        let (Some(n), Some(slug_dir)) = (
            f.file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<u32>().ok()),
            f.parent(),
        ) else {
            continue;
        };
        let Some(schema_dir) = slug_dir.parent() else {
            continue;
        };
        if schema_dir.file_name().is_none_or(|n| n != "schema") {
            continue;
        }
        let Some(krate) = schema_dir.parent() else {
            continue;
        };
        if !eitri::fs::present(b, krate.join("Cargo.toml")) || !krate.starts_with(root) {
            continue;
        }
        let slug = slug_dir
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        out.push((krate.to_path_buf(), slug, n, f.clone()));
    }
    out
}

/// The target number of each database kind by its [`slug`] (`work.db`, `runtime.db`, ...): the newest committed dump.
pub fn targets(b: &saman::Blocking, root: &Path) -> BTreeMap<String, u32> {
    let mut out: BTreeMap<String, u32> = BTreeMap::new();
    for (_, slug, n, _) in dumps(b, root, &crates_files(b, root)) {
        let e = out.entry(slug).or_insert(n);
        *e = (*e).max(n);
    }
    out
}

/// One `Schema { .. }` literal.
struct Chain {
    line: usize,
    db: String,
    base: Option<u32>,
    /// The `to` of each step; none: the steps are not written in the literal.
    steps: Option<Vec<u32>>,
}

#[derive(Default)]
struct Found {
    chains: Vec<Chain>,
    /// The lines of `Step { .. foreign_keys_off .. }` literals.
    steps: Vec<usize>,
}

fn last(path: &syn::Path) -> String {
    path.segments
        .last()
        .map(|s| s.ident.to_string())
        .unwrap_or_default()
}

fn field<'a>(s: &'a syn::ExprStruct, name: &str) -> Option<&'a syn::Expr> {
    s.fields.iter().find_map(|f| match &f.member {
        syn::Member::Named(i) if i == name => Some(&f.expr),
        _ => None,
    })
}

fn int(e: &syn::Expr) -> Option<u32> {
    match e {
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Int(i) => i.base10_parse().ok(),
            _ => None,
        },
        _ => None,
    }
}

fn text(e: &syn::Expr) -> Option<String> {
    match e {
        syn::Expr::Lit(l) => match &l.lit {
            syn::Lit::Str(s) => Some(s.value()),
            _ => None,
        },
        _ => None,
    }
}

/// The `to` of each `Step` in the expression of `steps:`; none when it is not an array written out.
fn step_targets(e: &syn::Expr) -> Option<Vec<u32>> {
    let syn::Expr::Reference(r) = e else {
        return None;
    };
    let syn::Expr::Array(a) = &*r.expr else {
        return None;
    };
    a.elems
        .iter()
        .map(|el| match el {
            syn::Expr::Struct(s) if last(&s.path) == "Step" => field(s, "to").and_then(int),
            _ => None,
        })
        .collect()
}

impl<'ast> Visit<'ast> for Found {
    fn visit_expr_struct(&mut self, s: &'ast syn::ExprStruct) {
        match last(&s.path).as_str() {
            "Schema" if field(s, "file").is_some() && field(s, "create").is_some() => {
                if let Some(db) = field(s, "file").and_then(text) {
                    self.chains.push(Chain {
                        line: s.span().start().line,
                        db,
                        base: field(s, "base").and_then(int),
                        steps: field(s, "steps").and_then(step_targets),
                    });
                }
            }
            "Step" if field(s, "foreign_keys_off").is_some() && field(s, "to").is_some() => {
                self.steps.push(s.span().start().line);
            }
            _ => {}
        }
        visit::visit_expr_struct(self, s);
    }
}

fn finding(file: &str, line: usize, rule: &str, message: String) -> Finding {
    Finding {
        file: PathBuf::from(file),
        line,
        id: "standards".into(),
        rule: rule.into(),
        message,
        krate: None,
    }
}

/// The nearest folder above FILE that has a `Cargo.toml`.
fn crate_dir(b: &saman::Blocking, root: &Path, file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .take_while(|d| d.starts_with(root) && *d != root)
        .find(|d| eitri::fs::present(b, d.join("Cargo.toml")))
        .map(Path::to_path_buf)
}

/// Whether REL is one of the migration modules (a file, or a folder ending in `/`).
fn is_migration(rel: &str, migrations: &BTreeSet<&str>) -> bool {
    migrations
        .iter()
        .any(|m| rel == *m || (m.ends_with('/') && rel.starts_with(m)))
}

/// The `schema-*` findings of the tree under ROOT.
pub fn check(b: &saman::Blocking, root: &Path, stores: &[Store]) -> Vec<Finding> {
    let files = crates_files(b, root);
    let dbs: BTreeSet<&str> = stores.iter().filter_map(|s| s.db.as_deref()).collect();
    let migrations: BTreeSet<&str> = stores
        .iter()
        .flat_map(|s| s.migrations.iter().map(String::as_str))
        .collect();
    let mut out = Vec::new();
    for f in &files {
        if f.extension().is_none_or(|x| x != "rs") {
            continue;
        }
        let r = rel(root, f);
        if r.contains("/tests/") || r.contains("/target/") {
            continue;
        }
        let Ok(src) = eitri::fs::read_to_string(b, f) else {
            continue;
        };
        if !src.contains("Schema {") && !src.contains("Step {") {
            continue;
        }
        let Ok(tree) = syn::parse_file(&src) else {
            continue;
        };
        let mut found = Found::default();
        found.visit_file(&tree);
        let krate = crate_dir(b, root, f);
        let has = |slug: &str, n: u32| {
            krate.as_ref().is_some_and(|k| {
                eitri::fs::present(b, k.join("schema").join(slug).join(format!("{n}.sql")))
            })
        };
        for c in &found.chains {
            if !dbs.contains(c.db.as_str()) {
                out.push(finding(
                    &r,
                    c.line,
                    "schema-no-store-row",
                    format!(
                        "the schema of `{}` has no `[[store]]` row with that `db` (docs/develop/store-map.md)",
                        c.db
                    ),
                ));
            }
            let slug = slug(&c.db);
            if let (Some(base), Some(steps)) = (c.base, &c.steps) {
                let want: Vec<u32> = (1..=steps.len() as u32).map(|i| base + i).collect();
                if *steps != want {
                    out.push(finding(
                        &r,
                        c.line,
                        "schema-step-gap",
                        format!(
                            "the steps of `{}` go to {steps:?}: they must go base+1, base+2, ... in order ({want:?})",
                            c.db
                        ),
                    ));
                }
                let target = steps.iter().copied().max().unwrap_or(base);
                if !has(&slug, target) {
                    out.push(finding(
                        &r,
                        c.line,
                        "schema-dump-missing",
                        format!(
                            "no dump `schema/{slug}/{target}.sql` for the target of `{}`: run the owner's schema test with UPDATE_SCHEMA_DUMPS=1",
                            c.db
                        ),
                    ));
                }
                if !steps.is_empty() && !has(&slug, base) {
                    out.push(finding(
                        &r,
                        c.line,
                        "schema-create-changed-without-step",
                        format!(
                            "the steps of `{}` start from {base}, whose dump `schema/{slug}/{base}.sql` was never frozen: a changed `create` needs the old dump kept beside the new step",
                            c.db
                        ),
                    ));
                }
            } else if let (Some(base), None) = (c.base, &c.steps)
                && !has(&slug, base)
            {
                out.push(finding(
                    &r,
                    c.line,
                    "schema-dump-missing",
                    format!(
                        "no dump `schema/{slug}/{base}.sql` for `{}`: run the owner's schema test with UPDATE_SCHEMA_DUMPS=1",
                        c.db
                    ),
                ));
            }
        }
        if found.chains.is_empty() && !is_migration(&r, &migrations) {
            for line in &found.steps {
                out.push(finding(
                    &r,
                    *line,
                    "schema-step-outside-owner",
                    "a migration step outside the schema chain of its store: steps live in the owner's chain or a `migrations` module of its `[[store]]` row".into(),
                ));
            }
        }
    }
    for (_, slug, n, path) in dumps(b, root, &files) {
        let Ok(text) = eitri::fs::read_to_string(b, &path) else {
            continue;
        };
        let at = text
            .lines()
            .next()
            .and_then(|l| l.split(" at ").nth(1))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse::<u32>().ok());
        if at != Some(n) {
            out.push(finding(
                &rel(root, &path),
                1,
                "schema-dump-differs",
                format!(
                    "the dump `{slug}/{n}.sql` says it is at {at:?}: a dump is written by the owner's test, never by hand"
                ),
            ));
        }
    }
    out
}
