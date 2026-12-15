//! The sandboxed launcher of the `hrafn-parse` worker (language packs Task 6b-1): what puts a fetched pack's grammar under
//! Gleipnir. The worker is this binary (`ratatoskr hrafn-parse`); its sandbox is the narrowest one a spec can say:
//!
//! - **reads** only its library (and the system's, which every spec gets); this binary runs as the sandbox's helper,
//!   bound inside by the sandbox itself (its folder is a closed directory, so no spec may read it);
//! - **writes** nothing: no write root, no home, no session dir, no socket;
//! - **no network**: `Net::None`, a network namespace with nothing in it and every TCP port denied;
//! - **stdin and stdout** are the whole interface: the framed protocol of `hrafn::chunk::worker`; stderr is kept (its
//!   tail goes into the reason of a failure);
//! - time is capped by the hub (the request deadline kills the process group) and memory by an address-space limit of 1 GiB
//!   (Linux; macOS refuses the field, so a macOS worker has the deadline alone), with 64 open files and no core dump.
//!
//! Only the full tier runs one: on the reduced tier (no mount or network namespace to keep the grammar out of the user's
//! files and the network) the launcher refuses, and the pack's files read as text with a doctor line saying why.

use hrafn::chunk::worker::{Launch, Started, WorkerSpec};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The runtime the spawns and the reaping run on: the chunker calls the launcher from threads that have none of their own.
fn runtime() -> &'static saman::Executor {
    static RT: OnceLock<saman::Executor> = OnceLock::new();
    RT.get_or_init(|| {
        saman::Executor::tuned(1, |b| {
            b.thread_name("hrafn-parse-launch");
        })
        .expect("the worker launcher's runtime")
    })
}

/// How long the sandbox gets to say it started.
const START_STATUS: Duration = Duration::from_secs(20);

pub struct Sandboxed {
    sandbox: gleipnir::Sandbox,
    ctx: gleipnir::Context,
    exe: PathBuf,
    /// Environment the worker gets besides its fixed one: tests' probes only.
    pub extra_env: Vec<(String, String)>,
}

impl Sandboxed {
    /// A launcher on SANDBOX, for the hub binary EXE (the helper of the sandbox and the worker's program).
    pub fn new(sandbox: gleipnir::Sandbox, ctx: gleipnir::Context, exe: PathBuf) -> Sandboxed {
        Sandboxed {
            sandbox,
            ctx,
            exe,
            extra_env: Vec::new(),
        }
    }

    /// The worker's resource caps: 1 GiB of address space (a grammar that allocates without bound fails its allocations,
    /// the worker dies, and the hub reads the file as text) and 64 open files. macOS refuses the field (Seatbelt has no
    /// such limit to set), so a macOS worker has only the request deadline: documented in `docs/develop/packs.md`.
    fn rlimits() -> Option<gleipnir::Rlimits> {
        cfg!(target_os = "linux").then(|| gleipnir::Rlimits {
            address_space: Some(1 << 30),
            data: None,
            cpu_seconds: None,
            open_files: Some(64),
        })
    }

    /// The spec of one child that loads a fetched grammar: see the module doc. READ is its library, this binary (the
    /// helper and the program) and, for the load check, the query files.
    fn spec(&self, read: Vec<PathBuf>, target: gleipnir::Target) -> Result<gleipnir::Spec, String> {
        let mut env = vec![
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            ("LANG".to_owned(), "C.UTF-8".to_owned()),
        ];
        env.extend(self.extra_env.iter().cloned());
        Ok(gleipnir::Spec {
            read,
            write: vec![],
            hide: vec![],
            sockets: vec![],
            binds: vec![],
            home: None,
            run: None,
            env,
            chdir: PathBuf::from("/"),
            net: gleipnir::Net::None,
            tmp: None,
            layers: gleipnir::Layers::for_target(target),
            extra_tcp_ports: vec![],
            trace: gleipnir::Trace::Off,
            browser: None,
            rlimits: Self::rlimits(),
        })
    }
}

