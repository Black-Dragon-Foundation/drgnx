//! Toolchain presets as data (`docs/guide/job-packs.md`, "Presets"). A preset is one TOML file that fills in a
//! toolchain's defaults for a stage: the commands its image needs, the build-output folders it writes and how a
//! borrowed folder reaches the tool, its caches, where `{jobs}` goes, how its units are listed and selected, and how its
//! results are read. Nothing here names a language or a tool: every name is in the files (`presets/`, embedded) or in
//! the project's own `.drgnx/presets/`. Pure: it reads text, never a file.
//!
//! - A stage's own fields override its preset's, field by field ([`ResolvedStage`]).
//! - The preset enters the stage's key as resolved: a preset change is a key change.
//! - A project preset of the same name wins over the built-in one.

use forseti::Canon;
use toml_edit::{Document, Item};

use crate::jobs::{
    Cx, LintError, collect_strings, command_placeholders, env_pairs, env_values, placeholders,
    strings, tool_name,
};

#[path = "../presets/builtin.rs"]
mod builtin_files;
mod resolved;
pub use resolved::ResolvedStage;
pub(crate) use resolved::words;

/// The output declarations are `forseti`'s: they ride in the job's `Derived` to the runner.
pub use forseti::{OutputDecl, Point, PruneDecl, Reuse, TrimDecl};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheDecl {
    pub name: String,
    /// `compiler`, `packages` or `other`.
    pub kind: String,
    pub env: Vec<(String, String)>,
    /// `size-env`: the variable that sets the tool's own size limit (`SCCACHE_CACHE_SIZE`, `CCACHE_MAXSIZE`); the runner
    /// sets it to the cache's budget.
    pub size_env: Option<String>,
    /// `sharing`: `locked` for a cache that two jobs may not write at once (Gradle's user home, Maven's repository). None:
    /// shared. Scheduling only: not in the key.
    pub sharing: Option<String>,
    /// `tool`: the program that the cache needs in the image (`sccache`). A stage has such a cache only when it names it, and
    /// its image is then checked for the program.
    pub tool: Option<String>,
}

/// Where `{jobs}` goes when neither the stage's `run` nor its `env` names it. A preset with `jobserver` gives no count.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobsDecl {
    /// `jobs-env`: the variables that the tool reads its count from (one name or a list).
    pub env: Vec<String>,
    /// `jobs-flag`: words added to the stage's command, for a tool whose every command takes them.
    pub flag: Vec<String>,
}

/// The readers that turn a tool's own listing into units: the named plugins of `units`.
pub use crate::units::Reader;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitsDecl {
    pub command: Vec<String>,
    pub reader: Reader,
    /// A selector dialect (`forseti::dialect::by_name`: a name, or `args:TEMPLATE`).
    pub dialect: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResultsDecl {
    pub parser: Option<String>,
    /// The report's path, where the tool writes one.
    pub report: Option<String>,
    /// `compile-errors`: plain substrings of the last line of a red job's output when the tree does not compile
    /// (`forseti::classify::last_line_says`). Never in the key: they only say why a job is red.
    pub compile_errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preset {
    pub name: String,
    /// `tools`: the programs that every stage of the preset needs in its image. A stage's own `tools` replaces them.
    pub tools: Vec<String>,
    /// Environment every stage of the preset gets (a stage's own `env` wins).
    pub env: Vec<(String, String)>,
    pub outputs: Vec<OutputDecl>,
    pub caches: Vec<CacheDecl>,
    pub jobs: JobsDecl,
    pub units: Option<UnitsDecl>,
    pub results: ResultsDecl,
    /// How `peaks` names the unit a process works on: a regex over its joined argv, whose non-empty groups joined by
    /// `:` are the unit (`--crate-name (\S+)`); none: its first path argument.
    pub unit_from_argv: Option<String>,
    /// `jobserver`: the stages of this preset take part in the machine's jobserver (their `Derived::jobserver`): the
    /// runner gives them its fifo and `MAKEFLAGS`, and leaves out the `-j {jobs}` that would make the tool ignore it.
    /// Scheduling only: not in the key.
    pub jobserver: bool,
    /// `used-report`: the shell script that makes a stage with `prune = true` write the list its output's `trim.prune`
    /// reads (`used`): it runs the stage's own command as its arguments (`bash -c SCRIPT bash RUN…`), and the tool's
    /// report of every unit it used, fresh ones too, ends in that file ([`crate::used`]). Scheduling only: not in the key
    /// of its own (the wrapped `run` is).
    pub used_report: Option<String>,
    /// `fresh-only`: the shell script for a stage that starts from a build and may not compile (`bash -c SCRIPT bash
    /// RUN…` with `DRGNX_NO_COMPILE=1`): it stops the tool at the first unit that is not fresh, and its last line names
    /// that unit and why. Without the variable it only runs the command. Scheduling only: not in the key.
    pub fresh_only: Option<String>,
    /// The `[fetch]` table: how a stage with `deps` gets this ecosystem's packages offline (none: no `deps`).
    pub fetch: Option<FetchDecl>,
    /// The `[trace]` table: how a recording maps to units (recorded keys). None: a stage of this preset is not traced.
    pub trace: Option<forseti::recorded::TraceTables>,
    /// The `[unit-keys]` table: what a stage with `keys = "output"` needs of this toolchain. None: no stage of this preset
    /// has output keys.
    pub unit_keys: Option<UnitKeys>,
    /// The words of the file that are still accepted and that no program reads ([`JobPack::notes`]).
    pub notes: Vec<LintError>,
    /// The commands and variables that a runner would refuse: a check that uses a stage of this preset is refused with them.
    pub refusals: Vec<LintError>,
}

/// A preset's `[unit-keys]` table (docs/guide/job-packs.md, "Output keys"): facts about the toolchain, with no project
/// logic in the runner. The preset names how the programs of the build are listed and how a test process gets the view in
/// front of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitKeys {
    /// A command that runs after the build in the same container and prints `UNIT<TAB>KIND<TAB>PATH` lines (KIND is `test`,
    /// `bin` or `out`).
    pub executables: Vec<String>,
    /// The path in the job (`{out:NAME}/…`) that `executables` writes for the run step. The runner removes it before the
    /// build: an output folder is lent warm, with the lists of an earlier job of another tree. None: it writes nothing.
    pub lists: Option<String>,
    /// The tree files that steer every test of the stage: in every unit's view and key.
    pub stage_files: Vec<String>,
    /// How the view program is put in front of each test process.
    pub view_hook: ViewHook,
    /// The arguments of a listing of tests: the view program checks the program and runs it with no view.
    pub view_skip_args: Vec<String>,
}

/// How the view program is put in front of a test process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewHook {
    /// The tool starts each test as `RUNNER EXE ARGS`, where RUNNER is the value of an environment variable, by the
    /// target architecture (`x86_64`, `aarch64`) to the variable's name.
    Env(std::collections::BTreeMap<String, String>),
}

