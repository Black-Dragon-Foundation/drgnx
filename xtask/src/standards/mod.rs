//! `cargo xtask standards`: the standards table, the generated clippy configs, the scanner and the ownership check
//! (docs/develop/standards/README.md).
//!
//! - `standards [--root DIR]`: every check; one line per finding. It exits 1 when a finding is enforced: one in the
//!   table, or in a crate marked clean. Findings in crates not yet clean are listed, with a count per crate.
//! - `standards --write`: writes the generated clippy.toml files, then checks.
//! - `standards --changed FILE…` (the pre-commit hook): the files' findings only, and costing what the change costs:
//!   the table's checks run only when a changed file feeds them (`standards.toml`, a `Cargo.toml`, a `clippy.toml`, a
//!   `REPLACED.md`, `store-map.md`), and the scan reads only the crates that hold a changed `.rs` file. A change of any
//!   other file does no work. The rules that need the whole tree (a new `use` of a crate the layers refuse, a file of
//!   another crate that a change makes wrong) are the gate's: `cargo xtask standards` without `--changed` runs every
//!   check on every file.
//! - A full run (not `--changed`) also refuses every Lisp data file of the tree (`no-lisp-data`, `data.rs`).
//! - Every member and every separate workspace (the root's `exclude`) is scanned. A file has at most `MAX_LINES`
//!   lines (`file-size`); like the other rules it is enforced in a crate marked clean.
//! - `standards --commit-msg MSGFILE FILE…` (the commit-msg hook): a commit touching a crate not yet clean must be a
//!   migration (its subject starts with `migrate`).

mod allows;
mod data;
mod deps;
mod feature_off;
mod kept_fields;
mod locks;
mod loops;
mod one_caller;
mod plane;
mod platform_boundary;
mod ports;
mod project_writes;
mod records;
mod reopen;
mod scan;
mod schema;
mod settings;
mod state;
mod state_types;
mod stores;
mod summary;
mod table;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use table::{Member, Table};

/// The most lines a code file has (AGENTS.md, "State: one owner, one writer", "Size").
const MAX_LINES: usize = 3000;

/// The stack of a thread that parses Rust: the main thread's usual 8 MiB, not the 2 MiB of a new one, as the parser and
/// the visitors recurse into nested code.
const STACK: usize = 8 << 20;

/// The id of the standard whose scan rules are the state rules (`state.rs`).
const STATE_ID: &str = "state";

/// The id of the standard whose scan rules are the store rules (`one-writer`, `one-door`, `store-path`, `raw-graph-write`,
/// `no-sqlite-open`, `no-raw-connection`, `no-pragma`, scanned in `state.rs`; `no-sqlite-dep`, read from the manifests in
/// `deps.rs`): enforced on a crate marked `state`, as the state rules are, and its row's owner is the crate they skip.
const STORE_ID: &str = "store";

/// The scan rules enforced in every crate, whatever its marks: no crate has a finding of them left.
const EVERY_CRATE: &[&str] = &[
    "reopen-without-end",
    one_caller::RULE,
    project_writes::RULE,
    kept_fields::RULE,
];

/// The id of the standard whose scan rule is `no-system-place`: enforced on a crate marked `places`.
const PLACES_ID: &str = "places";

/// One finding: `file:line: [<id>/<rule>] <message> (docs/develop/standards/<id>.md)`.
pub struct Finding {
    pub file: PathBuf,
    pub line: usize,
    pub id: String,
    pub rule: String,
    pub message: String,
    /// The crate the file belongs to; None for the table's own findings (always enforced).
    pub krate: Option<String>,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let page = if self.id == "standards" {
            "README".to_string()
        } else {
            self.id.clone()
        };
        write!(
            f,
            "{}:{}: [{}/{}] {} (docs/develop/standards/{page}.md)",
            self.file.display(),
            self.line,
            self.id,
            self.rule,
            self.message
        )
    }
}

struct Args {
    root: PathBuf,
    write: bool,
    changed: Option<Vec<PathBuf>>,
    commit_msg: Option<PathBuf>,
}

