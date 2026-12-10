//! `ratatoskr packs …` (`drgnx packs …`): the language pack tools.
//!
//! ```text
//! packs check DIR [--builtin] [--other DIR]…
//! packs sync --plan FILE [--out FILE]
//! packs sync --builtin OUT [--sources DIR] [PACK…]
//! packs load-check LIB NAME MIN_ABI [FILE=PATH]…
//! packs pin REPO COMMIT [--src DIR]
//! ```
//!
//! `pin` fetches a grammar at a commit and prints the `:repo`, `:commit`, `:tree-sha256` and `:src` of its
//! `:grammars` entry, with the ABI its `parser.c` declares (a comment line); it refuses a commit with no `parser.c`.
//!
//! `sync --plan` is the pack job's grammar half (`skald::job`): the plan (an `.eld` plist) lists the grammars to fetch
//! and build, and the answer, `(:ok t :staged (…))` or `(:ok nil :error "…")`, goes to `--out` (or stdout). Every
//! library is load-checked in a child of this same binary (`load-check`), so a grammar that crashes or loops there
//! fails the job and nothing else. Exit 0 when it staged, 1 when it did not.
//!
//! `sync --builtin OUT --sources DIR` reads each grammar's checkout from `DIR/NAME/COMMIT/` instead of fetching it (a CI
//! job's fetch step made them), and checks it against the pack's `:tree-sha256` all the same: the job needs no network.
//!
//! `load-check` is that child: it loads LIB, checks the ABI, compiles the queries, prints one answer line
//! (`skald::job::check_answer`) and exits 0, or 2 (ABI), 3 (query) or 4 (load).
//!
//! `check` reads the pack in DIR the way sync will (skald: the manifest, every file it names, the `highlights.scm`
//! subset, and, unless `--builtin`, the command, install, reserved-name and claim rules against the packs given with
//! `--other`). Needs no hub. Exit 0 when the pack passes, 1 when it does not (a line per problem on stderr), 2 for
//! arguments that do not parse.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use skald::{Claims, Source, check_dir};

#[derive(Debug, PartialEq, Eq)]
pub enum PacksCommand {
    Sync {
        plan: PathBuf,
        out: Option<PathBuf>,
    },
    /// `sync --builtin OUT [PACK…]`: the grammars of the built-in packs (default: those the hub parses with), built
    /// by the same job into OUT/grammars with their lock in OUT/drgnx.lock.eld.
    SyncBuiltin {
        out: PathBuf,
        packs: Vec<String>,
        /// `--sources DIR`: the grammars' checkouts are read from `DIR/NAME/COMMIT/` instead of fetched (no network).
        sources: Option<PathBuf>,
    },
    /// `install [PACK…]`: the same job, for the hub itself: the libraries go to `<data>/grammars/` and the lock to
    /// `<config>/drgnx.lock.eld`, which the hub reads at start.
    Install {
        packs: Vec<String>,
    },
    Pin {
        repo: String,
        commit: String,
        src: String,
    },
    LoadCheck {
        lib: PathBuf,
        name: String,
        min_abi: u32,
        queries: Vec<(String, PathBuf)>,
    },
    Check {
        dir: PathBuf,
        builtin: bool,
        others: Vec<PathBuf>,
    },
}