impl Default for ViewHook {
    fn default() -> Self {
        ViewHook::Env(Default::default())
    }
}

/// A preset's `[fetch]` table (docs/guide/job-packs.md, "Presets"): the fetch artifact `deps-<preset>` and how a stage
/// uses it. In `use-env` and `prepare`, `{art}` is the used artifact's folder in the stage (the pack reader writes it as
/// `{art:deps-<preset>}`). `{out}` in `steps` and `fetch-env` is the fetch's own output folder: what a fetch writes
/// there is the artifact.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FetchDecl {
    /// `vendor` (unpacked sources, read in place) or `cache` (the tool's own cache, with an offline `prepare`).
    pub shape: String,
    /// The files that fix what to fetch (globs), the paths the tool needs to exist as empty files, and the files that
    /// change how the tool behaves.
    pub pins: Vec<String>,
    pub tree: Vec<String>,
    pub config: Vec<String>,
    /// The network the fetch gets (`host:port`).
    pub hosts: Vec<String>,
    /// `net-errors`: plain substrings that a line of the tool's output holds when the network failed it (no name, no
    /// route, a time-out, a reset, a TLS fault). A failed step whose output tail has such a line ends `infra: network`,
    /// not red: a red fetch is final for its key, a network fault is not ([`forseti::classify::fetch_network`]).
    pub net_errors: Vec<String>,
    /// The fetch's commands and environment. A fetch writes `{out}`, the artifact's own folder: all of it is kept.
    pub steps: Vec<Vec<String>>,
    pub fetch_env: Vec<(String, String)>,
    /// How a stage mounts it (`ro` or `cow`), where in the stage's tree (none: its own place), its environment and the
    /// commands it runs before its own.
    pub use_mode: String,
    pub use_at: Option<String>,
    pub use_env: Vec<(String, String)>,
    pub prepare: Vec<Vec<String>>,
    /// Who checks the pins (a word for the docs and `jobs pack show`), or `none`.
    pub pinned: Option<String>,
    /// The names of the files this ecosystem keeps what it resolved in (cargo: `Cargo.lock`), and the fetch's commands
    /// that may resolve them on the fetch's own copy of the tree (`steps` insist that they are current). A stage whose
    /// `writes` name such a file gets the artifact of these `resolve-steps`, `deps-<preset>-resolve`, not the locked one
    /// (its lock is stale: that is why it runs). Empty: the preset has no such stage.
    pub lock_files: Vec<String>,
    pub resolve_steps: Vec<Vec<String>>,
    /// The resolving fetch's own `pins`, `config` and `tree` (`resolve-pins`, …): it reads more than the locked one (cargo:
    /// `cargo vendor` reads the manifests, the config and the target files; the locked fetch only unpacks the lock's
    /// list, so only the locks are its key). Empty: the same as the locked fetch's.
    pub resolve_pins: Vec<String>,
    pub resolve_config: Vec<String>,
    pub resolve_tree: Vec<String>,
    /// How the lock file is a graph of records: an entry's `closure` is a walk of it ([`crate::closure`]). None: the
    /// preset has no such lock, and no entry may name a `closure`.
    pub closure: Option<crate::closure::ClosureDecl>,
    /// How the lock files are a list of downloads (`[fetch.list]`, [`crate::list`]): the hub makes the fetch's list from
    /// them, and the runner downloads it before the `steps`. None: the fetch has only its `steps`.
    pub list: Option<crate::list::ListDecl>,
}

