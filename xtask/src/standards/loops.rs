//! The control-loops rules (docs/develop/standards/control-loops.md "Enforced by"): each loop that has a
//! `[[control_loop]]` row in standards.toml, each `[[signal]]` row, and two rules over the whole tree.
//!
//! - `loop-row`: a type that implements `styri::Loop` in a file that no row's `step` names; a row whose `step`, `owner`,
//!   `executor` or `tests` does not exist; a row with no property test (`proptest`) or no simulation among its tests.
//! - `loop-step-pure`: in the row's `step` file (its code, not its tests): a clock, a file, a socket, a process, a store,
//!   a blocking token, `async` or `.await`, or a `static`.
//! - `loop-fixed-const`: in the row's `step` and `owner` files: a `const` of type `Duration`, `u32`, `u64`, `usize`,
//!   `f32` or `f64` with no `// fixed: protocol|unit|invariant — why` comment on its line or the lines above it. Its
//!   value goes to a `skipan` default.
//! - `loop-one-executor`: in the row's `owner` file, a call that changes the world (`draugr::run*`, a kill, a removal)
//!   outside the row's `executor`.
//! - `loop-reason`: the `step` of a `Loop` impl gives `Stepped<Self>` (styri's type: a `Decision` takes its reason).
//! - `one-backoff`: outside `styri`, an item whose name holds `backoff` (any case), or a `checked_mul(1 <<` doubling.
//! - `one-signal-reader`: a string literal of a `[[signal]]` row's `source` outside the row's `readers`; and a
//!   `[[control_loop]]` row's `step` or `owner` file that names one of the signal's `views` (a view never feeds a loop).
//!
//! No allowlist. A row's `loop_later` lists the rules whose findings in its files wait for its lane's batch; the table's
//! `[control_loops] backoff_later` and a signal's `later` list the files whose findings wait. Their findings are counted,
//! not enforced, and an entry with no finding is itself a finding (on a full run), so the lists only shrink. Test code
//! (`#[cfg(test)]`, `#[test]`, a `tests/` folder) is never scanned.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Deserialize;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::Finding;

/// The standard's id (its page is docs/develop/standards/control-loops.md).
pub const ID: &str = "control-loops";

/// `[[control_loop]]`: one loop of the standard.
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct ControlLoop {
    pub name: String,
    /// `file::function`: the pure step.
    pub step: String,
    /// The loop's state type (its `[[state_type]]` row, when it has one).
    #[serde(default)]
    pub state: Option<String>,
    /// The file of the loop's one owner.
    pub owner: String,
    /// `file::function`: the one executor of its decisions.
    pub executor: String,
    /// The `skipan` family of its knobs.
    #[serde(default)]
    pub settings: Option<String>,
    /// Where its reasons show (`jobs why`).
    #[serde(default)]
    pub view: Option<String>,
    /// Its test files: one with a property test, one with a simulation.
    pub tests: Vec<String>,
    /// The rules whose findings in this row's files wait for its lane's batch (counted, not enforced).
    #[serde(default)]
    pub loop_later: Vec<String>,
}

/// `[[signal]]`: one machine signal and its one reader.
#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Signal {
    pub name: String,
    /// The text that names the signal's source (a path, a file name, a program).
    pub source: Vec<String>,
    /// The only files that may name it.
    pub readers: Vec<String>,
    /// The modules that show it and decide nothing (`telemetry`): no loop's step or owner names them.
    #[serde(default)]
    pub views: Vec<String>,
    /// The files that still name it outside its readers (counted, not enforced; each one's lane moves it).
    #[serde(default)]
    pub later: Vec<String>,
}

/// `[control_loops]`: the tree-wide entries.
#[derive(Debug, Default, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct LoopsTable {
    /// The files whose `one-backoff` findings wait for their lane's batch.
    #[serde(default)]
    pub backoff_later: Vec<String>,
}

/// What the rules gave: the findings (enforced) and the counts of the findings that a later entry lists.
#[derive(Default)]
pub struct Outcome {
    pub findings: Vec<Finding>,
    /// (rule, file or row) → how many findings its later entry holds.
    pub counted: BTreeMap<(String, String), usize>,
}

