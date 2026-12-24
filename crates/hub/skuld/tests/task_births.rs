//! A task is born in one place, a plan is made in one place (drgnx/AGENTS.md, "State: one owner, one writer";
//! `docs/develop/coordination.md`, "Births").
//!
//! test-pattern: D (the workspace's own sources, read as text).
//!
//! Every `EntityNew { … }` in the production code of every crate of the hub but `urdr` (the store itself) is checked by
//! its `kind`, so code that moves to another crate is still read:
//! - `"task"` is built only by `norn::lifecycle::task::born` (the exit from none; a job's own tasks are born through
//!   it too, `BirthFrom::Job`);
//! - `"plan"` only by `norn::plan::write`;
//! - a kind that is not a string literal (nor a `const` of one in the same file) is a site whose kinds come from
//!   elsewhere: it is in [`VARIABLE`] with the reason it never holds `task` or `plan`, and that list only shrinks.
//!
//! There is no importer, file-path or test-support exception: the records importer births through `born` and
//! `plan::write` too.  One class of write is no birth: a **migration** copies or rewrites rows that exist already, so a
//! store migration module (`norn/src/migrate*.rs`, [`is_migration`]) may make rows of any kind (the one-writer design,
//! `docs/specs/drgnx/2026-11-29-one-writer-check-design.md`, "What is a write" 2).  The only creators of task or plan
//! rows that are not births are these two copies: the store's migrations and `urdr`'s `graph/export` restore (the store
//! itself, out of scope here).  Test code is out of scope too (`tests/`, `tests.rs`, `*_tests.rs`, `#[cfg(test)]`
//! items and the files their `mod NAME;` names).

use std::path::{Path, PathBuf};

/// The one writer of each kind: (kind, file under `crates/hub/`, fn).
const WRITERS: &[(&str, &str, &str)] = &[
    ("task", "norn/src/lifecycle/task.rs", "born"),
    ("plan", "norn/src/plan.rs", "write"),
];

/// The sites whose kind is not a literal: (file, fn, why it is never `task` or `plan`). Only ever shrinks.
const VARIABLE: &[(&str, &str, &str)] = &[
    (
        "norn/src/parsed.rs",
        "apply_want",
        "the scan's kinds are FILE_KINDS/PARSED_KINDS, which hold neither (records import owns plan files)",
    ),
    (
        "norn/src/write/runners.rs",
        "put_record",
        "its callers pass the runner kinds (KINDS), huddle and always",
    ),
    (
        "norn/src/recorded.rs",
        "create",
        "the records writer: it refuses a kind with a lifecycle (task, plan, lane, grant) before it makes the row",
    ),
];

/// What a site's `kind:` is.
#[derive(Debug, PartialEq)]
enum Kind {
    Literal(String),
    Variable(String),
}

/// One `EntityNew { … }` in production code.
#[derive(Debug, PartialEq)]
struct Site {
    line: usize,
    func: String,
    kind: Kind,
}

/// SRC with its comments blanked (string literals kept: a kind is one), newlines kept.
fn uncomment(src: &str) -> String {
    let c: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_str = false;
    while i < c.len() {
        let ch = c[i];
        if in_str {
            out.push(ch);
            if ch == '\\' && i + 1 < c.len() {
                out.push(c[i + 1]);
                i += 2;
                continue;
            }
            in_str = ch != '"';
            i += 1;
        } else if ch == '"' {
            in_str = true;
            out.push(ch);
            i += 1;
        } else if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                out.push(' ');
                i += 1;
            }
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                out.push(if c[i] == '\n' { '\n' } else { ' ' });
                i += 1;
            }
            out.push_str("  ");
            i += 2;
        } else {
            out.push(ch);
            i += 1;
        }
    }
    out
}

