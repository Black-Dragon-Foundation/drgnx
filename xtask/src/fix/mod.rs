//! `cargo xtask fix RULE[,RULE] [-p PACKAGE]... [--root DIR] [--dry-run]`: the automatic fixer (docs/develop/standards/
//! README.md, "The fixer").
//!
//! The compiler finds the sites and a rule turns each into a text edit:
//! 1. a rule that has a clippy fix of its own (`Rule::clippy_fix`) first gets `cargo clippy --fix`;
//! 2. a round runs `cargo clippy --message-format=json --keep-going` with the rules' lints at `warn` (a crate that
//!    fails does not hide the others), hands each diagnostic to its rule, applies the edits that do not overlap, and
//!    checks the tree again. Before the check, the tree's rustfmt reads each edited file: a group whose edits leave
//!    code that rustfmt refuses is reverted and reported (a file that rustfmt refused before the round is not judged);
//! 3. a group that a later check shows to break the build is reverted and reported, never the whole round: a group
//!    with an edit at the error, or, when no edit is at it, the one group that a search by halves finds ([`search`]);
//!    a span from a macro expansion is reported, never edited; code that this target does not compile is listed in the
//!    report (it never has a diagnostic);
//! 4. an error that no rule handles, in a file with an error that a rule handles, is a follow-on (rustc reads the
//!    arguments of a call that lacks one as shifted): it neither stops the run nor counts as broken while its file has
//!    a rule error; once that file has none, an error still there is judged as any other (3): the group that makes it
//!    is reverted; when no group makes it (it is there with every group left out), the edits stay and it is reported;
//! 5. rounds go on while a round applies at least one new edit: they end when a check has no site left that a rule
//!    edits, or at the first round whose edits were all reverted, or at the safety cap [`SAFETY_ROUNDS`]; the report
//!    says which ([`Report::ended`]). Then `cargo fmt` runs on the changed packages;
//! 6. a package that the last check did not check (it fails, or rustc never compiled it because a package it needs
//!    fails) had no site seen: the report lists it ([`Report::not_checked`]) and the run is "incomplete", never "no
//!    site left".
//!
//! The report is `target/fix-report.json` under the root, and text on stdout: each follow-on with its verdict, every
//! error the last check still has, and every package it did not check. The command exits 1 when such an error or such
//! a package is left (never with `--dry-run`, which makes one round and changes nothing), else 0.

mod diag;
mod edit;
mod inactive;
mod rules;
mod span;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::{Deserialize, Serialize};
use stofn::proc::Command;

pub use diag::Diag;
pub use edit::Edit;

/// The most rounds a run makes: a safety cap. A run ends first, at the first round that applies no new edit.
const SAFETY_ROUNDS: u8 = 30;

/// Why the rounds ended ([`Report::ended`]): a check had no site that a rule edits.
const NO_SITE_LEFT: &str = "no site left that a rule edits";
/// Why the rounds ended: every edit of a round broke the build and was reverted.
const NO_PROGRESS: &str = "a round applied no new edit";
/// Why the rounds ended: the safety cap.
const SAFETY_CAP: &str = "the safety cap of 30 rounds";
/// Why the rounds ended: `--dry-run` makes one round.
const DRY_RUN: &str = "a dry run makes one round";
/// What the run is when the last check left a package unchecked: its sites were never seen, so "no site left" would be
/// false ([`Report::not_checked`]).
const INCOMPLETE: &str = "incomplete: rustc did not check every package";
/// Why a package is not checked: it has an error.
const FAILED: &str = "it does not compile";
/// Why a package is not checked: rustc never compiled it (a package it needs failed).
const SKIPPED: &str = "not compiled: a package it needs failed";

/// What a rule makes of one diagnostic.
pub enum Outcome {
    /// Edits that apply together (all of them or none), one site.
    Edit(Vec<Edit>),
    /// Nothing is edited here; the text goes into the report for a hand fix.
    Report(String),
    /// Not this rule's concern.
    Skip,
}

/// One rule of the fixer.
pub trait Rule {
    /// The rule's name on the command line and in the report.
    fn name(&self) -> &'static str;
    /// The diagnostics it handles: lint names (`clippy::unwrap_used`) the check turns on with `-W`, and compiler error
    /// numbers (`E0061`), which the compiler reports anyway.
    fn lints(&self) -> &[&'static str];
    /// Whether `cargo clippy --fix` runs for its lints before the first round.
    fn clippy_fix(&self) -> bool;
    /// The outcome for D, with the parsed FILE and its TEXT (the text the byte offsets of D index). ALL is every
    /// diagnostic of the same check: what the compiler resolved at other sites (the callee that wants a closure of
    /// another arity), which the syntax alone cannot tell. TREE is every source file of the run's packages, for an edit
    /// that must change other files in the same group (a trait method's declaration and its other impls).
    fn edits(
        &self,
        d: &Diag,
        all: &[Diag],
        file: &syn::File,
        text: &str,
        tree: &Tree<'_>,
    ) -> Outcome;
    /// The byte offsets, in SOURCE (an item or a block that this target does not compile), of the rule's pattern.
    fn inactive_sites(&self, _source: &str) -> Vec<usize> {
        Vec::new()
    }
    /// The lints (of [`Rule::lints`]) whose diagnostic is a site only when every scope of the fixer that compiles its
    /// package says it: the workspace with every feature, and the shipped build with its own features (`--ship`). A fix
    /// that removes code another feature set uses (an unused parameter that `cfg(feature = "test-hooks")` code reads)
    /// breaks that build, so the scope that does not report the diagnostic vetoes it.
    fn every_scope(&self) -> &[&'static str] {
        &[]
    }
}

/// What a run did. Paths are relative to the root, and a line is the line of the diagnostic.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Report {
    /// One entry for each site rewritten: the rule, the file, the line.
    pub applied: Vec<(String, PathBuf, usize)>,
    /// One entry for each site left for a hand fix: the rule, the file, the line, why.
    pub left: Vec<(String, PathBuf, usize, String)>,
    /// Each follow-on error (one that no rule handles, in a file with an error a rule handles): the file, the line
    /// where it was first seen, the compiler's message, and its final verdict.
    pub follow_ons: Vec<(PathBuf, usize, String, String)>,
    /// Every error that the last check still has: the file, the line, the compiler's message. Not empty: the command
    /// fails.
    pub errors: Vec<(PathBuf, usize, String)>,
    /// The rounds made.
    pub rounds: u8,
    /// What ended the rounds: no site left, a round with no new edit, the safety cap, or a dry run; "incomplete" when
    /// the last check left a package unchecked.
    #[serde(default)]
    pub ended: String,
    /// Each package of the run that the last check did not check, and why: it failed, or rustc skipped it because a
    /// package it needs failed. Its sites were never seen. Not empty: the run is incomplete and the command fails.
    #[serde(default)]
    pub not_checked: Vec<(String, String)>,
}