/// The rules over ROWS, SIGNALS and T, on FILES (each a path relative to the repository and its text: every scanned
/// Rust file of a full run, or the changed ones and the rows' files). FULL: every file was read, so a later entry with
/// no finding is stale.
pub fn check(
    rows: &[ControlLoop],
    signals: &[Signal],
    t: &LoopsTable,
    files: &BTreeMap<String, String>,
    full: bool,
) -> Outcome {
    let mut out = Outcome::default();
    let parsed: BTreeMap<&str, (&str, syn::File)> = files
        .iter()
        .filter(|(p, _)| !in_tests_dir(p))
        .filter_map(|(p, text)| Some((p.as_str(), (text.as_str(), syn::parse_file(text).ok()?))))
        .collect();
    let finding = |file: &str, line: usize, rule: &str, message: String| Finding {
        file: PathBuf::from(file),
        line,
        id: ID.into(),
        rule: rule.into(),
        message,
        krate: None,
    };
    // the rows' rules: a rule in the row's `loop_later` is counted, a listed rule with no finding is stale
    for row in rows {
        let mut got: Vec<Finding> = Vec::new();
        row_rules(row, files, &parsed, &mut |file, line, rule, m| {
            got.push(finding(
                file,
                line,
                rule,
                format!("loop `{}`: {m}", row.name),
            ))
        });
        // a step or owner that names a view of a signal: a view never feeds a loop
        for s in signals {
            for v in &s.views {
                let stem = file_stem(v);
                for f in [split_fn(&row.step).0, row.owner.as_str()] {
                    if let Some((text, _)) = parsed.get(f)
                        && let Some(line) = code_line_with(text, &format!("{stem}::"))
                    {
                        got.push(finding(
                            f,
                            line,
                            "one-signal-reader",
                            format!(
                                "loop `{}` reads `{stem}`, a view of the signal `{}`: a decision reads the signal's one reader, never a view",
                                row.name, s.name
                            ),
                        ));
                    }
                }
            }
        }
        for f in got {
            if row.loop_later.contains(&f.rule) {
                *out.counted
                    .entry((f.rule.clone(), row.name.clone()))
                    .or_default() += 1;
            } else {
                out.findings.push(f);
            }
        }
        if full {
            for r in &row.loop_later {
                if !out.counted.contains_key(&(r.clone(), row.name.clone())) {
                    out.findings.push(finding(
                        "standards.toml",
                        1,
                        "loop-row",
                        format!("loop `{}` lists `{r}` in `loop_later`, but has no `{r}` finding: drop the entry", row.name),
                    ));
                }
            }
        }
    }
    // a Loop impl in a file that no row's step names
    for (path, (_, file)) in &parsed {
        for (line, ty) in loop_impls(file) {
            if !rows.iter().any(|r| split_fn(&r.step).0 == *path) {
                out.findings.push(finding(
                    path,
                    line,
                    "loop-row",
                    format!("`{ty}` implements `styri::Loop` and no `[[control_loop]]` row names its file as `step`"),
                ));
            }
        }
    }
    // the tree-wide rules: their later entries are files
    let mut tree: Vec<(String, Finding)> = Vec::new();
    for (path, (_, file)) in &parsed {
        if !path.starts_with("crates/std/styri/") {
            for (line, what) in own_waits(file) {
                tree.push((
                    "one-backoff".into(),
                    finding(path, line, "one-backoff", format!("{what}: the one backoff is `styri::Backoff` (each use keeps its old numbers as its defaults)")),
                ));
            }
        }
        for s in signals {
            if s.readers.iter().any(|r| r == path) {
                continue;
            }
            for (line, lit) in literals(file) {
                if let Some(src) = s.source.iter().find(|src| lit.contains(src.as_str())) {
                    tree.push((
                        format!("one-signal-reader:{}", s.name),
                        finding(path, line, "one-signal-reader", format!("`{src}` names the signal `{}`, which only {} read: take it from the reader", s.name, s.readers.join(", "))),
                    ));
                }
            }
        }
    }
    let later_of = |key: &str| -> Vec<String> {
        match key.strip_prefix("one-signal-reader:") {
            Some(name) => signals
                .iter()
                .find(|s| s.name == name)
                .map(|s| s.later.clone())
                .unwrap_or_default(),
            None => t.backoff_later.clone(),
        }
    };
    for (key, f) in tree {
        let file = f.file.to_string_lossy().into_owned();
        if later_of(&key).contains(&file) {
            *out.counted.entry((f.rule.clone(), file)).or_default() += 1;
        } else {
            out.findings.push(f);
        }
    }
    if full {
        let mut stale = |rule: &str, list: &[String], what: &str| {
            for file in list {
                if !out.counted.contains_key(&(rule.to_string(), file.clone())) {
                    out.findings.push(finding(
                        "standards.toml",
                        1,
                        rule,
                        format!(
                            "{what} lists `{file}`, which has no `{rule}` finding: drop the entry"
                        ),
                    ));
                }
            }
        };
        stale(
            "one-backoff",
            &t.backoff_later,
            "[control_loops] backoff_later",
        );
        for s in signals {
            stale(
                "one-signal-reader",
                &s.later,
                &format!("[[signal]] `{}` later", s.name),
            );
        }
    }
    out
}