/// SRC with its test items (`#[cfg(test)]` and any `cfg` naming `test`, not `not(test)`) blanked, and the names of
/// the `#[cfg(test)] mod NAME;` files it declares.
fn production(src: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(src.len());
    let mut mods = Vec::new();
    let (mut depth, mut cfg_test, mut skip): (i64, bool, Option<(i64, bool)>) = (0, false, None);
    for line in src.split_inclusive('\n') {
        let t = line.trim();
        let start = depth;
        depth += line
            .chars()
            .map(|c| i64::from(c == '{') - i64::from(c == '}'))
            .sum::<i64>();
        if let Some((base, opened)) = skip.as_mut() {
            *opened |= line.contains('{');
            if *opened && depth <= *base {
                skip = None;
            }
            out.push_str(&" ".repeat(line.trim_end_matches('\n').len()));
            out.push_str(if line.ends_with('\n') { "\n" } else { "" });
            continue;
        }
        if t.starts_with("#[cfg(")
            && t.contains("test")
            && !t.contains("not(test)")
            && !t.contains("test-hooks")
        {
            cfg_test = true;
            out.push_str(line);
            continue;
        }
        if cfg_test && !t.starts_with("#[") && !t.is_empty() {
            cfg_test = false;
            let decl = t
                .trim_start_matches("pub(crate) ")
                .trim_start_matches("pub ");
            if let Some(rest) = decl.strip_prefix("mod ")
                && rest.ends_with(';')
            {
                mods.push(rest.trim_end_matches(';').trim().to_string());
            } else if !t.ends_with(';') {
                // an item that closes on its own line ends there; one that goes on is skipped to its close
                let opened = line.contains('{');
                if !(opened && depth <= start) {
                    skip = Some((start, opened));
                }
                out.push_str(&" ".repeat(line.trim_end_matches('\n').len()));
                out.push_str(if line.ends_with('\n') { "\n" } else { "" });
                continue;
            }
        }
        out.push_str(line);
    }
    (out, mods)
}