const TOP: &[&str] = &[
    "name",
    "tools",
    "env",
    "jobs-env",
    "jobs-flag",
    "outputs",
    "caches",
    "units",
    "results",
    "unit-from-argv",
    "jobserver",
    "used-report",
    "fresh-only",
    "fetch",
    "trace",
    "unit-keys",
];
const UNIT_KEYS: &[&str] = &[
    "executables",
    "lists",
    "stage-files",
    "view-hook",
    "view-skip-args",
];
const VIEW_HOOK: &[&str] = &["env"];
const TRACE: &[&str] = &[
    "exec-units",
    "compile-units",
    "unit-edges",
    "compile-from-argv",
    "build-script-from-exe",
    "compile-exe",
    "probe-roots",
    "rerun-if-changed",
    "build-step",
];
const FETCH: &[&str] = &[
    "shape",
    "pins",
    "tree",
    "config",
    "hosts",
    "net-errors",
    "steps",
    "fetch-env",
    "use",
    "use-env",
    "prepare",
    "pinned",
    "lock-files",
    "resolve-steps",
    "resolve-pins",
    "resolve-config",
    "resolve-tree",
    "closure",
    "list",
];
const FETCH_CLOSURE: &[&str] = &[
    "file", "array", "name", "version", "edges", "external", "identity",
];
const FETCH_LIST: &[&str] = &[
    "files", "array", "name", "version", "source", "registry", "checksum", "line",
];
const FETCH_USE: &[&str] = &["mode", "at"];
const OUTPUT: &[&str] = &["path", "point", "mtime", "reuse", "trim"];
const POINT: &[&str] = &["env", "flag", "mount"];
const TRIM: &[&str] = &["prune"];
const PRUNE: &[&str] = &["used", "key", "dirs"];
const CACHE: &[&str] = &["kind", "env", "size-env", "sharing", "tool"];
const UNITS: &[&str] = &["command", "reader", "dialect"];
const RESULTS: &[&str] = &["parser", "report", "pass-exits", "compile-errors"];
/// Why `name` of `[units]` and `unit` of `[results]` are refused: no key changes the rule for a row's unit.
const UNIT_RULE: &str =
    "no program reads it: a row's unit is always the text before `::` in its name; remove it";
const CACHE_KINDS: &[&str] = &["compiler", "packages", "other"];

