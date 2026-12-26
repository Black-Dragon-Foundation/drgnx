//! The job pack: a project's `.drgnx/jobs.toml` (docs/guide/job-packs.md). Pure: it reads text, never a file.
//!
//! - **Stages** (`[[stage]]`) and **artifacts** (`[[artifact]]`) share their fields ([`FIELDS`]); an artifact adds
//!   `kind`, `keep` and `retain`. A stage word is any word: nothing here names a language, a tool or a project.
//! - **Toolchains** (`[toolchains.NAME]`) are an image by digest or an image artifact; **caches** (`[caches.NAME]`) are
//!   named, runner-side folders; **pipelines** (`[pipelines]`) are lists of stages; **`[gate]`** names the stages that
//!   make a tree green; **`[defaults]`** fills stage fields an entry leaves out.
//! - **Refusals point at file and line.** An unknown key, a timebox without its `why`, a field the product does not
//!   build yet (they say "not built yet (after launch)"), an unknown placeholder, a stage a pipeline or the gate names
//!   but the pack does not have.
//! - [`JobPack::resolve`] gives an entry as the key reads it: the defaults merged under it, its toolchain and caches
//!   inlined (`forseti::artifact`).

use std::ops::Range;

use forseti::Canon;
use toml_edit::{Document, Item, TableLike, Value};

mod flags;
mod output;
mod refusal;
mod trace;

/// The pack's file in a tree.
pub const FILE: &str = ".drgnx/jobs.toml";

/// The folder of the project's own presets in a tree: `NAME.toml` in it is a preset, and a preset holds commands.
pub const PRESETS_DIR: &str = ".drgnx/presets/";

/// Whether PATH (below the tree's root) decides which commands the runners run: the pack, a preset of the project, or
/// their folders themselves (a link or a file at one takes the place of all below it).
pub fn holds_commands(path: &str) -> bool {
    let presets = PRESETS_DIR.trim_end_matches('/');
    path == FILE
        || path == presets
        || FILE
            .rsplit_once('/')
            .is_some_and(|(folder, _)| path == folder)
        || path
            .strip_prefix(PRESETS_DIR)
            .is_some_and(|f| f.ends_with(".toml") && !f.contains('/'))
}

/// The newest schema version this reader knows. Version 2 added the stage keys `trace` and `facts` and the preset's
/// `[trace]` table (recorded keys).
pub const VERSION: i64 = 2;

/// The oldest schema version this reader still takes: the hub reads the present and the previous format, so a pack that
/// was valid one release ago keeps working.
pub const OLDEST: i64 = 1;

/// Every field of a stage, an artifact, a toolchain or a cache (TOML names): `forseti::artifact::FIELDS`, the list the
/// key's property row walks, so a field is added in one place.
pub use forseti::artifact::FIELDS;
pub use output::{load, load_with_output_keys};
pub use refusal::{Of, Refusal};

/// The row parsers a stage may name (`sleipnir::jobs::parse::PARSERS`; a hub row keeps the two equal). `regex` takes
/// its pattern after a `:`.
pub const PARSERS: [&str; 4] = ["exit", "regex", "tap", "junit"];

/// The test-output readers a stage's `progress` may name (`sleipnir::jobs::testrun::READERS`; a hub row keeps the two
/// equal).
pub const PROGRESS: [&str; 1] = ["nextest"];

/// The readers of a compiler cache's `stats` output that a cache may name (`sleipnir::jobs::cachestats::READERS`; a hub
/// row keeps the two equal).
pub const STATS_READERS: [&str; 1] = ["cache-json"];

/// Why the parser P is refused: the removed tool-named parsers say what replaces them.
pub fn parser_refusal(p: &str) -> String {
    if matches!(
        p.split(':').next(),
        Some("libtest" | "libtest-json" | "domr")
    ) {
        format!(
            "the row parser `{p}` is gone: read a test tool's or a project runner's output as a JUnit report (`junit`) or \
             by a `regex:PATTERN` over its lines"
        )
    } else {
        format!(
            "no row parser `{p}` (the parsers are {})",
            PARSERS.join(", ")
        )
    }
}

pub(crate) const TOP: &[&str] = &[
    "jobs",
    "project",
    "toolchains",
    "caches",
    "stage",
    "artifact",
    "pipelines",
    "gate",
    "defaults",
    "policy-files",
    "default-pipeline",
    "tools",
];
pub(crate) const STAGE_ONLY: &[&str] = &[
    "trace",
    "facts",
    "host",
    "split",
    "preset",
    "outputs-pool",
    "outputs-share",
    "outputs-from",
    "may-build",
    "tmp",
    "split-select",
    "keep-going",
    "scope-from",
    "scope-features",
    "compiles",
    "units",
    "key-extra-deps",
    "key-whole-tree",
    "key-global-dirs",
    "key-extra-files",
    "key-paths",
    "wall-min",
    "tools",
    "deps",
    "prune",
    "progress",
    "keys",
    "build",
    "view-extra",
    "view-extra-all",
    "view-git",
];
pub(crate) const ARTIFACT_ONLY: &[&str] = &[
    "trace",
    "kind",
    "keep",
    "retain",
    "path",
    "pins",
    "config",
    "tree",
    "refresh",
    "pinned",
    "closure",
    "key-toolchain",
    "net-errors",
    "after",
];
pub(crate) const TOOLCHAIN: &[&str] = &["image", "env"];
pub(crate) const CACHE: &[&str] = &["kind", "env", "sharing", "budget-gib", "stats"];
/// The keys a stage and an artifact both take besides their fields: the values of each are checked in place.
pub(crate) const ENTRY_EXTRA: &[&str] = &["flaky", "recheck"];
/// The placeholder words that stand alone (`{rows}`) and the ones that name something after a `:` (`{art:NAME}`).
pub(crate) const PLACEHOLDERS: &[&str] = &[
    "rows",
    "src",
    "out",
    "build",
    "jobs",
    "deadline",
    "island",
    "scope",
    "scope-features",
    // a fetch's newest earlier folder of the same entry: only in a fetch's `steps`
    "prev",
];
pub(crate) const NAMED_PLACEHOLDERS: &[&str] = &["art", "cache", "key"];
const STATS: &[&str] = &["command", "reader"];
const EXPECT: &[&str] = &["min-ran", "max-skipped"];
const GATE: &[&str] = &["stages", "max-age"];
/// Keys the product does not build yet: a pack that sets one is refused, saying so. (`flaky`, `recheck`, `kind`,
/// `parser`, `os` and `expect` have values that stay allowed; those are checked in place.)
const RESERVED: &[&str] = &["matrix", "matrices", "sync", "sparse", "shards", "bisect"];
const LATER: &str = "is not built yet (after launch)";
/// Keys that a recording replaces (recorded keys): a pack that sets one is refused, with the message that names the
/// replacement. (`key-paths` and `key-whole-tree` stay for an untraced stage, until the first traced gate passes.)
const GONE: &[(&str, &str)] = &[(
    "record-max-age",
    "`record-max-age` is gone: a pass record has no age limit; for a gate stage whose inputs are not files, use `[gate] max-age`",
)];
/// The keys of a declared key that mean nothing on a traced stage: its keys are the files that each unit read. (An
/// artifact's `inputs` stay.)
const DECLARED_KEYS: &[&str] = &[
    "key-ignore",
    "inputs",
    "key-extra-deps",
    "key-extra-files",
    "key-global-dirs",
    "key-paths",
    "key-whole-tree",
];

/// One refusal: where, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LintError {
    pub file: String,
    pub line: u32,
    pub msg: String,
}

impl std::fmt::Display for LintError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.file, self.line, self.msg)
    }
}

/// How a stage weighs on the machine (memory and IO admission); never part of a key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Class {
    Light,
    #[default]
    Normal,
    IoHeavy,
}

impl Class {
    fn parse(s: &str) -> Option<Class> {
        match s {
            "light" => Some(Class::Light),
            "normal" => Some(Class::Normal),
            "io-heavy" => Some(Class::IoHeavy),
            _ => None,
        }
    }
}

/// Where a toolchain's image comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageSrc {
    /// `name@sha256:…`: by digest, always (the runner's allow-list decides whether it may be pulled).
    Ref(String),
    /// An `image` artifact of the pack, built from the tree's Containerfile.
    Artifact(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolchain {
    pub name: String,
    pub image: ImageSrc,
    pub env: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheDef {
    pub name: String,
    /// `compiler`, `packages` or `other`.
    pub kind: Option<String>,
    pub env: Vec<(String, String)>,
    /// `shared` (default), `locked` or `private`; scheduling only, never in a key.
    pub sharing: Option<String>,
    /// The cache's own budget, GiB; scheduling only.
    pub budget_gib: Option<u64>,
    /// How to read what the cache did for a job; scheduling only (it never changes what a job builds).
    pub stats: Option<StatsDef>,
}

/// A cache's `stats`: the command that prints its counts (run in the job's container after the job) and the reader of
/// its output (one of [`STATS_READERS`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatsDef {
    pub command: Vec<String>,
    pub reader: String,
}

/// A use of an artifact: `ro` (mounted read-only), `seed` (copied into an empty build folder), `image` (the job's image)
/// or `toolchain`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Use {
    pub artifact: String,
    pub how: String,
    /// Where under the job's tree the artifact is mounted (`at`); none: its own place.
    pub at: Option<String>,
    /// Whether the used artifact's key is an input of the entry's key (`key = false` says it is not: the entry's
    /// `closure` is its key, and the artifact must only be there to run).
    pub keyed: bool,
}

/// A stage or an artifact: the typed fields the hub reads, and the whole entry as data under TOML's names (`raw`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// `command` or `image` for an artifact; none for a stage.
    pub kind: Option<String>,
    pub toolchain: Option<String>,
    pub caches: Vec<String>,
    pub uses: Vec<Use>,
    pub needs: Vec<String>,
    pub class: Class,
    pub host: bool,
    pub preset: Option<String>,
    /// The stage's declared outputs are pooled and reused (`outputs-pool`, true unless it says `false`).
    pub outputs_pool: bool,
    /// `outputs-share = "WORD"`: stages with the same word build alike, so the result of one is a start for another
    /// (`build`, `nextest`; `clippy` names its own). Empty: none named, the stage is its own share.
    pub outputs_share: String,
    /// `outputs-mode = "keep" | "scratch"` (keep unless it says `scratch`): the old key, read for one more install with a note.
    /// A scratch stage starts from the newest result of its `outputs-share` and leaves none; a command artifact may say it too.
    pub outputs_mode: forseti::OutputsMode,
    /// `outputs-from = "STAGE"`: the stage starts from the result that STAGE of the same check built, and from no other. It
    /// needs STAGE too ([`JobPack`] adds that at load).
    pub outputs_from: Option<String>,
    /// `may-build = true` beside `outputs-from`: the stage may compile over that result. Without it the runner stops the
    /// stage at the first unit that is not fresh, and it runs one time more as a build.
    pub may_build: bool,
    /// An artifact's `after`: the stages that end before the artifact is built, so the pool folder it views is the one they
    /// left. Each stage that uses the artifact needs them too ([`JobPack`] adds them at load).
    pub after: Vec<String>,
    /// `tmp = "disk"`: the job's `/tmp` is a folder of its job folder, not a tmpfs (no memory, no tmpfs quota).
    pub tmp_disk: bool,
    pub inputs: Vec<String>,
    pub key_ignore: Vec<String>,
    pub outputs: Vec<String>,
    pub split: Option<String>,
    pub parser: Option<String>,
    /// The reader of the stage's test output (`progress`, one of [`PROGRESS`]): its runner tells the hub how far the
    /// run is.
    pub progress: Option<String>,
    pub select: Option<String>,
    /// `hosts` (`host:port`): the network a stage or a fetch artifact gets; none: no network.
    pub hosts: Vec<String>,
    /// A fetch artifact's `pins`, `config` and `tree` (globs) and its `refresh` and `pinned` words.
    pub pins: Vec<String>,
    pub config: Vec<String>,
    pub tree: Vec<String>,
    pub refresh: Option<String>,
    pub pinned: Option<String>,
    /// An artifact's `closure`: the packages (of its preset's lock) that it builds. Its key holds their external
    /// packages and not the whole lock ([`crate::closure`]).
    pub closure: Vec<String>,
    /// How many words the reader put before the stage's own command in `run` (`deps`, `prune`).
    pub wrapped: usize,
    /// `compiles = "WORD"`: stages of one check with the same word compile the same code for the same platform, so when one
    /// does not compile the others stop. Empty: none named. Not in the stage's key.
    pub compiles: String,
    /// The entry as the file wrote it.
    pub raw: Canon,
    /// The line it starts on.
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pipeline {
    pub name: String,
    pub stages: Vec<String>,
}

