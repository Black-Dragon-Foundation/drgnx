//! `ratatoskr packs …` (`drgnx packs …`): the language pack tools.
//!
//! ```text
//! packs check DIR [--builtin] [--other DIR]…
//! packs sync --builtin OUT [--sources DIR] [PACK…]
//! packs load-check LIB NAME MIN_ABI [FILE=PATH]…
//! packs build NAME TREE SRC OUT
//! packs fetch REPO COMMIT DEST
//! packs pin REPO COMMIT [--src DIR]
//! packs list [--json]
//! packs add FOLDER|ADDRESS[@COMMIT] [--yes]
//! packs remove NAME
//! ```
//!
//! `list`, `add` and `remove` are calls of the hub (`packs/*`), and so is `install NAME` while a hub runs: the hub is the
//! one owner of the packs' states. `add` shows what a yes lets happen and the tree that it names, and asks; a pipe or a
//! script says `--yes`. A no removes the staged source.
//!
//! `pin` fetches a grammar at a commit and prints the `repo`, `commit`, `tree_sha256` and `src` lines of its
//! `[[grammars]]` entry, with the ABI its `parser.c` declares (a comment line); it refuses a commit with no `parser.c`.
//!
//! `sync --builtin` and `install` run the pack job's grammar half (`skald::job`). Every library is load-checked in a
//! child of this same binary (`load-check`), so a grammar that crashes or loops there fails the job and nothing else.
//!
//! `sync --builtin OUT --sources DIR` reads each grammar's checkout from `DIR/NAME/COMMIT/` instead of fetching it (a CI
//! job's fetch step made them), and checks it against the pack's `tree_sha256` all the same: the job needs no network.
//!
//! `load-check` is that child: it loads LIB, checks the ABI, compiles the queries, prints one answer line
//! (`skald::job::check_answer`) and exits 0, or 2 (ABI), 3 (query) or 4 (load).
//!
//! `build` is the compiler's child, in the sandbox too: it compiles SRC of the source TREE into OUT and prints `ok`, or
//! `build MESSAGE` and exits 2.
//!
//! `fetch` is git's child: it checks COMMIT of REPO out into DEST and prints `ok`, or `fetch MESSAGE` and exits 2. It
//! runs in the sandbox with a network that reaches the repository's host alone. So `pin` and `sync` without `--sources`
//! need the sandbox too, and take public `https` addresses only.
//!
//! `check` reads the pack in DIR the way sync will (skald: the manifest, every file it names, the `highlights.scm`
//! subset, and, unless `--builtin`, the command, install, reserved-name and claim rules against the packs given with
//! `--other`). Needs no hub. Exit 0 when the pack passes, 1 when it does not (a line per problem on stderr), 2 for
//! arguments that do not parse.

use crate::update::from_cwd;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use skald::{Claims, Source, check_dir};