fn parse(args: Vec<String>) -> Result<Args, String> {
    let mut a = Args {
        root: Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
        write: false,
        changed: None,
        commit_msg: None,
    };
    let mut it = args.into_iter();
    let mut files = Vec::new();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--root" => a.root = it.next().ok_or("--root needs a directory")?.into(),
            "--write" => a.write = true,
            "--changed" => a.changed = Some(Vec::new()),
            "--commit-msg" => {
                a.commit_msg = Some(it.next().ok_or("--commit-msg needs a file")?.into())
            }
            f if !f.starts_with("--") => files.push(PathBuf::from(f)),
            other => return Err(format!("standards: unknown option `{other}`")),
        }
    }
    if a.changed.is_some() || a.commit_msg.is_some() {
        a.changed = Some(files);
    } else if !files.is_empty() {
        return Err("standards: files are given only with --changed or --commit-msg".into());
    }
    Ok(a)
}

/// The rule `page-in-summary` alone, for the documentation book's workflow.
pub fn doc_summary(b: &saman::Blocking) -> villa::Result<ExitCode> {
    let a = parse(Vec::new()).map_err(villa::Error::invalid)?;
    let table = Table::load(b, &a.root)?;
    let findings = summary::check(b, &a.root);
    Ok(report(&table, findings, &BTreeMap::new(), false))
}