/// The preset TEXT (FILE's content) declares, or every refusal with its line. NAME is the file's stem; a `name` key
/// must equal it.
pub fn parse(text: &str, file: &str, name: &str) -> Result<Preset, Vec<LintError>> {
    let mut cx = Cx {
        file,
        text,
        errs: vec![],
        notes: vec![],
        refusals: vec![],
    };
    let doc = match Document::parse(text.to_string()) {
        Ok(d) => d,
        Err(e) => {
            cx.err(e.span(), e.message().to_string());
            return Err(cx.errs);
        }
    };
    let root = doc.as_table();
    cx.keys(root, &[TOP], "the preset");
    if let Some(n) = root.get("name")
        && n.as_str() != Some(name)
    {
        cx.err(
            n.span(),
            format!("`name` must be the file's name, `{name}`"),
        );
    }
    let list = |cx: &mut Cx, k: &str| root.get(k).map(|i| strings(cx, i, k)).unwrap_or_default();
    let jobserver = match root.get("jobserver") {
        None => false,
        Some(j) => j.as_bool().unwrap_or_else(|| {
            cx.err(j.span(), "`jobserver` is `true` or `false`");
            false
        }),
    };
    let mut p = Preset {
        name: name.to_string(),
        tools: list(&mut cx, "tools"),
        env: root
            .get("env")
            .map(|i| env_pairs(&mut cx, i, "env"))
            .unwrap_or_default(),
        outputs: vec![],
        caches: vec![],
        jobs: JobsDecl {
            env: match root.get("jobs-env") {
                Some(i) if i.as_str().is_some() => {
                    word(&mut cx, root, "jobs-env").into_iter().collect()
                }
                _ => list(&mut cx, "jobs-env"),
            },
            flag: list(&mut cx, "jobs-flag"),
        },
        units: None,
        results: ResultsDecl::default(),
        unit_from_argv: word(&mut cx, root, "unit-from-argv"),
        jobserver,
        used_report: word(&mut cx, root, "used-report"),
        fresh_only: word(&mut cx, root, "fresh-only"),
        fetch: None,
        trace: None,
        unit_keys: None,
        notes: vec![],
        refusals: vec![],
    };
    if let Some(t) = root.get("outputs").and_then(|i| i.as_table_like()) {
        for (n, item) in t.iter() {
            if let Some(o) = output(&mut cx, n, item) {
                p.outputs.push(o);
            }
        }
    }
    if let Some(t) = root.get("caches").and_then(|i| i.as_table_like()) {
        for (n, item) in t.iter() {
            let Some(c) = item.as_table_like() else {
                continue;
            };
            cx.keys(c, &[CACHE], "a preset cache");
            let kind = c.get("kind").and_then(|k| k.as_str()).unwrap_or("other");
            if !CACHE_KINDS.contains(&kind) {
                cx.err(
                    c.get("kind").and_then(|k| k.span()),
                    "`kind` is compiler, packages or other",
                );
            }
            let size_env = c.get("size-env");
            if let Some(s) = size_env
                && s.as_str().is_none()
            {
                cx.err(
                    s.span(),
                    "`size-env` is the name of the variable that sets the tool's own size limit",
                );
            }
            p.caches.push(CacheDecl {
                name: n.to_string(),
                kind: kind.to_string(),
                env: c
                    .get("env")
                    .map(|i| env_pairs(&mut cx, i, "env"))
                    .unwrap_or_default(),
                size_env: size_env.and_then(|s| s.as_str()).map(String::from),
                sharing: word(&mut cx, c, "sharing").filter(|s| {
                    let known = forseti::caches::Sharing::parse(s).is_some();
                    if !known {
                        cx.err(
                            c.get("sharing").and_then(|s| s.span()),
                            "`sharing` is shared, locked or private",
                        );
                    }
                    known
                }),
                tool: word(&mut cx, c, "tool")
                    .filter(|t| program(&mut cx, c.get("tool"), "tool", t)),
            });
        }
    }
    if let Some(u) = root.get("units").and_then(|i| i.as_table_like()) {
        cx.keys(u, &[UNITS, &["name"]], "`[units]`");
        unread_units_keys(&mut cx, u);
        let reader = u.get("reader").and_then(|r| r.as_str());
        match reader.and_then(Reader::parse) {
            Some(reader) => {
                let dialect = u.get("dialect").and_then(|d| d.as_str());
                if let Some(d) = dialect
                    && forseti::dialect::by_name(d).is_err()
                {
                    cx.err(
                        u.get("dialect").and_then(|d| d.span()),
                        format!("no selector dialect `{d}`"),
                    );
                }
                p.units = Some(UnitsDecl {
                    command: u
                        .get("command")
                        .map(|i| strings(&mut cx, i, "command"))
                        .unwrap_or_default(),
                    reader,
                    dialect: dialect.map(String::from),
                });
            }
            None => cx.err(
                u.get("reader").and_then(|r| r.span()),
                Reader::refusal(reader.unwrap_or("")),
            ),
        }
    }
    if let Some(r) = root.get("results").and_then(|i| i.as_table_like()) {
        if let Some((k, _)) = r.get_key_value("unit") {
            cx.refuse(k.span(), format!("`unit` of `[results]`: {UNIT_RULE}"));
        }
        cx.keys(r, &[RESULTS, &["unit"]], "`[results]`");
        let s = |k: &str| r.get(k).and_then(|v| v.as_str()).map(String::from);
        p.results = ResultsDecl {
            parser: s("parser"),
            report: s("report"),
            compile_errors: r
                .get("compile-errors")
                .map(|i| strings(&mut cx, i, "compile-errors"))
                .unwrap_or_default(),
        };
        if let Some(v) = r.get("pass-exits") {
            cx.err(
                v.span(),
                "`pass-exits` is no longer read, remove it: an exit code for \"no tests\" is no pass"
                    .to_string(),
            );
        }
        if let Some(parser) = &p.results.parser
            && !crate::jobs::PARSERS.contains(&parser.split(':').next().unwrap_or(""))
        {
            cx.err(
                r.get("parser").and_then(|v| v.span()),
                crate::jobs::parser_refusal(parser),
            );
        }
    }
    if let Some(f) = root.get("fetch") {
        p.fetch = fetch_decl(&mut cx, f);
    }
    if let Some(t) = root.get("trace") {
        p.trace = trace_decl(&mut cx, t);
    }
    if let Some(u) = root.get("unit-keys") {
        p.unit_keys = unit_keys_decl(&mut cx, u);
    }
    commands_placeholders(&mut cx, root);
    if cx.errs.is_empty() {
        p.notes = cx.notes;
        p.refusals = cx.refusals.into_iter().map(|r| r.error).collect();
        Ok(p)
    } else {
        Err(cx.all())
    }
}

/// Refuses, in each command of the preset ROOT, the placeholders that the runner would refuse. A bare `{art}` is the
/// fetch artifact's folder in `prepare` only: `deps` replaces it with `{art:deps-PRESET}` in the stage.
fn commands_placeholders(cx: &mut Cx, root: &toml_edit::Table) {
    for script in ["used-report", "fresh-only"] {
        if let Some(i) = root.get(script) {
            command_placeholders(cx, i, false);
        }
    }
    for (table, key) in [
        ("units", "command"),
        ("unit-keys", "executables"),
        ("trace", "exec-units"),
        ("trace", "compile-units"),
        ("trace", "unit-edges"),
        ("fetch", "steps"),
        ("fetch", "resolve-steps"),
    ] {
        if let Some(i) = root.get(table).and_then(|t| t.as_table_like()?.get(key)) {
            command_placeholders(cx, i, table == "fetch");
        }
    }
    if let Some(i) = root
        .get("fetch")
        .and_then(|t| t.as_table_like()?.get("prepare"))
    {
        let mut all = vec![];
        collect_strings(i, &mut all);
        for s in all {
            let s = s.replace("{art}", "{art:deps}");
            placeholders(cx, i.span(), &s, false, false);
        }
    }
}