#[derive(Debug, PartialEq, Eq)]
pub enum PacksCommand {
    /// `sync --builtin OUT [PACK…]`: the grammars of the languages (default: those the hub parses with), built
    /// by the pack job into OUT/grammars with their lock in OUT/drgnx.lock.toml.
    SyncBuiltin {
        out: PathBuf,
        packs: Vec<String>,
        /// `--packs DIR`: the language folders are read from DIR (a source tree's `packs/`), not from the installed
        /// ones: a release binary has none before a hub took them.
        from: Option<PathBuf>,
        /// `--sources DIR`: the grammars' checkouts are read from `DIR/NAME/COMMIT/` instead of fetched (no network).
        sources: Option<PathBuf>,
    },
    /// `install [PACK…]`: the same job, for the hub itself: the libraries go to `<data>/grammars/` and the lock to
    /// `<config>/drgnx.lock.toml`, which the hub reads at start.
    Install {
        packs: Vec<String>,
    },
    List {
        json: bool,
    },
    /// `add SOURCE`: a folder, or a public `https` git repository, with its commit after the last `@`.
    Add {
        source: String,
        yes: bool,
    },
    Remove {
        name: String,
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
    Build {
        name: String,
        tree: PathBuf,
        src: String,
        out: PathBuf,
    },
    Fetch {
        repo: String,
        commit: String,
        dest: PathBuf,
    },
    Check {
        dir: PathBuf,
        builtin: bool,
        others: Vec<PathBuf>,
        /// `--sources DIR`: as for `sync`, so that the parser test needs no network.
        sources: Option<PathBuf>,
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
            let (mut builtin, mut packs, mut sources) = (None, Vec::new(), None);
            let mut from = None;
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("builtin") => builtin = Some(PathBuf::from(p.value().map_err(e)?)),
                    Long("sources") => sources = Some(PathBuf::from(p.value().map_err(e)?)),
                    Long("packs") => from = Some(PathBuf::from(p.value().map_err(e)?)),
                    Word(v) if builtin.is_some() => packs.push(v.to_string_lossy().into_owned()),
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            let out = builtin.ok_or_else(|| {
                villa::Error::invalid(
                    "usage: packs sync --builtin OUT [--packs DIR] [--sources DIR] [PACK…]",
                )
            })?;
            return Ok(PacksCommand::SyncBuiltin {
                out,
                packs,
                from,
                sources,
            });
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
        Some(Word(v)) if v == "list" => {
            let mut json = false;
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Long("json") => json = true,
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            return Ok(PacksCommand::List { json });
        }
        Some(Word(v)) if v == "add" => {
            let (mut words, mut yes) = (Vec::new(), false);
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Word(v) => words.push(v.into_string().map_err(|_| {
                        villa::Error::invalid("packs add: the source is plain text")
                    })?),
                    Long("yes") => yes = true,
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            let [source] = words.as_slice() else {
                return Err(villa::Error::invalid(
                    "usage: packs add FOLDER|ADDRESS[@COMMIT] [--yes]",
                ));
            };
            return Ok(PacksCommand::Add {
                source: source.clone(),
                yes,
            });
        }
        Some(Word(v)) if v == "remove" => {
            let mut words = Vec::new();
            while let Some(arg) = p.next().map_err(e)? {
                match arg {
                    Word(v) => words.push(v.to_string_lossy().into_owned()),
                    other => return Err(villa::Error::invalid(other.unexpected().to_string())),
                }
            }
            let [name] = words.as_slice() else {
                return Err(villa::Error::invalid("usage: packs remove NAME"));
            };
            return Ok(PacksCommand::Remove { name: name.clone() });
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
        Some(Word(v)) if v == "build" => {
            let words: Vec<OsString> = p.raw_args().map_err(e)?.collect();
            let usage = "usage: packs build NAME TREE SRC OUT";
            let [name, tree, src, out] = words.as_slice() else {
                return Err(villa::Error::invalid(usage));
            };
            let text = |w: &OsString| {
                w.to_str()
                    .map(str::to_owned)
                    .ok_or_else(|| villa::Error::invalid(usage))
            };
            return Ok(PacksCommand::Build {
                name: text(name)?,
                tree: PathBuf::from(tree),
                src: text(src)?,
                out: PathBuf::from(out),
            });
        }
        Some(Word(v)) if v == "fetch" => {
            let words: Vec<OsString> = p.raw_args().map_err(e)?.collect();
            let usage = "usage: packs fetch REPO COMMIT DEST";
            let [repo, commit, dest] = words.as_slice() else {
                return Err(villa::Error::invalid(usage));
            };
            let text = |w: &OsString| {
                w.to_str()
                    .map(str::to_owned)
                    .ok_or_else(|| villa::Error::invalid(usage))
            };
            return Ok(PacksCommand::Fetch {
                repo: text(repo)?,
                commit: text(commit)?,
                dest: PathBuf::from(dest),
            });
        }
        Some(Word(v)) => {
            return Err(villa::Error::invalid(format!(
                "unknown packs subcommand {v:?}"
            )));
        }
        _ => {
            return Err(villa::Error::invalid(
                "packs needs a subcommand (list, add, install, remove, check, sync, load-check, pin)",
            ));
        }
    }
    let (mut dir, mut builtin, mut others) = (None, false, Vec::new());
    let mut sources = None;
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Word(v) if dir.is_none() => dir = Some(PathBuf::from(v)),
            Long("builtin") => builtin = true,
            Long("other") => others.push(PathBuf::from(p.value().map_err(e)?)),
            Long("sources") => sources = Some(PathBuf::from(p.value().map_err(e)?)),
            Long(name) => {
                return Err(villa::Error::invalid(format!(
                    "packs check: unknown option --{name}"
                )));
            }
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let dir = dir.ok_or_else(|| {
        villa::Error::invalid("usage: packs check DIR [--builtin] [--other DIR]… [--sources DIR]")
    })?;
    Ok(PacksCommand::Check {
        dir,
        builtin,
        others,
        sources,
    })
}

/// `packs …`: the exit code.
pub fn run(b: &saman::Blocking, cmd: PacksCommand) -> i32 {
    let (dir, builtin, others, sources) = match cmd {
        PacksCommand::Check {
            dir,
            builtin,
            others,
            sources,
        } => {
            let cwd = match std::env::current_dir() {
                Ok(cwd) => cwd,
                Err(e) => {
                    annall::err_line(&format!("packs check: the folder the command runs in: {e}"));
                    return 1;
                }
            };
            // the readers of a folder's files take absolute paths only
            let absolute = |p: PathBuf| from_cwd(&cwd, &p);
            (
                absolute(dir),
                builtin,
                others.into_iter().map(absolute).collect::<Vec<_>>(),
                sources.map(absolute),
            )
        }
        PacksCommand::SyncBuiltin {
            out,
            packs,
            from,
            sources,
        } => return sync_builtin(b, &out, &packs, from.as_deref(), sources.as_deref()),
        PacksCommand::Install { packs } => {
            let env = runstav::paths::Env::process();
            let hub =
                crate::client::Client::user(b, &env, std::time::Duration::from_secs(2)).is_ok();
            if hub && !packs.is_empty() {
                return through_hub(b, &env, |c| install_through(c, &packs));
            }
            return install(b, &env, &packs);
        }
        PacksCommand::List { json } => {
            let env = runstav::paths::Env::process();
            return through_hub(b, &env, |c| {
                let list = c.call("packs/list", serde_json::json!({}), CALL)?;
                if json {
                    annall::out_line(&list.to_string());
                } else {
                    annall::out_text(&format_list(&list));
                }
                Ok(0)
            });
        }
        PacksCommand::Add { source, yes } => {
            let env = runstav::paths::Env::process();
            let source = match source_of(&source) {
                Ok(source) => source,
                Err(e) => {
                    annall::err_line(&format!("drgnx packs add: {e}"));
                    return 1;
                }
            };
            return through_hub(b, &env, |c| add_through(c, source, yes));
        }
        PacksCommand::Remove { name } => {
            let env = runstav::paths::Env::process();
            return through_hub(b, &env, |c| {
                c.call("packs/remove", serde_json::json!({"name": name}), WORK)?;
                annall::out_line(&format!("removed {name}"));
                Ok(0)
            });
        }
        PacksCommand::Pin { repo, commit, src } => {
            let staging = std::env::temp_dir().join(format!("skald-pin-{}", std::process::id()));
            let opts = job_options(b, &runstav::paths::Env::process(), &staging);
            let pinned = skald::job::pin(b, &repo, &commit, &src, &opts);
            annall::done(eitri::fs::remove_dir_all(b, &staging), "remove_dir_all");
            return match pinned {
                Ok((tree, abi)) => {
                    let quoted = |s: &str| toml_edit::Value::from(s).to_string();
                    annall::out_text(&format!(
                        "repo = {}\ncommit = {}\ntree_sha256 = {}\nsrc = {}\n# ABI {}\n",
                        quoted(&repo),
                        quoted(&commit),
                        quoted(&tree),
                        quoted(&src),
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
        PacksCommand::Build {
            name,
            tree,
            src,
            out,
        } => {
            let (line, code) = skald::job::build_main(b, &name, &tree, &src, &out);
            annall::out_line(&line);
            return code;
        }
        PacksCommand::Fetch { repo, commit, dest } => {
            let (line, code) = skald::fetch::fetch_main(b, &repo, &commit, &dest);
            annall::out_line(&line);
            return code;
        }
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
    let Some(manifest) = report.manifest.filter(|_| report.problems.is_empty()) else {
        return 1;
    };
    let env = runstav::paths::Env::process();
    let staging = runstav::paths::data_dir(&env).join(format!(".check-{}", std::process::id()));
    let mut opts = job_options(b, &env, &staging);
    opts.sources = sources;
    match skald::operate::check_grammars(b, &dir, &manifest, &opts) {
        Ok(n) => {
            annall::out_line(&format!("{}: ok ({n} grammars parsed)", manifest.pack));
            0
        }
        Err(e) => {
            annall::err_line(&format!("{}: {e}", manifest.pack));
            1
        }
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
    let (line, code) = skald::job::load_check_main(b, lib, name, min_abi, queries);
    annall::out_line(&line);
    code
}

/// The packs whose grammars `packs sync --builtin` builds when none is named: the ones the hub parses with, which the
/// tests of every crate that parses code run against.
fn hub_packs() -> impl Iterator<Item = &'static str> {
    hub_packs_of(skald::builtin::manifests())
}

fn hub_packs_of(all: &[skald::Manifest]) -> impl Iterator<Item = &str> {
    all.iter()
        .filter(|m| m.hrafn.as_ref().is_some_and(|h| h.chunks.is_some()))
        .map(|m| m.pack.as_str())
}

/// The packs that a plain `packs install` adds to the hub's: the common documents and config files.
const USUAL_PACKS: [&str; 5] = ["toml", "yaml", "json", "markdown", "dockerfile"];

/// `packs sync --builtin OUT [PACK…]`: builds the owned grammars of the built-in packs PACKS (the hub's twelve when none
/// is named) with the pack job, lays them out as `OUT/grammars/NAME/COMMIT/` and writes `OUT/drgnx.lock.toml`, a lock
/// whose `[[grammars]]` are what the hub's registry reads (`skald::registry`). The tests of every crate that parses
/// code run against this; its key is the packs' pins (`test/packs/hub-grammars.sh`).
fn sync_builtin(
    b: &saman::Blocking,
    out: &Path,
    packs: &[String],
    from: Option<&Path>,
    sources: Option<&Path>,
) -> i32 {
    let run = || -> villa::Result<()> {
        let read;
        let all: &[skald::Manifest] = match from {
            Some(dir) => {
                let cwd = std::env::current_dir().map_err(|e| {
                    villa::Error::io(format!("the folder the command runs in: {e}"))
                })?;
                read = skald::builtin::manifests_in(b, &from_cwd(&cwd, dir))?;
                &read
            }
            None => skald::builtin::manifests(),
        };
        let names: Vec<String> = if packs.is_empty() {
            hub_packs_of(all).map(str::to_owned).collect()
        } else {
            packs.to_vec()
        };
        let rows = build_builtin(
            b,
            all,
            &out.join("grammars"),
            &out.join("staging"),
            &names,
            sources,
        )?;
        let lock = skald::lock::Lock {
            schema: skald::lock::SCHEMA,
            grammars: rows,
            ..skald::lock::Lock::default()
        };
        skald::lock::write(b, &out.join(skald::lock::FILE), &lock)
    };
    match run() {
        Ok(()) => 0,
        Err(e) => {
            annall::err_line(&format!("packs sync --builtin: {e}"));
            1
        }
    }
}

/// The pack job in STAGING, each of its children in the sandbox.
pub fn job_options(
    b: &saman::Blocking,
    env: &runstav::paths::Env,
    staging: &Path,
) -> skald::job::Options {
    skald::job::Options::new(
        staging.to_path_buf(),
        14,
        muninn::parse_worker::check_launch(b, env),
        muninn::parse_worker::build_launch(b, env),
        muninn::parse_worker::fetch_launch(b, env),
    )
}

/// How long a call that only reads may take, and one that fetches and builds.
const CALL: std::time::Duration = std::time::Duration::from_secs(60);
const WORK: std::time::Duration = std::time::Duration::from_secs(3600);

/// RUN over a user connection to the hub, which is started when none runs; the exit code.
fn through_hub(
    b: &saman::Blocking,
    env: &runstav::paths::Env,
    run: impl FnOnce(&mut crate::client::Client) -> villa::Result<i32>,
) -> i32 {
    let hub = crate::supervise::ensure_quiet(b, env, crate::supervise::ENSURE_TIMEOUT);
    if hub != 0 {
        return hub;
    }
    let ran = crate::client::Client::user(b, env, std::time::Duration::from_secs(5))
        .and_then(|mut c| run(&mut c));
    match ran {
        Ok(code) => code,
        Err(e) => {
            annall::err_line(&format!("drgnx packs: {e}"));
            1
        }
    }
}

fn install_through(c: &mut crate::client::Client, packs: &[String]) -> villa::Result<i32> {
    for name in packs {
        c.call("packs/install", serde_json::json!({"name": name}), WORK)?;
        annall::out_line(&format!("installed {name}"));
    }
    Ok(0)
}

/// What `add` sends for SOURCE: an `https` address is a repository, everything else a folder of this machine.
fn source_of(source: &str) -> villa::Result<serde_json::Value> {
    if source.starts_with("https://") {
        let commit = |c: &str| c.len() >= 40 && c.bytes().all(|b| b.is_ascii_hexdigit());
        return Ok(match source.rsplit_once('@') {
            Some((address, at)) if commit(at) => {
                serde_json::json!({"kind": "git", "address": address, "commit": at})
            }
            _ => serde_json::json!({"kind": "git", "address": source}),
        });
    }
    let path =
        std::path::absolute(source).map_err(|e| villa::Error::invalid(format!("{source}: {e}")))?;
    Ok(serde_json::json!({"kind": "folder", "path": path}))
}

fn add_through(
    c: &mut crate::client::Client,
    source: serde_json::Value,
    yes: bool,
) -> villa::Result<i32> {
    use std::io::IsTerminal as _;
    let row = c.call("packs/add", serde_json::json!({"source": source}), WORK)?;
    let name = row["name"].as_str().unwrap_or_default().to_owned();
    let tree = row["offer"]["tree"].as_str().unwrap_or_default().to_owned();
    annall::out_text(&format_offer(&row));
    let tty = std::io::stdin().is_terminal();
    let (mut input, mut out) = (std::io::stdin().lock(), annall::raw_err());
    let go = match spurn::terminal::confirm(yes, tty) {
        spurn::terminal::Confirm::Go => true,
        spurn::terminal::Confirm::Ask => {
            spurn::terminal::ask(&format!("Build and install {name}?"), &mut input, &mut out)
        }
        spurn::terminal::Confirm::Refuse => {
            annall::err_line("drgnx packs add: not a terminal to ask; run it with --yes");
            false
        }
    };
    if !go {
        c.call("packs/remove", serde_json::json!({"name": name}), CALL)?;
        annall::out_line("nothing is installed");
        return Ok(1);
    }
    c.call(
        "packs/install",
        serde_json::json!({"name": name, "tree": tree}),
        WORK,
    )?;
    annall::out_line(&format!("installed {name}"));
    Ok(0)
}

/// What `add` shows before it asks.
fn format_offer(row: &serde_json::Value) -> String {
    let s = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_owned();
    let mut out = format!("{}\n  tree {}\n", s(&row["name"]), s(&row["offer"]["tree"]));
    if let Some(commit) = row["offer"]["commit"].as_str() {
        out.push_str(&format!("  commit {commit}\n"));
    }
    for right in row["offer"]["rights"].as_array().into_iter().flatten() {
        out.push_str(&format!("  {}\n", s(right)));
    }
    out
}

/// What `list` prints: a pack a line, with its state and its version.
fn format_list(list: &serde_json::Value) -> String {
    let mut out = String::new();
    for p in list["packs"].as_array().into_iter().flatten() {
        let s = |k: &str| p[k].as_str().unwrap_or_default().to_owned();
        out.push_str(&format!(
            "{:<10} {:<14} {}\n",
            s("state"),
            s("name"),
            p["version"].as_str().unwrap_or("-")
        ));
        if let Some(why) = p["reason"].as_str() {
            out.push_str(&format!("  {why}\n"));
        }
    }
    out
}

/// The lock of the folder CONFIG, an empty one when there is none.
pub fn lock_of(b: &saman::Blocking, config: &Path) -> villa::Result<skald::lock::Lock> {
    old_lock(b, &config.join(skald::lock::FILE))
}

/// Builds the grammars of the shipped pack NAME and writes them into the lock, as `packs install` does.
pub fn install_shipped(
    b: &saman::Blocking,
    env: &runstav::paths::Env,
    name: &str,
) -> villa::Result<()> {
    let grammars = runstav::paths::data_dir(env).join("grammars");
    let config = runstav::paths::config_dir(env);
    install_into(b, &config, &[name.to_owned()], |names| {
        let staging = grammars.join(format!(
            ".staging-{}-{}",
            std::process::id(),
            names.join("-")
        ));
        build_builtin(
            b,
            skald::builtin::manifests(),
            &grammars,
            &staging,
            names,
            None,
        )
    })
    .map(drop)
}

/// Takes the shipped pack NAME out of the lock of the folder CONFIG. Its libraries stay on the disk.
pub fn remove_shipped(b: &saman::Blocking, config: &Path, name: &str) -> villa::Result<()> {
    let lock_file = config.join(skald::lock::FILE);
    eitri::fs::create_dir_all(b, config)
        .map_err(|e| villa::Error::io(format!("{}: {e}", config.display())))?;
    let held = eitri::claim::hold(b, &config.join(format!("{}.lock", skald::lock::FILE)))
        .map_err(|e| villa::Error::io(format!("the lock of {}: {e}", lock_file.display())))?;
    let lock = skald::operate::without_pack(old_lock(b, &lock_file)?, name);
    skald::lock::write(b, &lock_file, &lock)?;
    drop(held);
    Ok(())
}

/// Builds the owned grammars of the built-in packs NAMES with the pack job in STAGING (removed after) and lays each
/// library out as `GRAMMARS/NAME/COMMIT/`. The answer is the lock's grammar rows.
fn build_builtin(
    b: &saman::Blocking,
    all: &[skald::Manifest],
    grammars: &Path,
    staging: &Path,
    names: &[String],
    sources: Option<&Path>,
) -> villa::Result<Vec<skald::lock::LockGrammar>> {
    let mut units: Vec<skald::builtin::ShippedUnit> = Vec::new();
    for n in names {
        let pinned = all
            .iter()
            .find(|m| m.pack == *n)
            .map(skald::builtin::units_of)
            .ok_or_else(|| villa::Error::not_found(format!("{n} is not a language here")))?;
        for u in pinned {
            if units.iter().all(|have| have.unit().name != u.unit().name) {
                units.push(u);
            }
        }
    }
    let mut opts = job_options(b, &runstav::paths::Env::process(), staging);
    opts.sources = sources.map(Path::to_path_buf);
    let plain: Vec<skald::job::Unit> = units.iter().map(|u| u.unit().clone()).collect();
    let laid = skald::job::run(b, &plain, &[], &opts)
        .map_err(|e| villa::Error::internal(e.to_string()))
        .and_then(|staged| lay_out(b, grammars, &units, &staged));
    // the staging folder goes whatever the job gave
    annall::done(eitri::fs::remove_dir_all(b, staging), "remove_dir_all");
    laid
}

/// Each library of STAGED (the job's answer for UNITS, in their order) copied to `GRAMMARS/NAME/COMMIT/`: to a temporary
/// name first, then renamed, so a running drgnx that has the old library mapped keeps its bytes. The answer is the
/// lock's grammar rows: a row is made only for a shipped unit.
fn lay_out(
    b: &saman::Blocking,
    grammars: &Path,
    units: &[skald::builtin::ShippedUnit],
    staged: &[skald::job::Staged],
) -> villa::Result<Vec<skald::lock::LockGrammar>> {
    let mut rows = Vec::new();
    for (u, s) in units.iter().zip(staged) {
        let (grammar, commit) = (&u.unit().name, &u.unit().commit);
        let dir = grammars.join(grammar).join(commit);
        eitri::fs::create_dir_all(b, &dir)
            .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))?;
        let name = s
            .lib
            .file_name()
            .ok_or_else(|| villa::Error::invalid("a library with no name"))?;
        let new = dir.join(format!(
            ".{}.new-{}",
            name.to_string_lossy(),
            std::process::id()
        ));
        eitri::fs::copy(b, &s.lib, &new)
            .and_then(|_| eitri::fs::rename(b, &new, dir.join(name)))
            .map_err(|e| {
                annall::done(eitri::fs::remove_file(b, &new), "remove_file");
                villa::Error::io(format!("{}: {e}", s.lib.display()))
            })?;
        rows.push(skald::lock::LockGrammar {
            name: grammar.clone(),
            commit: commit.clone(),
            lib_sha256: s.lib_sha256.clone(),
        });
    }
    Ok(rows)
}

/// `packs install [PACK…]`: the grammars of the built-in packs PACKS (the hub's twelve and the usual document packs when
/// none is named, less the ones the lock says you removed) built by the pack job into `<data>/grammars/NAME/COMMIT/`, and the lock
/// `<config>/drgnx.lock.toml` written with them ([`merged_lock`]). It needs git, the network and a C compiler, as the
/// job does. A running hub is then told to read the packs again (`search/packs-reload`); one not running reads the lock
/// when it starts. Either way the code index parses its files again (its language stamp moved).
fn install(b2: &saman::Blocking, env: &runstav::paths::Env, packs: &[String]) -> i32 {
    let grammars = runstav::paths::data_dir(env).join("grammars");
    let config = runstav::paths::config_dir(env);
    let installed = install_into(b2, &config, packs, |names| {
        let staging = grammars.join(format!(".staging-{}", std::process::id()));
        build_builtin(
            b2,
            skald::builtin::manifests(),
            &grammars,
            &staging,
            names,
            None,
        )
    });
    match installed {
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

/// The lock of the folder CONFIG with the grammar rows that BUILD gives for the packs PACKS. BUILD gets the pack names.
/// BUILD runs for minutes, so the lock is read again after it, under a file lock: a row that another install wrote
/// meanwhile stays. The answer is the number of grammars and the lock file.
fn install_into(
    b: &saman::Blocking,
    config: &Path,
    packs: &[String],
    build: impl FnOnce(&[String]) -> villa::Result<Vec<skald::lock::LockGrammar>>,
) -> villa::Result<(usize, PathBuf)> {
    let lock_file = config.join(skald::lock::FILE);
    // a lock this cannot keep is refused before anything is built
    let old = old_lock(b, &lock_file)?;
    let names: Vec<String> = if packs.is_empty() {
        hub_packs()
            .chain(USUAL_PACKS)
            .filter(|p| !old.removed_packs.iter().any(|r| r == p))
            .map(str::to_owned)
            .collect()
    } else {
        packs.to_vec()
    };
    let rows = build(&names)?;
    let n = rows.len();
    eitri::fs::create_dir_all(b, config)
        .map_err(|e| villa::Error::io(format!("{}: {e}", config.display())))?;
    let held = eitri::claim::hold(b, &config.join(format!("{}.lock", skald::lock::FILE)))
        .map_err(|e| villa::Error::io(format!("the lock of {}: {e}", lock_file.display())))?;
    let lock = merged_lock(old_lock(b, &lock_file)?, rows, packs);
    skald::lock::write(b, &lock_file, &lock)?;
    drop(held);
    Ok((n, lock_file))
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

/// The lock `install` starts from: FILE (`<config>/drgnx.lock.toml`), or an empty lock when there is none. A lock of
/// another schema or with a key it does not have is refused and left as it is. An old `drgnx.lock.eld` is not read.
fn old_lock(b: &saman::Blocking, file: &Path) -> villa::Result<skald::lock::Lock> {
    match eitri::fs::read(b, file) {
        Ok(bytes) => skald::lock::read(&bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(skald::lock::Lock {
            schema: skald::lock::SCHEMA,
            ..skald::lock::Lock::default()
        }),
        Err(e) => Err(villa::Error::io(format!("{}: {e}", file.display()))),
    }
}

/// The lock `install` writes: OLD's grammars with ROWS put in by name, sorted, and OLD's removed packs less the packs
/// NAMED (installing a pack by name takes back its removal). OLD's other rows stay as they are.
fn merged_lock(
    old: skald::lock::Lock,
    rows: Vec<skald::lock::LockGrammar>,
    named: &[String],
) -> skald::lock::Lock {
    let mut by_name: std::collections::BTreeMap<String, skald::lock::LockGrammar> = old
        .grammars
        .into_iter()
        .map(|g| (g.name.clone(), g))
        .collect();
    for g in rows {
        by_name.insert(g.name.clone(), g);
    }
    skald::lock::Lock {
        schema: skald::lock::SCHEMA,
        removed_packs: old
            .removed_packs
            .into_iter()
            .filter(|p| !named.contains(p))
            .collect(),
        packs: old.packs,
        grammars: by_name.into_values().collect(),
    }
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

    /// [D] The script that builds the tests' grammars names its packs by hand: each pack the hub parses with is there,
    /// else the hub's tests have no grammar for it.
    #[test]
    fn the_grammar_script_names_every_pack_the_hub_parses_with() {
        let named = include_str!("../../../../test/packs/hub-grammars.sh")
            .lines()
            .find_map(|l| l.strip_prefix("packs=\"")?.strip_suffix('"'))
            .unwrap_or_default();
        let missing: Vec<&str> = hub_packs()
            .filter(|p| !named.split_whitespace().any(|n| n == *p))
            .collect();
        assert_eq!(missing, Vec::<&str>::new());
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
                from: None,
                sources: Some("/s".into())
            })
        );
        assert_eq!(
            parse(args(&["sync", "--builtin", "/o", "--packs", "/p"])),
            Ok(PacksCommand::SyncBuiltin {
                out: "/o".into(),
                packs: vec![],
                from: Some("/p".into()),
                sources: None
            })
        );
        assert_eq!(
            parse(args(&["sync", "--builtin", "/o"])),
            Ok(PacksCommand::SyncBuiltin {
                out: "/o".into(),
                packs: vec![],
                from: None,
                sources: None
            })
        );
    }

    use skald::lock::{Lock, LockGrammar, LockPack};

    fn row(name: &str, commit: &str, sha: &str) -> LockGrammar {
        LockGrammar {
            name: name.into(),
            commit: commit.into(),
            lib_sha256: sha.into(),
        }
    }

    fn lock_of(text: &str) -> Lock {
        skald::lock::read(text.as_bytes()).unwrap()
    }

    /// An empty folder of this test process for the test NAME.
    fn temp(b: &saman::Blocking, name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("packs-{name}-{}", std::process::id()));
        eitri::fs::create_dir_all(b, &d).unwrap();
        d
    }

    /// The lock is read again after the build: a row that another install wrote during it stays.
    #[test]
    fn an_install_keeps_the_rows_another_one_wrote_while_it_built() {
        saman::entry(|b| {
            let config = temp(b, "two-installs");
            let file = config.join(skald::lock::FILE);
            install_into(b, &config, &["rust".into()], |_| {
                let other = merged_lock(lock_of("schema = 1\n"), vec![row("go", "g0", "gs")], &[]);
                skald::lock::write(b, &file, &other).unwrap();
                Ok(vec![row("rust", "c1", "s1")])
            })
            .unwrap();
            let lock = skald::lock::read(&eitri::fs::read(b, &file).unwrap()).unwrap();
            assert_eq!(
                lock.grammars,
                vec![row("go", "g0", "gs"), row("rust", "c1", "s1")]
            );
            annall::done(eitri::fs::remove_dir_all(b, &config), "remove_dir_all");
        })
        .unwrap();
    }

    /// A library that a running drgnx has mapped is not written over: the new one is another file under its name.
    #[test]
    fn a_library_is_replaced_by_another_file_and_never_written_over() {
        use std::os::unix::fs::MetadataExt;
        saman::entry(|b| {
            let d = temp(b, "lay-out");
            let units = skald::builtin::units("json").unwrap();
            let commit = units[0].unit().commit.clone();
            let dir = d.join("grammars/json").join(&commit);
            eitri::fs::create_dir_all(b, &dir).unwrap();
            let last = dir.join("libtree-sitter-json.so");
            eitri::replace_file(b, &last, b"the old library").unwrap();
            let built = d.join("libtree-sitter-json.so");
            eitri::replace_file(b, &built, b"the new library").unwrap();
            let before = eitri::fs::symlink_metadata(b, &last).unwrap().ino();
            let staged = skald::job::Staged {
                name: "json".into(),
                commit,
                tree_sha256: "t".into(),
                lib: built,
                lib_sha256: "s".into(),
                abi: 15,
            };
            lay_out(b, &d.join("grammars"), &units, &[staged]).unwrap();
            assert_ne!(
                eitri::fs::symlink_metadata(b, &last).unwrap().ino(),
                before,
                "the library was written over in place"
            );
            assert_eq!(eitri::fs::read(b, &last).unwrap(), b"the new library");
            assert_eq!(eitri::fs::read_dir(b, &dir).unwrap().count(), 1);
            annall::done(eitri::fs::remove_dir_all(b, &d), "remove_dir_all");
        })
        .unwrap();
    }

    #[test]
    fn an_install_into_no_lock_writes_a_lock_of_its_grammars() {
        let units = skald::builtin::units("rust").unwrap();
        let commit = &units[0].unit().commit;
        let lock = merged_lock(
            lock_of("schema = 1\n"),
            vec![row("rust", commit, "s1")],
            &[],
        );
        let text = skald::lock::to_text(&lock).unwrap();
        assert_eq!(
            text,
            format!(
                "schema = 1\n\n[[grammars]]\nname = \"rust\"\ncommit = \"{commit}\"\nlib_sha256 = \"s1\"\n"
            )
        );
        let entries = skald::registry::from_lock(text.as_bytes(), Path::new("/g")).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].lib(),
            PathBuf::from(format!(
                "/g/rust/{commit}/libtree-sitter-rust.{}",
                skald::job::LIB_EXT
            ))
        );
    }

    /// A plain `packs install` builds the hub's packs and the usual ones for documents and config files; a removed one
    /// stays out.
    #[test]
    fn a_plain_install_has_the_document_packs() {
        saman::entry(|b| {
            let d = temp(b, "packs-plain");
            eitri::fs::write(
                b,
                d.join(skald::lock::FILE),
                "schema = 1\nremoved_packs = [\"yaml\"]\n",
            )
            .unwrap();
            let mut asked = Vec::new();
            install_into(b, &d, &[], |names| {
                asked = names.to_vec();
                Ok(Vec::new())
            })
            .unwrap();
            for name in ["rust", "elisp", "toml", "json", "markdown", "dockerfile"] {
                assert!(asked.iter().any(|n| n == name), "{name}: {asked:?}");
            }
            assert!(!asked.iter().any(|n| n == "yaml"), "{asked:?}");
            annall::done(eitri::fs::remove_dir_all(b, &d), "remove_dir_all");
        })
        .unwrap();
    }

    #[test]
    fn an_install_keeps_the_other_grammars_and_rows_and_replaces_its_own() {
        let old = lock_of(
            "schema = 1\n\n[[packs]]\nname = \"python\"\nwanted = true\n\n[[grammars]]\nname = \"rust\"\ncommit = \"old\"\nlib_sha256 = \"s0\"\n\n[[grammars]]\nname = \"go\"\ncommit = \"g0\"\nlib_sha256 = \"gs\"\n",
        );
        let lock = merged_lock(old, vec![row("rust", "c1", "s1")], &[]);
        assert_eq!(
            lock.grammars,
            vec![row("go", "g0", "gs"), row("rust", "c1", "s1")]
        );
        assert_eq!(
            lock.packs,
            vec![LockPack {
                name: "python".into(),
                commit: None,
                wanted: true
            }]
        );
    }

    /// A lock of another schema, with a key it does not have, or in Lisp is refused before anything is built, and left.
    #[test]
    fn a_lock_of_another_schema_is_refused_and_left() {
        saman::entry(|b| {
            let d = std::env::temp_dir().join(format!("packs-lock-{}", std::process::id()));
            eitri::fs::create_dir_all(b, &d).unwrap();
            let file = d.join(skald::lock::FILE);
            for text in [
                "schema = 2\n",
                "schema = 1\npackages = []\n",
                "(:version 1 :grammars nil)",
            ] {
                eitri::fs::write(b, &file, text).unwrap();
                assert!(old_lock(b, &file).is_err(), "{text}");
                assert_eq!(eitri::fs::read_to_string(b, &file).unwrap(), text);
            }
            eitri::fs::remove_dir_all(b, &d).unwrap();
        })
        .unwrap();
    }

    /// Review Focus 4: an install with only `drgnx.lock.eld` starts from an empty lock; the old file is not read and
    /// stays as it is.
    #[test]
    fn an_install_with_only_an_old_lock_writes_a_toml_lock() {
        saman::entry(|b| {
            let d = std::env::temp_dir().join(format!("packs-old-lock-{}", std::process::id()));
            eitri::fs::create_dir_all(b, &d).unwrap();
            let old = "(:version 1 :grammars ((rust :commit \"c0\" :lib-sha256 \"s0\")))";
            eitri::fs::write(b, d.join("drgnx.lock.eld"), old).unwrap();
            let start = old_lock(b, &d.join(skald::lock::FILE)).unwrap();
            assert_eq!(
                start,
                Lock {
                    schema: 1,
                    ..Lock::default()
                }
            );
            let lock = merged_lock(start, vec![row("go", "g1", "gs")], &[]);
            assert_eq!(lock.grammars, vec![row("go", "g1", "gs")]);
            assert_eq!(
                eitri::fs::read_to_string(b, d.join("drgnx.lock.eld")).unwrap(),
                old
            );
            eitri::fs::remove_dir_all(b, &d).unwrap();
        })
        .unwrap();
    }

    /// An install whose build fails leaves no `.staging-N` folder in `grammars/`.
    #[test]
    fn a_failed_build_leaves_no_staging_folder() {
        saman::entry(|b| {
            let d = std::env::temp_dir().join(format!("packs-staging-{}", std::process::id()));
            let (grammars, none) = (d.join("grammars"), d.join("no-sources"));
            let staging = grammars.join(".staging-1");
            let all = skald::builtin::manifests();
            let e = build_builtin(b, all, &grammars, &staging, &["rust".into()], Some(&none))
                .expect_err("there are no sources");
            assert!(e.to_string().contains("there is no source"), "{e}");
            assert!(!eitri::fs::present(b, &staging));
            eitri::fs::remove_dir_all(b, &d).unwrap();
        })
        .unwrap();
    }

    /// An older drgnx reads the lock after an install and after a removal: they add no key to it and no schema.
    #[test]
    fn an_older_drgnx_reads_the_lock_after_an_install() {
        saman::entry(|b| {
            let config = temp(b, "older");
            install_into(b, &config, &["rust".into(), "go".into()], |_| {
                Ok(vec![row("rust", "c1", "s1"), row("go", "g1", "gs")])
            })
            .unwrap();
            remove_shipped(b, &config, "go").unwrap();
            let file = config.join(skald::lock::FILE);
            let text = eitri::fs::read_to_string(b, &file).unwrap();
            assert!(text.starts_with("schema = 1\n"), "{text}");
            for line in text.lines().filter(|l| !l.is_empty()) {
                let key = line.split(" = ").next().unwrap();
                assert!(
                    [
                        "schema",
                        "removed_packs",
                        "[[grammars]]",
                        "name",
                        "commit",
                        "lib_sha256"
                    ]
                    .contains(&key),
                    "{line:?} in {text}"
                );
            }
            annall::done(eitri::fs::remove_dir_all(b, &config), "remove_dir_all");
        })
        .unwrap();
    }

    #[test]
    fn installing_a_removed_pack_by_name_takes_its_removal_back() {
        let old = lock_of("schema = 1\nremoved_packs = [\"go\", \"java\"]\n");
        let lock = merged_lock(old, vec![row("go", "g1", "gs")], &["go".into()]);
        assert_eq!(lock.removed_packs, vec!["java".to_string()]);
        assert_eq!(lock.grammars, vec![row("go", "g1", "gs")]);
    }

    #[test]
    fn add_takes_one_source_and_splits_the_commit_from_an_address() {
        assert_eq!(
            parse(args(&["add", "p", "--yes"])),
            Ok(PacksCommand::Add {
                source: "p".into(),
                yes: true
            })
        );
        assert!(parse(args(&["add"])).is_err());
        let commit = "a".repeat(40);
        let at = source_of(&format!("https://git.test/p@{commit}")).unwrap();
        assert_eq!(at["address"], "https://git.test/p");
        assert_eq!(at["commit"], commit.as_str());
        let bare = source_of("https://git.test/p@main").unwrap();
        assert_eq!(bare["address"], "https://git.test/p@main");
    }

    #[test]
    fn check_takes_a_folder_and_options() {
        assert_eq!(
            parse(args(&["check", "p", "--builtin", "--other", "q"])),
            Ok(PacksCommand::Check {
                dir: "p".into(),
                builtin: true,
                others: vec!["q".into()],
                sources: None
            })
        );
        assert!(parse(args(&["check"])).is_err());
        assert!(parse(args(&["check", "p", "--nope"])).is_err());
        assert_eq!(
            parse(args(&["list"])),
            Ok(PacksCommand::List { json: false })
        );
        // the plan mode is gone: `sync` is `--builtin` only
        assert!(parse(args(&["sync", "--plan", "p.toml"])).is_err());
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
                sources: None,
            };
            assert_eq!(run(b, cmd(&d)), 1);
            eitri::fs::write(
                b,
                d.join("pack.toml"),
                "pack = \"scala\"\nschema = 1\nversion = \"1\"\nname = \"Scala\"\nsummary = \"s\"\nlicense = \"MIT\"\n",
            )
            .unwrap();
            assert_eq!(run(b, cmd(&d)), 0);
            // a folder that is named from the current one
            let here = std::env::current_dir().unwrap();
            let mut relative: std::path::PathBuf =
                here.components().skip(1).map(|_| "..").collect();
            relative.push(d.strip_prefix("/").unwrap());
            assert_eq!(run(b, cmd(&relative)), 0);
            // and the folder the command runs in, as each README says: `packs check .`
            assert_eq!(run(b, cmd(&from_cwd(&d, std::path::Path::new(".")))), 0);
            assert_eq!(
                from_cwd(&d, std::path::Path::new(".")).join("pack.toml"),
                d.join("pack.toml")
            );
            // a query file is read from such a folder too. A query needs a grammar, and `run` would fetch and
            // build that: only the folder is read here
            let grammar = format!(
                "[[grammars]]\nname = \"scala\"\nrepo = \"https://example.org/tree-sitter-scala\"\ncommit = \"{}\"\ntree_sha256 = \"{}\"\nsrc = \"src\"\nrequired = true\n",
                "a".repeat(40),
                "b".repeat(64),
            );
            let manifest = eitri::fs::read_to_string(b, d.join("pack.toml")).unwrap();
            eitri::fs::write(b, d.join("pack.toml"), format!("{manifest}{grammar}")).unwrap();
            eitri::fs::create_dir_all(b, d.join("queries")).unwrap();
            eitri::fs::write(b, d.join("queries/highlights.scm"), "; none\n").unwrap();
            let folder = from_cwd(&here, &relative);
            let report = check_dir(b, &folder, Source::Fetched, &Claims::default());
            let said: Vec<&str> = report
                .problems
                .iter()
                .map(|q| q.message.as_str())
                .collect();
            assert!(said.is_empty() && report.manifest.is_some(), "{said:?}");
            eitri::fs::remove_dir_all(b, &d).unwrap();
        })
        .unwrap();
    }
}