pub fn run(b: &saman::Blocking, args: Vec<String>) -> villa::Result<ExitCode> {
    let a = parse(args).map_err(villa::Error::invalid)?;
    let table = Table::load(b, &a.root)?;
    // `--changed` costs what the change costs: a change of no .rs file and no table input does no scan at all
    let scope = Scope::of(a.changed.as_deref(), a.commit_msg.is_some());
    // the table of contents of the docs: a full run, and a change of a file under `docs/`
    let pages = a
        .changed
        .as_deref()
        .is_none_or(|c| c.iter().any(|p| p.starts_with("docs")));
    if !scope.tables && !scope.rust {
        let mut findings = if pages && a.commit_msg.is_none() {
            summary::check(b, &a.root)
        } else {
            Vec::new()
        };
        findings.extend(settings::check(b, &a.root, a.changed.as_deref()));
        return Ok(report(&table, findings, &BTreeMap::new(), false));
    }
    let members = table::members(b, &a.root)?;
    let separate = table::separate(b, &a.root);
    let scanned: Vec<Member> = members.iter().chain(&separate).cloned().collect();
    if let Some(msg) = &a.commit_msg {
        return commit_msg(
            b,
            &a.root,
            &table,
            &scanned,
            msg,
            a.changed.as_deref().unwrap_or_default(),
        );
    }
    if a.write {
        for (path, text) in table::clippy_files(b, &a.root, &table, &scanned) {
            eitri::fs::write(b, &path, text)
                .map_err(|e| villa::Error::from(e).with_detail(path.display().to_string()))?;
        }
    }
    let mut findings = Vec::new();
    if pages {
        findings = summary::check(b, &a.root);
    }
    findings.extend(settings::check(b, &a.root, a.changed.as_deref()));
    if scope.tables {
        findings.extend(table::check(b, &a.root, &table, &members, &separate));
        findings.extend(table::check_separate(b, &a.root, &table, &separate));
        for (path, text) in table::clippy_files(b, &a.root, &table, &scanned) {
            let on_disk = eitri::fs::read_to_string(b, &path).unwrap_or_default();
            if on_disk != text {
                findings.push(Finding {
                    file: table::rel(&a.root, &path).into(),
                    line: 1,
                    id: "standards".into(),
                    rule: "clippy-config".into(),
                    message:
                        "missing or not what standards.toml gives: run `cargo xtask standards --write`"
                            .into(),
                    krate: None,
                });
            }
        }
        findings.extend(deps::check(b, &a.root, &table, &members));
        findings.extend(deps::sqlite_dep(b, &a.root, &table, &members));
        findings.extend(deps::test_support(b, &a.root, &members));
        findings.extend(locks::check(b, &a.root, &separate));
    }
    // a declared state type's shape and the control plane's files: when the table changes, or one of their files
    let named = |file: &str| {
        a.changed
            .as_deref()
            .is_some_and(|c| c.iter().any(|p| p == Path::new(file)))
    };
    let row_changed = table.state_type.iter().any(|r| named(&r.file))
        || table.control_plane.entries.iter().any(|e| named(e));
    if scope.tables || row_changed {
        let mut read = |f: &str| eitri::fs::read_to_string(b, a.root.join(f)).ok();
        findings.extend(state_types::check(&table.state_type, &mut read));
        findings.extend(plane::check(&table.control_plane, &mut read));
    }
    // the hub's connections: when the table changes, or a file that holds one
    let port_changed = a.changed.as_deref().is_some_and(|c| {
        c.iter()
            .any(|p| p.ends_with("host.rs") || p.ends_with("hosts.rs"))
    });
    if scope.tables || port_changed {
        let src = |name: &str| {
            let m = members.iter().find(|m| m.name == name)?;
            Some(table::rel(&a.root, &m.dir.join("src")))
        };
        let mut read = |f: &str| eitri::fs::read_to_string(b, a.root.join(f)).ok();
        findings.extend(ports::check(&table.ports, &src, &mut read));
    }
    // no Lisp data file in the tree: a walk of every file, so the gate's full run only
    if a.changed.is_none() {
        findings.extend(data::check(b, &a.root));
    }
    // the crates whose files are read: all of them, or those that hold a changed .rs file (the helper pre-pass needs
    // the whole crate, the scan only the changed files)
    let only = a
        .changed
        .as_deref()
        .map(|c| crates_of(&a.root, &scanned, c));
    let files = rust_files(b, &scanned, only.as_ref());
    // the loops rules read every file for themselves: a thread of their own, beside the passes below
    let table = Arc::new(table);
    let looped = {
        let (root, table, files) = (a.root.clone(), table.clone(), files.clone());
        let changed = a.changed.clone();
        saman::spawn_thread_with_stack("standards:loops", Some(STACK), move |b| {
            loops_check(b, &root, &table, &files, changed.as_deref())
        })?
    };
    let helpers = guard_helpers(&mut |f| eitri::fs::read_to_string(b, f).ok(), &files);
    let logging = log_crates(b, &a.root, &files);
    // the record types of the stores: a type that a listed one leads to can be in any file of the workspace
    if scope.tables
        || a.changed
            .as_deref()
            .is_none_or(|c| c.iter().any(|p| p.extension().is_some_and(|e| e == "rs")))
    {
        // every file, also with --changed: a store's record is in its owner's crate, which the change need not touch
        let every = match only {
            Some(_) => rust_files(b, &scanned, None),
            None => files.clone(),
        };
        let sources: Vec<records::Source> = every
            .iter()
            .map(|(f, k)| (table::rel(&a.root, f), k.clone()))
            .collect();
        let mut read = |f: &str| eitri::fs::read_to_string(b, a.root.join(f)).ok();
        findings.extend(records::check(&table.store, &sources, &mut read));
    }
    let mut wanted = Vec::new();
    for (file, krate) in files {
        let rel = table::rel(&a.root, &file);
        if let Some(changed) = &a.changed
            && !changed
                .iter()
                .any(|c| Path::new(&rel) == c || a.root.join(c) == file)
        {
            continue;
        }
        let guards = helpers.get(&krate).cloned().unwrap_or_default();
        let starts_log = logging.contains(&krate);
        wanted.push((file, krate, guards, starts_log));
    }
    let scanned = scan_files(b, &a.root, &table, wanted)?;
    let looped = joined(b, looped);
    findings.extend(looped.findings);
    findings.extend(scanned);
    Ok(report(
        &table,
        findings,
        &looped.counted,
        a.changed.is_none(),
    ))
}