/// `[gate]`: what "green" means.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Gate {
    pub stages: Vec<String>,
    /// `(stage, seconds)`: a record older than this counts as missing.
    pub max_age: Vec<(String, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobPack {
    pub version: i64,
    pub project: String,
    pub toolchains: Vec<Toolchain>,
    pub caches: Vec<CacheDef>,
    pub artifacts: Vec<Entry>,
    pub stages: Vec<Entry>,
    pub pipelines: Vec<Pipeline>,
    pub gate: Option<Gate>,
    /// `[defaults]`: the stage fields an entry leaves out.
    pub defaults: Canon,
    pub policy_files: Vec<String>,
    /// `default-pipeline`: the pipeline `jobs check` runs when it is given no stage words.
    pub default_pipeline: Option<String>,
    /// `tools`: programs every stage's image must have (a stage's own `tools` add to them).
    pub tools: Vec<String>,
    /// The entries an overlay replaced (stage and artifact names), for `jobs pack show`.
    pub replaced: Vec<String>,
    /// The project's own presets (`.drgnx/presets/`), set by the caller that read them: they win over the built-in
    /// ones by name.
    pub presets: Vec<crate::preset::Preset>,
    /// The words of the file that are still accepted and that no program reads: a later release refuses them.
    pub notes: Vec<LintError>,
    /// What no job can run with, each with whose it is: a check that uses that entry is refused ([`JobPack::refused`]).
    pub refusals: Vec<Refusal>,
}

/// The reading state of one file: its text (for lines) and the refusals so far. A preset file reads with it too.
pub(crate) struct Cx<'a> {
    pub(crate) file: &'a str,
    pub(crate) text: &'a str,
    pub(crate) errs: Vec<LintError>,
    /// What is accepted and not read ([`JobPack::notes`]).
    pub(crate) notes: Vec<LintError>,
    /// What refuses a part of the pack only ([`Cx::refuse`]).
    pub(crate) refusals: Vec<Refusal>,
}

impl Cx<'_> {
    pub(crate) fn note(&mut self, span: Option<Range<usize>>, msg: impl Into<String>) {
        self.notes.push(LintError {
            file: self.file.to_string(),
            line: self.line(span),
            msg: msg.into(),
        });
    }

    pub(crate) fn line(&self, span: Option<Range<usize>>) -> u32 {
        let at = span.map_or(0, |s| s.start).min(self.text.len());
        1 + self.text.as_bytes()[..at]
            .iter()
            .filter(|b| **b == b'\n')
            .count() as u32
    }

    pub(crate) fn err(&mut self, span: Option<Range<usize>>, msg: impl Into<String>) {
        let line = self.line(span);
        self.errs.push(LintError {
            file: self.file.to_string(),
            line,
            msg: msg.into(),
        });
    }

    /// The keys of T that LIST does not allow (reserved ones say so), each at its own line.
    pub(crate) fn keys(&mut self, t: &dyn TableLike, allowed: &[&[&str]], what: &str) {
        for (k, _) in t.iter() {
            if allowed.iter().any(|a| a.contains(&k)) {
                continue;
            }
            let span = t.get_key_value(k).and_then(|(key, _)| key.span());
            if let Some((_, msg)) = GONE.iter().find(|(g, _)| *g == k) {
                self.err(span, (*msg).to_string());
            } else if RESERVED.contains(&k) {
                self.err(span, format!("`{k}` {LATER}"));
            } else {
                self.err(span, format!("unknown key `{k}` in {what}"));
            }
        }
    }
}

fn str_of(item: &Item) -> Option<&str> {
    item.as_str()
}

fn value_canon(cx: &mut Cx, v: &Value) -> Option<Canon> {
    Some(match v {
        Value::String(s) => Canon::Str(s.value().clone()),
        Value::Integer(n) => Canon::Int(*n.value()),
        Value::Boolean(b) => Canon::Bool(*b.value()),
        Value::Array(a) => Canon::List(a.iter().filter_map(|x| value_canon(cx, x)).collect()),
        Value::InlineTable(t) => like_canon(cx, t),
        Value::Float(_) | Value::Datetime(_) => {
            cx.err(
                v.span(),
                "a pack holds strings, integers, booleans, lists and tables only",
            );
            return None;
        }
    })
}

fn like_canon(cx: &mut Cx, t: &dyn TableLike) -> Canon {
    Canon::Plist(
        t.iter()
            .filter_map(|(k, v)| item_canon(cx, v).map(|c| (k.to_string(), c)))
            .collect(),
    )
}

fn item_canon(cx: &mut Cx, item: &Item) -> Option<Canon> {
    match item {
        Item::Value(v) => value_canon(cx, v),
        Item::Table(t) => Some(like_canon(cx, t)),
        Item::ArrayOfTables(a) => Some(Canon::List(a.iter().map(|t| like_canon(cx, t)).collect())),
        Item::None => None,
    }
}

pub(crate) fn strings(cx: &mut Cx, item: &Item, what: &str) -> Vec<String> {
    match item.as_array() {
        Some(a) => a
            .iter()
            .filter_map(|v| match v.as_str() {
                Some(s) => Some(s.to_string()),
                None => {
                    cx.err(v.span(), format!("`{what}` holds strings"));
                    None
                }
            })
            .collect(),
        None => {
            cx.err(item.span(), format!("`{what}` is a list of strings"));
            vec![]
        }
    }
}

/// A table of NAME = "value" whose values are not checked for placeholders: a preset's `use-env`, where a bare `{art}`
/// is the fetch artifact's folder, which `deps` replaces with `{art:deps-PRESET}` in the stage.
pub(crate) fn env_values(cx: &mut Cx, item: &Item, what: &str) -> Vec<(String, String)> {
    let Some(t) = item.as_table_like() else {
        cx.err(
            item.span(),
            format!("`{what}` is a table of NAME = \"value\""),
        );
        return vec![];
    };
    let mut out = vec![];
    for (k, v) in t.iter() {
        match v.as_str() {
            Some(s) => out.push((k.to_string(), s.to_string())),
            None => cx.err(v.span(), format!("`{what}.{k}` is a string")),
        }
    }
    out
}

pub(crate) fn env_pairs(cx: &mut Cx, item: &Item, what: &str) -> Vec<(String, String)> {
    let Some(t) = item.as_table_like() else {
        cx.err(
            item.span(),
            format!("`{what}` is a table of NAME = \"value\""),
        );
        return vec![];
    };
    let mut out = vec![];
    for (k, v) in t.iter() {
        match v.as_str() {
            Some(s) => {
                placeholders(cx, v.span(), s, true, false);
                out.push((k.to_string(), s.to_string()));
            }
            None => cx.err(v.span(), format!("`{what}.{k}` is a string")),
        }
    }
    out
}

/// A `{name}` in S that the entry may not use ([`Cx::refuse`]): unknown names, and the ones that ship later. `{key:NAME}`
/// is allowed only where KEYS_OK (an `env` value), `{prev}` only where PREV_OK (a fetch's `steps`). What is a placeholder
/// is the runner's own rule ([`forseti::placeholder`]).
pub(crate) fn placeholders(
    cx: &mut Cx,
    span: Option<Range<usize>>,
    s: &str,
    keys_ok: bool,
    prev_ok: bool,
) {
    for name in forseti::placeholder::names(s) {
        let head = name.split([':', '.']).next().unwrap_or("");
        match head {
            "prev" if prev_ok => {}
            "prev" => cx.refuse(
                span.clone(),
                "`{prev}` is a fetch's earlier folder: it is allowed only in a fetch artifact's `steps`",
            ),
            h if PLACEHOLDERS.contains(&h) => {}
            "art" | "cache" if name.contains(':') => {}
            "key" if name.contains(':') && keys_ok => {}
            "key" => cx.refuse(span.clone(), "`{key:NAME}` is allowed only in `env`"),
            "cell" | "shard" | "shards" | "input" => {
                cx.refuse(span.clone(), format!("`{{{name}}}` {LATER}"))
            }
            _ => cx.refuse(
                span.clone(),
                format!(
                    "unknown placeholder `{{{name}}}` ({})",
                    forseti::placeholder::literal_way(name)
                ),
            ),
        }
    }
}

/// [`placeholders`] of each string of ITEM, a command that is no `env` value.
pub(crate) fn command_placeholders(cx: &mut Cx, item: &Item, prev_ok: bool) {
    let mut all = vec![];
    collect_strings(item, &mut all);
    for s in all {
        placeholders(cx, item.span(), &s, false, prev_ok);
    }
}

/// `{build}` and a bare `{out}` in S, a stage's string: only an artifact build has a build folder and an output; the
/// runner would refuse the job, so the stage is refused here, at its line.
fn artifact_only(cx: &mut Cx, span: Option<Range<usize>>, s: &str) {
    let used = forseti::placeholder::names(s);
    for name in ["build", "out"] {
        if used.contains(&name) {
            cx.refuse(
                span.clone(),
                format!(
                    "`{{{name}}}` is an artifact build's folder: a stage writes its build output to the outputs its preset \
                     declares (`{{out:NAME}}`, with `preset = \"NAME\"`)"
                ),
            );
        }
    }
}