/// The row's own rules: `loop-row`, `loop-step-pure`, `loop-fixed-const`, `loop-one-executor`, `loop-reason`.
fn row_rules(
    row: &ControlLoop,
    files: &BTreeMap<String, String>,
    parsed: &BTreeMap<&str, (&str, syn::File)>,
    put: &mut dyn FnMut(&str, usize, &str, String),
) {
    let (step_file, step_fn) = split_fn(&row.step);
    let (exec_file, exec_fn) = split_fn(&row.executor);
    for (file, func, what) in [
        (step_file, step_fn, "step"),
        (exec_file, exec_fn, "executor"),
    ] {
        match parsed.get(file) {
            None => put(
                file,
                1,
                "loop-row",
                format!("its {what} file `{file}` does not exist"),
            ),
            Some((_, f)) if !func.is_empty() && !has_fn(f, func) => put(
                file,
                1,
                "loop-row",
                format!("its {what} `{func}` is no function of `{file}`"),
            ),
            Some(_) => {}
        }
    }
    if !parsed.contains_key(row.owner.as_str()) {
        put(
            &row.owner,
            1,
            "loop-row",
            format!("its owner file `{}` does not exist", row.owner),
        );
    }
    let tests: Vec<(&str, &str)> = row
        .tests
        .iter()
        .filter_map(|t| files.get(t).map(|text| (t.as_str(), text.as_str())))
        .collect();
    for t in &row.tests {
        if !files.contains_key(t) {
            put(
                t,
                1,
                "loop-row",
                format!("its test file `{t}` does not exist"),
            );
        }
    }
    if !tests.iter().any(|(_, t)| t.contains("proptest")) {
        put(
            "standards.toml",
            1,
            "loop-row",
            "none of its tests is a property test (`proptest`)".into(),
        );
    }
    if !tests
        .iter()
        .any(|(p, t)| p.contains("sim") || t.contains("simulat") || t.contains("sim::"))
    {
        put(
            "standards.toml",
            1,
            "loop-row",
            "none of its tests is a simulation".into(),
        );
    }
    if let Some(state) = &row.state
        && let Some((_, f)) = parsed.get(step_file)
    {
        let name = state.rsplit("::").next().unwrap_or(state);
        if !has_type(f, name) {
            put(
                step_file,
                1,
                "loop-row",
                format!("its state `{state}` is no type of its step's file"),
            );
        }
    }
    let view = row.view.as_deref().unwrap_or("the log");
    if let Some((text, f)) = parsed.get(step_file) {
        for (line, what) in impure(f, text) {
            put(
                step_file,
                line,
                "loop-step-pure",
                format!(
                    "`{what}` in the step's file: a step reads no clock, file, socket, process or store, and is not `async`"
                ),
            );
        }
        for (line, ty) in loop_impls(f) {
            if !step_gives_stepped(f, &ty) {
                put(
                    step_file,
                    line,
                    "loop-reason",
                    format!(
                        "`{ty}`'s `step` does not give `Stepped<Self>`: every decision carries its reason, for {view}"
                    ),
                );
            }
        }
    }
    let family = row.settings.as_deref().unwrap_or("the loop's");
    for file in [step_file, row.owner.as_str()] {
        if let Some((text, f)) = parsed.get(file) {
            for (line, name) in unfixed_consts(f, text) {
                put(
                    file,
                    line,
                    "loop-fixed-const",
                    format!(
                        "`{name}` is a limit in a loop's file: make it a setting ({family} settings), or say `// fixed: protocol|unit|invariant — why`"
                    ),
                );
            }
        }
    }
    if let Some((_, f)) = parsed.get(row.owner.as_str()) {
        let allowed = if exec_file == row.owner { exec_fn } else { "" };
        for (line, call) in world_calls(f, allowed) {
            put(
                &row.owner,
                line,
                "loop-one-executor",
                format!(
                    "`{call}` changes the world outside the loop's executor `{}`",
                    row.executor
                ),
            );
        }
    }
}

/// `file::function` → (file, function); a path with no `::` is a file with no function.
fn split_fn(s: &str) -> (&str, &str) {
    s.rsplit_once("::").unwrap_or((s, ""))
}

fn file_stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".rs").unwrap_or(name)
}

fn in_tests_dir(path: &str) -> bool {
    path.split('/').any(|c| c == "tests")
}

fn is_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || (a.path().is_ident("cfg")
                && a.meta.require_list().is_ok_and(|l| {
                    l.tokens
                        .to_string()
                        .split_whitespace()
                        .collect::<String>()
                        .contains("test")
                }))
    })
}