/// The verdict of a follow-on that the last check no longer has.
const RESOLVED: &str = "resolved: it went with its file's rule errors";
/// The verdict of a follow-on that the last check still has.
const STILL_THERE: &str = "left: still an error at the end (see the errors)";

impl Report {
    /// The report as lines for a person.
    pub fn text(&self) -> String {
        let mut per_rule: BTreeMap<&str, usize> = BTreeMap::new();
        for (rule, _, _) in &self.applied {
            *per_rule.entry(rule).or_default() += 1;
        }
        let mut out = format!(
            "fix: {} sites rewritten, {} left, {} rounds (ended: {})\n",
            self.applied.len(),
            self.left.len(),
            self.rounds,
            self.ended
        );
        for (rule, n) in per_rule {
            out.push_str(&format!("  {rule}: {n} rewritten\n"));
        }
        for (rule, file, line, why) in &self.left {
            out.push_str(&format!(
                "  left [{rule}] {}:{line}: {why}\n",
                file.display()
            ));
        }
        for (file, line, message, verdict) in &self.follow_ons {
            out.push_str(&format!(
                "  follow-on {}:{line}: {message}: {verdict}\n",
                file.display()
            ));
        }
        for (file, line, message) in &self.errors {
            out.push_str(&format!(
                "  error left {}:{line}: {message}\n",
                file.display()
            ));
        }
        for (package, why) in &self.not_checked {
            out.push_str(&format!("  not checked {package}: {why}\n"));
        }
        out
    }

    /// Whether the command fails on this report: an error is left, or a package was not checked. A dry run never
    /// fails.
    pub fn fails(&self, dry_run: bool) -> bool {
        !dry_run && (!self.errors.is_empty() || !self.not_checked.is_empty())
    }
}

/// The packages of PKGS in the run (those named in ONLY, or all) that the check of UNITS did not check, with why.
fn not_checked(pkgs: &[Package], only: &[String], units: &diag::Units) -> Vec<(String, String)> {
    pkgs.iter()
        .filter(|p| only.is_empty() || only.contains(&p.name))
        .filter_map(|p| {
            if units.failed.contains(&p.id) {
                return Some((p.name.clone(), FAILED.to_string()));
            }
            let missing: Vec<String> = p
                .units
                .iter()
                .filter(|(kind, name, test)| {
                    !units.built.contains(&diag::Unit {
                        package: p.id.clone(),
                        kind: kind.clone(),
                        name: name.clone(),
                        test: *test,
                    })
                })
                .map(|(kind, name, test)| {
                    format!("{kind} {name}{}", if *test { " (test)" } else { "" })
                })
                .collect();
            if missing.is_empty() {
                None
            } else if missing.len() == p.units.len() {
                Some((p.name.clone(), SKIPPED.to_string()))
            } else {
                Some((
                    p.name.clone(),
                    format!("{SKIPPED} (its units {})", missing.join(", ")),
                ))
            }
        })
        .collect()
}

/// The errors of DIAGS that no rule handles (WANTED says which ones a rule does), split into follow-ons and the rest. A
/// follow-on is in a file that also has an error a rule handles: rustc reads the arguments of a call that lacks the
/// token as shifted (`write(path, text)` gives an E0277 beside the E0061), and the type that a closure of the wrong
/// arity returns is unknown. Such an error goes when the rule's error goes. Once its file has no rule error left, it is
/// not a follow-on any more.
fn unwanted<'a>(
    diags: &'a [Diag],
    wanted: &dyn Fn(&Diag) -> bool,
) -> (Vec<&'a Diag>, Vec<&'a Diag>) {
    let ruled: BTreeSet<&Path> = diags
        .iter()
        .filter(|d| d.is_error() && wanted(d))
        .map(|d| d.file.as_path())
        .collect();
    diags
        .iter()
        .filter(|d| d.is_error() && !wanted(d))
        .partition(|d| ruled.contains(d.file.as_path()))
}

/// Note the follow-ons of a check in SEEN (by file and message: the line moves with the edits), with their first line.
fn note_follow_ons(seen: &mut BTreeMap<(PathBuf, String), usize>, follow: &[&Diag]) {
    for d in follow {
        seen.entry((d.file.clone(), d.message.clone()))
            .or_insert(d.line);
    }
}

/// A group of edits for one site, with where it came from.
struct Group {
    rule: &'static str,
    file: PathBuf,
    line: usize,
    edits: Vec<Edit>,
}

impl Group {
    /// What names this site, so that a group that broke the build is never made again.
    fn key(&self) -> (PathBuf, &'static str, usize, String) {
        let first = self.edits.first().map(|e| e.text.clone());
        (
            self.file.clone(),
            self.rule,
            self.line,
            first.unwrap_or_default(),
        )
    }
}

/// A package of the workspace.
struct Package {
    name: String,
    /// Cargo's package id, as its messages name the package.
    id: String,
    /// The units a check compiles of it ([`expected_units`]): (kind, name, test mode).
    units: Vec<(String, String, bool)>,
    dir: PathBuf,
    /// Its Rust edition, as rustfmt reads its files.
    edition: String,
}

fn cargo() -> Command {
    Command::new(stig::var("CARGO").unwrap_or_else(|| "cargo".into()))
}

/// `cargo` for a check or a fix of the tree at ROOT: it builds in `ROOT/target`, whatever `CARGO_TARGET_DIR` the caller
/// has. What a check says (which units compiled, which failed) is a fact of that tree: a target folder that another
/// workspace shares mixes in the units of a package of the same name and path (cargo names a unit by the package's path
/// from its workspace), so a package that fails here would read as built from another tree's files.
fn cargo_in(root: &Path) -> Command {
    let mut c = cargo();
    c.env("CARGO_TARGET_DIR", root.join("target"));
    c
}