/// A program name the toolcheck can look up: letters, digits and `._+-`.
pub fn tool_name(t: &str) -> bool {
    !t.is_empty()
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

fn digest_ok(image: &str) -> bool {
    image.rsplit_once("@sha256:").is_some_and(|(n, d)| {
        !n.is_empty() && d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

fn duration_secs(s: &str) -> Option<u64> {
    stund::parse_duration(s).map(|d| d.as_secs())
}

fn toolchain(cx: &mut Cx, name: &str, item: &Item) -> Option<Toolchain> {
    let t = item.as_table_like()?;
    for (k, _) in t.iter() {
        if k == "host-mise" || k == "host_mise" || k == "macos" {
            let span = t.get_key_value(k).and_then(|(key, _)| key.span());
            cx.err(
                span,
                format!("`{k}` is refused: a toolchain is an image by digest or an image artifact"),
            );
        }
    }
    cx.keys(
        t,
        &[TOOLCHAIN, &["host-mise", "host_mise", "macos"]],
        "a toolchain",
    );
    let image = match t.get("image") {
        Some(i) => match (i.as_str(), i.as_table_like()) {
            (Some(s), _) if digest_ok(s) => Some(ImageSrc::Ref(s.to_string())),
            (Some(s), _) => {
                cx.err(
                    i.span(),
                    format!("the image `{s}` must carry a digest (name@sha256:…)"),
                );
                None
            }
            (None, Some(t)) => match t.get("artifact").and_then(str_of) {
                Some(a) => Some(ImageSrc::Artifact(a.to_string())),
                None => {
                    cx.err(
                        i.span(),
                        "an image table names its artifact: { artifact = \"NAME\" }",
                    );
                    None
                }
            },
            _ => {
                cx.err(
                    i.span(),
                    "`image` is a reference with a digest, or { artifact = \"NAME\" }",
                );
                None
            }
        },
        None => {
            cx.err(
                item.span(),
                format!("the toolchain `{name}` has no `image`"),
            );
            None
        }
    }?;
    let env = t
        .get("env")
        .map(|e| env_pairs(cx, e, "env"))
        .unwrap_or_default();
    Some(Toolchain {
        name: name.to_string(),
        image,
        env,
    })
}

fn cache(cx: &mut Cx, name: &str, item: &Item) -> Option<CacheDef> {
    let t = item.as_table_like()?;
    cx.keys(t, &[CACHE], "a cache");
    let env = t
        .get("env")
        .map(|e| env_pairs(cx, e, "env"))
        .unwrap_or_default();
    Some(CacheDef {
        name: name.to_string(),
        kind: t.get("kind").and_then(str_of).map(String::from),
        env,
        sharing: t.get("sharing").and_then(str_of).map(String::from),
        budget_gib: t
            .get("budget-gib")
            .and_then(|v| v.as_integer())
            .and_then(|n| u64::try_from(n).ok()),
        stats: t.get("stats").and_then(|s| stats_def(cx, s)),
    })
}

/// A cache's `stats`: the command that prints its counts and the reader of its output.
fn stats_def(cx: &mut Cx, item: &Item) -> Option<StatsDef> {
    let Some(t) = item.as_table_like() else {
        cx.err(
            item.span(),
            "`stats` is a table: { command = [\"...\"], reader = \"NAME\" }",
        );
        return None;
    };
    cx.keys(t, &[STATS], "a cache's `stats`");
    let command = t
        .get("command")
        .map(|c| strings(cx, c, "command"))
        .unwrap_or_default();
    if command.is_empty() {
        cx.err(
            item.span(),
            "`stats` names its `command`, the argv that prints the counts",
        );
    }
    let reader = t.get("reader").and_then(str_of).map(String::from);
    match &reader {
        None => cx.err(item.span(), "`stats` names its `reader`"),
        Some(r) if !STATS_READERS.contains(&r.as_str()) => cx.err(
            item.span(),
            format!(
                "no stats reader `{r}` (the readers are: {})",
                STATS_READERS.join(", ")
            ),
        ),
        Some(_) => {}
    }
    Some(StatsDef {
        command,
        reader: reader?,
    })
}

/// The fields a stage or an artifact has: the schema's, less what belongs to toolchains and caches alone (each then adds
/// its own: [`STAGE_ONLY`], [`ARTIFACT_ONLY`], and both [`ENTRY_EXTRA`]).
pub(crate) fn entry_fields() -> Vec<&'static str> {
    FIELDS
        .iter()
        .copied()
        .filter(|f| {
            !matches!(
                *f,
                "image"
                    | "setup-image"
                    | "sharing"
                    | "budget-gib"
                    | "image-digest"
                    | "path"
                    | "kind"
                    | "keep"
                    | "retain"
                    | "pins"
                    | "config"
                    | "tree"
                    | "refresh"
                    | "pinned"
                    | "closure"
                    | "after"
                    | "deps"
                    | "stats"
                    | "keys"
                    | "build"
                    | "view-extra"
                    | "view-extra-all"
                    | "view-git"
            )
        })
        .collect()
}

fn entry(
    cx: &mut Cx,
    t: &dyn TableLike,
    span: Option<Range<usize>>,
    artifact: bool,
) -> Option<Entry> {
    let what = if artifact { "an artifact" } else { "a stage" };
    let extra: &[&str] = if artifact { ARTIFACT_ONLY } else { STAGE_ONLY };
    cx.keys(t, &[&entry_fields(), extra, ENTRY_EXTRA], what);
    let line_of = |k: &str, t: &dyn TableLike| t.get_key_value(k).and_then(|(key, _)| key.span());
    let Some(name) = t.get("name").and_then(str_of) else {
        cx.err(span, format!("{what} needs a `name`"));
        return None;
    };
    let name = name.to_string();
    // reserved values: flaky other than hold, recheck other than 0, a parser ktap
    if let Some(v) = t.get("flaky").and_then(str_of)
        && v == "hold"
    {
        // allowed
    } else if t.get("flaky").is_some() {
        cx.err(line_of("flaky", t), format!("`flaky` {LATER}"));
    }
    if t.get("recheck").and_then(|v| v.as_integer()) == Some(0) {
        // allowed
    } else if t.get("recheck").is_some() {
        cx.err(line_of("recheck", t), format!("`recheck` {LATER}"));
    }
    let kind = t.get("kind").and_then(str_of).map(String::from);
    if let Some(k) = &kind {
        match k.as_str() {
            "command" | "image" | "fetch" => {}
            other => cx.err(
                line_of("kind", t),
                format!("unknown artifact kind `{other}` (command, image or fetch)"),
            ),
        }
    }
    if artifact && kind.is_none() {
        cx.err(
            span.clone(),
            format!("the artifact `{name}` needs a `kind` (command, image or fetch)"),
        );
    }
    // a job of its own containers is a stage's (the nested-containers design): an artifact is built for every stage
    // that uses it, so it never gets the namespace's capabilities
    if artifact
        && t.get("features")
            .and_then(|i| i.as_array())
            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("nested-containers")))
    {
        cx.err(
            line_of("features", t),
            "`nested-containers` is for a stage's job, never an artifact's build",
        );
    }
    let parser = t.get("parser").and_then(str_of).map(String::from);
    if let Some(p) = &parser {
        let base = p.split(':').next().unwrap_or("");
        if base == "ktap" {
            cx.err(line_of("parser", t), format!("`parser = \"ktap\"` {LATER}"));
        } else if !PARSERS.contains(&base) {
            cx.err(line_of("parser", t), parser_refusal(p));
        }
    }
    let progress = t.get("progress").and_then(str_of).map(String::from);
    if let Some(p) = &progress
        && !PROGRESS.contains(&p.as_str())
    {
        cx.err(
            line_of("progress", t),
            format!(
                "no progress reader `{p}` (the readers are: {})",
                PROGRESS.join(", ")
            ),
        );
    }
    let select = t.get("select").and_then(str_of).map(String::from);
    if let Some(s) = &select
        && let Err(e) = forseti::dialect::by_name(s)
    {
        cx.err(line_of("select", t), e.to_string());
    }
    if t.get("os").and_then(str_of) == Some("macos") && t.get("toolchain").is_some() {
        cx.err(
            line_of("toolchain", t),
            "`os = \"macos\"` with a toolchain: a Mac runner runs no container; the stage uses the Mac's own tools",
        );
    }
    if let Some(e) = t.get("expect") {
        match e.as_table_like() {
            Some(x) => {
                for (k, _) in x.iter() {
                    if k == "log-has" {
                        cx.err(
                            x.get_key_value(k).and_then(|(key, _)| key.span()),
                            format!("`expect.log-has` {LATER}"),
                        );
                    } else if !EXPECT.contains(&k) {
                        cx.err(
                            x.get_key_value(k).and_then(|(key, _)| key.span()),
                            format!("unknown key `{k}` in `expect`"),
                        );
                    }
                }
            }
            None => cx.err(
                e.span(),
                "`expect` is a table: { min-ran = 1, max-skipped = 0 }",
            ),
        }
    }
    // a limit that stops a job needs the reason it is set
    let limits: Vec<&str> = ["timebox", "stall", "silent"]
        .into_iter()
        .filter(|k| t.get(k).is_some())
        .collect();
    if !limits.is_empty()
        && t.get("why")
            .and_then(str_of)
            .is_none_or(|w| w.trim().is_empty())
    {
        cx.err(
            line_of(limits[0], t),
            format!(
                "`{}` needs a `why`: the reason this limit is set",
                limits[0]
            ),
        );
    }
    let class = match t.get("class").and_then(str_of) {
        None => Class::default(),
        Some(c) => Class::parse(c).unwrap_or_else(|| {
            cx.err(
                line_of("class", t),
                format!("`class` is light, normal or io-heavy, not `{c}`"),
            );
            Class::default()
        }),
    };
    // how soon the stage goes: `urgent` is the user's and the manager's, never a file's
    if let Some(p) = t.get("priority").and_then(str_of)
        && !matches!(p, "gate" | "author" | "background")
    {
        cx.err(
            line_of("priority", t),
            format!(
                "`priority` is gate, author or background, not `{p}` (`urgent` is asked for in the request: `jobs check --priority urgent`)"
            ),
        );
    }
    // steps and run hold placeholders; so do dir and env
    let fetch = artifact && kind.as_deref() == Some("fetch");
    for k in ["run", "build", "steps", "dir"] {
        if let Some(v) = t.get(k) {
            command_placeholders(cx, v, fetch && k == "steps");
        }
    }
    let env_item = t.get("env");
    if let Some(e) = env_item {
        env_pairs(cx, e, "env");
    }
    if !artifact {
        for k in ["run", "build", "dir"] {
            if let Some(v) = t.get(k) {
                let mut all = vec![];
                collect_strings(v, &mut all);
                for s in all {
                    artifact_only(cx, v.span(), &s);
                }
            }
        }
        if let Some(e) = env_item.and_then(|e| e.as_table_like()) {
            for (_, v) in e.iter() {
                if let Some(s) = v.as_str() {
                    artifact_only(cx, v.span(), s);
                }
            }
        }
    }
    let uses = match t.get("uses") {
        Some(u) => uses_of(cx, u),
        None => vec![],
    };
    let list = |cx: &mut Cx, k: &str| t.get(k).map(|i| strings(cx, i, k)).unwrap_or_default();
    let inputs = list(cx, "inputs");
    for i in &inputs {
        let u = i.trim_start_matches('!');
        if u.starts_with("git+") || u.starts_with("git@") || u.contains("://") {
            cx.err(
                line_of("inputs", t),
                format!("an input that is a git URL {LATER}"),
            );
        }
    }
    let outputs_mode = output::mode(cx, t, &name);
    let e = Entry {
        name,
        kind,
        toolchain: t.get("toolchain").and_then(str_of).map(String::from),
        caches: list(cx, "caches"),
        uses,
        needs: list(cx, "needs"),
        class,
        host: t.get("host").and_then(|h| h.as_bool()).unwrap_or(false),
        preset: t.get("preset").and_then(str_of).map(String::from),
        outputs_pool: t
            .get("outputs-pool")
            .and_then(|h| h.as_bool())
            .unwrap_or(true),
        outputs_share: t
            .get("outputs-share")
            .and_then(str_of)
            .map(String::from)
            .unwrap_or_default(),
        outputs_mode,
        outputs_from: t.get("outputs-from").and_then(str_of).map(String::from),
        may_build: t.get("may-build").and_then(|b| b.as_bool()) == Some(true),
        after: list(cx, "after"),
        tmp_disk: t.get("tmp").and_then(str_of) == Some("disk"),
        inputs,
        key_ignore: list(cx, "key-ignore"),
        outputs: list(cx, "outputs"),
        split: t.get("split").and_then(str_of).map(String::from),
        parser,
        progress,
        select,
        hosts: list(cx, "hosts"),
        pins: list(cx, "pins"),
        config: list(cx, "config"),
        tree: list(cx, "tree"),
        refresh: t.get("refresh").and_then(str_of).map(String::from),
        pinned: t.get("pinned").and_then(str_of).map(String::from),
        closure: list(cx, "closure"),
        wrapped: 0,
        compiles: String::new(),
        raw: like_canon(cx, t),
        line: cx.line(span),
    };
    if let Some(u) = t.get("units").and_then(|u| u.as_table_like()) {
        crate::preset::unread_units_keys(cx, u);
        if let Some(command) = u.get("command") {
            command_placeholders(cx, command, false);
        }
    }
    networked_checks(cx, t, &e, artifact);
    if artifact && let Some((key, _)) = t.get_key_value("git") {
        cx.err(
            key.span(),
            "only a stage may set `git`: an artifact's build gets no git dir, so fetch the source that it needs",
        );
    }
    closure_checks(cx, t, &e);
    if e.host && e.toolchain.is_some() {
        cx.err(
            line_of("host", t),
            "`host = true` runs outside a container: it takes no `toolchain`",
        );
    }
    if let Some(v) = t.get("tmp")
        && !matches!(str_of(v), Some("disk" | "memory"))
    {
        cx.err(
            line_of("tmp", t),
            "`tmp` is \"disk\" (a folder of the job's own) or \"memory\" (a tmpfs, the default)",
        );
    }
    if let Some(s) = &e.split
        && s != "units"
    {
        cx.err(
            line_of("split", t),
            format!("`split` is \"units\", not `{s}`"),
        );
    }
    Some(e)
}

/// The rules of a `closure`: it names a package, and its preset (a built-in one, as for `deps`) says how its lock is a
/// graph of records; a use with `key = false` needs a `closure` in the same entry.
fn closure_checks(cx: &mut Cx, t: &dyn TableLike, e: &Entry) {
    let line_of = |k: &str| t.get_key_value(k).and_then(|(key, _)| key.span());
    if t.get("closure").is_some() && e.closure.is_empty() {
        cx.err(
            line_of("closure"),
            "`closure` names no package: list the packages that the entry builds",
        );
    }
    if !e.closure.is_empty() {
        let graph = e
            .preset
            .as_deref()
            .and_then(crate::preset::builtin)
            .is_some_and(|p| p.fetch.is_some_and(|f| f.closure.is_some()));
        if !graph {
            cx.err(
                line_of("closure"),
                "`closure` needs a `preset` that is built in and has a `[fetch.closure]` table (how its lock is a graph of records)",
            );
        }
    }
    if e.closure.is_empty() && e.uses.iter().any(|u| !u.keyed) {
        cx.err(
            line_of("uses"),
            "`key = false` on a use needs a `closure` in the same entry: it is what keys the entry then",
        );
    }
}

/// The rules of the network: `hosts` is for a stage and a fetch artifact; the fetch fields are for a fetch artifact; a
/// networked entry (hosts, or a fetch) holds no key, is not `host = true` and takes no `features`; a fetch has `hosts`
/// unless its preset is `files`; a data fetch that no pin fixes needs a `refresh`.
fn networked_checks(cx: &mut Cx, t: &dyn TableLike, e: &Entry, artifact: bool) {
    let line_of = |k: &str| t.get_key_value(k).and_then(|(key, _)| key.span());
    let fetch = e.kind.as_deref() == Some("fetch");
    if artifact && !fetch && t.get("hosts").is_some() {
        cx.err(
            line_of("hosts"),
            "only a stage or a fetch artifact may declare `hosts`",
        );
    }
    for k in [
        "pins",
        "config",
        "tree",
        "refresh",
        "pinned",
        "key-toolchain",
        "net-errors",
    ] {
        if !fetch && t.get(k).is_some() {
            cx.err(line_of(k), format!("only a fetch artifact has `{k}`"));
        }
    }
    if let Some(v) = t.get("key-toolchain")
        && v.as_bool().is_none()
    {
        cx.err(
            line_of("key-toolchain"),
            "`key-toolchain` is `true` or `false`",
        );
    }
    if let Some(v) = &e.pinned
        && v != "none"
    {
        cx.err(
            line_of("pinned"),
            format!("`pinned` is \"none\" (no pin fixes the data), not `{v}`"),
        );
    }
    if let Some(r) = &e.refresh
        && let Err(why) = forseti::period_of(r)
    {
        cx.err(line_of("refresh"), why.to_string());
    }
    if e.pinned.as_deref() == Some("none") && e.refresh.is_none() {
        cx.err(
            line_of("pinned"),
            "`pinned = \"none\"` needs a `refresh` (`24h`, `7d`): what no pin fixes is fetched again each period",
        );
    }
    if fetch && e.hosts.is_empty() && e.preset.as_deref() != Some("files") {
        cx.err(
            line_of("kind"),
            "a fetch artifact needs `hosts` (the network it gets), unless its preset is `files`",
        );
    }
    if fetch {
        // the one fetch with no steps is the `files` download, which the runner itself does
        let files = e.preset.as_deref() == Some("files");
        let steps = t.get("steps").is_some();
        if files && steps {
            cx.errs.push(LintError {
                file: cx.file.to_string(),
                line: e.line,
                msg: "a fetch of the preset `files` has no `steps`: the runner downloads its list itself".into(),
            });
        }
        if !files && !steps {
            cx.errs.push(LintError {
                file: cx.file.to_string(),
                line: e.line,
                msg: "a fetch artifact needs `steps`, unless its preset is `files`".into(),
            });
        }
    }
    if e.hosts.is_empty() && !fetch {
        return;
    }
    if e.host {
        cx.err(
            line_of("host"),
            "a networked entry runs in a container: `host = true` is refused",
        );
    }
    if t.get("features").is_some() {
        cx.err(
            line_of("features"),
            "a networked entry takes no `features` (a device or a service of the host)",
        );
    }
    for k in ["run", "steps", "dir", "env"] {
        if let Some(v) = t.get(k) {
            let mut all = vec![];
            collect_strings(v, &mut all);
            if let Some(tbl) = v.as_table_like() {
                for (_, x) in tbl.iter() {
                    collect_strings(x, &mut all);
                }
            }
            if all.iter().any(|s| s.contains("{key:")) {
                cx.err(
                    line_of(k),
                    format!("a networked entry holds no key: `{{key:NAME}}` in `{k}` is refused"),
                );
            }
        }
    }
}

pub(crate) fn collect_strings(item: &Item, out: &mut Vec<String>) {
    if let Item::Value(v) = item {
        collect_value(v, out);
    }
}

fn collect_value(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.value().clone()),
        Value::Array(a) => a.iter().for_each(|x| collect_value(x, out)),
        _ => {}
    }
}