impl Sandboxed {
    /// The one policy for running a fetched grammar's library, whoever loads it (the parse worker, the pack sync's
    /// load check): only the full tier, with a backend; the spec of [`Sandboxed::spec`]; this binary with ARGS under
    /// it. The spawn spec and the status pipe's read end (to hold while the child runs). The refusal is a reason a
    /// person reads.
    ///
    /// On Linux the program is the helper, which bwrap binds at [`gleipnir::HELPER_INSIDE`] (this binary's own folder
    /// is a closed directory, so a spec cannot also read it); elsewhere it is this binary, read through the spec.
    fn prepared(
        &self,
        b: &saman::Blocking,
        mut read: Vec<PathBuf>,
        args: Vec<String>,
    ) -> Result<(draugr::Spec, Option<OwnedFd>), String> {
        let program = if cfg!(target_os = "linux") {
            gleipnir::HELPER_INSIDE.to_owned()
        } else {
            read.push(self.exe.clone());
            self.exe.to_string_lossy().into_owned()
        };
        let command: Vec<String> = std::iter::once(program).chain(args).collect();
        if self.sandbox.tier() != gleipnir::Tier::Full {
            return Err(
                "the sandbox is on its reduced tier: a fetched pack's grammar does not run".into(),
            );
        }
        let target = self
            .sandbox
            .target()
            .ok_or("there is no sandbox backend here: a fetched pack's grammar does not run")?;
        let spec = self.spec(read, target)?;
        let valid = gleipnir::validate(b, spec, &self.ctx, target).map_err(|r| r.message)?;
        let prepared = self
            .sandbox
            .prepare(
                b,
                valid,
                command,
                None,
                #[cfg(feature = "test-hooks")]
                gleipnir::TestHooks::default(),
            )
            .map_err(|r| r.message)?;
        Ok((
            crate::sandbox::to_draugr(prepared.invocation),
            prepared.status,
        ))
    }
}

impl Launch for Sandboxed {
    fn start(&self, b: &saman::Blocking, w: &WorkerSpec) -> Result<Started, String> {
        // one file and nothing else: the library (the worker is this binary)
        let read = vec![w.lib.clone()];
        let args: Vec<String> = vec![
            "hrafn-parse".into(),
            "--lib".into(),
            w.lib.to_string_lossy().into_owned(),
            "--grammar".into(),
            w.grammar.clone(),
            "--sha256".into(),
            w.sha256.clone(),
        ];
        let (mut dspec, status) = self.prepared(b, read, args)?;
        // the worker's stdin is the protocol's request end (a sandboxed one-shot reads /dev/null)
        dspec.stdin_null = false;
        runtime().drive(async move {
            let mut child = draugr::spawn_pinned(dspec)
                .await
                .map_err(|e| format!("the sandbox did not start: {e}"))?;
            if let Some(fd) = status {
                gleipnir::inner::read_status_for(
                    fd,
                    &|d| child.stderr().ended(d),
                    START_STATUS,
                    false,
                )
                .map_err(|r| format!("the sandbox did not start: {r}"))?;
            }
            let (Some(stdin), Some(stdout)) = (child.take_stdin(), child.take_stdout()) else {
                return Err("the worker has no stdio".to_owned());
            };
            let pid = child.id();
            let blocking = |fd: OwnedFd| -> Result<std::fs::File, String> {
                // tokio made the pipe non-blocking; the hub's side of this protocol is plain blocking reads and writes
                // SAFETY: fcntl(2) on a descriptor this function owns.
                unsafe {
                    let flags = libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&fd), libc::F_GETFL);
                    if flags < 0
                        || libc::fcntl(
                            std::os::fd::AsRawFd::as_raw_fd(&fd),
                            libc::F_SETFL,
                            flags & !libc::O_NONBLOCK,
                        ) < 0
                    {
                        return Err(format!("fcntl: {}", std::io::Error::last_os_error()));
                    }
                }
                Ok(std::fs::File::from(fd))
            };
            let stdin: Box<dyn Write + Send> =
                Box::new(blocking(stdin.into_owned_fd().map_err(|e| e.to_string())?)?);
            let stdout: Box<dyn Read + Send> = Box::new(blocking(
                stdout.into_owned_fd().map_err(|e| e.to_string())?,
            )?);
            let child = Arc::new(Mutex::new(child));
            let tail = child.clone();
            let ender = child;
            Ok(Started {
                stdin,
                stdout,
                kill: Box::new(move || {
                    // the group: the worker and anything it started; then reap it

                    runtime().drive(draugr::kill_group(
                        pid,
                        draugr::reap::GRACE,
                        &draugr::RealSignaller,
                    ));
                    let mut c = saman::lock(&ender);
                    annall::done(
                        runtime().drive(async {
                            crate::clock::timeout(Duration::from_secs(5), c.wait()).await
                        }),
                        "runtime",
                    );
                }),
                stderr: Box::new(move || saman::lock(&tail).stderr_tail()),
            })
        })
    }
}