/// The packages of the workspace at ROOT (`cargo metadata --no-deps`).
fn workspace_packages(b: &saman::Blocking, root: &Path) -> villa::Result<Vec<Package>> {
    #[derive(Deserialize)]
    struct Meta {
        packages: Vec<P>,
    }
    #[derive(Deserialize)]
    struct P {
        name: String,
        id: String,
        manifest_path: PathBuf,
        edition: String,
        #[serde(default)]
        targets: Vec<T>,
    }
    #[derive(Deserialize)]
    struct T {
        name: String,
        kind: Vec<String>,
        /// `test = …` of the target (cargo writes it; its kind's default when it does not).
        test: Option<bool>,
    }
    let out = cargo()
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(root)
        .output(b)
        .map_err(|e| villa::Error::unavailable("cargo did not start").with_source(e))?;
    if !out.status.success() {
        return Err(villa::Error::internal("cargo metadata failed")
            .with_detail(String::from_utf8_lossy(&out.stderr).into_owned()));
    }
    let meta: Meta = serde_json::from_slice(&out.stdout)
        .map_err(|e| villa::Error::internal("cargo metadata is not JSON").with_source(e))?;
    let mut pkgs = Vec::new();
    for p in meta.packages {
        let Some(dir) = p.manifest_path.parent().map(Path::to_path_buf) else {
            continue;
        };
        // cargo metadata does not write `bench = …`: the manifest has it
        let manifest: toml::Table = eitri::fs::read_to_string(b, &p.manifest_path)
            .map_err(|e| villa::Error::from(e).with_detail(p.manifest_path.display().to_string()))?
            .parse()
            .map_err(|e| {
                villa::Error::invalid("a manifest is not TOML")
                    .with_source(e)
                    .with_detail(p.manifest_path.display().to_string())
            })?;
        let mut units = Vec::new();
        for t in &p.targets {
            let kind = Kind::of(&t.kind);
            if kind == Kind::Build {
                continue;
            }
            let bench = bench_of(&manifest, kind, &t.name);
            let test = t.test.unwrap_or(kind.tested_by_default());
            units.extend(
                expected_units(kind, test, bench)
                    .into_iter()
                    .map(|m| (t.kind.join(","), t.name.clone(), m)),
            );
        }
        pkgs.push(Package {
            dir,
            name: p.name,
            id: p.id,
            units,
            edition: p.edition,
        });
    }
    Ok(pkgs)
}

/// A target's kind, as cargo's target selection reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// A library of any crate type (`lib`, `rlib`, `cdylib`, `proc-macro`, …).
    Lib,
    Bin,
    Example,
    Test,
    Bench,
    /// The build script: not the package's code.
    Build,
}

impl Kind {
    fn of(kinds: &[String]) -> Kind {
        match kinds.first().map(String::as_str) {
            Some("bin") => Kind::Bin,
            Some("example") => Kind::Example,
            Some("test") => Kind::Test,
            Some("bench") => Kind::Bench,
            Some("custom-build") => Kind::Build,
            _ => Kind::Lib,
        }
    }

    /// `test`'s default (cargo's target defaults): the library, binaries and tests are tested.
    fn tested_by_default(self) -> bool {
        matches!(self, Kind::Lib | Kind::Bin | Kind::Test)
    }

    /// `bench`'s default: the library, binaries and benches are benched.
    fn benched_by_default(self) -> bool {
        matches!(self, Kind::Lib | Kind::Bin | Kind::Bench)
    }

    /// The manifest's section of the kind: `[lib]`, or the array `[[bin]]`, `[[example]]`, `[[test]]`, `[[bench]]`.
    fn section(self) -> &'static str {
        match self {
            Kind::Lib => "lib",
            Kind::Bin => "bin",
            Kind::Example => "example",
            Kind::Test => "test",
            Kind::Bench => "bench",
            Kind::Build => "build",
        }
    }
}