/// The control-loops rules ([`loops`]) on the run's Rust files: on a full run every file, on a `--changed` run the
/// changed ones and every file a `[[control_loop]]` row names (its step, owner and tests: a row's rules need them all).
fn loops_check(
    b: &saman::Blocking,
    root: &Path,
    table: &Table,
    files: &[(PathBuf, String)],
    changed: Option<&[PathBuf]>,
) -> loops::Outcome {
    let row_files: BTreeSet<String> = table
        .control_loop
        .iter()
        .flat_map(|r| {
            let file = |s: &str| s.rsplit_once("::").map_or(s, |(f, _)| f).to_string();
            [file(&r.step), r.owner.clone(), file(&r.executor)]
                .into_iter()
                .chain(r.tests.iter().cloned())
        })
        .collect();
    let mut texts = BTreeMap::new();
    let wanted = files
        .iter()
        .map(|(f, _)| table::rel(root, f))
        .filter(|rel| changed.is_none_or(|c| c.iter().any(|p| Path::new(rel) == p)))
        .chain(row_files);
    for rel in wanted {
        if let Ok(text) = eitri::fs::read_to_string(b, root.join(&rel)) {
            texts.insert(rel, text);
        }
    }
    loops::check(
        &table.control_loop,
        &table.signal,
        &table.control_loops,
        &texts,
        changed.is_none(),
    )
}