fn line_of(node: &impl Spanned) -> usize {
    node.span().start().line
}

/// The non-test items of FILE: (first line, last line).
fn code_ranges(file: &syn::File) -> Vec<(usize, usize)> {
    file.items
        .iter()
        .filter(|i| !item_is_test(i))
        .map(|i| (i.span().start().line, i.span().end().line))
        .collect()
}

fn item_is_test(i: &syn::Item) -> bool {
    match i {
        syn::Item::Fn(x) => is_test(&x.attrs),
        syn::Item::Mod(x) => is_test(&x.attrs),
        syn::Item::Impl(x) => is_test(&x.attrs),
        syn::Item::Use(x) => is_test(&x.attrs),
        syn::Item::Const(x) => is_test(&x.attrs),
        syn::Item::Static(x) => is_test(&x.attrs),
        _ => false,
    }
}

/// The text of a line with its `//` comment cut.
fn code_of(line: &str) -> &str {
    line.split_once("//").map_or(line, |(c, _)| c)
}

/// The first line of TEXT's code (not its tests, not its comments) that holds NEEDLE.
fn code_line_with(text: &str, needle: &str) -> Option<usize> {
    let file = syn::parse_file(text).ok()?;
    let ranges = code_ranges(&file);
    text.lines().enumerate().find_map(|(i, l)| {
        let n = i + 1;
        (ranges.iter().any(|(a, b)| (*a..=*b).contains(&n)) && code_of(l).contains(needle))
            .then_some(n)
    })
}

const IMPURE: [&str; 12] = [
    "stund::now",
    "Instant::now",
    "SystemTime",
    "std::fs",
    "std::net",
    "eitri::",
    "draugr::",
    "rustix::",
    "rusqlite",
    "saman::Blocking",
    "async fn",
    ".await",
];

/// What makes FILE's code impure: (line, the text).
fn impure(file: &syn::File, text: &str) -> Vec<(usize, String)> {
    let ranges = code_ranges(file);
    let mut out = Vec::new();
    for (i, l) in text.lines().enumerate() {
        let n = i + 1;
        if !ranges.iter().any(|(a, b)| (*a..=*b).contains(&n)) {
            continue;
        }
        if let Some(w) = IMPURE.iter().find(|w| code_of(l).contains(**w)) {
            out.push((n, (*w).to_string()));
        }
    }
    for item in &file.items {
        if let syn::Item::Static(s) = item
            && !is_test(&s.attrs)
        {
            out.push((line_of(s), format!("static {}", s.ident)));
        }
    }
    out
}

/// Whether FILE defines a struct, an enum or a type alias named NAME at its top.
fn has_type(file: &syn::File, name: &str) -> bool {
    file.items.iter().any(|i| match i {
        syn::Item::Struct(s) => s.ident == name,
        syn::Item::Enum(e) => e.ident == name,
        syn::Item::Type(t) => t.ident == name,
        _ => false,
    })
}

fn has_fn(file: &syn::File, name: &str) -> bool {
    file.items.iter().any(|i| match i {
        syn::Item::Fn(f) => f.sig.ident == name,
        syn::Item::Impl(im) => im
            .items
            .iter()
            .any(|x| matches!(x, syn::ImplItem::Fn(f) if f.sig.ident == name)),
        _ => false,
    })
}

/// The `impl … Loop for T` items of FILE: (line, T).
fn loop_impls(file: &syn::File) -> Vec<(usize, String)> {
    file.items
        .iter()
        .filter_map(|i| match i {
            syn::Item::Impl(im) if !is_test(&im.attrs) => {
                let (_, path, _) = im.trait_.as_ref()?;
                let last = path.segments.last()?;
                (last.ident == "Loop").then(|| (line_of(im), type_name(&im.self_ty)))
            }
            _ => None,
        })
        .collect()
}

fn type_name(t: &syn::Type) -> String {
    match t {
        syn::Type::Path(p) => p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_default(),
        _ => "?".into(),
    }
}

/// Whether TY's `Loop::step` in FILE gives `Stepped<Self>` (or a pair whose second part is a `Vec` of `Decision`).
fn step_gives_stepped(file: &syn::File, ty: &str) -> bool {
    file.items.iter().any(|i| match i {
        syn::Item::Impl(im) if im.trait_.is_some() && type_name(&im.self_ty) == ty => {
            im.items.iter().any(|x| match x {
                syn::ImplItem::Fn(f) if f.sig.ident == "step" => match &f.sig.output {
                    syn::ReturnType::Type(_, t) => {
                        let s = type_text(t);
                        s.contains("Stepped") || s.contains("Decision")
                    }
                    syn::ReturnType::Default => false,
                },
                _ => false,
            })
        }
        _ => false,
    })
}