fn uses_of(cx: &mut Cx, item: &Item) -> Vec<Use> {
    let Some(arr) = item.as_array() else {
        cx.err(
            item.span(),
            "`uses` is a list of { artifact = \"NAME\", use = \"ro\" }",
        );
        return vec![];
    };
    let mut out = vec![];
    for v in arr.iter() {
        let (artifact, how, at, keyed) = match v {
            Value::String(s) => (Some(s.value().as_str()), Some("ro"), None, true),
            Value::InlineTable(t) => (
                t.get("artifact").and_then(|a| a.as_str()),
                Some(t.get("use").and_then(|a| a.as_str()).unwrap_or("ro")),
                t.get("at").and_then(|a| a.as_str()),
                match t.get("key") {
                    None => true,
                    Some(k) if k.as_bool() == Some(false) => false,
                    Some(k) => {
                        cx.err(
                            k.span(),
                            "`key` of a use is `false` (the artifact's key is not an input): leave it out otherwise",
                        );
                        true
                    }
                },
            ),
            _ => (None, None, None, true),
        };
        if let Some(at) = at
            && (at.is_empty()
                || at.starts_with('/')
                || at.split('/').any(|s| s.is_empty() || s == ".."))
        {
            cx.err(
                v.span(),
                format!("`at` is a relative path under the job's tree, not `{at}`"),
            );
        }
        match (artifact, how) {
            (Some(a), Some(h @ ("ro" | "seed" | "image" | "toolchain" | "cow"))) => out.push(Use {
                artifact: a.to_string(),
                how: h.to_string(),
                at: at.map(String::from),
                keyed,
            }),
            (Some(_), Some(h)) => cx.err(
                v.span(),
                format!("`use` is ro, seed, image, toolchain or cow, not `{h}`"),
            ),
            _ => cx.err(v.span(), "a use is { artifact = \"NAME\", use = \"ro\" }"),
        }
    }
    out
}

/// Reads TEXT (FILE's content): the pack, or every refusal with its line. OUTPUT_KEYS: whether a stage may have them, and
/// recorded keys.
fn read(text: &str, file: &str, output_keys: bool) -> Result<JobPack, Vec<LintError>> {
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
    cx.keys(root, &[TOP], "the pack");
    let version = root.get("jobs").and_then(|v| v.as_integer());
    match version {
        Some(v) if (OLDEST..=VERSION).contains(&v) => {}
        Some(v) if v > VERSION => cx.err(
            root.get("jobs").and_then(|v| v.span()),
            format!(
                "the pack needs format {v}: this hub reads formats {OLDEST} and {VERSION}; install a newer hub (`drgnx update`)"
            ),
        ),
        _ => cx.err(
            root.get("jobs").and_then(|v| v.span()),
            format!("`jobs = {VERSION}` (the schema version) is the pack's first line"),
        ),
    }
    let project = root
        .get("project")
        .and_then(str_of)
        .unwrap_or("")
        .to_string();
    if project.is_empty() {
        cx.err(None, "the pack needs `project`");
    }
    let mut toolchains = vec![];
    if let Some(ts) = root.get("toolchains").and_then(|t| t.as_table_like()) {
        for (n, it) in ts.iter() {
            toolchains.extend(toolchain(&mut cx, n, it));
            cx.own(Of::Toolchain(n.to_string()));
        }
    }
    let mut caches = vec![];
    if let Some(cs) = root.get("caches").and_then(|t| t.as_table_like()) {
        for (n, it) in cs.iter() {
            caches.extend(cache(&mut cx, n, it));
            cx.own(Of::Cache(n.to_string()));
        }
    }
    let read = |cx: &mut Cx, key: &str, artifact: bool| -> Vec<Entry> {
        let mut out = vec![];
        let Some(item) = root.get(key) else {
            return out;
        };
        let tables: Vec<(&dyn TableLike, Option<Range<usize>>)> = match item {
            Item::ArrayOfTables(a) => a.iter().map(|t| (t as &dyn TableLike, t.span())).collect(),
            Item::Value(Value::Array(a)) => a
                .iter()
                .filter_map(|v| match v {
                    Value::InlineTable(t) => Some((t as &dyn TableLike, v.span())),
                    _ => None,
                })
                .collect(),
            _ => {
                cx.err(
                    item.span(),
                    format!("`{key}` is a list of tables: [[{key}]]"),
                );
                vec![]
            }
        };
        for (t, span) in tables {
            let e = entry(cx, t, span, artifact);
            if let Some(e) = &e {
                cx.own(Of::Entry(e.name.clone()));
            }
            out.extend(e);
        }
        out
    };
    let mut stages = read(&mut cx, "stage", false);
    let mut artifacts = read(&mut cx, "artifact", true);
    let mut seen: Vec<&str> = vec![];
    for e in stages.iter().chain(&artifacts) {
        if seen.contains(&e.name.as_str()) {
            cx.errs.push(LintError {
                file: file.to_string(),
                line: e.line,
                msg: format!("the name `{}` is used twice", e.name),
            });
        }
        seen.push(&e.name);
    }
    crate::deps::expand(&mut cx, &mut stages, &mut artifacts);
    crate::used::expand(&mut cx, &mut stages);
    crate::compiles::take(&mut cx, &mut stages);
    let mut pipelines = vec![];
    if let Some(p) = root.get("pipelines").and_then(|t| t.as_table_like()) {
        for (n, it) in p.iter() {
            pipelines.push(Pipeline {
                name: n.to_string(),
                stages: strings(&mut cx, it, n),
            });
        }
    }
    let mut gate = None;
    if let Some(g) = root.get("gate").and_then(|t| t.as_table_like()) {
        cx.keys(g, &[GATE], "`[gate]`");
        let mut ga = Gate::default();
        if let Some(s) = g.get("stages") {
            ga.stages = strings(&mut cx, s, "stages");
        }
        if let Some(m) = g.get("max-age").and_then(|m| m.as_table_like()) {
            for (k, v) in m.iter() {
                match v.as_str().and_then(duration_secs) {
                    Some(s) => ga.max_age.push((k.to_string(), s)),
                    None => cx.err(
                        v.span(),
                        format!("`max-age.{k}` is a duration like 24h, 90m, 7d"),
                    ),
                }
            }
        }
        gate = Some(ga);
    }
    let defaults = match root.get("defaults") {
        Some(d) => {
            if let Some(t) = d.as_table_like() {
                let own: Vec<&str> = FIELDS.to_vec();
                cx.keys(t, &[&own, STAGE_ONLY], "`[defaults]`");
            }
            item_canon(&mut cx, d).unwrap_or(Canon::Plist(vec![]))
        }
        None => Canon::Plist(vec![]),
    };
    let policy_files = root
        .get("policy-files")
        .map(|p| strings(&mut cx, p, "policy-files"))
        .unwrap_or_default();
    let default_pipeline = root
        .get("default-pipeline")
        .and_then(str_of)
        .map(String::from);
    let tools = root
        .get("tools")
        .map(|t| strings(&mut cx, t, "tools"))
        .unwrap_or_default();
    for t in &tools {
        if !tool_name(t) {
            cx.err(
                root.get("tools").and_then(|i| i.span()),
                format!("`tools` names programs on a path: `{t}` is not a program name"),
            );
        }
    }
    let mut pack = JobPack {
        default_pipeline,
        tools,
        version: version.unwrap_or(0),
        project,
        toolchains,
        caches,
        artifacts,
        stages,
        pipelines,
        gate,
        defaults,
        policy_files,
        replaced: vec![],
        presets: vec![],
        notes: std::mem::take(&mut cx.notes),
        refusals: vec![],
    };
    pack.check_refs(&mut cx);
    pack.check_jobs_flags(&mut cx);
    pack.check_trace(&mut cx, output_keys);
    pack.check_output(&mut cx, output_keys);
    if cx.errs.is_empty() {
        pack.refusals = cx.refusals;
        pack.add_after_needs();
        pack.add_outputs_needs();
        Ok(pack)
    } else {
        Err(cx.all())
    }
}

/// The refusals of TEXT, if any: those of the whole pack, or those of its parts ([`JobPack::refusals`]).
pub fn lint(text: &str, file: &str) -> Vec<LintError> {
    match load(text, file) {
        Ok(pack) => pack.refusals.into_iter().map(|r| r.error).collect(),
        Err(all) => all,
    }
}

/// The strings of V, in order (a command is a list, or a list of lists).
fn leaves<'a>(v: &'a Canon, out: &mut Vec<&'a str>) {
    match v {
        Canon::Str(s) => out.push(s),
        Canon::List(l) => l.iter().for_each(|x| leaves(x, out)),
        _ => {}
    }
}

/// The refusal for a key that a format older than MIN does not have: the pack names its own format first.
fn needs_version(key: &str, min: i64) -> String {
    format!("`{key}` needs `jobs = {min}`")
}

/// The string at KEY of a resolved entry.
fn str_of_canon<'a>(c: &'a Canon, key: &str) -> Option<&'a str> {
    match c.get(key) {
        Some(Canon::Str(s)) => Some(s),
        _ => None,
    }
}

impl JobPack {
    /// A stage that uses an artifact that comes `after` stages needs those stages too: the artifact is built in the folder
    /// they leave, so it is built after them, and the stage that uses it runs after the artifact.
    fn add_after_needs(&mut self) {
        let after: std::collections::BTreeMap<String, Vec<String>> = self
            .artifacts
            .iter()
            .filter(|a| !a.after.is_empty())
            .map(|a| (a.name.clone(), a.after.clone()))
            .collect();
        for s in &mut self.stages {
            for u in &s.uses {
                for n in after.get(&u.artifact).into_iter().flatten() {
                    if *n != s.name && !s.needs.contains(n) {
                        s.needs.push(n.clone());
                    }
                }
            }
        }
    }

    /// A stage that starts from another stage's result needs that stage.
    fn add_outputs_needs(&mut self) {
        for s in &mut self.stages {
            if let Some(from) = s.outputs_from.clone().filter(|f| *f != s.name)
                && !s.needs.contains(&from)
            {
                s.needs.push(from);
            }
        }
    }

    /// Every name an entry, a pipeline or the gate mentions exists.
    fn check_refs(&self, cx: &mut Cx) {
        let has_stage = |n: &str| self.stages.iter().any(|s| s.name == n);
        let has_artifact = |n: &str| self.artifacts.iter().any(|s| s.name == n);
        let has_entry = |n: &str| has_stage(n) || has_artifact(n);
        let mut bad = |line: u32, msg: String| {
            cx.errs.push(LintError {
                file: cx.file.to_string(),
                line,
                msg,
            })
        };
        for e in self.stages.iter().chain(&self.artifacts) {
            if let Some(t) = &e.toolchain
                && !self.toolchains.iter().any(|x| &x.name == t)
            {
                bad(
                    e.line,
                    format!(
                        "`{}` names the toolchain `{t}`, which the pack does not declare",
                        e.name
                    ),
                );
            }
            // a stage's preset may declare it: [`JobPack::resolved`] refuses the rest, when the project's own presets are known
            for c in e.caches.iter().filter(|_| e.preset.is_none()) {
                if !self.caches.iter().any(|x| &x.name == c) {
                    bad(
                        e.line,
                        format!(
                            "`{}` names the cache `{c}`, which the pack does not declare",
                            e.name
                        ),
                    );
                }
            }
            for n in &e.needs {
                if !has_entry(n) {
                    bad(
                        e.line,
                        format!("`{}` needs `{n}`, which the pack does not have", e.name),
                    );
                }
            }
            if e.outputs_mode == forseti::OutputsMode::Scratch && e.outputs_share.is_empty() {
                bad(
                    e.line,
                    format!(
                        "`{}` is `outputs-mode = \"scratch\"` and names no `outputs-share`: a scratch views the folder of its share",
                        e.name
                    ),
                );
            }
            if let Some(from) = &e.outputs_from {
                let why = match self.stages.iter().find(|s| s.name == *from) {
                    None => Some("is not a stage of the pack".to_string()),
                    Some(s) if s.name == e.name => Some("is the stage itself".into()),
                    // the result of a build only: a chain has no one build to run again
                    Some(s) if s.outputs_from.is_some() => {
                        Some("starts from another stage's result itself".into())
                    }
                    Some(s) if !s.outputs_pool || !e.outputs_pool => {
                        Some("and this stage must both keep `outputs-pool`".into())
                    }
                    Some(s) if s.toolchain != e.toolchain => Some("has another toolchain".into()),
                    Some(_) => None,
                };
                if let Some(why) = why {
                    bad(
                        e.line,
                        format!(
                            "`{}` has `outputs-from = \"{from}\"`: `{from}` {why}",
                            e.name
                        ),
                    );
                }
            } else if e.may_build {
                bad(
                    e.line,
                    format!("`{}` has `may-build` and no `outputs-from`", e.name),
                );
            }
            for n in &e.after {
                if !has_stage(n) {
                    bad(
                        e.line,
                        format!(
                            "`{}` comes `after` `{n}`, which is not a stage of the pack",
                            e.name
                        ),
                    );
                }
            }
            for u in &e.uses {
                if !has_artifact(&u.artifact) {
                    bad(
                        e.line,
                        format!(
                            "`{}` uses the artifact `{}`, which the pack does not have",
                            e.name, u.artifact
                        ),
                    );
                }
            }
        }
        for t in &self.toolchains {
            if let ImageSrc::Artifact(a) = &t.image
                && !self
                    .artifacts
                    .iter()
                    .any(|x| &x.name == a && x.kind.as_deref() == Some("image"))
            {
                bad(
                    1,
                    format!(
                        "the toolchain `{}` names the image artifact `{a}`, which the pack does not have",
                        t.name
                    ),
                );
            }
        }
        for p in &self.pipelines {
            for s in &p.stages {
                if !has_stage(s) {
                    bad(
                        1,
                        format!(
                            "the pipeline `{}` names the stage `{s}`, which the pack does not have",
                            p.name
                        ),
                    );
                }
            }
        }
        if let Some(d) = &self.default_pipeline
            && !self.pipelines.iter().any(|p| &p.name == d)
        {
            bad(
                1,
                format!("`default-pipeline` names `{d}`, which is not one of the `[pipelines]`"),
            );
        }
        if let Some(g) = &self.gate {
            for s in g.stages.iter().chain(g.max_age.iter().map(|(s, _)| s)) {
                if !has_stage(s) {
                    bad(
                        1,
                        format!("`[gate]` names the stage `{s}`, which the pack does not have"),
                    );
                }
            }
        }
    }