/// FULL: the run read every file of every crate (a `--changed` run did not, so a count of zero proves nothing).
fn report(
    table: &Table,
    mut findings: Vec<Finding>,
    looped: &BTreeMap<(String, String), usize>,
    full: bool,
) -> ExitCode {
    findings.sort_by(|x, y| (&x.file, x.line).cmp(&(&y.file, y.line)));
    // the state rules (their standard's id is `state`, or `store` for the store rules) are enforced on a crate marked
    // `state` and not listed in its `state_later` for that rule, the others on a clean one; `EVERY_CRATE`'s in every crate
    let enforced = |f: &Finding| {
        f.krate.as_deref().is_none_or(|k| {
            if EVERY_CRATE.contains(&f.rule.as_str()) {
                true
            } else if f.id == STATE_ID || f.id == STORE_ID {
                table.is_state(k) && !table.is_state_later(k, &f.rule)
            } else if f.id == PLACES_ID {
                table.is_places(k)
            } else {
                table.is_clean(k)
            }
        })
    };
    let mut out = String::new();
    let mut later: BTreeMap<String, usize> = BTreeMap::new();
    let mut later_state: BTreeMap<String, usize> = BTreeMap::new();
    let mut later_places: BTreeMap<String, usize> = BTreeMap::new();
    // the findings of each (crate, rule) pair that a `state_later` entry lists
    let mut deferred: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut failed = 0;
    for f in &findings {
        out.push_str(&format!("{f}\n"));
        if enforced(f) {
            failed += 1;
        } else if let Some(k) = &f.krate {
            let is_state_rule = f.id == STATE_ID || f.id == STORE_ID;
            if is_state_rule && table.is_state(k) && table.is_state_later(k, &f.rule) {
                *deferred.entry((k.clone(), f.rule.clone())).or_default() += 1;
                continue;
            }
            let counts = if is_state_rule {
                &mut later_state
            } else if f.id == PLACES_ID {
                &mut later_places
            } else {
                &mut later
            };
            *counts.entry(k.clone()).or_default() += 1;
        }
    }
    for (k, n) in &later {
        out.push_str(&format!(
            "standards: {n} finding(s) in `{k}`, not clean yet (not enforced; its migration owns them)\n"
        ));
    }
    for (k, n) in &later_state {
        out.push_str(&format!(
            "standards: {n} state finding(s) in `{k}`, not marked `state` yet (not enforced; its plan's batch owns them)\n"
        ));
    }
    for (k, n) in &later_places {
        out.push_str(&format!(
            "standards: {n} place finding(s) in `{k}`, not marked `places` yet (not enforced; the places audit owns them)\n"
        ));
    }
    for ((k, rule), n) in &deferred {
        out.push_str(&format!(
            "standards: {n} `{rule}` finding(s) in `{k}`, listed in its `state_later` (not enforced; its plan's batch fixes them and drops the entry)\n"
        ));
    }
    for ((rule, at), n) in looped {
        out.push_str(&format!(
            "standards: {n} `{rule}` finding(s) in `{at}`, listed in a later entry of standards.toml (not enforced; its lane's batch fixes them and drops the entry) [{}]\n",
            loops::ID
        ));
    }
    // a `state_later` entry with no finding left is stale: the list only shrinks (a `--changed` run reads part of the
    // tree and cannot say a count is zero)
    if full {
        for (k, rule) in table.state_laters() {
            if !deferred.contains_key(&(k.clone(), rule.clone())) {
                out.push_str(&format!(
                    "standards.toml: [crates] `{k}` lists `{rule}` in `state_later`, but the crate has no `{rule}` finding: drop the entry [state] (docs/develop/standards/state.md)\n"
                ));
                failed += 1;
            }
        }
    }
    out.push_str(&format!("standards: {failed} enforced finding(s)\n"));
    annall::out_text(&out);
    if failed > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// Every .rs file of the members, with its crate: a file belongs to the deepest member directory holding it, and a
/// directory with its own Cargo.toml that is not a member (a fixture, a separate workspace) is not walked.
/// ONLY names the crates to walk (none: all of them).
fn rust_files(
    b: &saman::Blocking,
    members: &[Member],
    only: Option<&BTreeSet<String>>,
) -> Vec<(PathBuf, String)> {
    let dirs: BTreeMap<PathBuf, String> = members
        .iter()
        .map(|m| (m.dir.clone(), m.name.clone()))
        .collect();
    let mut out = Vec::new();
    let mut skip = Vec::new();
    for m in members
        .iter()
        .filter(|m| only.is_none_or(|o| o.contains(&m.name)))
    {
        walk(b, &m.dir, &m.name, &dirs, &mut skip, &mut out);
    }
    out.sort();
    out
}

/// What a run has to look at. `--changed` costs what the change costs (the user, 2026-12-12: a hook ran 100 s for one
/// changed data file): the table's checks (the table, the generated configs, the layers) read only the files that
/// feed them, and the scanner only the crates that hold a changed .rs file. The gate's `cargo xtask standards`, without
/// `--changed`, runs every check on every file, so a rule that needs the whole tree (a `use` of a crate the layers
/// refuse, a new file's crate) is caught there if the hook did not see it.
#[derive(Debug, PartialEq, Eq)]
struct Scope {
    /// The table-level checks run.
    tables: bool,
    /// Some changed file is Rust code: its crate is scanned.
    rust: bool,
}

impl Scope {
    /// CHANGED: the files of `--changed` (none: a full run); COMMIT_MSG: the commit-msg hook's run, which needs the members.
    fn of(changed: Option<&[PathBuf]>, commit_msg: bool) -> Scope {
        let Some(changed) = changed else {
            return Scope {
                tables: true,
                rust: true,
            };
        };
        let table_input = |p: &PathBuf| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            matches!(
                name,
                "standards.toml"
                    | "Cargo.toml"
                    | "Cargo.lock"
                    | "clippy.toml"
                    | "REPLACED.md"
                    | "store-map.md"
            )
        };
        Scope {
            tables: commit_msg || changed.iter().any(table_input),
            rust: changed
                .iter()
                .any(|p| p.extension().is_some_and(|e| e == "rs")),
        }
    }
}

/// The crates that hold a changed file: the deepest member directory above it.
fn crates_of(root: &Path, members: &[Member], changed: &[PathBuf]) -> BTreeSet<String> {
    changed
        .iter()
        .filter_map(|c| {
            let abs = root.join(c);
            members
                .iter()
                .filter(|m| abs.starts_with(&m.dir))
                .max_by_key(|m| m.dir.components().count())
                .map(|m| m.name.clone())
        })
        .collect()
}