/// The name of the fn the text before AT is inside (the last `fn NAME` before it).
fn func_at(text: &str, at: usize) -> String {
    let before = &text[..at];
    let mut from = before.len();
    while let Some(i) = before[..from].rfind("fn ") {
        let ok = before[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        if ok {
            return before[i + 3..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
        }
        from = i;
    }
    String::new()
}

/// The `kind` field's expression in BODY (the text inside `EntityNew { … }`), at depth 0.
fn kind_expr(body: &str) -> Option<String> {
    let (mut depth, mut field_start) = (0i64, 0usize);
    let b = body.as_bytes();
    let mut fields = Vec::new();
    for (i, &ch) in b.iter().enumerate() {
        match ch {
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth -= 1,
            b',' if depth == 0 => {
                fields.push(&body[field_start..i]);
                field_start = i + 1;
            }
            _ => {}
        }
    }
    fields.push(&body[field_start..]);
    fields.into_iter().map(str::trim).find_map(|f| {
        if f == "kind" {
            return Some("kind".to_string());
        }
        f.strip_prefix("kind:").map(|e| e.trim().to_string())
    })
}

/// EXPR as a kind: a string literal (`"x"`, `"x".into()`, `String::from("x")`, …) or a `const` of one in TEXT.
fn classify(expr: &str, text: &str) -> Kind {
    let core = expr
        .trim_end_matches(".into()")
        .trim_end_matches(".to_string()")
        .trim_end_matches(".to_owned()")
        .trim();
    let core = core
        .strip_prefix("String::from(")
        .and_then(|c| c.strip_suffix(')'))
        .unwrap_or(core)
        .trim();
    if let Some(s) = core.strip_prefix('"').and_then(|c| c.strip_suffix('"')) {
        return Kind::Literal(s.to_string());
    }
    if !core.is_empty()
        && core
            .chars()
            .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
    {
        let decl = format!("const {core}: &str = \"");
        if let Some(i) = text.find(&decl) {
            let rest = &text[i + decl.len()..];
            if let Some(end) = rest.find('"') {
                return Kind::Literal(rest[..end].to_string());
            }
        }
    }
    Kind::Variable(expr.to_string())
}

/// The `EntityNew { … }` sites of SRC's production code.
fn sites(src: &str) -> Vec<Site> {
    let (text, _) = production(&uncomment(src));
    let mut out = Vec::new();
    for (at, _) in text.match_indices("EntityNew {") {
        let open = at + "EntityNew {".len();
        let mut depth = 1i64;
        let mut end = open;
        for (i, ch) in text[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                end = open + i;
                break;
            }
        }
        let Some(expr) = kind_expr(&text[open..end]) else {
            continue;
        };
        out.push(Site {
            line: text[..at].matches('\n').count() + 1,
            func: func_at(&text, at),
            kind: classify(&expr, &text),
        });
    }
    out
}

/// Whether REL (under `crates/hub/`) is a store migration module (`norn/src/migrate*.rs`, its submodules too): a
/// migration copies or rewrites rows that exist already, a write of its own class, never a birth.
fn is_migration(rel: &str) -> bool {
    rel.strip_prefix("norn/src/migrate")
        .and_then(|r| r.chars().next())
        .is_some_and(|c| c.is_ascii_digit())
}

/// Every problem of one file REL (under `crates/hub/`) with SRC.
fn problems(rel: &str, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    if is_migration(rel) {
        return out;
    }
    for s in sites(src) {
        match &s.kind {
            Kind::Literal(k) if k == "task" || k == "plan" => {
                if !WRITERS
                    .iter()
                    .any(|(wk, f, func)| wk == k && *f == rel && *func == s.func)
                {
                    out.push(format!(
                        "{rel}:{}: fn {} makes a `{k}` row; only {} may (born for a task, plan::write for a plan)",
                        s.line,
                        s.func,
                        WRITERS
                            .iter()
                            .filter(|(wk, ..)| wk == k)
                            .map(|(_, f, func)| format!("{f}::{func}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
            Kind::Literal(_) => {}
            Kind::Variable(e) => {
                if !VARIABLE
                    .iter()
                    .any(|(f, func, _)| *f == rel && *func == s.func)
                {
                    out.push(format!(
                        "{rel}:{}: fn {} makes a row of kind `{e}`, not a literal: name the kind, or birth a task \
                         through born and a plan through plan::write",
                        s.line, s.func
                    ));
                }
            }
        }
    }
    out
}

fn rust_files(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if eitri::fs::is_dir(b, &p) {
            rust_files(b, &p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn read_text(b: &saman::Blocking, path: &Path) -> String {
    eitri::read_string(b, path, 16 << 20).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The production files of the scanned crates, as (path under `crates/hub/`, text).
fn sources(b: &saman::Blocking, hub: &Path) -> Vec<(String, String)> {
    let mut files = Vec::new();
    for e in eitri::fs::read_dir(b, hub).unwrap().flatten() {
        if e.file_name() != "urdr" {
            rust_files(b, &e.path().join("src"), &mut files);
        }
    }
    files.sort();
    let mut test_files = Vec::new();
    for f in &files {
        let (_, mods) = production(&uncomment(&read_text(b, f)));
        let dir = f.parent().unwrap();
        let own = f.file_stem().unwrap().to_string_lossy().into_owned();
        let base = if own == "mod" || own == "lib" || own == "main" {
            dir.to_path_buf()
        } else {
            dir.join(&own)
        };
        for m in mods {
            for d in [dir, base.as_path()] {
                test_files.push(d.join(format!("{m}.rs")));
                test_files.push(d.join(&m).join("mod.rs"));
            }
        }
    }
    files
        .iter()
        .filter(|f| !test_files.contains(f))
        .map(|f| {
            (
                f.strip_prefix(hub)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/"),
                f,
            )
        })
        .filter(|(rel, _)| {
            !(rel.ends_with("/tests.rs") || rel.ends_with("_tests.rs") || rel.contains("/tests/"))
        })
        .map(|(rel, f)| (rel, read_text(b, f)))
        .collect()
}

#[test]
fn a_task_is_born_and_a_plan_made_in_one_place() {
    saman::entry(|b| {
        let hub = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let files = sources(b, hub);
        let mut found: Vec<String> = files
            .iter()
            .flat_map(|(rel, src)| problems(rel, src))
            .collect();
        // the variable sites only shrink: each listed one still exists
        for (f, func, why) in VARIABLE {
            let here = files
                .iter()
                .find(|(rel, _)| rel == f)
                .map(|(_, s)| sites(s))
                .unwrap_or_default();
            if !here
                .iter()
                .any(|s| s.func == *func && matches!(s.kind, Kind::Variable(_)))
            {
                found.push(format!(
                    "{f}: fn {func} is in VARIABLE ({why}) but builds no such row: drop it"
                ));
            }
        }
        // each writer still is one
        for (k, f, func) in WRITERS {
            let here = files
                .iter()
                .find(|(rel, _)| rel == f)
                .map(|(_, s)| sites(s))
                .unwrap_or_default();
            if !here
                .iter()
                .any(|s| s.func == *func && s.kind == Kind::Literal((*k).into()))
            {
                found.push(format!(
                    "{f}: fn {func} is the `{k}` writer but makes no `{k}` row"
                ));
            }
        }
        assert!(
            found.is_empty(),
            "task and plan rows made outside their writers:\n{}",
            found.join("\n")
        );
    })
    .unwrap();
}

#[test]
fn the_check_reads_kinds_and_skips_test_code() {
    let src = "const KIND: &str = \"anchor\";\n\
               fn made() { entity::create(tx, EntityNew { id, kind: \"task\".into(), data: json!({\"a\": 1}) }); }\n\
               fn named() { EntityNew { kind: KIND.into(), id } }\n\
               fn moved(k: &str) { EntityNew { id, kind: k.into() } }\n\
               fn short(kind: String) { EntityNew { id, kind } }\n\
               // fn comment() { EntityNew { kind: \"plan\".into() } }\n\
               #[cfg(test)]\nmod tests {\n    fn t() { EntityNew { kind: \"plan\".into() } }\n}\n\
               fn after() { EntityNew { kind: String::from(\"plan\") } }\n";
    let got: Vec<(usize, String, Kind)> = sites(src)
        .into_iter()
        .map(|s| (s.line, s.func, s.kind))
        .collect();
    assert_eq!(
        got,
        vec![
            (2, "made".into(), Kind::Literal("task".into())),
            (3, "named".into(), Kind::Literal("anchor".into())),
            (4, "moved".into(), Kind::Variable("k.into()".into())),
            (5, "short".into(), Kind::Variable("kind".into())),
            (11, "after".into(), Kind::Literal("plan".into())),
        ]
    );
    let p = problems("stjorn/src/x.rs", src);
    assert_eq!(p.len(), 4, "{p:#?}");
    assert!(
        problems(
            "norn/src/lifecycle/task.rs",
            "fn born() { EntityNew { kind: \"task\".into() } }\n"
        )
        .is_empty()
    );
    assert_eq!(
        production("#[cfg(test)]\nmod births_tests;\nfn a() {}\n").1,
        vec!["births_tests".to_string()]
    );
    // a migration module copies rows (any kind); a file that only starts with the word is not one
    let copy = "fn fill() { EntityNew { kind: \"task\".into() } }\n";
    assert!(problems("norn/src/migrate7.rs", copy).is_empty());
    assert!(problems("norn/src/migrate7/fill.rs", copy).is_empty());
    assert_eq!(problems("norn/src/migrated.rs", copy).len(), 1);
    assert_eq!(problems("stjorn/src/migrate7.rs", copy).len(), 1);
}