/// The arguments after `packs`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<PacksCommand> {
    use lexopt::Arg::{Long, Value as Word};
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    match p.next().map_err(e)? {
        Some(Word(v)) if v == "check" => {}
        Some(Word(v)) if v == "sync" => {
            let (mut plan, mut out, mut builtin, mut packs) = (None, None, None, Vec::new());
            let mut sources = None;
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("plan") => plan = Some(PathBuf::from(p.value().map_err(e)?)),
                    Long("out") => out = Some(PathBuf::from(p.value().map_err(e)?)),
                    Long("builtin") => builtin = Some(PathBuf::from(p.value().map_err(e)?)),
                    Long("sources") => sources = Some(PathBuf::from(p.value().map_err(e)?)),
                    Word(v) if builtin.is_some() => packs.push(v.to_string_lossy().into_owned()),
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            if let Some(out) = builtin {
                return Ok(PacksCommand::SyncBuiltin {
                    out,
                    packs,
                    sources,
                });
            }
            if sources.is_some() {
                return Err(villa::Error::invalid(
                    "`--sources` goes with `--builtin`: packs sync --builtin OUT --sources DIR [PACK…]",
                ));
            }
            let plan = plan.ok_or_else(|| {
                villa::Error::invalid(
                    "usage: packs sync --plan FILE [--out FILE] | --builtin OUT [--sources DIR] [PACK…]",
                )
            })?;
            return Ok(PacksCommand::Sync { plan, out });
        }
        Some(Word(v)) if v == "install" => {
            let mut packs = Vec::new();
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Word(v) => packs.push(v.to_string_lossy().into_owned()),
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            return Ok(PacksCommand::Install { packs });
        }
        Some(Word(v)) if v == "pin" => {
            let (mut words, mut src) = (Vec::new(), "src".to_string());
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Word(v) => words.push(v.to_string_lossy().into_owned()),
                    Long("src") => src = p.value().map_err(e)?.to_string_lossy().into_owned(),
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            let [repo, commit] = words.as_slice() else {
                return Err(villa::Error::invalid(
                    "usage: packs pin REPO COMMIT [--src DIR]",
                ));
            };
            return Ok(PacksCommand::Pin {
                repo: repo.clone(),
                commit: commit.clone(),
                src,
            });
        }
        Some(Word(v)) if v == "load-check" => {
            let words: Vec<OsString> = p.raw_args().map_err(e)?.collect();
            let usage = "usage: packs load-check LIB NAME MIN_ABI [FILE=PATH]…";
            let [lib, name, abi, rest @ ..] = words.as_slice() else {
                return Err(villa::Error::invalid(usage));
            };
            let min_abi = abi
                .to_str()
                .and_then(|a| a.parse().ok())
                .ok_or_else(|| villa::Error::invalid(usage))?;
            let mut queries = Vec::new();
            for q in rest {
                let q = q.to_str().ok_or_else(|| villa::Error::invalid(usage))?;
                let (file, path) = q
                    .split_once('=')
                    .ok_or_else(|| villa::Error::invalid(usage))?;
                queries.push((file.to_string(), PathBuf::from(path)));
            }
            return Ok(PacksCommand::LoadCheck {
                lib: PathBuf::from(lib),
                name: name
                    .to_str()
                    .ok_or(usage)
                    .map_err(|e| villa::Error::invalid(e.to_string()))?
                    .to_string(),
                min_abi,
                queries,
            });
        }
        Some(Word(v)) => {
            return Err(villa::Error::invalid(format!(
                "unknown packs subcommand {v:?}"
            )));
        }
        _ => {
            return Err(villa::Error::invalid(
                "packs needs a subcommand (check, sync, install, load-check, pin)",
            ));
        }
    }
    let (mut dir, mut builtin, mut others) = (None, false, Vec::new());
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Word(v) if dir.is_none() => dir = Some(PathBuf::from(v)),
            Long("builtin") => builtin = true,
            Long("other") => others.push(PathBuf::from(p.value().map_err(e)?)),
            Long(name) => {
                return Err(villa::Error::invalid(format!(
                    "packs check: unknown option --{name}"
                )));
            }
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let dir = dir.ok_or_else(|| {
        villa::Error::invalid("usage: packs check DIR [--builtin] [--other DIR]…")
    })?;
    Ok(PacksCommand::Check {
        dir,
        builtin,
        others,
    })
}

/// `packs …`: the exit code.
pub fn run(b: &saman::Blocking, cmd: PacksCommand) -> i32 {
    let (dir, builtin, others) = match cmd {
        PacksCommand::Check {
            dir,
            builtin,
            others,
        } => (dir, builtin, others),
        PacksCommand::Sync { plan, out } => return sync(b, &plan, out.as_deref()),
        PacksCommand::SyncBuiltin {
            out,
            packs,
            sources,
        } => return sync_builtin(b, &out, &packs, sources.as_deref()),
        PacksCommand::Install { packs } => {
            return install(b, &runstav::paths::Env::process(), &packs);
        }
        PacksCommand::Pin { repo, commit, src } => {
            return match skald::job::pin(b, &repo, &commit, &src) {
                Ok((tree, abi)) => {
                    annall::out_line(&format!(
                        "(:repo {} :commit {} :tree-sha256 {} :src {})  ; ABI {}",
                        lisp_string(&repo),
                        lisp_string(&commit),
                        lisp_string(&tree),
                        lisp_string(&src),
                        abi.map_or("?".to_string(), |a| a.to_string())
                    ));
                    0
                }
                Err(e) => {
                    annall::err_line(&e.to_string());
                    1
                }
            };
        }
        PacksCommand::LoadCheck {
            lib,
            name,
            min_abi,
            queries,
        } => return load_check(b, &lib, &name, min_abi, &queries),
    };
    let source = if builtin {
        Source::Builtin
    } else {
        Source::Fetched
    };
    let mut claims = Claims::default();
    for o in &others {
        let r = check_dir(b, o, Source::Builtin, &Claims::default());
        match r.manifest {
            Some(m) => claims.add_pack(&m),
            None => {
                annall::err_line(&format!("{}: not a readable pack", o.display()));
                return 1;
            }
        }
    }
    let report = check_dir(b, &dir, source, &claims);
    for q in &report.problems {
        annall::err_line(&format!("{}: {:?}: {}", q.path, q.kind, q.message));
    }
    if report.problems.is_empty() {
        let name = report.manifest.map(|m| m.pack).unwrap_or_default();
        annall::out_line(&format!("{name}: ok"));
        0
    } else {
        1
    }
}