/// The fetched packs the hub chunks with a worker (`active.eld`: the installed packs the built-in set does not have, whose
/// manifest names `:hrafn` queries and which have a built grammar), each with the library the lock hashes. A pack that
/// does not read, lacks its library or its lock entry, or has no `:hrafn :chunks` is left out: its files read as text.
pub fn fetched(
    b2: &saman::Blocking,
    env: &runstav::paths::Env,
) -> Vec<hrafn::chunk::worker::Fetched> {
    use hrafn::chunk::worker::{Fetched, Init};
    let Ok(active) = eitri::fs::read(b2, runstav::paths::state_dir(env).join("packs/active.eld"))
    else {
        return Vec::new();
    };
    let Ok(packs) = skald::registry::active_from(&active) else {
        return Vec::new();
    };
    let grammars = runstav::paths::data_dir(env).join("grammars");
    let locked = eitri::fs::read(b2, runstav::paths::config_dir(env).join("drgnx.lock.eld"))
        .ok()
        .and_then(|b| skald::registry::from_lock(&b, &grammars).ok())
        .unwrap_or_default();
    let mut out = Vec::new();
    for p in packs {
        if skald::builtin::get(&p.name).is_some() {
            continue;
        }
        let Ok(bytes) = eitri::fs::read(b2, &p.manifest) else {
            continue;
        };
        let Ok(m) = skald::read(&bytes) else { continue };
        let (Some(h), Some(g), Some(dir)) = (&m.hrafn, m.grammars.first(), p.manifest.parent())
        else {
            continue;
        };
        let Some(chunks) = h.chunks.as_deref() else {
            continue;
        };
        let Some(entry) = locked.iter().find(|e| e.name == g.name) else {
            continue;
        };
        let (Ok(chunks_scm), true) = (
            eitri::fs::read_to_string(b2, dir.join(chunks)),
            eitri::fs::is_file(b2, &entry.lib),
        ) else {
            continue;
        };
        // the references' queries are `queries/tags.scm` unless the manifest names another file; a pack may have none
        let tags_scm = eitri::fs::read_to_string(
            b2,
            dir.join(h.tags.as_deref().unwrap_or("queries/tags.scm")),
        )
        .ok();
        out.push(Fetched {
            spec: hrafn::chunk::worker::WorkerSpec {
                pack: p.name.clone(),
                lib: entry.lib.clone(),
                grammar: g.name.clone(),
                sha256: entry.sha256.clone(),
            },
            init: Init {
                // the fold ranges' query is `queries/folds.scm` when the pack has one, else its `tags.scm`'s definitions
                folds_scm: eitri::fs::read_to_string(b2, dir.join("queries/folds.scm")).ok(),
                ..Init::from_manifest(&m, chunks_scm, tags_scm)
            },
            extensions: m.files.extensions.clone(),
        });
    }
    out
}

/// A launcher that never starts one, saying why: the hub has no usable sandbox.
struct Unavailable(String);

impl Launch for Unavailable {
    fn start(&self, _b: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
        Err(self.0.clone())
    }
}

/// This binary's sandbox for a fetched pack's grammar (the full tier), or why there is none.
fn sandboxed(b: &saman::Blocking, env: &runstav::paths::Env) -> Result<Sandboxed, String> {
    let exe = std::env::current_exe().map_err(|e| format!("no path for the hub's binary: {e}"))?;
    let sb = gleipnir::Sandbox::detect(
        b,
        gleipnir::Tier::Full,
        crate::sandbox::helper_at(&exe),
        None,
    )
    .map_err(|r| {
        format!(
            "no full-tier sandbox for a fetched pack's grammar: {}",
            r.message
        )
    })?;
    Ok(Sandboxed::new(sb, crate::sandbox::context(b, env), exe))
}