    /// The stage or artifact NAME.
    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.stages
            .iter()
            .chain(&self.artifacts)
            .find(|e| e.name == name)
    }

    /// NAME as a key and a job read it: `[defaults]` merged under it (a table merges key by key, the entry wins), its
    /// toolchain and caches inlined as tables under `toolchain` and `caches`; a stage that names a preset has it
    /// inlined too ([`JobPack::resolved`]).
    pub fn resolve(&self, name: &str) -> villa::Result<Canon> {
        if self.stages.iter().any(|s| s.name == name) {
            return Ok(self.resolved(name)?.entry);
        }
        self.merged(name)
    }

    /// [`JobPack::resolve`] before the preset: only what the pack itself says.
    pub fn merged(&self, name: &str) -> villa::Result<Canon> {
        let e = self.entry(name).ok_or_else(|| {
            villa::Error::not_found(format!("the pack has no stage or artifact `{name}`"))
        })?;
        let mut kv = merge(&self.defaults, &e.raw);
        if let Some(t) = &e.toolchain {
            let tc = self
                .toolchains
                .iter()
                .find(|x| &x.name == t)
                .ok_or_else(|| {
                    villa::Error::invalid(format!("the toolchain `{t}` is not declared"))
                })?;
            set(&mut kv, "toolchain", toolchain_canon(tc));
        }
        // the entry's list, or the one of `[defaults]`
        let names = crate::preset::words(kv.iter().find(|(k, _)| k == "caches").map(|(_, v)| v));
        if !names.is_empty() {
            let of_preset = e.preset.is_some() && self.stages.iter().any(|s| s.name == name);
            if let Some(c) = names
                .iter()
                .find(|c| !of_preset && !self.caches.iter().any(|x| &x.name == *c))
            {
                return Err(villa::Error::invalid(format!(
                    "the cache `{c}` is not declared"
                )));
            }
            let list = names.iter().map(|c| self.cache_table(c)).collect();
            set(&mut kv, "caches", Canon::List(list));
        }
        Ok(Canon::Plist(kv))
    }

    /// The cache NAME as the pack declares it; only its name when the pack does not (a stage's preset may declare it).
    pub(crate) fn cache_table(&self, name: &str) -> Canon {
        self.caches.iter().find(|c| c.name == name).map_or_else(
            || Canon::Plist(vec![("name".into(), Canon::Str(name.into()))]),
            cache_canon,
        )
    }
}

pub(crate) fn set(kv: &mut Vec<(String, Canon)>, key: &str, v: Canon) {
    match kv.iter_mut().find(|(k, _)| k == key) {
        Some(slot) => slot.1 = v,
        None => kv.push((key.to_string(), v)),
    }
}

/// DEFAULTS under ENTRY: the entry's keys win; two tables merge key by key.
fn merge(defaults: &Canon, entry: &Canon) -> Vec<(String, Canon)> {
    let (Canon::Plist(d), Canon::Plist(e)) = (defaults, entry) else {
        return vec![];
    };
    let mut out: Vec<(String, Canon)> = d
        .iter()
        // `name`, `kind`, `toolchain` and a table's own identity never default
        .filter(|(k, _)| !e.iter().any(|(ek, _)| ek == k) && k != "name")
        .cloned()
        .collect();
    for (k, v) in e {
        match (d.iter().find(|(dk, _)| dk == k), v) {
            (Some((_, dv @ Canon::Plist(_))), Canon::Plist(_)) => {
                out.push((k.clone(), Canon::Plist(merge(dv, v))))
            }
            _ => out.push((k.clone(), v.clone())),
        }
    }
    out
}

fn toolchain_canon(t: &Toolchain) -> Canon {
    let image = match &t.image {
        ImageSrc::Ref(r) => Canon::Str(r.clone()),
        ImageSrc::Artifact(a) => Canon::Plist(vec![("artifact".into(), Canon::Str(a.clone()))]),
    };
    let mut kv = vec![
        ("name".to_string(), Canon::Str(t.name.clone())),
        ("image".to_string(), image),
    ];
    if !t.env.is_empty() {
        kv.push(("env".into(), pairs(&t.env)));
    }
    Canon::Plist(kv)
}

fn cache_canon(c: &CacheDef) -> Canon {
    let mut kv = vec![("name".to_string(), Canon::Str(c.name.clone()))];
    if let Some(k) = &c.kind {
        kv.push(("kind".into(), Canon::Str(k.clone())));
    }
    if !c.env.is_empty() {
        kv.push(("env".into(), pairs(&c.env)));
    }
    if let Some(s) = &c.sharing {
        kv.push(("sharing".into(), Canon::Str(s.clone())));
    }
    if let Some(g) = c.budget_gib {
        kv.push(("budget-gib".into(), Canon::Int(g as i64)));
    }
    if let Some(s) = &c.stats {
        kv.push((
            "stats".into(),
            Canon::Plist(vec![
                (
                    "command".into(),
                    Canon::List(s.command.iter().cloned().map(Canon::Str).collect()),
                ),
                ("reader".into(), Canon::Str(s.reader.clone())),
            ]),
        ));
    }
    Canon::Plist(kv)
}

fn pairs(p: &[(String, String)]) -> Canon {
    Canon::Plist(
        p.iter()
            .map(|(k, v)| (k.clone(), Canon::Str(v.clone())))
            .collect(),
    )
}