/// What a `REPLACED.md` in a folder switches off (code kept as reference, not compiled): the whole folder, or the
/// paths (relative to the folder) its `files:` line lists.
enum Replaced {
    Whole,
    Files(Vec<String>),
}

/// The `REPLACED.md` in DIR, if there is one.
fn replaced_in(b: &saman::Blocking, dir: &Path) -> Option<Replaced> {
    let text = eitri::fs::read_to_string(b, dir.join("REPLACED.md")).ok()?;
    let files = text.lines().find_map(|l| l.strip_prefix("files:"));
    Some(match files {
        None => Replaced::Whole,
        Some(list) => Replaced::Files(
            list.split('#')
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
        ),
    })
}

/// DIR's .rs files and subfolders into OUT, but not what a `REPLACED.md` switches off; SKIP collects the paths those
/// files name.
fn walk(
    b: &saman::Blocking,
    dir: &Path,
    krate: &str,
    members: &BTreeMap<PathBuf, String>,
    skip: &mut Vec<PathBuf>,
    out: &mut Vec<(PathBuf, String)>,
) {
    match replaced_in(b, dir) {
        Some(Replaced::Whole) => return,
        Some(Replaced::Files(files)) => skip.extend(files.iter().map(|f| dir.join(f))),
        None => {}
    }
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if skip.iter().any(|s| p.starts_with(s)) {
            continue;
        }
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if eitri::fs::is_dir(b, &p) {
            if name == "target"
                || name.starts_with('.')
                || members.contains_key(&p)
                || eitri::fs::is_file(b, p.join("Cargo.toml"))
            {
                continue;
            }
            walk(b, &p, krate, members, skip, out);
        } else if name.ends_with(".rs") {
            out.push((p, krate.to_string()));
        }
    }
}

/// The names of the helpers that give back a `MutexGuard`, by crate (`no-guard-across-token` sees a guard through them,
/// whichever file of the crate declares them). A file without the word `MutexGuard` has none.
/// READ gives a file's text (a test counts its calls).
fn guard_helpers(
    read: &mut dyn FnMut(&Path) -> Option<String>,
    files: &[(PathBuf, String)],
) -> BTreeMap<String, BTreeSet<String>> {
    let mut by_crate: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (file, krate) in files {
        let Some(text) = read(file) else {
            continue;
        };
        if !text.contains("MutexGuard") {
            continue;
        }
        if let Ok(parsed) = syn::parse_file(&text) {
            by_crate
                .entry(krate.clone())
                .or_default()
                .extend(scan::guard_helpers(&parsed));
        }
    }
    by_crate
}

/// The crates that start the process's log (`no-bare-exit`): one of their code files calls annall's `init`. A test file
/// does not make a crate one.
fn log_crates(b: &saman::Blocking, root: &Path, files: &[(PathBuf, String)]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (file, krate) in files {
        if out.contains(krate) || is_test_path(&table::rel(root, file)) {
            continue;
        }
        let Ok(text) = eitri::fs::read_to_string(b, file) else {
            continue;
        };
        if !text.contains("annall") {
            continue;
        }
        if let Ok(parsed) = syn::parse_file(&text)
            && scan::starts_log(&parsed)
        {
            out.insert(krate.clone());
        }
    }
    out
}