/// The word at KEY of T; a value that is no string is refused.
fn word(cx: &mut Cx, t: &dyn toml_edit::TableLike, key: &str) -> Option<String> {
    let item = t.get(key)?;
    if item.as_str().is_none() {
        cx.err(item.span(), format!("`{key}` is a string"));
    }
    item.as_str().map(String::from)
}

/// Whether NAME (at KEY, the value ITEM) is a program that the toolcheck can look up; it is refused when not.
fn program(cx: &mut Cx, item: Option<&Item>, key: &str, name: &str) -> bool {
    let ok = tool_name(name);
    if !ok {
        cx.err(
            item.and_then(|i| i.span()),
            format!("`{key}` names a program on a path: `{name}` is not a program name"),
        );
    }
    ok
}

/// The keys of the units table U (a preset's or a stage's) that no program reads: `name` is refused. A stage's table was
/// never checked, so another unknown word there is a note, no refusal.
pub(crate) fn unread_units_keys(cx: &mut Cx, u: &dyn toml_edit::TableLike) {
    for (k, _) in u.iter().filter(|(k, _)| !UNITS.contains(k)) {
        let span = u.get_key_value(k).and_then(|(key, _)| key.span());
        match k {
            "name" => cx.refuse(span, format!("`name` of the units: {UNIT_RULE}")),
            _ => cx.note(
                span,
                format!("`{k}` of the units: no program reads it; remove it"),
            ),
        }
    }
}

/// A list of argv lists (`steps`, `prepare`).
fn argvs(cx: &mut Cx, item: &Item, key: &str) -> Vec<Vec<String>> {
    let Some(a) = item.as_array() else {
        cx.err(item.span(), format!("`{key}` is a list of argv lists"));
        return vec![];
    };
    a.iter()
        .map(|v| match v.as_array() {
            Some(inner) => inner
                .iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect(),
            None => {
                cx.err(v.span(), format!("`{key}` is a list of argv lists"));
                vec![]
            }
        })
        .collect()
}

/// A preset's `[unit-keys]` table: `executables` (a command), `lists`, `stage-files`, `view-hook` and `view-skip-args`.
fn unit_keys_decl(cx: &mut Cx, item: &Item) -> Option<UnitKeys> {
    let Some(t) = item.as_table_like() else {
        cx.err(item.span(), "`unit-keys` is a table");
        return None;
    };
    cx.keys(t, &[UNIT_KEYS], "`[unit-keys]`");
    let list = |cx: &mut Cx, k: &str| t.get(k).map(|i| strings(cx, i, k)).unwrap_or_default();
    let executables = list(cx, "executables");
    let stage_files = list(cx, "stage-files");
    let view_skip_args = list(cx, "view-skip-args");
    let lists = t.get("lists").and_then(|i| {
        // the runner removes this path: a folder below an output, never an output itself or a path of the tree
        let path = i.as_str().filter(|p| {
            p.strip_prefix("{out:")
                .and_then(|p| p.split_once("}/"))
                .is_some_and(|(_, below)| {
                    below
                        .split('/')
                        .all(|part| !part.is_empty() && part != "." && part != "..")
                })
        });
        if path.is_none() {
            cx.err(
                i.span(),
                "`lists` is a path below an output: \"{out:NAME}/FOLDER\"",
            );
        }
        path.map(str::to_string)
    });
    let mut hook = std::collections::BTreeMap::new();
    let hook_span = t.get("view-hook").and_then(|h| h.span()).or(item.span());
    match t.get("view-hook").and_then(|h| h.as_table_like()) {
        Some(h) => {
            cx.keys(h, &[VIEW_HOOK], "`view-hook`");
            match h.get("env").and_then(|e| e.as_table_like()) {
                Some(env) => {
                    for (arch, v) in env.iter() {
                        match v.as_str() {
                            Some(var) if !var.is_empty() => {
                                hook.insert(arch.to_string(), var.to_string());
                            }
                            _ => cx.err(
                                v.span(),
                                "a `view-hook` variable is the name of an environment variable",
                            ),
                        }
                    }
                }
                None => cx.err(
                    hook_span.clone(),
                    "`view-hook` is `{ env = { ARCH = VARIABLE } }`",
                ),
            }
        }
        None => cx.err(
            hook_span.clone(),
            "`[unit-keys]` needs `view-hook = { env = { ARCH = VARIABLE } }`",
        ),
    }
    if hook.is_empty() {
        cx.err(
            hook_span,
            "`view-hook` names a variable for at least one architecture",
        );
    }
    if executables.is_empty() {
        cx.err(
            item.span(),
            "`[unit-keys]` needs `executables`, the command that lists the programs of the build",
        );
    }
    Some(UnitKeys {
        executables,
        lists,
        stage_files,
        view_hook: ViewHook::Env(hook),
        view_skip_args,
    })
}