/// The pack of the repo with the OVERLAY's entries added; an overlay entry of an existing name replaces it and is listed
/// in `replaced`. The overlay's project name, version and gate never override the repo's.
pub fn merge_overlay(repo: JobPack, overlay: JobPack) -> JobPack {
    let mut out = repo;
    fn put<T: Clone>(
        list: &mut Vec<T>,
        new: &[T],
        name: impl Fn(&T) -> &str,
        replaced: &mut Vec<String>,
        mark: bool,
    ) {
        for n in new {
            match list.iter().position(|x| name(x) == name(n)) {
                Some(i) => {
                    if mark {
                        replaced.push(name(n).to_string());
                    }
                    list[i] = n.clone();
                }
                None => list.push(n.clone()),
            }
        }
    }
    let mut replaced = std::mem::take(&mut out.replaced);
    put(
        &mut out.stages,
        &overlay.stages,
        |e| &e.name,
        &mut replaced,
        true,
    );
    put(
        &mut out.artifacts,
        &overlay.artifacts,
        |e| &e.name,
        &mut replaced,
        true,
    );
    put(
        &mut out.toolchains,
        &overlay.toolchains,
        |t| &t.name,
        &mut replaced,
        true,
    );
    put(
        &mut out.caches,
        &overlay.caches,
        |c| &c.name,
        &mut replaced,
        true,
    );
    put(
        &mut out.pipelines,
        &overlay.pipelines,
        |p| &p.name,
        &mut replaced,
        true,
    );
    put(
        &mut out.presets,
        &overlay.presets,
        |p| &p.name,
        &mut replaced,
        false,
    );
    let more: Vec<String> = overlay
        .policy_files
        .iter()
        .filter(|p| !out.policy_files.contains(p))
        .cloned()
        .collect();
    out.policy_files.extend(more);
    out.notes.extend(overlay.notes.iter().cloned());
    // a refusal goes with the entry or the table that the overlay replaced
    out.refusals
        .retain(|r| !r.of.as_ref().is_some_and(|of| overlay.has(of)));
    out.refusals.extend(overlay.refusals);
    out.replaced = replaced;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    mod rk;
    mod uk;

    const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// The acceptance pack P1: a small C project with an artifact and two stages.
    fn hello_c() -> String {
        format!(
            r#"jobs = 1
project = "hello-c"

[toolchains.gcc]
image = "registry.fedoraproject.org/fedora:45@sha256:{D}"

[caches.ccache]
kind = "compiler"
sharing = "shared"
budget-gib = 2
env = {{ CCACHE_DIR = "{{cache:ccache}}", CCACHE_BASEDIR = "{{src}}" }}

[[artifact]]
name = "build"
kind = "command"
toolchain = "gcc"
caches = ["ccache"]
inputs = ["src/**", "include/**", "Makefile"]
steps = [["make", "-C", "{{src}}", "O={{build}}", "-j{{jobs}}", "CC=ccache gcc"]]
keep = {{ from = "{{build}}", paths = ["test-runner", "fuzz"] }}
mem = [256, 2048]
disk-gib = 1

[[stage]]
name = "unit"
uses = [{{ artifact = "build", use = "ro" }}]
toolchain = "gcc"
run = ["{{art:build}}/test-runner", "--tap"]
parser = "tap"
expect = {{ min-ran = 1 }}
mem = [128, 512]
light = true

[[stage]]
name = "fuzz-smoke"
uses = [{{ artifact = "build", use = "ro" }}]
toolchain = "gcc"
run = ["{{art:build}}/fuzz", "-runs=10000"]
parser = "exit"
timebox = 600
why = "ten thousand runs take about ten minutes on the slowest runner"

[pipelines]
check = ["unit", "fuzz-smoke"]
"#
        )
    }

    fn refused(text: &str) -> Vec<LintError> {
        lint(text, "jobs.toml")
    }

    /// [D] pure
    #[test]
    fn the_hello_c_pack_parses() {
        let p = load(&hello_c(), FILE).unwrap();
        assert_eq!((p.version, p.project.as_str()), (1, "hello-c"));
        assert_eq!(p.toolchains.len(), 1);
        assert!(matches!(&p.toolchains[0].image, ImageSrc::Ref(r) if r.ends_with(D)));
        assert_eq!(p.caches[0].env[0].0, "CCACHE_DIR");
        assert_eq!(p.artifacts[0].kind.as_deref(), Some("command"));
        assert_eq!(p.artifacts[0].caches, ["ccache"]);
        let unit = p.entry("unit").unwrap();
        assert_eq!(unit.parser.as_deref(), Some("tap"));
        assert_eq!(
            unit.uses,
            [Use {
                artifact: "build".into(),
                how: "ro".into(),
                at: None,
                keyed: true,
            }]
        );
        assert_eq!(p.pipelines[0].stages, ["unit", "fuzz-smoke"]);
        // the resolved artifact has its toolchain and cache inlined for the key
        let r = p.resolve("build").unwrap();
        assert!(matches!(r.get("toolchain"), Some(Canon::Plist(_))));
        assert!(matches!(r.get("caches"), Some(Canon::List(l)) if l.len() == 1));
    }

    /// [D] pure
    #[test]
    fn a_limit_without_a_reason_is_refused() {
        let text = hello_c().replace(
            "why = \"ten thousand runs take about ten minutes on the slowest runner\"\n",
            "",
        );
        let e = refused(&text);
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(e[0].msg.contains("`timebox` needs a `why`"), "{e:?}");
        assert_eq!(
            e[0].line,
            text.lines().position(|l| l.starts_with("timebox")).unwrap() as u32 + 1
        );
    }

    /// [D] pure
    #[test]
    fn an_unknown_key_is_refused_with_its_line() {
        let text = hello_c().replace("parser = \"tap\"", "parser = \"tap\"\nfrobnicate = 1");
        let e = refused(&text);
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(e[0].msg.contains("unknown key `frobnicate`"), "{e:?}");
        assert_eq!(
            e[0].line,
            text.lines()
                .position(|l| l.starts_with("frobnicate"))
                .unwrap() as u32
                + 1
        );
        // and an unknown top-level key, and a TOML syntax error, each at its own line
        assert!(
            refused(&format!("{}\nmystery = 1\n", hello_c()))[0]
                .msg
                .contains("mystery")
        );
        let broken = refused("jobs = 1\nproject = \n");
        assert_eq!(broken[0].line, 2, "{broken:?}");
    }

    /// [D] pure
    #[test]
    fn each_reserved_field_says_not_built_yet() {
        for extra in [
            "matrix = \"arch\"",
            "sparse = [\"src\"]",
            "shards = 4",
            "flaky = \"report\"",
            "recheck = 2",
            "bisect = \"exit\"",
            "expect = { log-has = \"x\" }",
            "inputs = [\"git+https://example.org/x\"]",
            "run = [\"x\", \"{cell.arch}\"]",
            "run = [\"x\", \"{shard}\"]",
        ] {
            // a second `parser`/`expect`/`run` key is a duplicate: use a fresh stage for those
            let text = hello_c() + &format!("\n[[stage]]\nname = \"later\"\n{extra}\n");
            let e = refused(&text);
            assert!(
                e.iter()
                    .any(|e| e.msg.contains("not built yet (after launch)")),
                "{extra}: {e:?}"
            );
        }
        let e = refused(&hello_c().replace("parser = \"tap\"", "parser = \"ktap\""));
        assert!(e[0].msg.contains("not built yet"), "{e:?}");
        let top = refused(&format!("{}\n[matrices]\narch = [\"x\"]\n", hello_c()));
        assert!(
            top[0].msg.contains("`matrices` is not built yet"),
            "{top:?}"
        );
        // the values that stay allowed
        let ok = hello_c() + "\n[[stage]]\nname = \"calm\"\nflaky = \"hold\"\nrecheck = 0\n";
        assert!(refused(&ok).is_empty());
    }

    /// [D] pure: a Mac stage runs on the Mac's own tools, so a toolchain image is refused, at the stage's line
    #[test]
    fn a_mac_stage_with_a_toolchain_image_is_refused() {
        let stage = "\n[[stage]]\nname = \"mac\"\nos = \"macos\"\nrun = [\"true\"]\n";
        assert!(refused(&(hello_c() + stage)).is_empty());
        let e = refused(&(hello_c() + stage + "toolchain = \"gcc\"\n"));
        assert!(
            e.iter()
                .any(|e| e.msg.contains("a Mac runner runs no container")),
            "{e:?}"
        );
    }

    /// [D] pure
    #[test]
    fn defaults_merge_under_the_entry() {
        let text = hello_c()
            + "\n[defaults]\nparser = \"junit\"\nclass = \"io-heavy\"\nenv = { CI = \"1\", A = \"default\" }\n\n\
               [[stage]]\nname = \"plain\"\nenv = { A = \"mine\" }\nrun = [\"true\"]\n";
        let p = load(&text, FILE).unwrap();
        let r = p.resolve("plain").unwrap();
        assert_eq!(r.get("parser"), Some(&Canon::Str("junit".into())));
        let env = r.get("env").unwrap();
        assert_eq!(env.get("A"), Some(&Canon::Str("mine".into())));
        assert_eq!(env.get("CI"), Some(&Canon::Str("1".into())));
        // an entry's own value beats the default
        let unit = p.resolve("unit").unwrap();
        assert_eq!(unit.get("parser"), Some(&Canon::Str("tap".into())));
        assert_eq!(unit.get("name"), Some(&Canon::Str("unit".into())));
    }

    /// [D] pure
    #[test]
    fn an_overlay_entry_replaces_and_is_listed() {
        let repo = load(&hello_c(), FILE).unwrap();
        let overlay = load(
            r#"jobs = 1
project = "hello-c"

[[stage]]
name = "unit"
run = ["private-runner"]

[[stage]]
name = "extra"
run = ["true"]
"#,
            "overlay/jobs.toml",
        )
        .unwrap();
        let m = merge_overlay(repo, overlay);
        assert_eq!(m.replaced, ["unit"]);
        assert!(m.entry("extra").is_some());
        assert_eq!(m.stages.iter().filter(|s| s.name == "unit").count(), 1);
        assert_eq!(
            m.resolve("unit").unwrap().get("run"),
            Some(&Canon::List(vec![Canon::Str("private-runner".into())]))
        );
    }

    /// [D] pure
    #[test]
    fn resolve_inlines_toolchain_caches() {
        let p = load(&hello_c(), FILE).unwrap();
        let r = p.resolve("build").unwrap();
        let tc = r.get("toolchain").unwrap();
        assert_eq!(tc.get("name"), Some(&Canon::Str("gcc".into())));
        assert!(matches!(tc.get("image"), Some(Canon::Str(s)) if s.contains("@sha256:")));
        let Some(Canon::List(caches)) = r.get("caches") else {
            panic!("{r:?}")
        };
        assert_eq!(caches[0].get("name"), Some(&Canon::Str("ccache".into())));
        assert!(caches[0].get("env").is_some());
        assert!(p.resolve("nope").is_err());
    }

    /// [D] pure
    #[test]
    fn host_mise_is_refused() {
        let text = hello_c().replace(
            "[caches.ccache]",
            &format!("[toolchains.mise]\nhost-mise = [\"rust@1.95\"]\nimage = \"x@sha256:{D}\"\n\n[caches.ccache]"),
        );
        let e = refused(&text);
        assert!(
            e.iter().any(|e| e.msg.contains("`host-mise` is refused")),
            "{e:?}"
        );
        // an image without a digest is refused too
        let loose = hello_c().replace(&format!("@sha256:{D}"), "");
        assert!(refused(&loose)[0].msg.contains("must carry a digest"));
    }

    /// [D] pure
    #[test]
    fn class_parses_and_stays_out_of_the_key() {
        let text =
            hello_c() + "\n[[stage]]\nname = \"io\"\nclass = \"io-heavy\"\nrun = [\"true\"]\n";
        let p = load(&text, FILE).unwrap();
        assert_eq!(p.entry("io").unwrap().class, Class::IoHeavy);
        assert_eq!(p.entry("unit").unwrap().class, Class::Normal);
        assert!(
            refused(&(hello_c() + "\n[[stage]]\nname = \"b\"\nclass = \"huge\"\n"))[0]
                .msg
                .contains("light, normal or io-heavy")
        );
        assert!(forseti::SCHEDULING_ONLY.contains(&"class"));
        // two packs that differ only in class resolve to the same key's entry less its scheduling fields
        let key = |t: &str| {
            let p = load(t, FILE).unwrap();
            forseti::artifact_key(&forseti::KeyInputs {
                entry: p.resolve("io").unwrap(),
                toolchain: String::new(),
                blobs: vec![],
                overlay: vec![],
                used: vec![],
                inputs: vec![],
                recipe_files: vec![],
                period: 0,
            })
        };
        assert_eq!(key(&text), key(&text.replace("io-heavy", "light")));
    }

    /// [D] pure (runners repair batch 1): a stage's `priority` is gate, author or background, and `urgent` is no file's
    /// word; it stays out of the key
    #[test]
    fn priority_parses_refuses_urgent_and_stays_out_of_the_key() {
        let with = |p: &str| {
            hello_c()
                + &format!("\n[[stage]]\nname = \"io\"\npriority = \"{p}\"\nrun = [\"true\"]\n")
        };
        for ok in ["gate", "author", "background"] {
            assert!(load(&with(ok), FILE).is_ok(), "{ok}");
        }
        let e = refused(&with("urgent"));
        assert!(e[0].msg.contains("gate, author or background"), "{e:?}");
        assert!(!refused(&with("soon")).is_empty());
        assert!(forseti::SCHEDULING_ONLY.contains(&"priority"));
        let key = |t: &str| {
            let p = load(t, FILE).unwrap();
            forseti::artifact_key(&forseti::KeyInputs {
                entry: p.resolve("io").unwrap(),
                toolchain: String::new(),
                blobs: vec![],
                overlay: vec![],
                used: vec![],
                inputs: vec![],
                recipe_files: vec![],
                period: 0,
            })
        };
        assert_eq!(key(&with("gate")), key(&with("background")));
    }

    /// [D] pure
    #[test]
    fn stage_inputs_gate_and_split_parse() {
        let text = hello_c()
            + r#"
[[stage]]
name = "everything"
preset = "plain"
toolchain = "gcc"
run = ["true"]
inputs = ["packages/**", "!**/*.md"]
key-ignore = ["**/*.md"]
outputs = ["coverage/**"]
env = { CI = "1" }
class = "normal"
mem = [512, 4096]
split = "units"
needs = ["unit"]
select = "args:{name}"

[[stage]]
name = "on-host"
host = true
run = ["true"]

[gate]
stages = ["unit", "everything"]
max-age = { everything = "24h" }
"#;
        let p = load(&text, FILE).unwrap();
        let s = p.entry("everything").unwrap();
        assert_eq!(
            (s.split.as_deref(), s.preset.as_deref()),
            (Some("units"), Some("plain"))
        );
        assert_eq!(s.inputs, ["packages/**", "!**/*.md"]);
        assert_eq!(s.outputs, ["coverage/**"]);
        assert!(p.entry("on-host").unwrap().host);
        let g = p.gate.unwrap();
        assert_eq!(g.stages, ["unit", "everything"]);
        assert_eq!(g.max_age, [("everything".to_string(), 86400)]);
        // a gate naming an unknown stage is refused, and so is a pipeline
        let e = refused(&text.replace(
            "stages = [\"unit\", \"everything\"]",
            "stages = [\"unit\", \"nope\"]",
        ));
        assert!(
            e.iter()
                .any(|e| e.msg.contains("`[gate]` names the stage `nope`")),
            "{e:?}"
        );
        let e = refused(&text.replace(
            "check = [\"unit\", \"fuzz-smoke\"]",
            "check = [\"unit\", \"gone\"]",
        ));
        assert!(
            e.iter()
                .any(|e| e.msg.contains("pipeline `check` names the stage `gone`")),
            "{e:?}"
        );
        // a host stage never takes a toolchain
        let e = refused(&text.replace("host = true", "host = true\ntoolchain = \"gcc\""));
        assert!(e.iter().any(|e| e.msg.contains("`host = true`")), "{e:?}");
    }

    /// [D] pure: placeholders are checked; `{key:NAME}` only in `env`
    #[test]
    fn placeholders_are_validated() {
        let add = |extra: &str| hello_c() + &format!("\n[[stage]]\nname = \"p\"\n{extra}\n");
        assert!(
            refused(&add("run = [\"echo\", \"{nope}\"]"))[0]
                .msg
                .contains("unknown placeholder `{nope}`")
        );
        assert!(
            refused(&add("run = [\"echo\", \"{key:TOKEN}\"]"))[0]
                .msg
                .contains("only in `env`")
        );
        assert!(refused(&add("env = { T = \"{key:TOKEN}\" }")).is_empty());
        assert!(refused(&add("run = [\"sh\", \"-c\", \"echo ${HOME} {rows}\"]")).is_empty());
    }

    /// [D] pure: the pack is refused where the runner would refuse the job, by the runner's own rule for what a placeholder
    /// is: also after a `$`, and also in the command that lists a stage's units. The words say how to write the braces, and
    /// text that the runner leaves alone passes
    #[test]
    fn a_brace_of_another_language_is_refused_with_the_way_to_write_it() {
        let add = |extra: &str| hello_c() + &format!("\n[[stage]]\nname = \"p\"\n{extra}\n");
        for extra in [
            "run = [\"sh\", \"-c\", \"echo ${name}\"]",
            "run = [\"sh\", \"-c\", \"{ echo {name}; }\"]",
            "run = [\"true\"]\nenv = { T = \"${name}\" }",
            "run = [\"true\"]\nsplit = \"units\"\nunits = { command = [\"node\", \"-e\", \"${name}\"], reader = \"lines\" }",
        ] {
            let e = refused(&add(extra));
            assert_eq!(e.len(), 1, "{extra}: {e:?}");
            assert!(e[0].msg.contains("`{{name}}`"), "{extra}: {e:?}");
            assert!(e[0].line >= 46, "{extra}: the stage's own line: {e:?}");
        }
        let e = refused(&add("run = [\"sh\", \"-c\", \"echo ${out}\"]"));
        assert!(e.len() == 1 && e[0].msg.contains("{out:NAME}"), "{e:?}");
        for extra in [
            "run = [\"sh\", \"-c\", \"echo ${{name}} {{.Dir}} ${NAME} {1,2} { x }\"]",
            "run = [\"sh\", \"-c\", \"echo {foo_bar}\"]",
        ] {
            let e = refused(&add(extra));
            assert!(e.is_empty(), "{extra}: {e:?}");
        }
    }

    /// [D] pure: only an artifact build has a build folder and an output: a stage that names `{build}` or `{out}` (in
    /// its `run` or its `env`) is refused at its line, pointing at its preset's outputs; `{out:NAME}` stays allowed, and
    /// the artifact's own `{build}` (hello-c's) passes
    #[test]
    fn a_stage_may_not_use_the_build_folder() {
        let add = |extra: &str| hello_c() + &format!("\n[[stage]]\nname = \"p\"\n{extra}\n");
        for extra in [
            "run = [\"make\", \"O={build}\"]",
            "run = [\"echo\", \"{out}\"]",
            "run = [\"true\"]\nenv = { CARGO_TARGET_DIR = \"{build}\" }",
        ] {
            let e = refused(&add(extra));
            assert_eq!(e.len(), 1, "{extra}: {e:?}");
            assert!(e[0].msg.contains("{out:NAME}"), "{extra}: {e:?}");
            assert!(e[0].line >= 46, "{extra}: the stage's own line: {e:?}");
        }
        assert!(refused(&add("run = [\"true\"]\nenv = { T = \"{out:target}\" }")).is_empty());
        assert!(refused(&hello_c()).is_empty());
    }

    /// [D] pure: the pack's accepted parsers are the registry's names
    #[test]
    fn an_unknown_parser_is_refused() {
        let e = refused(&hello_c().replace("parser = \"tap\"", "parser = \"ert\""));
        assert!(e[0].msg.contains("no row parser `ert`"), "{e:?}");
        assert!(
            refused(&hello_c().replace("parser = \"tap\"", "parser = \"regex:^(?P<name>x)$\""))
                .is_empty()
        );
    }

    /// [D] pure: a project's own runner is no built-in parser; its old name is refused with the generic replacement
    #[test]
    fn the_removed_project_runner_parser_is_refused_naming_regex() {
        let e = refused(&hello_c().replace("parser = \"tap\"", "parser = \"domr\""));
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(
            e[0].msg.contains("`domr` is gone") && e[0].msg.contains("regex:PATTERN"),
            "{e:?}"
        );
        assert!(!PARSERS.contains(&"domr"));
    }

    /// [D] pure (D4): a stage's `progress` names one of the test-output readers; another name is refused by name, at the
    /// stage's line, and a known one is kept on the stage
    #[test]
    fn an_unknown_progress_reader_is_refused_by_name() {
        let add = |extra: &str| hello_c() + &format!("\n[[stage]]\nname = \"p\"\n{extra}\n");
        let e = refused(&add("run = [\"true\"]\nprogress = \"ert\""));
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(
            e[0].msg.contains("no progress reader `ert`") && e[0].msg.contains("nextest"),
            "{e:?}"
        );
        assert!(refused(&add("run = [\"true\"]\nprogress = \"nextest\"")).is_empty());
        let p = load(&add("run = [\"true\"]\nprogress = \"nextest\""), FILE).unwrap();
        assert_eq!(
            p.entry("p").and_then(|s| s.progress.as_deref()),
            Some("nextest")
        );
    }

    /// [D] pure (D7): a cache's `stats` names the command that prints its counts and one of the known readers; both are
    /// kept on the cache, and the cache reaches a stage's resolved entry with it
    #[test]
    fn a_cache_with_stats_names_a_known_reader() {
        let text = hello_c()
            + "\n[caches.objects]\nkind = \"compiler\"\n\
               stats = { command = [\"objs\", \"--show-stats\"], reader = \"cache-json\" }\n";
        assert!(refused(&text).is_empty(), "{:?}", refused(&text));
        let p = load(&text, FILE).unwrap();
        let c = p.caches.iter().find(|c| c.name == "objects").unwrap();
        assert_eq!(
            c.stats,
            Some(StatsDef {
                command: vec!["objs".into(), "--show-stats".into()],
                reader: "cache-json".into(),
            })
        );
        // a cache with none has none
        assert_eq!(
            load(
                &(hello_c() + "\n[caches.other]\nkind = \"compiler\"\n"),
                FILE
            )
            .unwrap()
            .caches
            .iter()
            .find(|c| c.name == "other")
            .unwrap()
            .stats,
            None
        );
    }

    /// [D] pure (D7): a `stats` that names a reader the runner does not have is refused by name, at the cache's line, with
    /// the readers there are; a `stats` with no command or no reader is refused too
    #[test]
    fn an_unknown_stats_reader_is_refused_by_name() {
        let add = |stats: &str| {
            hello_c() + &format!("\n[caches.objects]\nkind = \"compiler\"\nstats = {stats}\n")
        };
        let e = refused(&add("{ command = [\"objs\"], reader = \"nope\" }"));
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(
            e[0].msg.contains("no stats reader `nope`") && e[0].msg.contains("cache-json"),
            "{e:?}"
        );
        let e = refused(&add("{ reader = \"cache-json\" }"));
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(e[0].msg.contains("`command`"), "{e:?}");
        let e = refused(&add("{ command = [\"objs\"] }"));
        assert_eq!(e.len(), 1, "{e:?}");
        assert!(e[0].msg.contains("`reader`"), "{e:?}");
    }

    /// [D] pure: a stage on a preset that places `{jobs}` names no literal `-j N`, `--jobs N` or `--build-jobs N` (the
    /// job-sizing design §8); `{jobs}` and a stage on a preset without a jobs place are accepted
    #[test]
    fn a_literal_jobs_flag_on_a_preset_with_a_jobs_place_is_refused() {
        let stage = |preset: &str, run: &str| {
            with_stages(&format!(
                "[[stage]]\nname = \"b\"\npreset = \"{preset}\"\nrun = {run}\n"
            ))
        };
        for run in [
            "[\"cargo\", \"build\", \"-j\", \"6\"]",
            "[\"cargo\", \"build\", \"-j6\"]",
            "[\"sh\", \"-c\", \"x\", \"--jobs=4\"]",
            "[\"cargo\", \"nextest\", \"--build-jobs\", \"4\"]",
        ] {
            let e = refused(&stage("cargo", run));
            assert_eq!(e.len(), 1, "{run}: {e:?}");
            assert!(e[0].msg.contains("remove it"), "{run}: {e:?}");
        }
        assert!(
            refused(&stage(
                "cargo",
                "[\"cargo\", \"build\", \"-j\", \"{jobs}\"]"
            ))
            .is_empty()
        );
        assert!(refused(&stage("plain", "[\"cargo\", \"build\", \"-j\", \"6\"]")).is_empty());
    }

    /// [D] pure: a stage opts out of the output pool with `outputs-pool = false`; it is pooled without the field, and the
    /// opt-out is part of the stage's key
    #[test]
    fn a_stage_can_opt_out_of_the_output_pool() {
        let base = hello_c();
        let p = load(&base, FILE).unwrap();
        let off = base.replacen(
            "[[stage]]\nname = \"unit\"",
            "[[stage]]\nname = \"unit\"\noutputs-pool = false",
            1,
        );
        assert_ne!(base, off, "the fixture's first stage is `unit`");
        let q = load(&off, FILE).unwrap();
        assert!(p.entry("unit").unwrap().outputs_pool);
        assert!(!q.entry("unit").unwrap().outputs_pool);
    }

    /// [D] pure: a stage puts its `/tmp` on disk with `tmp = "disk"`; memory (a tmpfs) is the default and `"memory"`
    /// says so; any other word is refused
    #[test]
    fn a_stage_can_put_tmp_on_disk() {
        let base = hello_c();
        let with = |v: &str| {
            base.replacen(
                "[[stage]]\nname = \"unit\"",
                &format!("[[stage]]\nname = \"unit\"\ntmp = \"{v}\""),
                1,
            )
        };
        assert_ne!(base, with("disk"), "the fixture's first stage is `unit`");
        let tmp = |text: &str| load(text, FILE).unwrap().entry("unit").unwrap().tmp_disk;
        assert!(!tmp(&base));
        assert!(tmp(&with("disk")));
        assert!(!tmp(&with("memory")));
        let e = refused(&with("ram"));
        assert!(e[0].msg.contains("`tmp` is \"disk\""), "{e:?}");
    }

    /// A pack with a fetch artifact `pull` (extra lines EXTRA) and a stage `online` with `hosts`.
    fn networked(extra: &str) -> String {
        hello_c()
            + &format!(
                "\n[[artifact]]\nname = \"pull\"\nkind = \"fetch\"\ntoolchain = \"gcc\"\n{extra}\nsteps = [[\"get\"]]\n"
            )
    }

    /// [D] pure: a stage and a fetch artifact read their `hosts`, `pins`, `config`, `tree`, `refresh` and `pinned`,
    /// and a use reads `cow` and `at`
    #[test]
    fn a_networked_stage_and_a_fetch_parse_with_their_hosts() {
        let text = networked(
            "hosts = [\"crates.io:443\", \"*.crates.io:443\"]\npins = [\"Cargo.lock\"]\nconfig = [\".cargo/config.toml\"]\ntree = [\"src/lib.rs\"]\nrefresh = \"24h\"\npinned = \"none\"",
        ) + "\n[[stage]]\nname = \"online\"\ntoolchain = \"gcc\"\nhosts = [\"example.org:443\"]\nrun = [\"x\"]\nuses = [{ artifact = \"pull\", use = \"cow\", at = \"vendor\" }]\n";
        let p = load(&text, FILE).unwrap();
        let pull = p.entry("pull").unwrap();
        assert_eq!(pull.hosts, ["crates.io:443", "*.crates.io:443"]);
        assert_eq!(pull.pins, ["Cargo.lock"]);
        assert_eq!(pull.config, [".cargo/config.toml"]);
        assert_eq!(pull.tree, ["src/lib.rs"]);
        assert_eq!(pull.refresh.as_deref(), Some("24h"));
        assert_eq!(pull.pinned.as_deref(), Some("none"));
        let online = p.entry("online").unwrap();
        assert_eq!(online.hosts, ["example.org:443"]);
        assert_eq!(
            online.uses,
            [Use {
                artifact: "pull".into(),
                how: "cow".into(),
                at: Some("vendor".into()),
                keyed: true,
            }]
        );
    }

    /// [D] pure: `key-toolchain` is `true` or `false`, and only a fetch artifact has it: a command artifact and a stage
    /// [D] pure (incremental deps-cargo, B14 design note): `{prev}`, the runner's copy of the newest earlier folder of the
    /// same fetch, is named only in a fetch artifact's steps; a stage, a command artifact, a fetch's `env` that names it
    /// is refused at its line
    #[test]
    fn prev_is_named_only_in_a_fetchs_steps() {
        let fetch = |steps: &str, extra: &str| {
            hello_c()
                + &format!(
                    "\n[[artifact]]\nname = \"pull\"\nkind = \"fetch\"\ntoolchain = \"gcc\"\nhosts = [\"crates.io:443\"]\n{extra}\nsteps = [{steps}]\n"
                )
        };
        let ok = refused(&fetch("[\"sh\", \"-c\", \"cp -R {prev}/a {out}/a\"]", ""));
        assert!(ok.is_empty(), "{ok:?}");
        for (what, text) in [
            (
                "a fetch's env",
                fetch("[\"get\"]", "env = { P = \"{prev}\" }"),
            ),
            (
                "a stage",
                hello_c() + "\n[[stage]]\nname = \"p\"\nrun = [\"ls\", \"{prev}\"]\n",
            ),
            (
                "a command artifact",
                hello_c().replace("kind = \"command\"", "kind = \"command\"\ndir = \"{prev}\""),
            ),
        ] {
            let e = refused(&text);
            assert!(
                e.iter()
                    .any(|e| e.msg.contains("`{prev}`") && e.msg.contains("fetch")),
                "{what}: {e:?}"
            );
        }
    }

    /// refuse it with its line
    #[test]
    fn key_toolchain_is_for_a_fetch_artifact_only() {
        let ok = load(
            &networked("hosts = [\"crates.io:443\"]\nkey-toolchain = false"),
            FILE,
        )
        .unwrap();
        assert_eq!(
            ok.entry("pull").unwrap().raw.get("key-toolchain"),
            Some(&Canon::Bool(false))
        );
        let e = refused(&networked(
            "hosts = [\"crates.io:443\"]\nkey-toolchain = \"no\"",
        ));
        assert!(
            e.iter().any(|e| e.msg.contains("`true` or `false`")),
            "{e:?}"
        );
        let cmd = hello_c().replace(
            "kind = \"command\"",
            "kind = \"command\"\nkey-toolchain = false",
        );
        let e = refused(&cmd);
        assert!(
            e.iter()
                .any(|e| e.msg.contains("only a fetch artifact has `key-toolchain`")),
            "{e:?}"
        );
        let stage = hello_c().replace("[[stage]]", "[[stage]]\nkey-toolchain = false");
        assert!(!refused(&stage).is_empty());
    }

    /// [D] pure: a fetch with no `hosts` is refused unless its preset is `files`
    #[test]
    fn a_fetch_without_hosts_is_refused_unless_files() {
        let e = refused(&networked(""));
        assert!(
            e.iter().any(|e| e.msg.contains("hosts")),
            "a fetch without hosts: {e:?}"
        );
        let ok = refused(&networked("preset = \"files\"").replace("steps = [[\"get\"]]\n", ""));
        assert!(ok.is_empty(), "{ok:?}");
        // the one fetch with no steps is `files`, and `files` has none
        let both = refused(&networked("preset = \"files\""));
        assert!(
            both.iter().any(|e| e.msg.contains("no `steps`")),
            "{both:?}"
        );
        let neither =
            refused(&networked("hosts = [\"a.example:443\"]").replace("steps = [[\"get\"]]\n", ""));
        assert!(
            neither.iter().any(|e| e.msg.contains("needs `steps`")),
            "{neither:?}"
        );
    }

    /// [D] pure: an entry with hosts or of kind fetch holds no key, no `host = true` and no `features`; each refusal
    /// names its line
    #[test]
    fn hosts_with_keys_or_host_or_features_is_refused() {
        for (bad, word) in [
            ("env = { T = \"{key:token}\" }", "key"),
            ("host = true", "host"),
            ("features = [\"udmabuf\"]", "features"),
        ] {
            let text = networked(&format!("hosts = [\"crates.io:443\"]\n{bad}"));
            let e = refused(&text);
            let line = text.lines().position(|l| l.starts_with(bad)).unwrap() as u32 + 1;
            assert!(
                e.iter().any(|e| e.line == line
                    && e.msg.contains("a networked entry")
                    && e.msg.contains(word)),
                "{bad}: {e:?}"
            );
        }
    }

    /// [D] pure (the nested-containers design, 8): `nested-containers` is for a stage's job, never an artifact's build;
    /// a stage takes it
    #[test]
    fn nested_containers_on_an_artifact_is_refused() {
        let text = hello_c().replace(
            "kind = \"command\"",
            "kind = \"command\"\nfeatures = [\"nested-containers\"]",
        );
        let e = refused(&text);
        let line = text
            .lines()
            .position(|l| l.starts_with("features"))
            .unwrap() as u32
            + 1;
        assert!(
            e.iter().any(|e| e.line == line
                && e.msg.contains("nested-containers")
                && e.msg.contains("stage")),
            "{e:?}"
        );
        let stage = hello_c().replace(
            "[[stage]]\nname",
            "[[stage]]\nfeatures = [\"nested-containers\"]\nname",
        );
        assert!(stage.contains("nested-containers"), "{stage}");
        assert!(load(&stage, FILE).is_ok(), "{:?}", load(&stage, FILE).err());
    }

    /// [D] pure: only a stage and a fetch artifact may declare `hosts`
    #[test]
    fn hosts_on_a_command_or_image_artifact_is_refused() {
        let text = hello_c().replace(
            "kind = \"command\"",
            "kind = \"command\"\nhosts = [\"crates.io:443\"]",
        );
        let e = refused(&text);
        let line = text.lines().position(|l| l.starts_with("hosts")).unwrap() as u32 + 1;
        assert!(
            e.iter()
                .any(|e| e.line == line && e.msg.contains("only a stage or a fetch artifact")),
            "{e:?}"
        );
    }

    /// [D] pure: `git` is for a stage. An artifact's build gets no git dir, so the key is refused there, at its line, and
    /// never read with no effect
    #[test]
    fn git_on_an_artifact_is_refused() {
        let text = hello_c().replace("kind = \"command\"", "kind = \"command\"\ngit = \"ro\"");
        let e = refused(&text);
        let line = text.lines().position(|l| l.starts_with("git")).unwrap() as u32 + 1;
        assert!(
            e.iter()
                .any(|e| e.line == line && e.msg.contains("only a stage may set `git`")),
            "{e:?}"
        );
        let stage = hello_c().replace("[[stage]]\nname", "[[stage]]\ngit = \"ro\"\nname");
        assert!(stage.contains("git = \"ro\""), "{stage}");
        assert!(load(&stage, FILE).is_ok(), "{:?}", load(&stage, FILE).err());
    }

    /// [D] pure: `pinned = "none"` (or a fetch with no pins that is not `files`) without a `refresh` is a finding
    #[test]
    fn pinned_none_without_refresh_is_a_lint_finding() {
        let none = networked("hosts = [\"crates.io:443\"]\npinned = \"none\"");
        let e = refused(&none);
        assert!(e.iter().any(|e| e.msg.contains("refresh")), "{e:?}");
        let with = networked("hosts = [\"crates.io:443\"]\npinned = \"none\"\nrefresh = \"7d\"");
        assert!(refused(&with).is_empty());
        let pinned = networked("hosts = [\"crates.io:443\"]\npins = [\"Cargo.lock\"]");
        assert!(refused(&pinned).is_empty());
    }

    /// The pack `hello_c` with the command artifact `g` (extra lines EXTRA), on the `gcc` toolchain.
    fn with_artifact(extra: &str) -> String {
        hello_c()
            + &format!(
                "\n[[artifact]]\nname = \"g\"\nkind = \"command\"\ntoolchain = \"gcc\"\nsteps = [[\"make\"]]\n{extra}\n"
            )
    }

    /// [D] pure: an artifact's `closure` needs a preset whose `[fetch.closure]` says how its lock is a graph; a use with
    /// `key = false` needs a `closure`; an empty `closure` and a `closure` on a stage are refused
    #[test]
    fn a_closure_needs_its_presets_lock_graph_and_a_use_without_key_needs_a_closure() {
        let ok = with_artifact(
            "preset = \"cargo\"\nclosure = [\"app\"]\nuses = [{ artifact = \"dep\", key = false }]\n\
             [[artifact]]\nname = \"dep\"\nkind = \"command\"\ntoolchain = \"gcc\"\nsteps = [[\"make\"]]\n",
        );
        assert_eq!(refused(&ok), vec![], "a closure of a cargo artifact");
        let loaded = load(&ok, FILE).unwrap();
        let g = loaded.entry("g").unwrap();
        assert_eq!(g.closure, ["app"]);
        assert!(!g.uses[0].keyed);

        let no_preset = with_artifact("closure = [\"app\"]");
        let e = refused(&no_preset);
        assert!(e.iter().any(|l| l.msg.contains("`closure`")), "{e:?}");

        let no_graph = with_artifact("preset = \"gcc\"\nclosure = [\"app\"]");
        let e = refused(&no_graph);
        assert!(e.iter().any(|l| l.msg.contains("[fetch.closure]")), "{e:?}");

        let key_only = with_artifact(
            "uses = [{ artifact = \"dep\", key = false }]\n\
             [[artifact]]\nname = \"dep\"\nkind = \"command\"\ntoolchain = \"gcc\"\nsteps = [[\"make\"]]\n",
        );
        let e = refused(&key_only);
        assert!(e.iter().any(|l| l.msg.contains("`key = false`")), "{e:?}");

        let empty = with_artifact("preset = \"cargo\"\nclosure = []");
        let e = refused(&empty);
        assert!(
            e.iter().any(|l| l.msg.contains("names no package")),
            "{e:?}"
        );
    }

    /// [D] pure: every field a table takes is in `FIELDS`, the list the key's property row walks
    #[test]
    fn the_allowed_keys_are_in_the_fields_list() {
        for k in STAGE_ONLY
            .iter()
            .chain(ARTIFACT_ONLY)
            .chain(TOOLCHAIN)
            .chain(CACHE)
        {
            assert!(FIELDS.contains(k), "{k} is accepted but not in FIELDS");
        }
    }

    /// The pack `hello_c` with stages EXTRA (TOML), each on the `gcc` toolchain.
    fn with_stages(extra: &str) -> String {
        hello_c() + extra
    }

    fn field<'a>(c: &'a Canon, key: &str) -> Option<&'a Canon> {
        match c {
            Canon::Plist(kv) => kv.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn strs_of(c: Option<&Canon>) -> Vec<String> {
        match c {
            Some(Canon::List(l)) => l
                .iter()
                .filter_map(|x| match x {
                    Canon::Str(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => vec![],
        }
    }

    /// [D] pure: `deps = true` makes the fetch artifact `deps-<preset>` from the preset's `[fetch]` table, once for all
    /// the preset's stages; each stage uses it as the table says, with its `use-env` and its `prepare` before `run`
    #[test]
    fn deps_true_makes_one_artifact_per_preset_shared_by_its_stages() {
        let text = with_stages(
            "\n[[stage]]\nname = \"ta\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\ndeps = true\nrun = [\"cargo\", \"test\"]\n\
             \n[[stage]]\nname = \"tb\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\ndeps = true\nrun = [\"cargo\", \"build\"]\n",
        );
        let p = load(&text, FILE).unwrap();
        let fetches: Vec<_> = p
            .artifacts
            .iter()
            .filter(|a| a.name == "deps-cargo")
            .collect();
        assert_eq!(fetches.len(), 1, "one artifact for both stages");
        let f = fetches[0];
        assert_eq!(f.kind.as_deref(), Some("fetch"));
        assert_eq!(f.preset.as_deref(), Some("cargo"));
        assert_eq!(f.toolchain.as_deref(), Some("gcc"));
        assert_eq!(f.hosts, ["index.crates.io:443", "static.crates.io:443"]);
        assert!(
            f.pins.contains(&"**/Cargo.lock".to_string()),
            "{:?}",
            f.pins
        );
        assert!(
            field(&f.raw, "steps").is_some(),
            "the steps are the entry's"
        );
        for name in ["ta", "tb"] {
            let s = p.entry(name).unwrap();
            assert_eq!(
                s.uses,
                [Use {
                    artifact: "deps-cargo".into(),
                    how: "cow".into(),
                    at: None,
                    keyed: true,
                }],
                "{name}"
            );
            let env = field(&s.raw, "env").unwrap_or_else(|| panic!("{name} has no env"));
            assert_eq!(
                field(env, "CARGO_NET_OFFLINE"),
                Some(&Canon::Str("true".into())),
                "{name}"
            );
            assert_eq!(
                field(env, "CARGO_HOME"),
                Some(&Canon::Str("{art:deps-cargo}".into())),
                "{name}"
            );
            let run = strs_of(field(&s.raw, "run"));
            assert_eq!(&run[..2], ["sh", "-c"], "{name}: prepare runs before run");
            assert_eq!(&run[run.len() - 2..], ["cargo", name_cmd(name)], "{name}");
            assert!(
                field(&s.raw, "deps").is_none(),
                "{name}: deps is expanded away"
            );
        }
    }

    /// [D] pure (the flip's write-back proof: `lock` could not start, as the locked fetch fails on the stale lock the stage
    /// exists to write): a stage that `writes` a lock file of its preset gets the resolving fetch `deps-<preset>-resolve`,
    /// whose command (`cargo vendor`) takes no `--locked`; a stage that does not keeps the locked one, which is the download
    /// list and the offline unpack (no `cargo vendor`)
    #[test]
    fn a_stage_that_writes_a_lock_file_gets_the_resolving_fetch() {
        let text = with_stages(
            "\n[[stage]]\nname = \"ta\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\ndeps = true\nrun = [\"cargo\", \"test\"]\n\
             \n[[stage]]\nname = \"tl\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\ndeps = true\nwrites = [\"Cargo.lock\", \"**/Cargo.lock\"]\nrun = [\"cargo\", \"build\"]\n\
             \n[[stage]]\nname = \"tw\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\ndeps = true\nwrites = [\"**/*.rs\"]\nrun = [\"cargo\", \"fix\"]\n",
        );
        let p = load(&text, FILE).unwrap();
        let steps = |name: &str| format!("{:?}", field(&p.entry(name).unwrap().raw, "steps"));
        assert!(
            steps("deps-cargo").contains("vendor-config.toml")
                && !steps("deps-cargo").contains("cargo vendor"),
            "{}",
            steps("deps-cargo")
        );
        let resolve = steps("deps-cargo-resolve");
        assert!(resolve.contains("cargo vendor"), "{resolve}");
        assert!(!resolve.contains("--locked"), "{resolve}");
        let uses = |s: &str| {
            p.entry(s)
                .unwrap()
                .uses
                .iter()
                .map(|u| u.artifact.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(uses("ta"), ["deps-cargo"]);
        assert_eq!(uses("tl"), ["deps-cargo-resolve"]);
        // a write of other files keeps the locked fetch
        assert_eq!(uses("tw"), ["deps-cargo"]);
        // the stage's environment and its prepare name the artifact it uses
        let env = field(&p.entry("tl").unwrap().raw, "env").unwrap();
        assert_eq!(
            field(env, "CARGO_HOME"),
            Some(&Canon::Str("{art:deps-cargo-resolve}".into()))
        );
        // the locked fetch is the list of the lock files, unpacked: only the locks change its crates, so only they are
        // its key (a manifest edit with the same lock is the same artifact; the manager, 2026-12-21). It needs no config
        // and no tree. The resolving fetch runs `cargo vendor` over the manifests: they, the config and the target files
        // are its inputs too.
        let locked = p.entry("deps-cargo").unwrap();
        assert_eq!(locked.pins, ["**/Cargo.lock"], "deps-cargo");
        let raw = |e: &Entry, k: &str| strs_of(field(&e.raw, k));
        assert_eq!(raw(locked, "config"), Vec::<String>::new(), "deps-cargo");
        assert_eq!(raw(locked, "tree"), Vec::<String>::new(), "deps-cargo");
        let res = p.entry("deps-cargo-resolve").unwrap();
        for want in ["**/Cargo.lock", "**/Cargo.toml"] {
            assert!(res.pins.contains(&want.to_string()), "{:?}", res.pins);
        }
        assert!(raw(res, "config").contains(&".cargo/config.toml".to_string()));
        assert!(raw(res, "tree").contains(&"**/src/lib.rs".to_string()));
    }

    fn name_cmd(stage: &str) -> &'static str {
        if stage == "ta" { "test" } else { "build" }
    }

    /// [D] pure: `deps = { pins = [...] }` replaces the preset's `pins`
    #[test]
    fn deps_pins_override_the_presets_pins() {
        let text = with_stages(
            "\n[[stage]]\nname = \"ta\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\ndeps = { pins = [\"web/Cargo.toml\", \"web/Cargo.lock\"] }\nrun = [\"cargo\", \"test\"]\n",
        );
        let p = load(&text, FILE).unwrap();
        assert_eq!(
            p.entry("deps-cargo").unwrap().pins,
            ["web/Cargo.toml", "web/Cargo.lock"]
        );
    }

    /// [D] pure: two stages of one preset that ask for different pins, or other toolchains, are refused: one fetch
    /// artifact per preset
    #[test]
    fn stages_of_one_preset_that_disagree_on_deps_are_refused() {
        let text = with_stages(
            "\n[[stage]]\nname = \"ta\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\ndeps = { pins = [\"a\"] }\nrun = [\"x\"]\n\
             \n[[stage]]\nname = \"tb\"\ntoolchain = \"gcc\"\npreset = \"cargo\"\ndeps = true\nrun = [\"x\"]\n",
        );
        let e = refused(&text);
        assert!(
            e.iter()
                .any(|e| e.msg.contains("deps-cargo") && e.msg.contains("pins")),
            "{e:?}"
        );
    }

    /// [D] pure: `deps` on a stage whose preset has no `[fetch]` table, or that names no preset, or that has no `run`
    /// for the preset's `prepare` to go before, is refused at the stage's line
    #[test]
    fn a_preset_without_fetch_refuses_deps() {
        for (stage, word) in [
            ("preset = \"plain\"\ndeps = true\nrun = [\"x\"]", "[fetch]"),
            ("deps = true\nrun = [\"x\"]", "preset"),
            ("preset = \"npm\"\ndeps = true", "run"),
            ("preset = \"cargo\"\ndeps = 3\nrun = [\"x\"]", "deps"),
        ] {
            let text = with_stages(&format!(
                "\n[[stage]]\nname = \"ta\"\ntoolchain = \"gcc\"\n{stage}\n"
            ));
            let e = refused(&text);
            let line = text.lines().position(|l| l == "name = \"ta\"").unwrap() as u32;
            assert!(
                e.iter().any(|e| e.msg.contains(word) && e.line >= line),
                "{stage}: {e:?}"
            );
        }
    }
}