/// The launcher of the hub's fetched packs' workers: under this binary's sandbox (the full tier) or, where there is
/// none, one that says why (each pack then reads as text, with the reason in the doctor).
fn launcher(b: &saman::Blocking, env: &runstav::paths::Env) -> Arc<dyn Launch> {
    match sandboxed(b, env) {
        Ok(s) => Arc::new(s),
        Err(why) => Arc::new(Unavailable(why)),
    }
}

/// The launcher of the pack sync's load check: the same sandbox and the same refusals as the worker's (one policy,
/// [`Sandboxed::prepared`]), running `THIS-BINARY packs load-check …` with the library and the query files readable.
/// Where the worker would refuse, the check fails with the same reason, so a fetched grammar is never loaded outside
/// the sandbox.
pub fn check_launch(b: &saman::Blocking, env: &runstav::paths::Env) -> skald::job::CheckLaunch {
    match sandboxed(b, env) {
        Err(why) => Arc::new(move |_, _| Err(why.clone())),
        Ok(sb) => check_launch_on(sb),
    }
}

/// [`check_launch`] on a given sandbox (the tests give one on a tier they choose).
pub fn check_launch_on(sb: Sandboxed) -> skald::job::CheckLaunch {
    Arc::new(move |b, job| {
        let mut read = vec![job.lib.clone()];
        read.extend(job.queries.iter().map(|(_, p)| p.clone()));
        let args = job
            .args()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let (spec, status) = sb.prepared(b, read, args)?;
        let hold = status.map(|fd| Box::new(fd) as Box<dyn std::any::Any + Send>);
        Ok(skald::job::CheckStart { spec, hold })
    })
}

/// The lock file and the `grammars/` folder the hub parses with: `DRGNX_PACK_LOCK` and `DRGNX_PACK_GRAMMARS` when both
/// are set (how a test run points at libraries built beforehand, `test/packs/hub-grammars.sh`), else the config's lock
/// and the data's `grammars/`.
fn grammar_paths(env: &runstav::paths::Env) -> (PathBuf, PathBuf) {
    match (
        std::env::var_os("DRGNX_PACK_LOCK"),
        std::env::var_os("DRGNX_PACK_GRAMMARS"),
    ) {
        (Some(lock), Some(grammars)) => (PathBuf::from(lock), PathBuf::from(grammars)),
        _ => (
            runstav::paths::config_dir(env).join("drgnx.lock.eld"),
            runstav::paths::data_dir(env).join("grammars"),
        ),
    }
}

/// The parser set the lock, `active.eld` and the grammar libraries name now: the built-in packs' grammars loaded, the
/// fetched packs' workers under LAUNCH (started on first use). Nothing is held process-wide: the hub's owner keeps the
/// result in its `Parsers` (the doctor and the eval build their own).
pub fn load_with(
    b: &saman::Blocking,
    env: &runstav::paths::Env,
    launch: Arc<dyn Launch>,
) -> villa::Result<hrafn::chunk::ParserSet> {
    let (lock, grammars) = grammar_paths(env);
    let loaded = skald::registry::Grammars::load_lock(b, &lock, &grammars)?;
    Ok(hrafn::chunk::ParserSet::build(
        loaded,
        fetched(b, env),
        launch,
    ))
}

/// The set of the grammars `DRGNX_PACK_LOCK` and `DRGNX_PACK_GRAMMARS` name (a test run's libraries, built beforehand by
/// `test/packs/hub-grammars.sh`), with no fetched pack. Panics when they are not set: for tests.
pub fn test_set(b: &saman::Blocking) -> hrafn::chunk::ParserSet {
    let lock = PathBuf::from(std::env::var_os("DRGNX_PACK_LOCK").expect("DRGNX_PACK_LOCK"));
    let grammars =
        PathBuf::from(std::env::var_os("DRGNX_PACK_GRAMMARS").expect("DRGNX_PACK_GRAMMARS"));
    hrafn::chunk::ParserSet::of_grammars(
        skald::registry::Grammars::load_lock(b, &lock, &grammars).expect("the tests' grammars"),
    )
}