/// `bench = …` of the target NAME of KIND in MANIFEST, else the kind's default.
fn bench_of(manifest: &toml::Table, kind: Kind, name: &str) -> bool {
    let entry = match manifest.get(kind.section()) {
        Some(toml::Value::Table(t)) => Some(t),
        Some(toml::Value::Array(a)) => a
            .iter()
            .filter_map(toml::Value::as_table)
            .find(|t| t.get("name").and_then(toml::Value::as_str) == Some(name)),
        _ => None,
    };
    entry
        .and_then(|t| t.get("bench"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(kind.benched_by_default())
}

/// The modes in which `cargo clippy --all-targets` (which is `--lib --bins --tests --benches --examples`) checks a
/// target of KIND that is TESTed and BENCHed: the library, each binary and each example in the normal mode (false);
/// every target with `test = true` (`--tests`) or `bench = true` (`--benches`) in the test mode (true), which a check
/// makes for both.
fn expected_units(kind: Kind, test: bool, bench: bool) -> Vec<bool> {
    let mut modes = Vec::new();
    if matches!(kind, Kind::Lib | Kind::Bin | Kind::Example) {
        modes.push(false);
    }
    if test || bench {
        modes.push(true);
    }
    modes
}

/// What a clippy call covers, as the gate's `clippy` stage does: the packages (`-p NAME` for each, or the whole
/// workspace), every target (a test is code too, for an error that a rule fixes) and every feature; `--locked` when
/// the tree has a lock file, so that the fixer never writes it.
fn scope(b: &saman::Blocking, root: &Path, packages: &[String]) -> Vec<String> {
    let mut args: Vec<String> = if packages.is_empty() {
        vec!["--workspace".into()]
    } else {
        packages
            .iter()
            .flat_map(|p| ["-p".to_string(), p.clone()])
            .collect()
    };
    args.extend(["--all-targets".into(), "--all-features".into()]);
    if eitri::fs::is_file(b, root.join("Cargo.lock")) {
        args.push("--locked".into());
    }
    args
}

/// What the release build builds, each entry one cargo call as `xtask/runner-bundle.sh` makes it: the packages, and the one
/// binary of them (all their binaries when `None`).
const SHIPPED: &[(&[&str], Option<&str>)] = &[
    (&["sleipnir", "ferja"], None),
    (&["ratatoskr"], Some("drgnx")),
    (&["drgnx"], Some("drgnx-editor")),
];

/// The cargo calls of the shipped build (`--ship`): the packages the tree has, each call built alone, so with the feature
/// set the release build gets (not `--all-features`: `cfg(not(feature = "test-hooks"))` code is compiled here and in no
/// other check). The host triple stands for the musl one: no `cfg` of ours tells them apart.
fn ship_calls(b2: &saman::Blocking, root: &Path, pkgs: &[Package]) -> Vec<Vec<String>> {
    SHIPPED
        .iter()
        .filter_map(|(names, bin)| {
            let mut args: Vec<String> = names
                .iter()
                .filter(|n| pkgs.iter().any(|p| p.name == **n))
                .flat_map(|n| ["-p".to_string(), (*n).to_string()])
                .collect();
            if args.is_empty() {
                return None;
            }
            match bin {
                Some(b) => args.extend(["--bin".to_string(), (*b).to_string()]),
                None => args.push("--bins".into()),
            }
            if eitri::fs::is_file(b2, root.join("Cargo.lock")) {
                args.push("--locked".into());
            }
            Some(args)
        })
        .collect()
}

/// The packages of the shipped build that the last check did not check, with why: a package that failed, and a shipped
/// binary that was never compiled (a package it needs failed).
fn not_checked_ship(pkgs: &[Package], units: &diag::Units) -> Vec<(String, String)> {
    pkgs.iter()
        .filter_map(|p| {
            if units.failed.contains(&p.id) {
                return Some((p.name.clone(), FAILED.to_string()));
            }
            let shipped = SHIPPED
                .iter()
                .find(|(names, _)| names.contains(&p.name.as_str()))?;
            let missing = p.units.iter().any(|(kind, name, test)| {
                kind == "bin"
                    && !*test
                    && shipped.1.is_none_or(|b| b == name)
                    && !units.built.contains(&diag::Unit {
                        package: p.id.clone(),
                        kind: kind.clone(),
                        name: name.clone(),
                        test: false,
                    })
            });
            missing.then(|| (p.name.clone(), SKIPPED.to_string()))
        })
        .collect()
}

/// The warning flags for the rules' lints (the compiler's error numbers are not lints).
fn lint_flags(rules: &[&dyn Rule]) -> Vec<String> {
    let mut flags = Vec::new();
    for lint in rules.iter().flat_map(|r| r.lints()) {
        if !diag::is_error_number(lint) {
            flags.push("-W".to_string());
            flags.push((*lint).to_string());
        }
    }
    flags
}

/// The diagnostics of one clippy run over the tree, and what it compiled. `--keep-going`: a crate that fails does not
/// stop the others, so one check sees every crate whose dependencies build (else each round saw only the first crates
/// that failed); a crate that needs a failed one is still never compiled, and the units say so. CALLS are the cargo calls'
/// package and target arguments ([`scope`], or [`ship_calls`]): the diagnostics and units of all of them are one answer.
fn check(
    b: &saman::Blocking,
    root: &Path,
    calls: &[Vec<String>],
    flags: &[String],
) -> villa::Result<(Vec<Diag>, diag::Units)> {
    let mut diags: Vec<Diag> = Vec::new();
    let mut units = diag::Units::default();
    for call in calls {
        let out = cargo_in(root)
            .args(["clippy", "--message-format=json", "--keep-going"])
            .args(call)
            .arg("--")
            .args(flags)
            .current_dir(root)
            .output(b)
            .map_err(|e| villa::Error::unavailable("cargo did not start").with_source(e))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let found = diag::parse(&stdout, root);
        if !out.status.success() && !found.iter().any(Diag::is_error) {
            return Err(villa::Error::internal("cargo clippy failed")
                .with_detail(String::from_utf8_lossy(&out.stderr).into_owned()));
        }
        // the same diagnostic from two calls (a crate both build) counts once
        for d in found {
            let seen = diags.iter().any(|o| {
                (&o.file, o.byte_start, o.byte_end, &o.message)
                    == (&d.file, d.byte_start, d.byte_end, &d.message)
            });
            if !seen {
                diags.push(d);
            }
        }
        let u = diag::units(&stdout);
        units.built.extend(u.built);
        units.failed.extend(u.failed);
    }
    Ok((diags, units))
}

/// What [`check_scopes`] leaves out of a check: the code of the lint, the file and the line of each diagnostic that
/// another scope vetoed.
type Vetoed = Vec<(String, PathBuf, usize)>;

/// [`check`] of CALLS, without the diagnostics of the EVERY lints ([`Rule::every_scope`]) that the scope of OTHER compiles
/// the package of and does not report at the same span: that scope reads what the diagnostic calls unused. Nothing is
/// asked of OTHER when EVERY is empty or OTHER has no call; a package that OTHER does not compile has no say.
fn check_scopes(
    b: &saman::Blocking,
    root: &Path,
    calls: &[Vec<String>],
    other: &[Vec<String>],
    flags: &[String],
    every: &[&str],
    pkgs: &[Package],
) -> villa::Result<(Vec<Diag>, diag::Units, Vetoed)> {
    let (mut diags, units) = check(b, root, calls, flags)?;
    if every.is_empty() || other.is_empty() {
        return Ok((diags, units, Vec::new()));
    }
    let (theirs, their_units) = check(b, root, other, flags)?;
    let mut vetoed = Vec::new();
    diags.retain(|d| {
        if !every.contains(&d.code.as_str()) {
            return true;
        }
        // a package that fails there is compiled there too: in a round's half-made state (a parameter gone, its calls
        // not yet) both scopes fail, and the failing one still says what it sees
        let compiled = package_of_id(pkgs, &d.file).is_some_and(|id| {
            their_units.failed.contains(id)
                || their_units.built.iter().any(|u| u.package == id && !u.test)
        });
        let reported = theirs.iter().any(|o| {
            (&o.file, o.byte_start, o.byte_end, &o.code)
                == (&d.file, d.byte_start, d.byte_end, &d.code)
        });
        let veto = compiled && !reported;
        if veto {
            vetoed.push((d.code.clone(), d.file.clone(), d.line));
        }
        !veto
    });
    Ok((diags, units, vetoed))
}

/// Cargo's package id of the deepest package of PKGS that holds FILE.
fn package_of_id<'p>(pkgs: &'p [Package], file: &Path) -> Option<&'p str> {
    pkgs.iter()
        .filter(|p| file.starts_with(&p.dir))
        .max_by_key(|p| p.dir.components().count())
        .map(|p| p.id.as_str())
}

/// `cargo clippy --fix` for the lints of the rules that ask for it.
fn clippy_fix(
    b: &saman::Blocking,
    rules: &[&dyn Rule],
    root: &Path,
    packages: &[String],
) -> villa::Result<()> {
    let own: Vec<&dyn Rule> = rules.iter().copied().filter(|r| r.clippy_fix()).collect();
    if own.is_empty() {
        return Ok(());
    }
    let out = cargo_in(root)
        .args(["clippy", "--fix", "--allow-dirty", "--allow-no-vcs"])
        .args(scope(b, root, packages))
        .arg("--")
        .args(lint_flags(&own))
        .current_dir(root)
        .output(b)
        .map_err(|e| villa::Error::unavailable("cargo did not start").with_source(e))?;
    if out.status.success() {
        return Ok(());
    }
    Err(villa::Error::internal("cargo clippy --fix failed")
        .with_detail(String::from_utf8_lossy(&out.stderr).into_owned()))
}

/// A source file as the round reads it.
pub struct Source {
    pub text: String,
    pub parsed: Option<syn::File>,
}

/// The source files of one round: the run's packages' `.rs` files, each read once when a rule first asks for it. A
/// round makes a new one, as the files change between rounds.
pub struct Tree<'a> {
    b: &'a saman::Blocking,
    files: Vec<PathBuf>,
    /// The folder of each package.
    dirs: Vec<PathBuf>,
    read: std::cell::RefCell<BTreeMap<PathBuf, std::rc::Rc<Source>>>,
    /// What a rule derives from the whole tree once a round ([`Tree::derived`]), by its key.
    derived: std::cell::RefCell<BTreeMap<&'static str, std::rc::Rc<dyn std::any::Any>>>,
}