/// A preset's `[trace]` table: three table commands and five patterns; every key is needed.
fn trace_decl(cx: &mut Cx, item: &Item) -> Option<forseti::recorded::TraceTables> {
    let Some(t) = item.as_table_like() else {
        cx.err(item.span(), "`trace` is a table");
        return None;
    };
    cx.keys(t, &[TRACE], "`[trace]`");
    let mut missing = false;
    let mut cmd = |cx: &mut Cx, k: &str| {
        let v = t.get(k).map(|i| strings(cx, i, k)).unwrap_or_default();
        missing |= v.is_empty();
        v
    };
    let (exec_units, compile_units, unit_edges) = (
        cmd(cx, "exec-units"),
        cmd(cx, "compile-units"),
        cmd(cx, "unit-edges"),
    );
    let mut pat = |k: &str| {
        let v = t
            .get(k)
            .and_then(|i| i.as_str())
            .map(String::from)
            .unwrap_or_default();
        missing |= v.is_empty();
        v
    };
    let out = forseti::recorded::TraceTables {
        exec_units,
        compile_units,
        unit_edges,
        compile_from_argv: pat("compile-from-argv"),
        build_script_from_exe: pat("build-script-from-exe"),
        // optional: a preset without it counts any program that matches the argv pattern
        compile_exe: t
            .get("compile-exe")
            .and_then(|i| i.as_str())
            .map(String::from)
            .unwrap_or_default(),
        probe_roots: t
            .get("probe-roots")
            .map(|i| strings(cx, i, "probe-roots"))
            .unwrap_or_default(),
        rerun_if_changed: pat("rerun-if-changed"),
        build_step: pat("build-step"),
    };
    if missing {
        cx.err(
            item.span(),
            "`[trace]` needs every key: exec-units, compile-units, unit-edges (commands) and compile-from-argv, build-script-from-exe, rerun-if-changed, build-step (patterns)",
        );
        return None;
    }
    Some(out)
}

fn fetch_decl(cx: &mut Cx, item: &Item) -> Option<FetchDecl> {
    let t = item.as_table_like()?;
    cx.keys(t, &[FETCH], "`[fetch]`");
    let list = |cx: &mut Cx, k: &str| t.get(k).map(|i| strings(cx, i, k)).unwrap_or_default();
    let shape = t.get("shape").and_then(|s| s.as_str()).unwrap_or("");
    if !matches!(shape, "vendor" | "cache") {
        cx.err(
            t.get("shape").and_then(|s| s.span()).or(item.span()),
            "`shape` is \"vendor\" or \"cache\"",
        );
    }
    let (mut use_mode, mut use_at) = ("ro".to_string(), None);
    if let Some(u) = t.get("use").and_then(|u| u.as_table_like()) {
        cx.keys(u, &[FETCH_USE], "`use`");
        if let Some(m) = u.get("mode") {
            match m.as_str() {
                Some(m @ ("ro" | "cow")) => use_mode = m.to_string(),
                _ => cx.err(m.span(), "`mode` is \"ro\" or \"cow\""),
            }
        }
        use_at = u.get("at").and_then(|a| a.as_str()).map(String::from);
    }
    Some(FetchDecl {
        shape: shape.to_string(),
        pins: list(cx, "pins"),
        tree: list(cx, "tree"),
        config: list(cx, "config"),
        hosts: list(cx, "hosts"),
        net_errors: list(cx, "net-errors"),
        steps: t
            .get("steps")
            .map(|i| argvs(cx, i, "steps"))
            .unwrap_or_default(),
        fetch_env: t
            .get("fetch-env")
            .map(|i| env_pairs(cx, i, "fetch-env"))
            .unwrap_or_default(),
        use_mode,
        use_at,
        use_env: t
            .get("use-env")
            .map(|i| env_values(cx, i, "use-env"))
            .unwrap_or_default(),
        prepare: t
            .get("prepare")
            .map(|i| argvs(cx, i, "prepare"))
            .unwrap_or_default(),
        pinned: t.get("pinned").and_then(|p| p.as_str()).map(String::from),
        lock_files: list(cx, "lock-files"),
        resolve_steps: t
            .get("resolve-steps")
            .map(|i| argvs(cx, i, "resolve-steps"))
            .unwrap_or_default(),
        resolve_pins: list(cx, "resolve-pins"),
        resolve_config: list(cx, "resolve-config"),
        resolve_tree: list(cx, "resolve-tree"),
        closure: t.get("closure").and_then(|c| closure_decl(cx, c)),
        list: t.get("list").and_then(|l| list_decl(cx, l)),
    })
}

/// A preset's `[fetch.list]`: every key is one word but `files`, a list of globs.
fn list_decl(cx: &mut Cx, item: &Item) -> Option<crate::list::ListDecl> {
    let t = item.as_table_like()?;
    cx.keys(t, &[FETCH_LIST], "`[fetch.list]`");
    let word = |cx: &mut Cx, k: &str| match t.get(k).and_then(|v| v.as_str()) {
        Some(w) if !w.is_empty() => w.to_string(),
        _ => {
            cx.err(
                t.get(k).and_then(|v| v.span()).or(item.span()),
                format!("`[fetch.list]` needs `{k}`, a word"),
            );
            String::new()
        }
    };
    Some(crate::list::ListDecl {
        files: t
            .get("files")
            .map(|i| strings(cx, i, "files"))
            .unwrap_or_default(),
        array: word(cx, "array"),
        name: word(cx, "name"),
        version: word(cx, "version"),
        source: word(cx, "source"),
        registry: word(cx, "registry"),
        checksum: word(cx, "checksum"),
        line: word(cx, "line"),
    })
}