/// The idents of a type, joined: enough to see `Stepped` or `Decision` in it.
fn type_text(t: &syn::Type) -> String {
    struct Idents(String);
    impl<'a> Visit<'a> for Idents {
        fn visit_ident(&mut self, i: &'a proc_macro2::Ident) {
            self.0.push_str(&i.to_string());
            self.0.push(' ');
        }
    }
    let mut v = Idents(String::new());
    v.visit_type(t);
    v.0
}

const LIMIT_TYPES: [&str; 6] = ["Duration", "u32", "u64", "usize", "f32", "f64"];

/// FILE's limits with no `// fixed:` reason: (line, name).
fn unfixed_consts(file: &syn::File, text: &str) -> Vec<(usize, String)> {
    struct Consts(Vec<(usize, String, String)>);
    impl<'a> Visit<'a> for Consts {
        fn visit_item_mod(&mut self, m: &'a syn::ItemMod) {
            if !is_test(&m.attrs) {
                visit::visit_item_mod(self, m);
            }
        }
        fn visit_item_fn(&mut self, f: &'a syn::ItemFn) {
            if !is_test(&f.attrs) {
                visit::visit_item_fn(self, f);
            }
        }
        fn visit_item_const(&mut self, c: &'a syn::ItemConst) {
            self.0
                .push((line_of(&c.ident), c.ident.to_string(), type_name(&c.ty)));
        }
        fn visit_impl_item_const(&mut self, c: &'a syn::ImplItemConst) {
            self.0
                .push((line_of(&c.ident), c.ident.to_string(), type_name(&c.ty)));
        }
    }
    let mut v = Consts(Vec::new());
    v.visit_file(file);
    let lines: Vec<&str> = text.lines().collect();
    v.0.into_iter()
        .filter(|(_, _, ty)| LIMIT_TYPES.contains(&ty.as_str()))
        .filter(|(line, _, _)| !fixed_reason(&lines, *line))
        .map(|(line, name, _)| (line, name))
        .collect()
}

/// Whether the const at LINE (1-based) has `// fixed:` on its line or in the comment lines just above it.
fn fixed_reason(lines: &[&str], line: usize) -> bool {
    let at = |n: usize| lines.get(n.wrapping_sub(1)).copied().unwrap_or("");
    if at(line).contains("// fixed:") {
        return true;
    }
    let mut n = line.saturating_sub(1);
    while n > 0 {
        let l = at(n).trim_start();
        if l.starts_with("#[") {
            n -= 1;
            continue;
        }
        if !l.starts_with("//") {
            return false;
        }
        if l.contains("fixed:") {
            return true;
        }
        n -= 1;
    }
    false
}

const WORLD: [&str; 6] = [
    "kill",
    "killpg",
    "remove_file",
    "remove_dir",
    "remove_dir_all",
    "remove_tree_slice",
];

/// FILE's calls that change the world outside the function ALLOWED (none: outside every function): (line, path).
fn world_calls(file: &syn::File, allowed: &str) -> Vec<(usize, String)> {
    struct Calls<'s> {
        allowed: &'s str,
        inside: bool,
        out: Vec<(usize, String)>,
    }
    impl Calls<'_> {
        fn enter(&mut self, name: &syn::Ident, attrs: &[syn::Attribute]) -> Option<bool> {
            if is_test(attrs) {
                return None;
            }
            let was = self.inside;
            self.inside = !self.allowed.is_empty() && name == self.allowed;
            Some(was)
        }
    }
    impl<'a> Visit<'a> for Calls<'_> {
        fn visit_item_mod(&mut self, m: &'a syn::ItemMod) {
            if !is_test(&m.attrs) {
                visit::visit_item_mod(self, m);
            }
        }
        fn visit_item_fn(&mut self, f: &'a syn::ItemFn) {
            if let Some(was) = self.enter(&f.sig.ident, &f.attrs) {
                visit::visit_item_fn(self, f);
                self.inside = was;
            }
        }
        fn visit_impl_item_fn(&mut self, f: &'a syn::ImplItemFn) {
            if let Some(was) = self.enter(&f.sig.ident, &f.attrs) {
                visit::visit_impl_item_fn(self, f);
                self.inside = was;
            }
        }
        fn visit_expr_call(&mut self, c: &'a syn::ExprCall) {
            if let syn::Expr::Path(p) = &*c.func {
                let segs: Vec<String> = p
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect();
                let last = segs.last().map(String::as_str).unwrap_or("");
                let world = (segs.first().is_some_and(|f| f == "draugr")
                    && last.starts_with("run"))
                    || WORLD.contains(&last);
                if world && !self.inside {
                    self.out.push((line_of(c), segs.join("::")));
                }
            }
            visit::visit_expr_call(self, c);
        }
        fn visit_expr_method_call(&mut self, m: &'a syn::ExprMethodCall) {
            if WORLD.contains(&m.method.to_string().as_str()) && !self.inside {
                self.out.push((line_of(m), format!(".{}", m.method)));
            }
            visit::visit_expr_method_call(self, m);
        }
    }
    let mut v = Calls {
        allowed,
        inside: false,
        out: Vec::new(),
    };
    v.visit_file(file);
    v.out
}