impl<'a> Tree<'a> {
    fn new(b: &'a saman::Blocking, files: Vec<PathBuf>, dirs: Vec<PathBuf>) -> Tree<'a> {
        Tree {
            b,
            files,
            dirs,
            read: std::cell::RefCell::default(),
            derived: std::cell::RefCell::default(),
        }
    }

    /// What MAKE derives from the tree, made on the first ask of KEY in this round. The files do not change within a
    /// round (its edits are written after every rule has read them), and a round makes a new tree, so it is never
    /// stale. A rule that reads every file for each site asks this once instead.
    pub fn derived<T: 'static>(
        &self,
        key: &'static str,
        make: impl FnOnce() -> T,
    ) -> std::rc::Rc<T> {
        if let Some(v) = self.derived.borrow().get(key).cloned()
            && let Ok(v) = v.downcast::<T>()
        {
            return v;
        }
        let v = std::rc::Rc::new(make());
        self.derived
            .borrow_mut()
            .insert(key, v.clone() as std::rc::Rc<dyn std::any::Any>);
        v
    }

    /// Every file of the tree (absolute paths).
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    /// The folder of the deepest package that holds FILE.
    pub fn package_dir(&self, file: &Path) -> Option<&Path> {
        self.dirs
            .iter()
            .filter(|d| file.starts_with(d))
            .max_by_key(|d| d.components().count())
            .map(PathBuf::as_path)
    }

    /// Whether A and B name the same file (the compiler's path and the package walk's may differ by a link).
    pub fn same_file(&self, a: &Path, b: &Path) -> bool {
        a == b
            || matches!(
                (
                    eitri::fs::canonicalize(self.b, a),
                    eitri::fs::canonicalize(self.b, b)
                ),
                (Ok(x), Ok(y)) if x == y
            )
    }

    /// The file at PATH, read on the first ask.
    pub fn source(&self, path: &Path) -> villa::Result<std::rc::Rc<Source>> {
        if let Some(s) = self.read.borrow().get(path) {
            return Ok(s.clone());
        }
        let s = std::rc::Rc::new(read_source(self.b, path)?);
        self.read.borrow_mut().insert(path.to_path_buf(), s.clone());
        Ok(s)
    }
}

/// The `.rs` files of PKGS, or of the ones named in ONLY when it is not empty.
fn tree_files(b: &saman::Blocking, pkgs: &[Package], only: &[String]) -> Vec<PathBuf> {
    let mut files = BTreeSet::new();
    for p in pkgs
        .iter()
        .filter(|p| only.is_empty() || only.contains(&p.name))
    {
        rust_files(b, &p.dir, &mut files);
    }
    files.into_iter().collect()
}

fn read_source(b: &saman::Blocking, file: &Path) -> villa::Result<Source> {
    let text = eitri::fs::read_to_string(b, file)
        .map_err(|e| villa::Error::from(e).with_detail(file.display().to_string()))?;
    let parsed = syn::parse_file(&text).ok();
    Ok(Source { text, parsed })
}

fn relative(root: &Path, file: &Path) -> PathBuf {
    file.strip_prefix(root).unwrap_or(file).to_path_buf()
}

/// Whether two byte ranges share a byte (an empty range counts at its own position).
fn meets(a: &std::ops::Range<usize>, b: &std::ops::Range<usize>) -> bool {
    (a.start < b.end && b.start < a.end) || a.start == b.start
}

/// The rules' edits for DIAGS, as groups; what no rule edits goes into LEFT.
fn groups_of(
    tree: &Tree<'_>,
    rules: &[&dyn Rule],
    root: &Path,
    diags: &[Diag],
    left: &mut Vec<(String, PathBuf, usize, String)>,
) -> villa::Result<Vec<Group>> {
    let mut groups = Vec::new();
    for d in diags {
        for r in rules
            .iter()
            .filter(|r| r.lints().contains(&d.code.as_str()))
        {
            let rel = relative(root, &d.file);
            if d.from_macro {
                left.push((
                    r.name().into(),
                    rel,
                    d.line,
                    "the span comes from a macro expansion".into(),
                ));
                continue;
            }
            let src = tree.source(&d.file)?;
            let Some(parsed) = &src.parsed else {
                left.push((
                    r.name().into(),
                    rel,
                    d.line,
                    "the file does not parse".into(),
                ));
                continue;
            };
            match r.edits(d, diags, parsed, &src.text, tree) {
                Outcome::Edit(edits) => groups.push(Group {
                    rule: r.name(),
                    file: d.file.clone(),
                    line: d.line,
                    edits,
                }),
                Outcome::Report(why) => left.push((r.name().into(), rel, d.line, why)),
                Outcome::Skip => {}
            }
        }
    }
    Ok(groups)
}

/// The groups that fit together: a group joins when none of its edits meets an edit that is already in, unless the two
/// are the same edit (two sites in one function both add its parameter: that is one edit, made once).
fn fit(groups: Vec<Group>) -> Vec<Group> {
    let mut taken: BTreeMap<PathBuf, Vec<(std::ops::Range<usize>, String)>> = BTreeMap::new();
    let mut out = Vec::new();
    'group: for g in groups {
        for (i, e) in g.edits.iter().enumerate() {
            let clash = |o: &Edit| o.file == e.file && meets(&o.range, &e.range) && o != e;
            let own = g.edits[..i].iter().any(clash);
            let other = taken.get(&e.file).is_some_and(|rs| {
                rs.iter()
                    .any(|(r, t)| meets(r, &e.range) && !(*r == e.range && *t == e.text))
            });
            if own || other {
                continue 'group;
            }
        }
        for e in &g.edits {
            taken
                .entry(e.file.clone())
                .or_default()
                .push((e.range.clone(), e.text.clone()));
        }
        out.push(g);
    }
    out
}