/// A preset's `[fetch.closure]`: every key but `identity` is one word, `identity` is a list of words.
fn closure_decl(cx: &mut Cx, item: &Item) -> Option<crate::closure::ClosureDecl> {
    let t = item.as_table_like()?;
    cx.keys(t, &[FETCH_CLOSURE], "`[fetch.closure]`");
    let word = |cx: &mut Cx, k: &str| match t.get(k).and_then(|v| v.as_str()) {
        Some(w) if !w.is_empty() => w.to_string(),
        _ => {
            cx.err(
                t.get(k).and_then(|v| v.span()).or(item.span()),
                format!("`[fetch.closure]` needs `{k}`, a word"),
            );
            String::new()
        }
    };
    let d = crate::closure::ClosureDecl {
        file: word(cx, "file"),
        array: word(cx, "array"),
        name: word(cx, "name"),
        version: word(cx, "version"),
        edges: word(cx, "edges"),
        external: word(cx, "external"),
        identity: t
            .get("identity")
            .map(|i| strings(cx, i, "identity"))
            .unwrap_or_default(),
    };
    Some(d)
}

fn output(cx: &mut Cx, name: &str, item: &Item) -> Option<OutputDecl> {
    let t = item.as_table_like()?;
    cx.keys(t, &[OUTPUT], "a preset output");
    let path = t.get("path").and_then(|p| p.as_str());
    let Some(path) = path else {
        cx.err(item.span(), "an output needs a `path`");
        return None;
    };
    let point = match t.get("point").and_then(|p| p.as_table_like()) {
        Some(pt) => {
            cx.keys(pt, &[POINT], "`point`");
            if let Some(v) = pt.get("env").and_then(|v| v.as_str()) {
                Point::Env(v.to_string())
            } else if let Some(f) = pt.get("flag") {
                Point::Flag(strings(cx, f, "point.flag"))
            } else if pt.get("mount").and_then(|m| m.as_bool()) == Some(true) {
                Point::Mount
            } else {
                cx.err(
                    item.span(),
                    "`point` is `{ env = NAME }`, `{ flag = [..] }` or `{ mount = true }`",
                );
                return None;
            }
        }
        None => {
            cx.err(item.span(), "an output needs a `point`");
            return None;
        }
    };
    let reuse = match t.get("reuse") {
        None => Reuse::Always,
        Some(r) if r.as_str() == Some("always") => Reuse::Always,
        Some(r) => match r.as_table_like().and_then(|l| l.get("lock")) {
            Some(l) => Reuse::Lock(strings(cx, l, "reuse.lock")),
            None => {
                cx.err(r.span(), "`reuse` is \"always\" or `{ lock = [files] }`");
                return None;
            }
        },
    };
    let mut trim = TrimDecl::default();
    if let Some(tr) = t.get("trim").and_then(|x| x.as_table_like()) {
        cx.keys(tr, &[TRIM], "`trim`");
        if let Some(pr) = tr.get("prune") {
            trim.prune = prune(cx, pr);
        }
    }
    Some(OutputDecl {
        name: name.to_string(),
        path: path.to_string(),
        point,
        mtime: t.get("mtime").and_then(|m| m.as_bool()).unwrap_or(false),
        reuse,
        trim,
    })
}

/// `trim.prune = { used = FILE, key = REGEX, dirs = [..] }`: all three are needed (the runner removes only what a list the
/// job wrote does not name, so a half-named rule would remove by a guess).
fn prune(cx: &mut Cx, item: &Item) -> Option<PruneDecl> {
    let t = item.as_table_like()?;
    cx.keys(t, &[PRUNE], "`trim.prune`");
    let used = t.get("used").and_then(|v| v.as_str());
    let key = t.get("key").and_then(|v| v.as_str());
    let (Some(used), Some(key)) = (used, key) else {
        cx.err(item.span(), "`trim.prune` needs `used`, `key` and `dirs`");
        return None;
    };
    let dirs = t
        .get("dirs")
        .map(|i| strings(cx, i, "trim.prune.dirs"))
        .unwrap_or_default();
    if dirs.is_empty() {
        cx.err(item.span(), "`trim.prune` needs `used`, `key` and `dirs`");
        return None;
    }
    Some(PruneDecl {
        used: used.to_string(),
        key: key.to_string(),
        dirs,
    })
}

/// The names of the built-in presets.
pub fn builtin_names() -> impl Iterator<Item = &'static str> {
    builtin_files::FILES.iter().map(|(n, _)| *n)
}

/// The text of the built-in preset NAME.
pub fn builtin_text(name: &str) -> Option<&'static str> {
    builtin_files::FILES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, t)| *t)
}

/// The built-in preset NAME (the files are linted by a test, so a broken one reads as missing here).
pub fn builtin(name: &str) -> Option<Preset> {
    parse(builtin_text(name)?, &format!("presets/{name}.toml"), name).ok()
}