/// A holder of a new [`test_set`]: for the tests' stores and projects.
pub fn test_parsers(b: &saman::Blocking) -> Arc<hrafn::chunk::Parsers> {
    Arc::new(hrafn::chunk::Parsers::new(test_set(b)))
}

/// [`load_with`] with the hub's own launcher: the workers under the sandbox where it is usable (it is looked for only
/// when a fetched pack exists). A lock that cannot be read gives the text-only set, logged: every file reads as text.
pub fn load(b: &saman::Blocking, env: &runstav::paths::Env) -> hrafn::chunk::ParserSet {
    let launch: Arc<dyn Launch> = if fetched(b, env).is_empty() {
        Arc::new(Unavailable("no fetched pack".into()))
    } else {
        launcher(b, env)
    };
    match load_with(b, env, launch) {
        Ok(set) => set,
        Err(e) => {
            tracing::warn!("no grammars ({e}): every file reads as text");
            hrafn::chunk::ParserSet::text_only()
        }
    }
}

/// Test builds only: the worker in this process on two pipes (`serve` is what the real worker runs), and a fetched pack
/// made of the C# grammar the tests' pack job built, claiming one extension nothing else has.
#[cfg(feature = "test-hooks")]
pub mod fixture {
    use super::*;
    use hrafn::chunk::worker::{Fetched, Init, serve};

    struct InProcess;

    impl Launch for InProcess {
        fn start(&self, _b: &saman::Blocking, s: &WorkerSpec) -> Result<Started, String> {
            let (req_r, req_w) = std::io::pipe().map_err(|e| e.to_string())?;
            let (rep_r, rep_w) = std::io::pipe().map_err(|e| e.to_string())?;
            let (lib, grammar, sha) = (s.lib.clone(), s.grammar.clone(), s.sha256.clone());
            annall::done(
                saman::spawn_thread("ratatoskr:parse_worker", move |b| {
                    let (mut r, mut w) = (req_r, rep_w);
                    serve(b, &lib, &grammar, &sha, &mut r, &mut w);
                }),
                "thread",
            );
            Ok(Started {
                stdin: Box::new(req_w),
                stdout: Box::new(rep_r),
                kill: Box::new(|| {}),
                stderr: Box::new(String::new),
            })
        }
    }

    /// The set of the tests' lock and grammars (`DRGNX_PACK_LOCK`, `DRGNX_PACK_GRAMMARS`) with the pack `PACK` claiming
    /// `.EXT` added: its worker runs in this process. Each caller owns its set, so tests need no turns.
    pub fn install_csharp(b: &saman::Blocking, pack: &str, ext: &str) -> hrafn::chunk::ParserSet {
        let lock = PathBuf::from(std::env::var_os("DRGNX_PACK_LOCK").expect("DRGNX_PACK_LOCK"));
        let grammars =
            PathBuf::from(std::env::var_os("DRGNX_PACK_GRAMMARS").expect("DRGNX_PACK_GRAMMARS"));
        let loaded = skald::registry::Grammars::load_lock(b, &lock, &grammars).unwrap();
        let entry = skald::registry::from_lock(&eitri::fs::read(b, lock).unwrap(), &grammars)
            .unwrap()
            .into_iter()
            .find(|e| e.name == "c-sharp")
            .expect("c-sharp is in the lock");
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs/csharp");
        let m = skald::builtin::get("csharp").expect("the csharp pack");
        let read = |f: &str| eitri::fs::read_to_string(b, dir.join(f)).unwrap();
        hrafn::chunk::ParserSet::build(
            loaded,
            vec![Fetched {
                spec: WorkerSpec {
                    pack: pack.into(),
                    lib: entry.lib,
                    grammar: "c-sharp".into(),
                    sha256: entry.sha256,
                },
                init: Init {
                    folds_scm: Some(read("queries/folds.scm")),
                    ..Init::from_manifest(
                        m,
                        read("queries/chunks.scm"),
                        Some(read("queries/tags.scm")),
                    )
                },
                extensions: vec![ext.into()],
            }],
            Arc::new(InProcess),
        )
    }
}