/// Write each file of BEFORE (its text before the round) with the edits of GROUPS applied, a file that no group edits
/// as it was; where each edit's new text lies, for each group and edit.
fn write_groups(
    b: &saman::Blocking,
    before: &BTreeMap<PathBuf, String>,
    groups: &[&Group],
) -> villa::Result<Vec<Vec<std::ops::Range<usize>>>> {
    let mut by_file: BTreeMap<&Path, Vec<(usize, usize)>> = BTreeMap::new();
    for file in before.keys() {
        by_file.entry(file).or_default();
    }
    for (gi, g) in groups.iter().enumerate() {
        for (ei, e) in g.edits.iter().enumerate() {
            by_file.entry(&e.file).or_default().push((gi, ei));
        }
    }
    let mut placed: Vec<Vec<std::ops::Range<usize>>> =
        groups.iter().map(|g| vec![0..0; g.edits.len()]).collect();
    for (file, ids) in by_file {
        let text = before.get(file).map(String::as_str).unwrap_or_default();
        // an edit that two groups share is made once
        let mut unique: Vec<&Edit> = Vec::new();
        let mut which = Vec::new();
        for &(g, e) in &ids {
            let edit = &groups[g].edits[e];
            let at = unique.iter().position(|u| *u == edit).unwrap_or_else(|| {
                unique.push(edit);
                unique.len() - 1
            });
            which.push(at);
        }
        let (new_text, ranges) = edit::render(text, &unique);
        for (&(g, e), at) in ids.iter().zip(which) {
            placed[g][e] = ranges[at].clone().ok_or_else(|| {
                villa::Error::internal("an edit does not fit its file")
                    .with_detail(file.display().to_string())
            })?;
        }
        eitri::fs::write_atomic(b, file, &new_text)
            .map_err(|e| villa::Error::from(e).with_detail(file.display().to_string()))?;
    }
    Ok(placed)
}

/// What a trial of the round's groups (a search by halves, a rustfmt pass) needs to write the tree and check it.
struct Search<'a> {
    b: &'a saman::Blocking,
    root: &'a Path,
    calls: &'a [Vec<String>],
    flags: &'a [String],
    pkgs: &'a [Package],
    before: &'a BTreeMap<PathBuf, String>,
}

/// The name of the deepest package of PKGS that holds FILE.
fn package_of<'p>(pkgs: &'p [Package], file: &Path) -> Option<&'p str> {
    pkgs.iter()
        .filter(|p| file.starts_with(&p.dir))
        .max_by_key(|p| p.dir.components().count())
        .map(|p| p.name.as_str())
}

/// The group of GROUPS that makes the error TARGET (its file and message), where no edit is at the error: the suspects
/// are the groups that edit the error's package first, then the others; a check runs with the first half of the
/// suspects left out, and the half the error goes with is split again, until one is left. None when the error is still
/// there with every group left out (it is not the edits'). The files are left as the last check wrote them.
fn search(
    s: &Search<'_>,
    groups: &[Group],
    target: &(PathBuf, String),
) -> villa::Result<Option<usize>> {
    let home = package_of(s.pkgs, &target.0);
    let in_home = |g: &Group| {
        g.edits
            .iter()
            .any(|e| home.is_some() && package_of(s.pkgs, &e.file) == home)
    };
    let mut suspects: Vec<usize> = (0..groups.len()).filter(|&i| in_home(&groups[i])).collect();
    suspects.extend((0..groups.len()).filter(|&i| !in_home(&groups[i])));
    // whether the error is there with the groups of OUT left out
    let still = |out: &[usize]| -> villa::Result<bool> {
        let trial: Vec<&Group> = (0..groups.len())
            .filter(|i| !out.contains(i))
            .map(|i| &groups[i])
            .collect();
        write_groups(s.b, s.before, &trial)?;
        let (diags, _) = check(s.b, s.root, s.calls, s.flags)?;
        Ok(diags
            .iter()
            .any(|d| d.is_error() && d.file == target.0 && d.message == target.1))
    };
    if suspects.is_empty() || still(&suspects)? {
        return Ok(None);
    }
    while suspects.len() > 1 {
        let (first, rest) = suspects.split_at(suspects.len() / 2);
        suspects = if still(first)? {
            rest.to_vec()
        } else {
            first.to_vec()
        };
    }
    Ok(suspects.first().copied())
}

/// Whether rustfmt (the tree's, as `cargo fmt` runs it) formats FILE as it is now, with the edition of its package.
/// Nothing is written (`--emit stdout`).
fn formats(b: &saman::Blocking, root: &Path, pkgs: &[Package], file: &Path) -> villa::Result<bool> {
    let edition = pkgs
        .iter()
        .filter(|p| file.starts_with(&p.dir))
        .max_by_key(|p| p.dir.components().count())
        .map_or("2024", |p| p.edition.as_str());
    let out = Command::new(stig::var("RUSTFMT").unwrap_or_else(|| "rustfmt".into()))
        .args(["--edition", edition, "--emit", "stdout"])
        .arg(file)
        .current_dir(root)
        .output(b)
        .map_err(|e| villa::Error::unavailable("rustfmt did not start").with_source(e))?;
    Ok(out.status.success())
}