/// The findings of [`scan_file`] on each of FILES, in their order: the files are dealt to a thread for each processor.
fn scan_files(
    b: &saman::Blocking,
    root: &Path,
    table: &Arc<Table>,
    files: Vec<(PathBuf, String, BTreeSet<String>, bool)>,
) -> villa::Result<Vec<Finding>> {
    let count = files.len();
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, count.max(1));
    // dealt in turns, so that the large files of one crate do not all go to one thread
    let mut hands: Vec<Vec<_>> = (0..threads).map(|_| Vec::new()).collect();
    for (at, file) in files.into_iter().enumerate() {
        hands[at % threads].push((at, file));
    }
    let mut running = Vec::new();
    for hand in hands {
        let (root, table) = (root.to_path_buf(), table.clone());
        running.push(saman::spawn_thread_with_stack(
            "standards:scan",
            Some(STACK),
            move |b| {
                hand.into_iter()
                    .map(|(at, (file, krate, guards, starts_log))| {
                        let found = scan_file(b, &root, &table, &file, &krate, guards, starts_log);
                        (at, found)
                    })
                    .collect::<Vec<_>>()
            },
        )?);
    }
    let mut found: Vec<_> = running.into_iter().flat_map(|t| joined(b, t)).collect();
    found.sort_by_key(|(at, _)| *at);
    Ok(found.into_iter().flat_map(|(_, f)| f).collect())
}