/// The units that the stage NAME with `split = "units"` takes from its preset (PRESET), or none when its own table OWN lists
/// them: a listing, its reader and its dialect belong together, so the stage's table replaces the preset's whole. Neither
/// lists units: why the stage is refused.
pub(crate) fn split_units(
    name: &str,
    own: Option<&Canon>,
    preset: Option<&UnitsDecl>,
) -> Result<Option<Canon>, String> {
    let lists = |u: &Canon| {
        matches!(u.get("command"), Some(Canon::List(l)) if !l.is_empty())
            && matches!(u.get("reader"), Some(Canon::Str(_)))
    };
    match (own, preset) {
        (Some(own), _) if lists(own) => Ok(None),
        (None, Some(u)) if !u.command.is_empty() => {
            let mut kv = vec![
                ("command".to_string(), strs(&u.command)),
                ("reader".into(), Canon::Str(u.reader.name().into())),
            ];
            if let Some(d) = &u.dialect {
                kv.push(("dialect".into(), Canon::Str(d.clone())));
            }
            Ok(Some(Canon::Plist(kv)))
        }
        _ => Err(format!(
            "`{name}` has `split = \"units\"` and lists no units: give it `units = {{ command, reader }}`, or a preset \
             whose `[units]` has a `command`"
        )),
    }
}

fn strs(v: &[String]) -> Canon {
    Canon::List(v.iter().map(|s| Canon::Str(s.clone())).collect())
}

fn kvs(v: &[(String, String)]) -> Canon {
    Canon::Plist(
        v.iter()
            .map(|(k, s)| (k.clone(), Canon::Str(s.clone())))
            .collect(),
    )
}

/// The preset as the key reads it: everything that changes what a stage builds. The patterns have no `..`: a field that is
/// not in the key is named here, with why.
fn canon(p: &Preset) -> Canon {
    let Preset {
        name,
        tools,
        env,
        outputs,
        caches,
        jobs: JobsDecl {
            env: jobs_env,
            flag: jobs_flag,
        },
        // a split stage has the table as its own `units`
        units: _,
        results:
            ResultsDecl {
                parser,
                // where the rows are read, not what is built: a pass with rows stays a pass when the path changes
                report: _,
                // why a job is red, not what is built
                compile_errors: _,
            },
        unit_from_argv,
        // scheduling, and what the pack reader puts into the stage's own entry
        jobserver: _,
        used_report: _,
        // put around the command where the job runs
        fresh_only: _,
        fetch: _,
        // the recorder's tables have a digest of their own in the stage's identity
        trace: _,
        // output keys are off until after v1
        unit_keys: _,
        // words for whoever wrote the file
        notes: _,
        // a stage with one never runs
        refusals: _,
    } = p;
    let output = |o: &OutputDecl| {
        let point = match &o.point {
            Point::Env(v) => Canon::Plist(vec![("env".into(), Canon::Str(v.clone()))]),
            Point::Flag(f) => Canon::Plist(vec![("flag".into(), strs(f))]),
            Point::Mount => Canon::Plist(vec![("mount".into(), Canon::Bool(true))]),
        };
        let reuse = match &o.reuse {
            Reuse::Always => Canon::Str("always".into()),
            Reuse::Lock(l) => Canon::Plist(vec![("lock".into(), strs(l))]),
        };
        Canon::Plist(vec![
            ("name".into(), Canon::Str(o.name.clone())),
            ("path".into(), Canon::Str(o.path.clone())),
            ("point".into(), point),
            ("mtime".into(), Canon::Bool(o.mtime)),
            ("reuse".into(), reuse),
        ])
    };
    let mut kv = vec![
        ("name".to_string(), Canon::Str(name.clone())),
        ("tools".into(), strs(tools)),
        ("env".into(), kvs(env)),
        (
            "outputs".into(),
            Canon::List(outputs.iter().map(output).collect()),
        ),
        (
            "caches".into(),
            Canon::List(
                caches
                    .iter()
                    .map(|c| {
                        let CacheDecl {
                            name,
                            kind,
                            env,
                            size_env,
                            // scheduling, and a check of the image
                            sharing: _,
                            tool: _,
                        } = c;
                        let mut kv = vec![
                            ("name".into(), Canon::Str(name.clone())),
                            ("kind".into(), Canon::Str(kind.clone())),
                            ("env".into(), kvs(env)),
                        ];
                        if let Some(s) = size_env {
                            kv.push(("size-env".into(), Canon::Str(s.clone())));
                        }
                        Canon::Plist(kv)
                    })
                    .collect(),
            ),
        ),
        (
            "jobs".into(),
            Canon::Plist(vec![
                (
                    "env".into(),
                    match jobs_env.as_slice() {
                        [] => Canon::Str(String::new()),
                        [one] => Canon::Str(one.clone()),
                        many => strs(many),
                    },
                ),
                ("flag".into(), strs(jobs_flag)),
            ]),
        ),
    ];
    if let Some(parser) = parser {
        kv.push(("parser".into(), Canon::Str(parser.clone())));
    }
    if let Some(u) = unit_from_argv {
        kv.push(("unit-from-argv".into(), Canon::Str(u.clone())));
    }
    Canon::Plist(kv)
}

#[cfg(test)]
mod tests;