/// The child of a sync: one answer line, and an exit code the parent does not need (it reads the line).
fn load_check(
    b: &saman::Blocking,
    lib: &Path,
    name: &str,
    min_abi: u32,
    queries: &[(String, PathBuf)],
) -> i32 {
    let mut texts = Vec::new();
    for (file, path) in queries {
        match eitri::fs::read_to_string(b, path) {
            Ok(t) => texts.push((file.clone(), t)),
            Err(e) => {
                annall::out_line(&format!("load {file}: {e}"));
                return 4;
            }
        }
    }
    let r = skald::job::check_library(lib, name, min_abi, &texts);
    annall::out_line(&(skald::job::check_answer(&r)).to_string());
    match r {
        Ok(_) => 0,
        Err(skald::job::JobError::Abi { .. }) => 2,
        Err(skald::job::JobError::Query { .. }) => 3,
        Err(_) => 4,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanUnit {
    name: String,
    repo: String,
    commit: String,
    tree_sha256: String,
    #[serde(default = "default_src")]
    src: String,
}

fn default_src() -> String {
    "src".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanQuery {
    grammar: String,
    file: String,
    path: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    version: i64,
    staging: PathBuf,
    #[serde(default = "default_abi")]
    min_abi: u32,
    #[serde(default)]
    units: Vec<PlanUnit>,
    #[serde(default)]
    queries: Vec<PlanQuery>,
}

fn default_abi() -> u32 {
    15
}

fn lisp_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn read_plan(b: &saman::Blocking, path: &Path) -> villa::Result<Plan> {
    let bytes = eitri::fs::read(b, path)
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    let nodes = huginn::read::read_all(&bytes, huginn::read::Limits::default())
        .map_err(|e| villa::Error::io(format!("the plan: {e}")))?;
    let [node] = nodes.as_slice() else {
        return Err(villa::Error::invalid("the plan is one plist"));
    };
    let plan: Plan = serde_path_to_error::deserialize(huginn::de::Deserializer::new(node))
        .map_err(|e| {
            villa::Error::invalid(format!("the plan: {}: {}", e.path(), e.inner().message))
        })?;
    if plan.version != 1 {
        return Err(villa::Error::invalid(format!(
            "plan version {} is not one this drgnx reads (1)",
            plan.version
        )));
    }
    Ok(plan)
}

/// `packs sync --plan`: the answer is `(:ok t :staged …)` or `(:ok nil :error …)`.
fn sync(b: &saman::Blocking, plan_path: &Path, out: Option<&Path>) -> i32 {
    let answer = (|| -> villa::Result<String> {
        let plan = read_plan(b, plan_path)?;
        let units: Vec<skald::job::Unit> = plan
            .units
            .into_iter()
            .map(|u| skald::job::Unit {
                name: u.name,
                repo: u.repo,
                commit: u.commit,
                tree_sha256: u.tree_sha256,
                src: u.src,
            })
            .collect();
        let mut queries = Vec::new();
        for q in plan.queries {
            let text = eitri::fs::read_to_string(b, &q.path)
                .map_err(|e| villa::Error::io(format!("{}: {e}", q.path.display())))?;
            queries.push(skald::job::Query {
                grammar: q.grammar,
                file: q.file,
                text,
            });
        }
        let mut opts = skald::job::Options::new(plan.staging, plan.min_abi);
        opts.checker = Some(std::env::current_exe().map_err(|e| villa::Error::io(e.to_string()))?);
        let staged = skald::job::run(b, &units, &queries, &opts)
            .map_err(|e| villa::Error::internal(e.to_string()))?;
        let rows: Vec<String> = staged
            .iter()
            .map(|s| {
                format!(
                    "(:name {} :commit {} :tree-sha256 {} :lib {} :lib-sha256 {} :abi {})",
                    lisp_string(&s.name),
                    lisp_string(&s.commit),
                    lisp_string(&s.tree_sha256),
                    lisp_string(&s.lib.to_string_lossy()),
                    lisp_string(&s.lib_sha256),
                    s.abi
                )
            })
            .collect();
        Ok(format!("(:ok t :staged ({}))\n", rows.join("\n  ")))
    })();
    let (text, code) = match answer {
        Ok(t) => (t, 0),
        Err(e) => (
            format!("(:ok nil :error {})\n", lisp_string(e.message())),
            1,
        ),
    };
    match out {
        Some(p) => {
            if let Err(e) = eitri::fs::write(b, p, &text) {
                annall::err_line(&format!("{}: {e}", p.display()));
                return 1;
            }
        }
        None => annall::out_text(&text),
    }
    code
}

/// The packs whose grammars the hub parses with.
const HUB_PACKS: [&str; 11] = [
    "rust",
    "c",
    "cpp",
    "shell",
    "python",
    "javascript",
    "typescript",
    "tsx",
    "go",
    "java",
    "csharp",
];

/// `packs sync --builtin OUT [PACK…]`: builds the owned grammars of the built-in packs PACKS (the hub's eleven when none
/// is named) with the pack job, lays them out as `OUT/grammars/NAME/COMMIT/` and writes `OUT/drgnx.lock.eld`, a lock
/// whose `:grammars` are what the hub's registry reads (`skald::registry`). The tests of every crate that parses
/// code run against this; its key is the packs' pins (`test/packs/hub-grammars.sh`).
fn sync_builtin(b: &saman::Blocking, out: &Path, packs: &[String], sources: Option<&Path>) -> i32 {
    let run = || -> villa::Result<()> {
        let names: Vec<String> = if packs.is_empty() {
            HUB_PACKS.iter().map(|s| (*s).to_owned()).collect()
        } else {
            packs.to_vec()
        };
        let rows = build_builtin(
            b,
            &out.join("grammars"),
            &out.join("staging"),
            &names,
            sources,
        )?;
        let rows: Vec<String> = rows.into_iter().map(|(_, r)| r).collect();
        eitri::fs::write(
            b,
            out.join("drgnx.lock.eld"),
            format!(
                "(:version 1 :packages nil :grammars ({}))\n",
                rows.join("\n  ")
            ),
        )
        .map_err(|e| villa::Error::io(e.to_string()))?;
        Ok(())
    };
    match run() {
        Ok(()) => 0,
        Err(e) => {
            annall::err_line(&format!("packs sync --builtin: {e}"));
            1
        }
    }
}

/// Builds the owned grammars of the built-in packs NAMES with the pack job in STAGING (removed after) and lays each
/// library out as `GRAMMARS/NAME/COMMIT/`. The answer is the lock rows, `(NAME :commit C :lib-sha256 S)`, by grammar
/// name.
fn build_builtin(
    b: &saman::Blocking,
    grammars: &Path,
    staging: &Path,
    names: &[String],
    sources: Option<&Path>,
) -> villa::Result<Vec<(String, String)>> {
    let mut units: Vec<skald::job::Unit> = Vec::new();
    for n in names {
        let m = skald::builtin::get(n)
            .ok_or_else(|| villa::Error::not_found(format!("{n} is not a built-in pack")))?;
        for g in &m.grammars {
            let (Some(repo), Some(commit), Some(tree)) = (&g.repo, &g.commit, &g.tree_sha256)
            else {
                continue;
            };
            if units.iter().any(|u| u.name == g.name) {
                continue;
            }
            units.push(skald::job::Unit {
                name: g.name.clone(),
                repo: repo.clone(),
                commit: commit.clone(),
                tree_sha256: tree.clone(),
                src: g.src.clone().unwrap_or_else(|| "src".into()),
            });
        }
    }
    let mut opts = skald::job::Options::new(staging.to_path_buf(), 14);
    opts.checker = Some(std::env::current_exe().map_err(|e| villa::Error::io(e.to_string()))?);
    opts.sources = sources.map(Path::to_path_buf);
    let staged = skald::job::run(b, &units, &[], &opts)
        .map_err(|e| villa::Error::internal(e.to_string()))?;
    let mut rows = Vec::new();
    for s in &staged {
        let dir = grammars.join(&s.name).join(&s.commit);
        eitri::fs::create_dir_all(b, &dir)
            .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
        let name = s
            .lib
            .file_name()
            .ok_or_else(|| villa::Error::invalid("a library with no name"))?;
        eitri::fs::copy(b, &s.lib, dir.join(name))
            .map_err(|e| villa::Error::io(format!("{}: {e}", s.lib.display())))?;
        rows.push((
            s.name.clone(),
            format!(
                "({} :commit {} :lib-sha256 {})",
                s.name,
                lisp_string(&s.commit),
                lisp_string(&s.lib_sha256)
            ),
        ));
    }
    annall::done(eitri::fs::remove_dir_all(b, staging), "remove_dir_all");
    Ok(rows)
}

/// `packs install [PACK…]`: the grammars of the built-in packs PACKS (the hub's eleven when none is named, less the
/// ones the lock says you removed) built by the pack job into `<data>/grammars/NAME/COMMIT/`, and the lock
/// `<config>/drgnx.lock.eld` written with them ([`merged_lock`]). It needs git, the network and a C compiler, as the
/// job does. A running hub is then told to read the packs again (`search/packs-reload`); one not running reads the lock
/// when it starts. Either way the code index parses its files again (its language stamp moved).
fn install(b2: &saman::Blocking, env: &runstav::paths::Env, packs: &[String]) -> i32 {
    let run = || -> villa::Result<(usize, PathBuf)> {
        let grammars = runstav::paths::data_dir(env).join("grammars");
        let config = runstav::paths::config_dir(env);
        let lock_file = config.join("drgnx.lock.eld");
        let old = match eitri::fs::read(b2, &lock_file) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => b"(:version 1)".to_vec(),
            Err(e) => return Err(villa::Error::io(format!("{}: {e}", lock_file.display()))),
        };
        // a lock this cannot keep is refused before anything is built
        merged_lock(&old, &grammars, &[], packs)?;
        let removed = skald::registry::removed_from_lock(&old);
        let names: Vec<String> = if packs.is_empty() {
            HUB_PACKS
                .iter()
                .filter(|p| !removed.iter().any(|r| r == *p))
                .map(|s| (*s).to_owned())
                .collect()
        } else {
            packs.to_vec()
        };
        let staging = grammars.join(format!(".staging-{}", std::process::id()));
        let rows = build_builtin(b2, &grammars, &staging, &names, None)?;
        let text = merged_lock(&old, &grammars, &rows, packs)?;
        eitri::fs::create_dir_all(b2, &config)
            .map_err(|e| villa::Error::io(format!("{}: {e}", config.display())))?;
        eitri::fs::write(b2, &lock_file, text).map_err(|e| villa::Error::io(e.to_string()))?;
        Ok((rows.len(), lock_file))
    };
    match run() {
        Ok((n, lock)) => {
            annall::out_line(&format!("installed {n} grammars ({})", lock.display()));
            annall::out_line(&reload_line(b2, env));
            0
        }
        Err(e) => {
            annall::err_line(&format!("packs install: {e}"));
            1
        }
    }
}

/// Tells a running hub to read the packs again (`search/packs-reload`, explicit: nothing watches the lock) and says what
/// happened. No hub running is not a failure: it reads the lock when it starts.
fn reload_line(b: &saman::Blocking, env: &runstav::paths::Env) -> String {
    let call =
        crate::client::Client::user(b, env, std::time::Duration::from_secs(5)).and_then(|mut c| {
            c.call(
                "search/packs-reload",
                serde_json::json!({}),
                std::time::Duration::from_secs(120),
            )
        });
    match call {
        Ok(v) if v.as_bool() == Some(true) => {
            "the running hub parses with them now; its code indexes parse their files again"
                .to_owned()
        }
        Ok(_) => "the running hub already parsed with them".to_owned(),
        Err(_) => "no hub is running to tell; it reads them when it starts".to_owned(),
    }
}

/// The lock `install` writes: OLD's grammars with ROWS put in by name, sorted, and OLD's `:removed-packs` less the
/// packs NAMED (installing a pack by name takes back its removal). OLD may hold only what this lock holds
/// (`:version`, `:packages nil`, `:grammars`, `:removed-packs`): a lock with anything else is refused and left as it
/// is, never rewritten without it.
fn merged_lock(
    old: &[u8],
    grammars: &Path,
    rows: &[(String, String)],
    named: &[String],
) -> villa::Result<String> {
    use huginn::value::{Datum, Node};
    let forms = huginn::read::read_all(old, huginn::read::Limits::default())
        .map_err(|e| villa::Error::invalid(format!("the lock does not read: {e}")))?;
    let items: &[Node] = match forms.as_slice() {
        [] => &[],
        [n] => match &n.datum {
            Datum::List(v) => v,
            Datum::Sym(s) if s == "nil" => &[],
            _ => return Err(villa::Error::invalid("the lock holds no plist")),
        },
        _ => return Err(villa::Error::invalid("the lock is more than one form")),
    };
    for pair in items.chunks(2) {
        let Datum::Sym(key) = &pair[0].datum else {
            return Err(villa::Error::invalid("the lock is not a plist"));
        };
        let nil = pair.get(1).is_some_and(|v| match &v.datum {
            Datum::Sym(s) => s == "nil",
            Datum::List(l) => l.is_empty(),
            _ => false,
        });
        match key.as_str() {
            ":version" | ":grammars" | ":removed-packs" => {}
            ":packages" if nil => {}
            other => {
                return Err(villa::Error::invalid(format!(
                    "the lock holds {other}, which `packs install` does not write: it is left as it is"
                )));
            }
        }
    }
    let mut by_name: std::collections::BTreeMap<String, String> =
        skald::registry::from_lock(old, grammars)
            .map_err(|e| villa::Error::invalid(format!("the lock: {e}")))?
            .into_iter()
            .filter_map(|e| {
                let commit = e.lib.parent()?.file_name()?.to_str()?.to_owned();
                let row = format!(
                    "({} :commit {} :lib-sha256 {})",
                    e.name,
                    lisp_string(&commit),
                    lisp_string(&e.sha256)
                );
                Some((e.name, row))
            })
            .collect();
    for (name, row) in rows {
        by_name.insert(name.clone(), row.clone());
    }
    let rows: Vec<String> = by_name.into_values().collect();
    let mut text = format!(
        "(:version 1 :packages nil :grammars ({})",
        rows.join("\n  ")
    );
    let removed: Vec<String> = skald::registry::removed_from_lock(old)
        .into_iter()
        .filter(|p| !named.contains(p))
        .map(|p| lisp_string(&p))
        .collect();
    if !removed.is_empty() {
        text.push_str(&format!(" :removed-packs ({})", removed.join(" ")));
    }
    text.push_str(")\n");
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }

    #[test]
    fn install_takes_pack_names() {
        assert_eq!(
            parse(args(&["install"])),
            Ok(PacksCommand::Install { packs: vec![] })
        );
        assert_eq!(
            parse(args(&["install", "rust", "go"])),
            Ok(PacksCommand::Install {
                packs: vec!["rust".into(), "go".into()]
            })
        );
        assert!(parse(args(&["install", "--all"])).is_err());
    }

    /// [D] `sync --builtin OUT --sources DIR [PACK…]` reads the grammars' checkouts from DIR; without the flag it fetches
    #[test]
    fn sync_builtin_takes_a_sources_folder() {
        assert_eq!(
            parse(args(&[
                "sync",
                "--builtin",
                "/o",
                "--sources",
                "/s",
                "rust"
            ])),
            Ok(PacksCommand::SyncBuiltin {
                out: "/o".into(),
                packs: vec!["rust".into()],
                sources: Some("/s".into())
            })
        );
        assert_eq!(
            parse(args(&["sync", "--builtin", "/o"])),
            Ok(PacksCommand::SyncBuiltin {
                out: "/o".into(),
                packs: vec![],
                sources: None
            })
        );
    }

    fn row(name: &str, commit: &str, sha: &str) -> (String, String) {
        (
            name.into(),
            format!("({name} :commit \"{commit}\" :lib-sha256 \"{sha}\")"),
        )
    }

    #[test]
    fn an_install_into_no_lock_writes_a_lock_of_its_grammars() {
        let lock = merged_lock(
            b"(:version 1)",
            Path::new("/g"),
            &[row("rust", "c1", "s1")],
            &[],
        )
        .unwrap();
        assert_eq!(
            lock,
            "(:version 1 :packages nil :grammars ((rust :commit \"c1\" :lib-sha256 \"s1\")))\n"
        );
        let entries = skald::registry::from_lock(lock.as_bytes(), Path::new("/g")).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].lib,
            PathBuf::from(format!(
                "/g/rust/c1/libtree-sitter-rust.{}",
                skald::job::LIB_EXT
            ))
        );
    }

    #[test]
    fn an_install_keeps_the_other_grammars_and_replaces_its_own() {
        let old = b"(:version 1 :packages nil :grammars ((rust :commit \"old\" :lib-sha256 \"s0\")\n  (go :commit \"g0\" :lib-sha256 \"gs\")))\n";
        let lock = merged_lock(old, Path::new("/g"), &[row("rust", "c1", "s1")], &[]).unwrap();
        assert_eq!(
            lock,
            "(:version 1 :packages nil :grammars ((go :commit \"g0\" :lib-sha256 \"gs\")\n  (rust :commit \"c1\" :lib-sha256 \"s1\")))\n"
        );
    }

    #[test]
    fn a_lock_with_more_than_grammars_is_refused_and_left() {
        let e = merged_lock(b"(:version 1 :packs ((x)))", Path::new("/g"), &[], &[]).unwrap_err();
        assert!(e.message().contains(":packs"), "{e}");
        let e = merged_lock(b"(:version 1 :packages (a))", Path::new("/g"), &[], &[]).unwrap_err();
        assert!(e.message().contains(":packages"), "{e}");
        assert!(merged_lock(b"not a plist", Path::new("/g"), &[], &[]).is_err());
    }

    #[test]
    fn installing_a_removed_pack_by_name_takes_its_removal_back() {
        let old = b"(:version 1 :removed-packs (\"go\" \"java\"))";
        let lock = merged_lock(
            old,
            Path::new("/g"),
            &[row("go", "g1", "gs")],
            &["go".into()],
        )
        .unwrap();
        assert_eq!(
            skald::registry::removed_from_lock(lock.as_bytes()),
            vec!["java".to_string()]
        );
        assert!(lock.contains("(go :commit \"g1\""), "{lock}");
    }

    #[test]
    fn check_takes_a_folder_and_options() {
        assert_eq!(
            parse(args(&["check", "p", "--builtin", "--other", "q"])),
            Ok(PacksCommand::Check {
                dir: "p".into(),
                builtin: true,
                others: vec!["q".into()]
            })
        );
        assert!(parse(args(&["check"])).is_err());
        assert!(parse(args(&["check", "p", "--nope"])).is_err());
        assert!(parse(args(&["list"])).is_err());
        assert_eq!(
            parse(args(&["sync", "--plan", "p.eld", "--out", "o.eld"])),
            Ok(PacksCommand::Sync {
                plan: "p.eld".into(),
                out: Some("o.eld".into())
            })
        );
        assert!(parse(args(&["sync"])).is_err());
        assert_eq!(
            parse(args(&[
                "load-check",
                "l.so",
                "json",
                "15",
                "q/tags.scm=/tmp/x"
            ])),
            Ok(PacksCommand::LoadCheck {
                lib: "l.so".into(),
                name: "json".into(),
                min_abi: 15,
                queries: vec![("q/tags.scm".into(), "/tmp/x".into())]
            })
        );
        assert!(parse(args(&["load-check", "l.so", "json", "x"])).is_err());
    }

    #[test]
    fn a_missing_pack_fails_and_a_good_one_passes() {
        saman::entry(|b| {
            let d = std::env::temp_dir().join(format!("packs-cli-{}", std::process::id()));
            eitri::fs::create_dir_all(b, &d).unwrap();
            let cmd = |dir: &std::path::Path| PacksCommand::Check {
                dir: dir.into(),
                builtin: false,
                others: vec![],
            };
            assert_eq!(run(b, cmd(&d)), 1);
            eitri::fs::write(b,
            d.join("pack.eld"),
            r#"(:pack "scala" :schema 1 :version "1" :name "Scala" :summary "s" :license "MIT")"#,
        )
        .unwrap();
            assert_eq!(run(b, cmd(&d)), 0);
            eitri::fs::remove_dir_all(b, &d).unwrap();
        })
        .unwrap();
    }
}