/// What THREAD gave; its panic goes on in this thread, so a scan that broke never reads as a clean one.
fn joined<T>(b: &saman::Blocking, thread: std::thread::JoinHandle<T>) -> T {
    saman::join(b, thread).unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn scan_file(
    b: &saman::Blocking,
    root: &Path,
    table: &Table,
    file: &Path,
    krate: &str,
    guard_helpers: BTreeSet<String>,
    starts_log: bool,
) -> Vec<Finding> {
    let rel: PathBuf = table::rel(root, file).into();
    let text = match eitri::fs::read_to_string(b, file) {
        Ok(t) => t,
        Err(e) => return vec![parse_failure(rel, krate, e.to_string())],
    };
    let lines = text.lines().count();
    let too_long = (lines > MAX_LINES).then(|| Finding {
        file: rel.clone(),
        line: lines,
        id: "standards".into(),
        rule: "file-size".into(),
        message: format!(
            "{lines} lines: a code file has at most {MAX_LINES}; split it along its state types"
        ),
        krate: Some(krate.to_string()),
    });
    let parsed = match syn::parse_file(&text) {
        Ok(p) => p,
        Err(e) => {
            return too_long
                .into_iter()
                .chain([parse_failure(rel, krate, e.to_string())])
                .collect();
        }
    };
    let mut rules = scan::Rules {
        ui: table.is_ui(krate),
        reactive: table.is_ui(krate) || rel.starts_with("crates/ui/"),
        opens: table.concurrency.opens.apis.clone(),
        guard_helpers,
        starts_log: starts_log && !is_test_path(&rel.to_string_lossy()),
        ..Default::default()
    };
    // the store rules are scanned in the owner's crate too (urdr writes its own tables, from named modules): only
    // `no-sqlite-open` skips it, as it is the crate that opens (`Ctx::owns_store`)
    for s in table
        .standard
        .iter()
        .filter(|s| s.id == STORE_ID || !s.owned_by(krate))
    {
        for p in &s.clippy {
            rules
                .methods
                .insert(p.clone(), (s.id.clone(), s.owner.clone()));
        }
        for p in &s.clippy_types {
            rules
                .types
                .insert(p.clone(), (s.id.clone(), s.owner.clone()));
        }
        for r in &s.scan {
            rules.scan.insert(r.clone(), s.id.clone());
        }
    }
    let mut hits = scan::scan(&parsed, &rules);
    let relative = rel.to_string_lossy().into_owned();
    let ctx = state::Ctx {
        scan: &rules.scan,
        hub: relative.starts_with("crates/hub/"),
        rel: &relative,
        test_file: is_test_path(&relative),
        test_module: table.store_paths.in_text(&text) && declared_for_tests(b, root, &relative),
        source: &text,
        uses_sql: ["rusqlite", "WTx", ".sql()"]
            .iter()
            .any(|k| text.contains(k)),
        stores: &table.store,
        raw: &table.raw_graph,
        store_paths: &table.store_paths,
        owns_store: table
            .standard
            .iter()
            .any(|s| s.id == STORE_ID && s.owned_by(krate)),
        store_owner: table
            .standard
            .iter()
            .find(|s| s.id == STORE_ID)
            .map_or("", |s| s.owner.as_str()),
    };
    if ctx.wanted() {
        hits.extend(state::scan(&parsed, &ctx));
    }
    hits.extend(allows::check(&parsed, table, krate));
    hits.extend(feature_off::check(&parsed, table, krate));
    hits.extend(platform_boundary::check(&parsed, table, krate, &relative));
    // a test file's calls are tests' calls (its module is under `#[cfg(test)]` in its parent)
    if !is_test_path(&relative) {
        hits.extend(kept_fields::check(&parsed));
        hits.extend(one_caller::check(
            &table.one_caller,
            &relative,
            krate,
            &parsed,
        ));
        hits.extend(project_writes::check(
            &table.project_writes,
            &relative,
            krate,
            &parsed,
        ));
    }
    hits.into_iter()
        .map(|h| Finding {
            file: rel.clone(),
            line: h.line,
            id: h.id,
            rule: h.rule,
            message: h.message,
            krate: Some(krate.to_string()),
        })
        .chain(too_long)
        .collect()
}

/// Whether the file at REL (relative to the repository) is test code as a whole: a `tests/` folder, a `tests.rs` or
/// `…_tests.rs` or `tests_….rs` file, a bench or a fuzz target.
fn is_test_path(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or_default();
    rel.contains("/tests/")
        || rel.contains("/benches/")
        || rel.contains("/fuzz_targets/")
        || name == "tests.rs"
        || name.ends_with("_tests.rs")
        || name.starts_with("tests_")
}

/// Whether the module of the file REL is declared for tests only (`#[cfg(test)] mod testkit;`) in its parent's file.
fn declared_for_tests(b: &saman::Blocking, root: &Path, rel: &str) -> bool {
    let path = Path::new(rel);
    let (Some(folder), Some(name)) = (path.parent(), path.file_stem()) else {
        return false;
    };
    let parents = ["mod.rs", "lib.rs", "main.rs"].map(|f| folder.join(f));
    parents
        .into_iter()
        .chain([folder.with_extension("rs")])
        .filter_map(|p| eitri::fs::read_to_string(b, root.join(p)).ok())
        .filter_map(|text| syn::parse_file(&text).ok())
        .flat_map(|file| file.items)
        .any(|item| {
            matches!(&item, syn::Item::Mod(m)
                if m.content.is_none() && name == m.ident.to_string().as_str() && state::is_test(&m.attrs))
        })
}

fn parse_failure(file: PathBuf, krate: &str, why: String) -> Finding {
    Finding {
        file,
        line: 1,
        id: "standards".into(),
        rule: "parse".into(),
        message: format!("the scanner could not read this file: {why}"),
        krate: Some(krate.to_string()),
    }
}

/// The freeze (D15): a commit that touches a crate not yet clean must say it is a migration.
fn commit_msg(
    b: &saman::Blocking,
    root: &Path,
    table: &Table,
    members: &[Member],
    msg: &Path,
    files: &[PathBuf],
) -> villa::Result<ExitCode> {
    let text = eitri::fs::read_to_string(b, msg)
        .map_err(|e| villa::Error::from(e).with_detail(msg.display().to_string()))?;
    let subject = text.lines().find(|l| !l.starts_with('#')).unwrap_or("");
    if subject.starts_with("migrate") {
        return Ok(ExitCode::SUCCESS);
    }
    let mut frozen: Vec<&str> = Vec::new();
    for f in files {
        let abs = root.join(f);
        let owner = members
            .iter()
            .filter(|m| abs.starts_with(&m.dir))
            .max_by_key(|m| m.dir.components().count());
        if let Some(m) = owner
            && !table.is_clean(&m.name)
            && !frozen.contains(&m.name.as_str())
        {
            frozen.push(&m.name);
        }
    }
    if frozen.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    annall::out_line(&format!(
        "standards: this commit touches {}, not clean yet: such a crate takes migration commits only (D15). Start the subject with `migrate` if it is one (docs/develop/standards/README.md).",
        frozen.join(", ")
    ));
    Ok(ExitCode::from(1))
}