/// GROUPS without the ones whose edits leave code that rustfmt refuses (a blank left at a line's end that rustfmt
/// cannot lay out again: `cargo fmt` at the end would fail the run). BEFORE holds the files as they were, and
/// UNFORMATTED the files that rustfmt refused before any edit (they say nothing of an edit). Such a group is reverted,
/// reported in LEFT and never made again (REJECTED); the files are left as BEFORE with the groups that stay.
fn drop_unformatted(
    s: &Search<'_>,
    unformatted: &BTreeSet<PathBuf>,
    groups: Vec<Group>,
    rejected: &mut HashSet<(PathBuf, &'static str, usize, String)>,
    left: &mut Vec<(String, PathBuf, usize, String)>,
) -> villa::Result<Vec<Group>> {
    let (b, root, before) = (s.b, s.root, s.before);
    let checked = |b: &saman::Blocking, files: &mut dyn Iterator<Item = &PathBuf>| {
        let mut bad = BTreeSet::new();
        for f in files.filter(|f| !unformatted.contains(*f)) {
            if !formats(b, root, s.pkgs, f)? {
                bad.insert(f.clone());
            }
        }
        villa::Result::Ok(bad)
    };
    write_groups(b, before, &groups.iter().collect::<Vec<_>>())?;
    let bad = checked(b, &mut before.keys())?;
    if bad.is_empty() {
        return Ok(groups);
    }
    // each group that edits a refused file is tried alone
    let mut keep = Vec::new();
    for g in groups {
        let suspect = g.edits.iter().any(|e| bad.contains(&e.file));
        let refused = suspect && {
            write_groups(b, before, &[&g])?;
            !checked(b, &mut g.edits.iter().map(|e| &e.file))?.is_empty()
        };
        if refused {
            rejected.insert(g.key());
            left.push((
                g.rule.into(),
                relative(root, &g.file),
                g.line,
                "the edit leaves code that rustfmt refuses".into(),
            ));
        } else {
            keep.push(g);
        }
    }
    write_groups(b, before, &keep.iter().collect::<Vec<_>>())?;
    Ok(keep)
}

/// Run the RULES over the workspace at ROOT, in PACKAGES (all of them when empty). See the module's text.
#[cfg(test)]
pub fn run(
    b: &saman::Blocking,
    rules: &[&dyn Rule],
    root: &Path,
    packages: &[String],
) -> villa::Result<Report> {
    run_with(b, rules, root, packages, false, false)
}

/// [`run`], and with DRY_RUN one round that changes no file: `applied` is what would be rewritten. With SHIP the check is
/// of what the release build builds ([`ship_calls`]) and not of the workspace with every feature; PACKAGES is then empty,
/// and the sites that no check compiles are not listed (the workspace run lists them).
pub fn run_with(
    b: &saman::Blocking,
    rules: &[&dyn Rule],
    root: &Path,
    packages: &[String],
    dry_run: bool,
    ship: bool,
) -> villa::Result<Report> {
    let flags = lint_flags(rules);
    let wanted = |d: &Diag| rules.iter().any(|r| r.lints().contains(&d.code.as_str()));
    let pkgs = workspace_packages(b, root)?;
    let calls = if ship {
        ship_calls(b, root, &pkgs)
    } else {
        vec![scope(b, root, packages)]
    };
    if !dry_run && !ship {
        clippy_fix(b, rules, root, packages)?;
    }
    // the other scope of the fixer: a diagnostic of an `every_scope` lint is a site only when it reports it too
    let every: Vec<&str> = rules
        .iter()
        .flat_map(|r| r.every_scope())
        .copied()
        .collect();
    let other = if ship {
        vec![scope(b, root, packages)]
    } else {
        ship_calls(b, root, &pkgs)
    };
    let scan = || check_scopes(b, root, &calls, &other, &flags, &every, &pkgs);
    let (mut diags, mut units, mut vetoed) = scan()?;
    let mut seen: BTreeMap<(PathBuf, String), usize> = BTreeMap::new();
    let (follow, broken) = unwanted(&diags, &wanted);
    note_follow_ons(&mut seen, &follow);
    if !broken.is_empty() {
        // every such error, so that one run shows all of them
        let all: Vec<String> = broken
            .iter()
            .map(|d| {
                format!(
                    "{}:{}: {}",
                    relative(root, &d.file).display(),
                    d.line,
                    d.message
                )
            })
            .collect();
        return Err(
            villa::Error::invalid("the tree does not compile before the fix")
                .with_detail(all.join("\n")),
        );
    }
    let mut report = Report::default();
    let mut rejected: HashSet<(PathBuf, &'static str, usize, String)> = HashSet::new();
    let mut changed: BTreeSet<PathBuf> = BTreeSet::new();
    let files = tree_files(b, &pkgs, packages);
    for round in 1..=SAFETY_ROUNDS + 1 {
        report.rounds = round.min(SAFETY_ROUNDS);
        let mut left = Vec::new();
        let tree = Tree::new(
            b,
            files.clone(),
            pkgs.iter().map(|p| p.dir.clone()).collect(),
        );
        let groups: Vec<Group> = groups_of(&tree, rules, root, &diags, &mut left)?
            .into_iter()
            .filter(|g| !rejected.contains(&g.key()))
            .collect();
        let groups = fit(groups);
        if dry_run {
            report.applied = groups
                .iter()
                .map(|g| (g.rule.into(), relative(root, &g.file), g.line))
                .collect();
        }
        let ended = if dry_run {
            Some(DRY_RUN)
        } else if groups.is_empty() {
            Some(NO_SITE_LEFT)
        } else if round > SAFETY_ROUNDS {
            for g in &groups {
                left.push((
                    g.rule.into(),
                    relative(root, &g.file),
                    g.line,
                    "the safety cap of 30 rounds came before this edit".into(),
                ));
            }
            Some(SAFETY_CAP)
        } else {
            None
        };
        if let Some(why) = ended {
            report.ended = why.into();
            report.left.extend(left);
            break;
        }
        let mut before: BTreeMap<PathBuf, String> = BTreeMap::new();
        for g in &groups {
            for e in &g.edits {
                if !before.contains_key(&e.file) {
                    before.insert(e.file.clone(), read_source(b, &e.file)?.text);
                }
            }
        }
        // the files as they are now: one that rustfmt refuses before any edit says nothing of an edit
        let mut unformatted = BTreeSet::new();
        for f in before.keys() {
            if !formats(b, root, &pkgs, f)? {
                unformatted.insert(f.clone());
            }
        }
        let trial = Search {
            b,
            root,
            calls: &calls,
            flags: &flags,
            pkgs: &pkgs,
            before: &before,
        };
        let mut kept = drop_unformatted(
            &trial,
            &unformatted,
            groups,
            &mut rejected,
            &mut report.left,
        )?;
        if kept.is_empty() {
            report.ended = NO_PROGRESS.into();
            report.left.extend(left);
            break;
        }
        loop {
            let placed = write_groups(b, &before, &kept.iter().collect::<Vec<_>>())?;
            let (d, u, v) = scan()?;
            (diags, units, vetoed) = (d, u, v);
            // a follow-on waits for its file's rule errors; once they are fixed, an error still there is the round's
            let (follow, broken) = unwanted(&diags, &wanted);
            note_follow_ons(&mut seen, &follow);
            let Some(first) = broken.first() else {
                for g in &kept {
                    report
                        .applied
                        .push((g.rule.into(), relative(root, &g.file), g.line));
                }
                break;
            };
            // a group with an edit at an error's span broke it: that group goes
            let at_error: Vec<Option<&Diag>> = kept
                .iter()
                .zip(&placed)
                .map(|(g, ranges)| {
                    g.edits.iter().zip(ranges).find_map(|(e, r)| {
                        broken
                            .iter()
                            .copied()
                            .find(|d| d.file == e.file && meets(r, &(d.byte_start..d.byte_end)))
                    })
                })
                .collect();
            let bad: Vec<(usize, String)> = if at_error.iter().any(Option::is_some) {
                at_error
                    .iter()
                    .enumerate()
                    .filter_map(|(i, d)| d.map(|d| (i, d.message.clone())))
                    .collect()
            } else {
                // no edit is at the error: search the groups by halves, never revert the round
                let target = (first.file.clone(), first.message.clone());
                let culprit = search(&trial, &kept, &target)?;
                culprit.map_or_else(Vec::new, |i| vec![(i, target.1.clone())])
            };
            if bad.is_empty() {
                // no group carries it: the error is not the edits' (a search that cannot place it keeps them all)
                for g in &kept {
                    report
                        .applied
                        .push((g.rule.into(), relative(root, &g.file), g.line));
                }
                write_groups(b, &before, &kept.iter().collect::<Vec<_>>())?;
                let (d, u, v) = scan()?;
                (diags, units, vetoed) = (d, u, v);
                break;
            }
            let mut next = Vec::new();
            for (i, g) in kept.into_iter().enumerate() {
                if let Some((_, message)) = bad.iter().find(|(at, _)| *at == i) {
                    rejected.insert(g.key());
                    report.left.push((
                        g.rule.into(),
                        relative(root, &g.file),
                        g.line,
                        format!("the edit breaks the build: {message}"),
                    ));
                } else {
                    next.push(g);
                }
            }
            kept = next;
        }
        if kept.is_empty() {
            // every edit of the round was reverted: the next round would find the same sites
            report.ended = NO_PROGRESS.into();
            report.left.extend(left);
            break;
        }
        for g in &kept {
            changed.extend(g.edits.iter().map(|e| e.file.clone()));
        }
    }
    // the last check is of the tree as it stays: every error it has is reported, and a follow-on is never accepted
    report.errors = diags
        .iter()
        .filter(|d| d.is_error())
        .map(|d| (relative(root, &d.file), d.line, d.message.clone()))
        .collect();
    report.follow_ons = seen
        .into_iter()
        .map(|((file, message), line)| {
            let still = diags
                .iter()
                .any(|d| d.is_error() && d.file == file && d.message == message);
            let verdict = if still { STILL_THERE } else { RESOLVED };
            (relative(root, &file), line, message, verdict.to_string())
        })
        .collect();
    // a package the last check did not check had no site seen: the run is not done, whatever ended the rounds
    let unchecked = if ship {
        not_checked_ship(&pkgs, &units)
    } else {
        not_checked(&pkgs, packages, &units)
    };
    if !unchecked.is_empty() && !dry_run {
        report.ended = format!("{INCOMPLETE} (the rounds ended: {})", report.ended);
    }
    report.not_checked = unchecked;
    // what the last check vetoed (the tree as it stays): another scope reads it, so it stays
    for (code, file, line) in vetoed {
        let rule = rules
            .iter()
            .find(|r| r.every_scope().contains(&code.as_str()))
            .map_or("", |r| r.name());
        report.left.push((
            rule.into(),
            relative(root, &file),
            line,
            "another scope of the fixer (the workspace with every feature, or the shipped build) reads it: it stays".into(),
        ));
    }
    if !ship {
        report.left.extend(inactive_sites(b, rules, root, &files)?);
    }
    format_changed(b, root, &pkgs, &changed)?;
    write_report(b, root, &report)?;
    Ok(report)
}

/// The sites of the rules in code that this target does not compile, in the `.rs` files of the packages.
fn inactive_sites(
    b: &saman::Blocking,
    rules: &[&dyn Rule],
    root: &Path,
    files: &[PathBuf],
) -> villa::Result<Vec<(String, PathBuf, usize, String)>> {
    let mut out = Vec::new();
    for file in files {
        let src = read_source(b, file)?;
        let Some(parsed) = &src.parsed else {
            continue;
        };
        for r in rules {
            for line in inactive::lines(*r, parsed, &src.text) {
                out.push((
                    r.name().into(),
                    relative(root, file),
                    line,
                    "not compiled on this target".into(),
                ));
            }
        }
    }
    Ok(out)
}

/// The `.rs` files under DIR, but not `target`, a dot folder, or another package's folder.
fn rust_files(b: &saman::Blocking, dir: &Path, out: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if eitri::fs::is_dir(b, &p) {
            if name != "target"
                && !name.starts_with('.')
                && !eitri::fs::is_file(b, p.join("Cargo.toml"))
            {
                rust_files(b, &p, out);
            }
        } else if name.ends_with(".rs") {
            out.insert(p);
        }
    }
}

/// `cargo fmt` on the packages that hold CHANGED files.
fn format_changed(
    b: &saman::Blocking,
    root: &Path,
    pkgs: &[Package],
    changed: &BTreeSet<PathBuf>,
) -> villa::Result<()> {
    let mut names = BTreeSet::new();
    for file in changed {
        // the deepest package folder that holds the file
        if let Some(p) = pkgs
            .iter()
            .filter(|p| file.starts_with(&p.dir))
            .max_by_key(|p| p.dir.components().count())
        {
            names.insert(p.name.clone());
        }
    }
    for name in names {
        let out = cargo()
            .args(["fmt", "-p", &name])
            .current_dir(root)
            .output(b)
            .map_err(|e| villa::Error::unavailable("cargo did not start").with_source(e))?;
        if !out.status.success() {
            return Err(villa::Error::internal("cargo fmt failed")
                .with_detail(String::from_utf8_lossy(&out.stderr).into_owned()));
        }
    }
    Ok(())
}

fn write_report(b: &saman::Blocking, root: &Path, report: &Report) -> villa::Result<()> {
    let dir = root.join("target");
    eitri::fs::create_dir_all(b, &dir)
        .map_err(|e| villa::Error::from(e).with_detail(dir.display().to_string()))?;
    let json = serde_json::to_string_pretty(report)
        .map_err(|e| villa::Error::internal("the report is not JSON").with_source(e))?;
    let path = dir.join("fix-report.json");
    eitri::fs::write(b, &path, json)
        .map_err(|e| villa::Error::from(e).with_detail(path.display().to_string()))
}

/// The command line: `fix RULE[,RULE] [-p PACKAGE]... [--root DIR] [--dry-run] [--ship]`.
pub fn cli(b: &saman::Blocking, args: Vec<String>) -> villa::Result<ExitCode> {
    let mut root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let (mut names, mut pkgs, mut dry_run, mut ship) = (Vec::new(), Vec::new(), false, false);
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-p" => pkgs.push(
                it.next()
                    .ok_or_else(|| villa::Error::invalid("fix: -p needs a package"))?,
            ),
            "--root" => {
                root = it
                    .next()
                    .ok_or_else(|| villa::Error::invalid("fix: --root needs a directory"))?
                    .into();
            }
            "--dry-run" => dry_run = true,
            "--ship" => ship = true,
            f if f.starts_with('-') => {
                return Err(villa::Error::invalid(format!("fix: unknown option `{f}`")));
            }
            list => names.extend(list.split(',').map(str::to_owned)),
        }
    }
    if names.is_empty() {
        return Err(villa::Error::invalid(
            "usage: cargo xtask fix RULE[,RULE] [-p PACKAGE]... [--root DIR] [--dry-run] [--ship]",
        ));
    }
    if ship && !pkgs.is_empty() {
        return Err(villa::Error::invalid(
            "fix: --ship names its packages (what the release build builds): no -p",
        ));
    }
    let boxed: Vec<Box<dyn Rule>> = names
        .iter()
        .map(|n| {
            rules::named(n).ok_or_else(|| villa::Error::invalid(format!("fix: unknown rule `{n}`")))
        })
        .collect::<villa::Result<_>>()?;
    let refs: Vec<&dyn Rule> = boxed.iter().map(|r| &**r).collect();
    let report = run_with(b, &refs, &root, &pkgs, dry_run, ship)?;
    annall::out_line(report.text().trim_end());
    if report.fails(dry_run) {
        Ok(ExitCode::from(1))
    } else {
        Ok(ExitCode::SUCCESS)
    }
}