/// FILE's waits that grow on their own: an item whose name holds the word, or a `checked_mul(1 << n)` doubling:
/// (line, what).
fn own_waits(file: &syn::File) -> Vec<(usize, String)> {
    struct Names(Vec<(usize, String)>);
    impl<'a> Visit<'a> for Names {
        fn visit_item_mod(&mut self, m: &'a syn::ItemMod) {
            if !is_test(&m.attrs) {
                visit::visit_item_mod(self, m);
            }
        }
        fn visit_item_fn(&mut self, f: &'a syn::ItemFn) {
            if is_test(&f.attrs) {
                return;
            }
            self.name(line_of(&f.sig.ident), &f.sig.ident);
            visit::visit_item_fn(self, f);
        }
        fn visit_impl_item_fn(&mut self, f: &'a syn::ImplItemFn) {
            if is_test(&f.attrs) {
                return;
            }
            self.name(line_of(&f.sig.ident), &f.sig.ident);
            visit::visit_impl_item_fn(self, f);
        }
        fn visit_item_const(&mut self, c: &'a syn::ItemConst) {
            self.name(line_of(&c.ident), &c.ident);
        }
        fn visit_impl_item_const(&mut self, c: &'a syn::ImplItemConst) {
            self.name(line_of(&c.ident), &c.ident);
        }
        fn visit_item_struct(&mut self, s: &'a syn::ItemStruct) {
            self.name(line_of(&s.ident), &s.ident);
        }
        fn visit_item_enum(&mut self, e: &'a syn::ItemEnum) {
            self.name(line_of(&e.ident), &e.ident);
        }
        fn visit_item_type(&mut self, t: &'a syn::ItemType) {
            self.name(line_of(&t.ident), &t.ident);
        }
        fn visit_item_static(&mut self, s: &'a syn::ItemStatic) {
            self.name(line_of(&s.ident), &s.ident);
        }
        fn visit_expr_method_call(&mut self, m: &'a syn::ExprMethodCall) {
            let doubles = |e: &syn::Expr| {
                matches!(e, syn::Expr::Binary(b) if matches!(b.op, syn::BinOp::Shl(_))
                    && matches!(&*b.left, syn::Expr::Lit(l) if matches!(&l.lit, syn::Lit::Int(i) if i.base10_digits() == "1")))
            };
            if m.method == "checked_mul" && m.args.first().is_some_and(doubles) {
                self.0
                    .push((line_of(m), "a doubling (`checked_mul(1 << n)`)".into()));
            }
            visit::visit_expr_method_call(self, m);
        }
    }
    impl Names {
        fn name(&mut self, line: usize, i: &syn::Ident) {
            if i.to_string().to_ascii_lowercase().contains("backoff") {
                self.0.push((line, format!("`{i}`")));
            }
        }
    }
    let mut v = Names(Vec::new());
    v.visit_file(file);
    v.0.sort();
    v.0
}

/// FILE's string literals outside its tests: (line, value).
fn literals(file: &syn::File) -> Vec<(usize, String)> {
    struct Lits(Vec<(usize, String)>);
    impl<'a> Visit<'a> for Lits {
        fn visit_item_mod(&mut self, m: &'a syn::ItemMod) {
            if !is_test(&m.attrs) {
                visit::visit_item_mod(self, m);
            }
        }
        fn visit_item_fn(&mut self, f: &'a syn::ItemFn) {
            if !is_test(&f.attrs) {
                visit::visit_item_fn(self, f);
            }
        }
        fn visit_impl_item_fn(&mut self, f: &'a syn::ImplItemFn) {
            if !is_test(&f.attrs) {
                visit::visit_impl_item_fn(self, f);
            }
        }
        // a doc comment is an attribute: it describes the signal, it reads nothing
        fn visit_attribute(&mut self, _: &'a syn::Attribute) {}
        fn visit_lit_str(&mut self, s: &'a syn::LitStr) {
            self.0.push((line_of(s), s.value()));
        }
        fn visit_macro(&mut self, m: &'a syn::Macro) {
            // a format string: the literals inside a macro's tokens
            for t in m.tokens.clone() {
                if let proc_macro2::TokenTree::Literal(l) = t
                    && let Ok(s) = syn::parse_str::<syn::LitStr>(&l.to_string())
                {
                    self.0.push((l.span().start().line, s.value()));
                }
            }
        }
    }
    let mut v = Lits(Vec::new());
    v.visit_file(file);
    v.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(list: &[(&str, &str)]) -> BTreeMap<String, String> {
        list.iter()
            .map(|(p, t)| (p.to_string(), t.to_string()))
            .collect()
    }

    fn row(step: &str, owner: &str, executor: &str, tests: &[&str]) -> ControlLoop {
        ControlLoop {
            name: "l".into(),
            step: step.into(),
            state: None,
            owner: owner.into(),
            executor: executor.into(),
            settings: None,
            view: None,
            tests: tests.iter().map(|s| s.to_string()).collect(),
            loop_later: vec![],
        }
    }

    const PROPS: &str = "proptest! { #[test] fn p(x in 0u8..1) {} }";
    const SIM: &str = "#[test] fn a_simulation_runs() { sim::run(); }";
    const STEP: &str = "pub fn step(s: &u8) -> u8 { *s }\n";
    const OWNER: &str = "pub fn acted() { draugr::run(); }\nfn look() {}\n";

    fn good() -> (ControlLoop, Vec<(&'static str, &'static str)>) {
        (
            row(
                "crates/a/src/step.rs::step",
                "crates/a/src/owner.rs",
                "crates/a/src/owner.rs::acted",
                &["crates/a/tests/props.rs", "crates/a/src/sim.rs"],
            ),
            vec![
                ("crates/a/src/step.rs", STEP),
                ("crates/a/src/owner.rs", OWNER),
                ("crates/a/tests/props.rs", PROPS),
                ("crates/a/src/sim.rs", SIM),
            ],
        )
    }

    fn rules(o: &Outcome) -> Vec<String> {
        o.findings.iter().map(|f| f.rule.clone()).collect()
    }

    // [D] pure: a whole row passes; a missing step, a test set with no property test or no simulation, and a Loop
    // impl in a file no row names each fail `loop-row`
    #[test]
    fn a_row_must_name_what_exists_and_a_loop_must_have_a_row() {
        let (r, f) = good();
        assert!(
            check(
                std::slice::from_ref(&r),
                &[],
                &LoopsTable::default(),
                &files(&f),
                true
            )
            .findings
            .is_empty()
        );
        let mut gone = r.clone();
        gone.step = "crates/a/src/step.rs::nope".into();
        assert_eq!(
            rules(&check(
                &[gone],
                &[],
                &LoopsTable::default(),
                &files(&f),
                true
            )),
            ["loop-row"]
        );
        let mut no_props = r.clone();
        no_props.tests = vec!["crates/a/src/sim.rs".into()];
        assert_eq!(
            rules(&check(
                &[no_props],
                &[],
                &LoopsTable::default(),
                &files(&f),
                true
            )),
            ["loop-row"]
        );
        let mut more = f.clone();
        more.push(("crates/b/src/x.rs", "impl styri::Loop for X { }"));
        let o = check(&[r], &[], &LoopsTable::default(), &files(&more), true);
        assert_eq!(rules(&o), ["loop-row"]);
        assert_eq!(o.findings[0].file, PathBuf::from("crates/b/src/x.rs"));
    }

    // [D] pure: the step file's code may not read a clock or a file; its tests may
    #[test]
    fn a_step_reads_no_clock_and_no_file() {
        let (r, mut f) = good();
        f[0].1 = "pub fn step() -> u64 { stund::now().as_millis() as u64 }\n#[cfg(test)]\nmod tests { fn t() { let _ = std::fs::read(\"x\"); } }\n";
        let o = check(&[r], &[], &LoopsTable::default(), &files(&f), true);
        assert_eq!(rules(&o), ["loop-step-pure"]);
        assert_eq!(o.findings[0].line, 1);
    }

    // [D] pure: a limit in a loop's files is a setting, or a constant with its typed reason
    #[test]
    fn a_limit_in_a_loop_file_is_a_setting_or_says_why_it_is_fixed() {
        let (r, mut f) = good();
        f[1].1 = "use std::time::Duration;\nconst WAIT: Duration = Duration::from_secs(2);\n// fixed: unit — ms in a second\nconst MS: u64 = 1000;\nconst NAME: &str = \"x\";\npub fn acted() {}\n";
        let o = check(&[r], &[], &LoopsTable::default(), &files(&f), true);
        assert_eq!(rules(&o), ["loop-fixed-const"]);
        assert_eq!(o.findings[0].line, 2);
    }

    // [D] pure: the owner changes the world only in its executor
    #[test]
    fn the_owner_changes_the_world_only_in_its_executor() {
        let (r, mut f) = good();
        f[1].1 =
            "pub fn acted() { draugr::run(); }\nfn look() { eitri::fs::remove_file(\"x\"); }\n";
        let o = check(&[r], &[], &LoopsTable::default(), &files(&f), true);
        assert_eq!(rules(&o), ["loop-one-executor"]);
        assert_eq!(o.findings[0].line, 2);
    }

    // [D] pure: a backoff of its own outside styri fails; a listed file is counted; a stale entry fails on a full run
    #[test]
    fn a_backoff_lives_only_in_styri() {
        let f = files(&[
            ("crates/std/styri/src/lib.rs", "pub struct Backoff;"),
            (
                "crates/hub/x/src/a.rs",
                "const BACKOFF_MS: u64 = 5;\nfn redial_backoff() {}\n",
            ),
            (
                "crates/hub/y/src/b.rs",
                "fn grow(d: u64) -> u64 { d.checked_mul(1 << 2).unwrap_or(d) }\n",
            ),
        ]);
        let o = check(&[], &[], &LoopsTable::default(), &f, true);
        assert_eq!(rules(&o), ["one-backoff", "one-backoff", "one-backoff"]);
        let t = LoopsTable {
            backoff_later: vec![
                "crates/hub/x/src/a.rs".into(),
                "crates/hub/z/src/gone.rs".into(),
            ],
        };
        let o = check(&[], &[], &t, &f, true);
        assert_eq!(
            o.counted
                .get(&("one-backoff".into(), "crates/hub/x/src/a.rs".into())),
            Some(&2)
        );
        let files_of: Vec<_> = o.findings.iter().map(|f| f.file.clone()).collect();
        assert_eq!(
            files_of,
            [
                PathBuf::from("crates/hub/y/src/b.rs"),
                PathBuf::from("standards.toml")
            ],
            "y is enforced; the stale entry for gone.rs is a finding"
        );
        assert!(
            check(&[], &[], &t, &f, false)
                .findings
                .iter()
                .all(|f| f.file != std::path::Path::new("standards.toml")),
            "a partial run proves no zero"
        );
    }

    // [D] pure: a signal's source is named only by its readers (tests aside); a loop's owner may not use a view
    #[test]
    fn a_signal_has_one_reader_and_a_view_feeds_no_loop() {
        let sig = Signal {
            name: "psi".into(),
            source: vec!["/proc/pressure/".into(), "memory.pressure".into()],
            readers: vec!["crates/a/src/psi.rs".into()],
            views: vec!["crates/a/src/telemetry.rs".into()],
            later: vec![],
        };
        let (r, mut f) = good();
        f.push((
            "crates/a/src/psi.rs",
            "const F: &str = \"memory.pressure\";",
        ));
        f.push(("crates/a/src/other.rs", "fn r() { read(\"/proc/pressure/io\"); }\n#[cfg(test)]\nmod t { const X: &str = \"memory.pressure\"; }\n"));
        let o = check(
            std::slice::from_ref(&r),
            std::slice::from_ref(&sig),
            &LoopsTable::default(),
            &files(&f),
            true,
        );
        assert_eq!(rules(&o), ["one-signal-reader"]);
        assert_eq!(o.findings[0].file, PathBuf::from("crates/a/src/other.rs"));
        let mut g = good().1;
        g[1].1 = "pub fn acted() { draugr::run(); }\nfn look() { telemetry::sample(); }\n";
        let o = check(&[r], &[sig], &LoopsTable::default(), &files(&g), true);
        assert_eq!(rules(&o), ["one-signal-reader"], "the owner reads a view");
    }

    // [D] pure: a row's loop_later counts its rule's findings; a listed rule with none is a finding
    #[test]
    fn a_rows_later_list_counts_and_only_shrinks() {
        let (mut r, mut f) = good();
        f[1].1 = "const WAIT: u64 = 2;\npub fn acted() {}\n";
        r.loop_later = vec!["loop-fixed-const".into(), "loop-step-pure".into()];
        let o = check(&[r], &[], &LoopsTable::default(), &files(&f), true);
        assert_eq!(
            o.counted.get(&("loop-fixed-const".into(), "l".into())),
            Some(&1)
        );
        assert_eq!(
            rules(&o),
            ["loop-row"],
            "the loop-step-pure entry has no finding"
        );
    }
}
