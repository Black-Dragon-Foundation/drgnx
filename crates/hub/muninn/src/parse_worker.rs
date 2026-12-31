//! The sandboxed launcher of the `hrafn-parse` worker (language packs Task 6b-1): what puts a fetched pack's grammar under
//! Gleipnir. The worker is this binary (`ratatoskr hrafn-parse`); its sandbox is the narrowest one a spec can say:
//!
//! - **reads** only a copy of its library (and the system's, which every spec gets): the library is in the data folder,
//!   which is a closed directory ([`Copies`]); this binary runs as the sandbox's helper, bound inside by the sandbox
//!   itself (its folder is a closed directory too, so no spec may read it);
//! - **writes** nothing: no write root, no home, no session dir, no socket;
//! - **no network**: `Net::None`, a network namespace with nothing in it and every TCP port denied;
//! - **stdin and stdout** are the whole interface: the framed protocol of `hrafn::chunk::worker`; stderr is kept (its
//!   tail goes into the reason of a failure), except of a worker of colours;
//! - **stands still** between two requests (`stops_the_leaf_of`): a worker of colours and a fetched pack's;
//! - **no process**: the worker refuses a new process or program for itself before it loads the library;
//! - time is capped by the hub (the request deadline kills the process group) and memory by an address-space limit of 1 GiB
//!   (Linux; macOS refuses the field, so a macOS worker has the deadline alone), with 64 open files and no core dump.
//!
//! The pack job's compiler runs here too ([`build_launch`]): it reads a copy of the source tree and writes one private
//! folder, with the wider caps of [`build_rlimits`]. So does its git ([`fetch_launch`]): it writes one private folder,
//! and it has one socket, to a proxy of this one fetch that reaches the repository's host and nothing else.
//!
//! Only the full tier runs one: on the reduced tier (no mount or network namespace to keep the grammar out of the user's
//! files and the network) the launcher refuses, and the pack's files read as text with a doctor line saying why.

use gleipnir::net::proxy::{
    FailWhy, Listener, ProxyConfig, ProxyEvent, RefuseWhy, SystemResolver, Upstream,
    UpstreamFailure,
};
use hrafn::chunk::worker::{Launch, Started, WorkerSpec};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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

/// The port inside the sandbox that git's proxy is at (Linux: the sandbox's own loopback), the name of the proxy's socket,
/// and the longest path a socket may have (macOS's `sun_path`).
const FETCH_PORT: u16 = 3128;
const FETCH_SOCKET: &str = "proxy.sock";
const SOCKET_PATH_MAX: usize = 103;

/// How long the sandbox gets to say it started.
const START_STATUS: Duration = Duration::from_secs(20);

pub struct Sandboxed {
    sandbox: gleipnir::Sandbox,
    ctx: gleipnir::Context,
    exe: PathBuf,
    /// Where the children's copies of their files lie ([`copies_root`]).
    copies_root: PathBuf,
    /// Where a fetch's folder for its proxy's socket is made ([`runstav::paths::session_parents`]).
    run_parents: [PathBuf; 2],
    /// The user's proxy and `no_proxy`, as the environment of the one that made this launcher says them.
    user_proxy: Option<(hulda::Secret<String>, String)>,
    /// The user's certificates, when the environment names them.
    certificates: Vec<(&'static str, PathBuf)>,
    /// Environment the worker gets besides its fixed one: tests' probes only.
    pub extra_env: Vec<(String, String)>,
    /// The data limit of a worker of colours: [`COLOURS_DATA`]. Only a test gives another one; no setting, variable or
    /// word of the wire reaches it.
    pub colours_data: u64,
}

impl Sandboxed {
    /// A launcher on SANDBOX in the environment ENV, for the hub binary EXE (the helper of the sandbox and the worker's
    /// program).
    pub fn new(
        b: &saman::Blocking,
        sandbox: gleipnir::Sandbox,
        env: &runstav::paths::Env,
        exe: PathBuf,
    ) -> Sandboxed {
        let copies = copies_root(env);
        remove_left_copies(b, &copies);
        Sandboxed {
            sandbox,
            ctx: crate::sandbox::context(b, env),
            exe,
            copies_root: copies,
            run_parents: runstav::paths::session_parents(env, &runstav::paths::socket_path(b, env)),
            user_proxy: user_proxy(env),
            certificates: ["SSL_CERT_FILE", "SSL_CERT_DIR"]
                .into_iter()
                .filter_map(|name| Some((name, PathBuf::from(env.vars.get(name)?))))
                .filter(|(_, path)| path.is_absolute())
                .collect(),
            extra_env: Vec::new(),
            colours_data: COLOURS_DATA,
        }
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
        // it writes nothing that stays: this bounds what it can put in its private temporary folder, a file at a time
        file_size: Some(64 << 20),
    })
}

/// The compiler's resource caps, wider than the worker's: a large `parser.c` takes gigabytes to compile. The first
/// values; the largest shipped grammars are to be measured. macOS refuses the field.
fn build_rlimits() -> Option<gleipnir::Rlimits> {
    cfg!(target_os = "linux").then(|| gleipnir::Rlimits {
        address_space: Some(8 << 30),
        data: None,
        cpu_seconds: None,
        open_files: Some(512),
        file_size: Some(MAX_LIBRARY),
    })
}

/// git's resource caps: its index of a large pack takes memory, and no one file may pass the tree's limit. First values.
/// macOS refuses the field.
fn fetch_rlimits() -> Option<gleipnir::Rlimits> {
    cfg!(target_os = "linux").then(|| gleipnir::Rlimits {
        address_space: Some(8 << 30),
        data: None,
        cpu_seconds: None,
        open_files: Some(512),
        file_size: Some(2 << 30),
    })
}

/// SPEC with DIR writable, its temporary files in it.
fn writes(spec: &mut gleipnir::Spec, dir: &Path) {
    spec.write = vec![dir.to_path_buf()];
    spec.env
        .push(("TMPDIR".to_owned(), dir.to_string_lossy().into_owned()));
}

/// SPEC made git's: WORK writable and its home, one socket in RUN, to the fetch's proxy, which is at PORT inside, and the
/// user's CERTIFICATES. No word of the user's own proxy is in it.
fn fetch_shape(
    spec: &mut gleipnir::Spec,
    work: &Path,
    run: &Path,
    port: u16,
    linux: bool,
    certificates: &[(&'static str, PathBuf)],
) {
    writes(spec, work);
    spec.rlimits = fetch_rlimits();
    spec.env.extend([
        (stig::HOME_VAR.to_owned(), work.display().to_string()),
        ("HTTPS_PROXY".to_owned(), format!("http://127.0.0.1:{port}")),
    ]);
    spec.env.extend(
        certificates
            .iter()
            .map(|(name, p)| ((*name).to_owned(), p.display().to_string())),
    );
    spec.run = Some(gleipnir::Bind {
        mode: gleipnir::Mode::Ro,
        source: run.to_path_buf(),
        dest: run.to_path_buf(),
    });
    let socket = run.join(FETCH_SOCKET);
    spec.sockets = if linux { vec![socket.clone()] } else { vec![] };
    spec.net = gleipnir::Net::Isolated {
        relay: if linux {
            vec![gleipnir::RelayPort { port, socket }]
        } else {
            vec![]
        },
        mac_tcp_ports: if linux { vec![] } else { vec![port] },
        loopback: false,
        mac_loopback_ports: vec![],
    };
}

/// What the fetch's proxy saw stop the fetch from HOST, as the user is told it.
fn why_stopped(
    host: &str,
    over_limit: bool,
    private: bool,
    upstream: Option<UpstreamFailure>,
    unreached: Option<(String, FailWhy)>,
) -> Option<String> {
    if over_limit {
        return Some(format!(
            "the repository is over the size limit: more than {} bytes came",
            skald::fetch::MAX_TRANSFER
        ));
    }
    if private {
        return Some(format!(
            "{host}: the host is on a private address; only a public host is fetched"
        ));
    }
    upstream
        .map(|why| format!("{host}: {why} (https_proxy)"))
        .or_else(|| unreached.map(|(host, why)| format!("{host}: {why}")))
}

/// `https_proxy` and `no_proxy` as ENV says them, the lower case names first (curl's).
fn user_proxy(env: &runstav::paths::Env) -> Option<(hulda::Secret<String>, String)> {
    let var = |names: [&str; 2]| {
        names
            .iter()
            .find_map(|n| env.vars.get(*n).filter(|v| !v.is_empty()))
            .cloned()
    };
    let url = var(["https_proxy", "HTTPS_PROXY"])?;
    let no_proxy = var(["no_proxy", "NO_PROXY"]).unwrap_or_default();
    Some((hulda::Secret::new(url), no_proxy))
}

/// The largest library a compile may leave, and the largest file the compiler may write. A first value.
const MAX_LIBRARY: u64 = 512 << 20;

/// BUILT, a file the compiler's child wrote, copied to TO. A compile that failed leaves none: the job says so. Only a
/// regular file of at most [`MAX_LIBRARY`] bytes is taken: a link there would make the parent read what the user can.
fn take_library(b: &saman::Blocking, built: &Path, to: &Path) -> Result<(), String> {
    let meta = match eitri::fs::symlink_metadata(b, built) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("{}: {e}", built.display())),
    };
    if !meta.is_file() {
        return Err("what the compiler left is not a regular file".to_owned());
    }
    if meta.len() > MAX_LIBRARY {
        return Err(format!("the library is over {MAX_LIBRARY} bytes"));
    }
    eitri::fs::copy(b, built, to)
        .map(drop)
        .map_err(|e| format!("could not take the built library: {e}"))
}

/// The compiler's folders in DIR: a copy of the source tree SOURCE and an empty folder for what it writes, both by their
/// real paths (a spec's root is refused through a link).
fn build_folders(
    b: &saman::Blocking,
    dir: &Path,
    source: &Path,
) -> Result<(PathBuf, PathBuf), String> {
    let tree = dir.join("tree");
    skald::job::copy_tree(b, source, &tree).map_err(|e| e.to_string())?;
    let out = dir.join("out");
    eitri::fs::create_dir_all(b, &out).map_err(|e| format!("{}: {e}", out.display()))?;
    let canon =
        |p: &Path| eitri::fs::canonicalize(b, p).map_err(|e| format!("{}: {e}", p.display()));
    Ok((canon(&tree)?, canon(&out)?))
}

/// The spec of one child that loads a fetched grammar: see the module doc. READ is (the copy of) its library, for the
/// load check the query files, and on macOS this binary; EXTRA_ENV is what it gets besides `PATH` and `LANG`.
fn spec_of(
    read: Vec<PathBuf>,
    extra_env: &[(String, String)],
    target: gleipnir::Target,
) -> gleipnir::Spec {
    let mut env = vec![
        ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
        ("LANG".to_owned(), "C.UTF-8".to_owned()),
    ];
    env.extend(extra_env.iter().cloned());
    gleipnir::Spec {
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
        rlimits: rlimits(),
        private: None,
    }
}

/// Where the copies of a user's children lie: `<tmp>/drgnx-grammar-UID`, a private folder. It is no closed directory (as
/// `<tmp>/drgnx-hub-UID` is).
fn copies_root(env: &runstav::paths::Env) -> PathBuf {
    crate::sandbox::tmp_dir(env).join(format!("drgnx-grammar-{}", env.uid))
}

/// The file in a folder of copies that its maker holds a lock on until the folder goes. The kernel lets the lock go at the
/// end of the process, however it ends.
const HELD: &str = "held";

/// Removes the copies that an ended or killed process left in ROOT: a folder `PID-N` ([`Copies::make`]), or `PID-N.new`
/// while it was made, whose lock can be
/// taken. A process id does not say who lives: two hubs may have other process numbers and one temporary folder. A folder
/// with no lock file is of a program that took none: it goes when no process of its id lives. A ROOT or a folder that is
/// not this user's own, a link, and a name of another form stay.
fn remove_left_copies(b: &saman::Blocking, root: &Path) {
    if !eitri::fs::present(b, root) || runstav::paths::private_dir(b, root).is_err() {
        return;
    }
    let Ok(entries) = eitri::fs::read_dir(b, root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((pid, n)) = name.to_str().and_then(|name| name.split_once('-')) else {
            continue;
        };
        let n = n.strip_suffix(".new").unwrap_or(n);
        let (Ok(pid), Ok(_)) = (pid.parse::<i32>(), n.parse::<u64>()) else {
            continue;
        };
        let dir = entry.path();
        if runstav::paths::private_dir(b, &dir).is_err() {
            continue;
        }
        let lock = if eitri::fs::present(b, dir.join(HELD)) {
            match held(b, &dir) {
                Ok(lock) => Some(lock),
                Err(_) => continue,
            }
        } else if draugr::alive(pid) {
            continue;
        } else {
            None
        };
        Copies {
            dir,
            files: Vec::new(),
            lock,
        }
        .end(b);
    }
}

/// The lock of the folder of copies DIR, taken now; an error while another holds it.
fn held(b: &saman::Blocking, dir: &Path) -> std::io::Result<eitri::LockFile> {
    let lock = eitri::open_lock(b, &dir.join(HELD), 0o600).map_err(std::io::Error::other)?;
    lock.try_lock().map_err(std::io::Error::from)?;
    Ok(lock)
}

/// The files of one child, copied out of the hub's own folders. The installed libraries and the pack job's work folder are
/// in the data folder, which is closed to every sandbox; the child gets a copy, and the folder stays closed. The copies
/// live as long as the child: [`Copies::end`] removes them.
struct Copies {
    dir: PathBuf,
    /// The copies, in the order of the files asked for.
    files: Vec<PathBuf>,
    /// The lock on the folder's [`HELD`] file, so long as the folder is in use.
    lock: Option<eitri::LockFile>,
}

impl Copies {
    /// FILES copied into a new private folder of ROOT.
    fn make(b: &saman::Blocking, root: &Path, files: &[PathBuf]) -> Result<Copies, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let mut copies = Copies {
            dir: root.join(name),
            files: Vec::new(),
            lock: None,
        };
        match copies.fill(b, root, files) {
            Ok(()) => Ok(copies),
            Err(e) => {
                let why = format!(
                    "the grammar's files were not copied to {}: {e}",
                    copies.dir.display()
                );
                // a folder that never got its name: the lock or the rename failed
                if let Err(e) = eitri::fs::remove_dir_all(b, copies.dir.with_extension("new"))
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(error = %e, "could not remove the folder that was being made for copies");
                }
                copies.end(b);
                Err(why)
            }
        }
    }

    fn fill(&mut self, b: &saman::Blocking, root: &Path, files: &[PathBuf]) -> std::io::Result<()> {
        runstav::paths::private_dir(b, root)?;
        // locked before it has its name: nobody takes a folder that is being made for a left one
        let made = self.dir.with_extension("new");
        runstav::paths::private_dir(b, &made)?;
        self.lock = Some(held(b, &made)?);
        eitri::fs::rename(b, &made, &self.dir)?;
        // the real path: a spec's read is refused through a link (macOS's temporary folder is one)
        let dir = eitri::fs::canonicalize(b, &self.dir)?;
        for (i, file) in files.iter().enumerate() {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            // two of the files may have one name
            let copy = dir.join(format!("{i}-{name}"));
            eitri::fs::copy(b, file, &copy)?;
            self.files.push(copy);
        }
        Ok(())
    }

    /// Removes the copies: the child has ended.
    fn end(self, b: &saman::Blocking) {
        if let Err(e) = eitri::fs::remove_dir_all(b, &self.dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %self.dir.display(), error = %e, "could not remove the copies of a grammar");
        }
    }
}

/// KILL of a worker, and after it the end of its COPIES, once. A caller has no runtime of its own, so the blocking call
/// is made inside ours: it is spawned where it is made.
fn and_end(mut kill: Box<dyn FnMut() + Send>, copies: Copies) -> Box<dyn FnMut() + Send> {
    let mut copies = Some(copies);
    Box::new(move || {
        kill();
        if let Some(copies) = copies.take() {
            annall::done(
                runtime()
                    .drive(async move { crate::clock::blocking(move |b| copies.end(b)).await }),
                "the end of a grammar's copies",
            );
        }
    })
}

/// Whether STATUS is the end that a stop gives: at the end of its input, or by the signals of the stop (`bwrap` says a
/// signal of its child as 128 and the number).
fn stopped_by_us(status: std::process::ExitStatus) -> bool {
    use std::os::unix::process::ExitStatusExt;
    let ours = [libc::SIGTERM, libc::SIGKILL];
    status.success()
        || status.signal().is_some_and(|s| ours.contains(&s))
        || status.code().is_some_and(|c| ours.contains(&(c - 128)))
}

/// A child that loads a fetched grammar, ready to start: its spawn spec, the status pipe's read end (to hold while the
/// child runs) and its files (to end after it).
struct Ready {
    spec: draugr::Spec,
    status: Option<OwnedFd>,
    copies: Copies,
}

impl Sandboxed {
    /// The one policy for running a fetched grammar's library, whoever loads it (the parse worker, the pack sync's
    /// load check): only the full tier, with a backend; the spec of [`spec_of`], which reads copies of FILES, as SHAPE
    /// changes it; this binary under it, with the arguments that ARGS gives for the copies. The refusal is a reason a
    /// person reads.
    fn prepared(
        &self,
        b: &saman::Blocking,
        files: &[PathBuf],
        args: impl FnOnce(&[PathBuf]) -> Vec<String>,
        shape: impl FnOnce(&mut gleipnir::Spec),
    ) -> Result<Ready, String> {
        let copies = Copies::make(b, &self.copies_root, files)?;
        let args = args(&copies.files);
        match self.invocation(b, copies.files.clone(), args, shape) {
            Ok((spec, status)) => Ok(Ready {
                spec,
                status,
                copies,
            }),
            Err(e) => {
                copies.end(b);
                Err(e)
            }
        }
    }

    /// The compiler's child of JOB ([`build_launch`]).
    fn building(
        &self,
        b: &saman::Blocking,
        job: &skald::job::BuildJob,
    ) -> Result<skald::job::JobStart, String> {
        let folder = Copies::make(b, &self.copies_root, &[])?;
        let (tree, out) = match build_folders(b, &folder.dir, &job.tree) {
            Ok(dirs) => dirs,
            Err(e) => {
                folder.end(b);
                return Err(e);
            }
        };
        let inside = skald::job::BuildJob {
            tree: tree.clone(),
            out: out.clone(),
            ..job.clone()
        };
        let args = inside
            .args()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        match self.invocation(b, vec![tree], args, |spec| {
            writes(spec, &out);
            spec.rlimits = build_rlimits();
        }) {
            Ok((spec, status)) => {
                let (built, last) = (out.join(job.lib_name()), job.out.join(job.lib_name()));
                Ok(skald::job::JobStart {
                    spec,
                    end: Box::new(move |b| {
                        drop(status);
                        let why = take_library(b, &built, &last).err();
                        folder.end(b);
                        why
                    }),
                })
            }
            Err(e) => {
                folder.end(b);
                Err(e)
            }
        }
    }

    /// git's child of JOB ([`fetch_launch`]).
    fn fetching(
        &self,
        b: &saman::Blocking,
        job: &skald::fetch::FetchJob,
    ) -> Result<skald::job::JobStart, String> {
        let (host, port) = skald::fetch::https_host(&job.repo).map_err(|e| e.to_string())?;
        let allowed = gleipnir::net::host::parse_target(&format!("{host}:{port}"))
            .map_err(|e| format!("{host}:{port}: {e}"))?;
        let upstream = match &self.user_proxy {
            Some((url, no_proxy)) => Some(
                Upstream::parse(url.expose(), no_proxy)
                    .map_err(|why| format!("https_proxy: {why}"))?,
            ),
            None => None,
        };
        let config = ProxyConfig {
            allow: vec![allowed],
            upstream,
            upstream_timeout: skald::fetch::PROXY_DEADLINE,
            byte_limit: Some(skald::fetch::MAX_TRANSFER),
            ..ProxyConfig::default()
        };
        let folder = Copies::make(b, &self.copies_root, &[])?;
        match self.fetching_in(b, job, config, &folder.dir) {
            Ok(mut started) => {
                let end = started.end;
                started.end = Box::new(move |b| {
                    let why = end(b);
                    folder.end(b);
                    why
                });
                Ok(started)
            }
            Err(e) => {
                folder.end(b);
                Err(e)
            }
        }
    }

    /// [`Sandboxed::fetching`] with its work folder in FOLDER: the proxy and its socket, then the child's spec.
    fn fetching_in(
        &self,
        b: &saman::Blocking,
        job: &skald::fetch::FetchJob,
        config: ProxyConfig,
        folder: &Path,
    ) -> Result<skald::job::JobStart, String> {
        let at = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
        let work = eitri::fs::canonicalize(b, folder).map_err(|e| at(folder, e))?;
        let (run, socket) = self.run_dir(b)?;
        let (events, mut said) = tokio::sync::mpsc::channel(16);
        let linux = self.sandbox.target() != Some(gleipnir::Target::Macos);
        let proxy = runtime().drive(async {
            let listener = if linux {
                stofn::socket::bind_socket_async(&socket)
                    .await
                    .map(|l| (Listener::Unix(l), FETCH_PORT))?
            } else {
                let l = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
                let port = l.local_addr()?.port();
                (Listener::Tcp(l), port)
            };
            let proxy = gleipnir::net::proxy::start(config, Arc::new(SystemResolver), events);
            proxy.listen(listener.0, 0);
            Ok::<_, std::io::Error>((proxy, listener.1))
        });
        let remove_run = |b: &saman::Blocking, run: &Path| {
            if let Err(e) = eitri::fs::remove_dir_all(b, run) {
                tracing::warn!(path = %run.display(), error = %e, "could not remove a fetch's folder");
            }
        };
        let (proxy, port) = match proxy {
            Ok(started) => started,
            Err(e) => {
                remove_run(b, &run);
                return Err(format!("the fetch's proxy did not start: {e}"));
            }
        };
        let out = work.join("repo");
        let inside = skald::fetch::FetchJob {
            dest: out.clone(),
            ..job.clone()
        };
        let args = inside
            .args()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let read = self.certificates.iter().map(|(_, p)| p.clone()).collect();
        let invocation = self.invocation(b, read, args, |spec| {
            fetch_shape(spec, &work, &run, port, linux, &self.certificates);
        });
        let (spec, status) = match invocation {
            Ok(ready) => ready,
            Err(e) => {
                drop(proxy);
                remove_run(b, &run);
                return Err(e);
            }
        };
        let (dest, host) = (job.dest.clone(), job.repo.clone());
        Ok(skald::job::JobStart {
            spec,
            end: Box::new(move |b| {
                drop(status);
                let mut private = false;
                let mut unreached = None;
                while let Ok(event) = said.try_recv() {
                    match event {
                        ProxyEvent::Refused {
                            why: RefuseWhy::Private,
                            ..
                        } => private = true,
                        ProxyEvent::Failed { host, why, .. } => unreached = Some((host, why)),
                        _ => {}
                    }
                }
                let mut why = why_stopped(
                    &host,
                    proxy.over_limit(),
                    private,
                    proxy.upstream_failure(),
                    unreached,
                );
                drop(proxy);
                // a fetch that failed leaves no tree, or a part of one: the job says so
                if why.is_none()
                    && eitri::fs::symlink_metadata(b, &out).is_ok()
                    && let Err(e) = skald::job::copy_tree(b, &out, &dest)
                {
                    why = Some(e.to_string());
                }
                remove_run(b, &run);
                why
            }),
        })
    }

    /// A new folder of one session parent for a fetch's socket, and the socket's path in it.
    fn run_dir(&self, b: &saman::Blocking) -> Result<(PathBuf, PathBuf), String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "pack-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let fits =
            |dir: &PathBuf| dir.join(&name).join(FETCH_SOCKET).as_os_str().len() <= SOCKET_PATH_MAX;
        let parent = self
            .run_parents
            .iter()
            .find(|d| fits(d))
            .ok_or("the path for a fetch's socket is too long")?;
        let run = parent.join(&name);
        for d in [parent, &run] {
            runstav::paths::private_dir(b, d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let run =
            eitri::fs::canonicalize(b, &run).map_err(|e| format!("{}: {e}", run.display()))?;
        let socket = run.join(FETCH_SOCKET);
        Ok((run, socket))
    }

    /// The child that reads READ, writes WRITE (none for a child that writes nothing) and runs this binary with ARGS.
    ///
    /// On Linux the program is the helper, which bwrap binds at [`gleipnir::HELPER_INSIDE`] (this binary's own folder
    /// is a closed directory, so a spec cannot also read it); elsewhere it is this binary, read through the spec.
    fn invocation(
        &self,
        b: &saman::Blocking,
        mut read: Vec<PathBuf>,
        args: Vec<String>,
        shape: impl FnOnce(&mut gleipnir::Spec),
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
        let mut spec = spec_of(read, &self.extra_env, target);
        shape(&mut spec);
        let valid = gleipnir::validate(b, spec, &self.ctx, target).map_err(|r| r.message)?;
        let prepared = self
            .sandbox
            .prepare(b, valid, command, None)
            .map_err(|r| r.message)?;
        Ok((
            crate::sandbox::to_draugr(prepared.invocation),
            prepared.status,
        ))
    }
}

impl Launch for Sandboxed {
    fn start(&self, b: &saman::Blocking, w: &WorkerSpec) -> Result<Started, String> {
        self.worker(b, w, false, true)
    }

    fn start_colours(&self, b: &saman::Blocking, w: &WorkerSpec) -> Result<Started, String> {
        self.worker(b, w, true, true)
    }
}

/// The data of a worker of colours (`RLIMIT_DATA`: heap and anonymous memory): one text of a few MiB and its tree. A
/// limit of the address space cannot be this small: the worker is this binary, and the binary alone maps hundreds of
/// MiB (about 300 in a release build, more in a test build), so under 512 MiB of address space it did not start. The
/// address space keeps the limit of every worker ([`rlimits`]).
const COLOURS_DATA: u64 = 512 << 20;

impl Sandboxed {
    /// A parse worker for W. A worker of COLOURS has less memory, the hub keeps nothing of its stderr (it could hold
    /// the text). A worker that STANDS can be stopped between two requests (a stranger's library).
    fn worker(
        &self,
        b: &saman::Blocking,
        w: &WorkerSpec,
        colours: bool,
        stands: bool,
    ) -> Result<Started, String> {
        // one file and nothing else: the library (the worker is this binary)
        let ready = self.prepared(
            b,
            std::slice::from_ref(&w.lib),
            |copies| {
                vec![
                    "hrafn-parse".into(),
                    "--lib".into(),
                    copies[0].to_string_lossy().into_owned(),
                    "--grammar".into(),
                    w.grammar.clone(),
                    "--sha256".into(),
                    w.sha256.clone(),
                ]
            },
            |spec| {
                if colours && let Some(limits) = &mut spec.rlimits {
                    limits.data = Some(self.colours_data);
                }
            },
        )?;
        let Ready {
            spec: mut dspec,
            status,
            copies,
        } = ready;
        // the worker's stdin is the protocol's request end (a sandboxed one-shot reads /dev/null)
        dspec.stdin_null = false;
        // only Linux runs a fetched grammar in a way that a stop reaches
        let stands = colours || (stands && cfg!(target_os = "linux"));
        match Self::spawned(dspec, status, colours, stands) {
            Ok(mut started) => {
                started.kill = and_end(started.kill, copies);
                Ok(started)
            }
            Err(e) => {
                copies.end(b);
                Err(e)
            }
        }
    }
}

impl Sandboxed {
    /// The worker of DSPEC, started, once the sandbox said so on STATUS.
    fn spawned(
        dspec: draugr::Spec,
        status: Option<OwnedFd>,
        colours: bool,
        stands: bool,
    ) -> Result<Started, String> {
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

                    // a stopped process does not take SIGTERM: SIGKILL at once ends it
                    let grace = if stands {
                        Duration::ZERO
                    } else {
                        draugr::reap::GRACE
                    };
                    runtime().drive(draugr::kill_group(pid, grace, &draugr::RealSignaller));
                    let mut c = saman::lock(&ender);
                    let ended = runtime().drive(async {
                        crate::clock::timeout(Duration::from_secs(5), c.wait()).await
                    });
                    // a worker that ended before this stop (a limit, a fault of its grammar) is said once, with its
                    // status and nothing of a text
                    match ended {
                        Ok(Ok(Some(status))) if !stopped_by_us(status) => {
                            tracing::warn!("a parse worker ended by itself: {status}");
                        }
                        ended => {
                            annall::done(ended, "runtime");
                        }
                    }
                }),
                stderr: if colours {
                    Box::new(String::new)
                } else {
                    Box::new(move || saman::lock(&tail).stderr_tail())
                },
                still: if stands {
                    stops_the_leaf_of(pid)
                } else {
                    Box::new(|_, _| Ok(()))
                },
            })
        })
    }
}

/// The fetched packs the hub chunks with a worker: each pack installed under `<data>/packs/` ([`skald::installed`])
/// that the built-in set does not have and that has `hrafn` queries and a built library. Its worker checks the library
/// against the record's hash before it loads it. A pack that lacks any of this is left out.
pub fn fetched(
    b2: &saman::Blocking,
    env: &runstav::paths::Env,
) -> Vec<hrafn::chunk::worker::Fetched> {
    use hrafn::chunk::worker::{Fetched, Init};
    let packs = runstav::paths::data_dir(env).join("packs");
    let mut out = Vec::new();
    for p in skald::installed::all(b2, &packs) {
        if skald::builtin::get(&p.name).is_some() {
            continue;
        }
        let Ok(m) = skald::dir::manifest_of(b2, &p.dir) else {
            continue;
        };
        let (Some(h), Some(g)) = (&m.hrafn, m.grammars.first()) else {
            continue;
        };
        let Some(chunks) = h.chunks.as_deref() else {
            continue;
        };
        let Some(built) = p.record.grammars.iter().find(|r| r.name == g.name) else {
            continue;
        };
        let lib = p.lib(&g.name);
        let (Ok(chunks_scm), true) = (
            eitri::fs::read_to_string(b2, p.dir.join(chunks)),
            eitri::fs::is_file(b2, &lib),
        ) else {
            continue;
        };
        // the references' queries are `queries/tags.scm` unless the manifest names another file; a pack may have none
        let tags_scm = eitri::fs::read_to_string(
            b2,
            p.dir.join(h.tags.as_deref().unwrap_or("queries/tags.scm")),
        )
        .ok();
        out.push(Fetched {
            spec: hrafn::chunk::worker::WorkerSpec {
                pack: p.name.clone(),
                lib,
                grammar: g.name.clone(),
                sha256: built.lib_sha256.clone(),
            },
            init: Init {
                // the fold ranges' query is `queries/folds.scm` when the pack has one, else its `tags.scm`'s definitions
                folds_scm: eitri::fs::read_to_string(b2, p.dir.join("queries/folds.scm")).ok(),
                ..Init::from_manifest(&m, chunks_scm, tags_scm)
            },
            extensions: m.files.extensions.clone(),
        });
    }
    foreign(b2, env, &mut out);
    out
}

/// The extensions that are not of our list and have a parser in their own folder, into OUT. While a newer version is
/// being built, the parser of the version before and its queries serve.
fn foreign(
    b2: &saman::Blocking,
    env: &runstav::paths::Env,
    out: &mut Vec<hrafn::chunk::worker::Fetched>,
) {
    use hrafn::chunk::worker::{Fetched, Init};
    let data = runstav::paths::data_dir(env);
    let record = match skald::store::read(b2, &runstav::paths::config_dir(env)) {
        Ok(record) => record,
        Err(e) => {
            tracing::warn!("the parsers of the extensions: {e}");
            return;
        }
    };
    for entry in &record.extensions {
        let versions = [Some(entry), entry.previous.as_deref()];
        let Some((hash, built)) = versions.into_iter().flatten().find_map(|e| {
            let built = skald::foreign::built(b2, &data, &entry.id, &e.hash);
            (!built.is_empty()).then_some((&e.hash, built))
        }) else {
            continue;
        };
        let dir = skald::store::folder(&data, &entry.id, hash);
        let Ok(m) = skald::dir::manifest_of(b2, &dir) else {
            continue;
        };
        let (Some(h), Some(g)) = (&m.hrafn, m.grammars.first()) else {
            continue;
        };
        let Some(chunks) = h.chunks.as_deref() else {
            continue;
        };
        let Some((parser, lib)) = built.iter().find(|(p, _)| p.grammar == g.name) else {
            continue;
        };
        let Ok(chunks_scm) = eitri::fs::read_to_string(b2, dir.join(chunks)) else {
            continue;
        };
        let tags = h.tags.as_deref().unwrap_or("queries/tags.scm");
        out.push(Fetched {
            spec: hrafn::chunk::worker::WorkerSpec {
                pack: entry.id.clone(),
                lib: lib.clone(),
                grammar: g.name.clone(),
                sha256: parser.lib_sha256.clone(),
            },
            init: Init {
                folds_scm: eitri::fs::read_to_string(b2, dir.join("queries/folds.scm")).ok(),
                ..Init::from_manifest(
                    &m,
                    chunks_scm,
                    eitri::fs::read_to_string(b2, dir.join(tags)).ok(),
                )
            },
            extensions: m.files.extensions.clone(),
        });
    }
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
    Ok(Sandboxed::new(b, sb, env, exe))
}

/// Stops and continues the one process of a worker below ROOT, the sandbox's first: each process of the sandbox has
/// one child, and the worker itself refuses to start any before it loads the library, so it is the leaf and holds every
/// thread of the library. It is found once, at the first call (after the worker said that it is ready), and held by a
/// descriptor of the process, so that a signal reaches no other.
#[cfg(target_os = "linux")]
fn stops_the_leaf_of(root: i32) -> hrafn::chunk::worker::Still {
    use std::os::fd::{AsRawFd as _, FromRawFd as _};
    let mut worker: Option<OwnedFd> = None;
    Box::new(move |b, still| {
        let fd = match &mut worker {
            Some(fd) => fd,
            none => {
                let pid = leaf_below(b, root)?;
                // SAFETY: pidfd_open(2) reads no memory of this process.
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
                let Ok(fd @ 0..) = i32::try_from(fd) else {
                    let e = std::io::Error::last_os_error();
                    return Err(format!("the worker cannot be held: {e}"));
                };
                // SAFETY: a descriptor that was opened just now and has no other owner.
                none.insert(unsafe { OwnedFd::from_raw_fd(fd) })
            }
        };
        let signal = if still { libc::SIGSTOP } else { libc::SIGCONT };
        // SAFETY: pidfd_send_signal(2) on an owned descriptor, with no siginfo.
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if sent != 0 {
            let e = std::io::Error::last_os_error();
            return Err(format!("the worker cannot be stopped or continued: {e}"));
        }
        Ok(())
    })
}

/// Elsewhere there is no sandbox that runs a fetched grammar, so there is no worker to stop.
#[cfg(not(target_os = "linux"))]
fn stops_the_leaf_of(_root: i32) -> hrafn::chunk::worker::Still {
    Box::new(|_, _| Err("a worker of colours does not stand still here".to_owned()))
}

/// The last process of the chain of single children that starts at ROOT.
#[cfg(target_os = "linux")]
fn leaf_below(b: &saman::Blocking, root: i32) -> Result<i32, String> {
    let fail = |e: std::io::Error| format!("the worker's process was not found: {e}");
    let mut pid = root;
    // the sandbox puts two or three processes before the worker
    for _ in 0..8 {
        let mut below = Vec::new();
        for task in eitri::fs::read_dir(b, format!("/proc/{pid}/task")).map_err(fail)? {
            let list = task.map_err(fail)?.path().join("children");
            let list = eitri::fs::read_to_string(b, list).map_err(fail)?;
            below.extend(
                list.split_whitespace()
                    .filter_map(|p| p.parse::<i32>().ok()),
            );
        }
        match below[..] {
            [] => return Ok(pid),
            [one] => pid = one,
            _ => return Err("the worker has started a process".to_owned()),
        }
    }
    Err("the worker's process was not found".to_owned())
}

/// The launcher of the hub's fetched packs' workers: under this binary's sandbox (the full tier) or, where there is
/// none, one that says why (each pack then reads as text, with the reason in the doctor).
pub fn launcher(b: &saman::Blocking, env: &runstav::paths::Env) -> Arc<dyn Launch> {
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
        let mut files = vec![job.lib.clone()];
        files.extend(job.queries.iter().map(|(_, p)| p.clone()));
        let args = |copies: &[PathBuf]| {
            let mut job = job.clone();
            job.lib = copies[0].clone();
            for ((_, path), copy) in job.queries.iter_mut().zip(&copies[1..]) {
                *path = copy.clone();
            }
            job.args()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let ready = sb.prepared(b, &files, args, |_| {})?;
        let Ready {
            spec,
            status,
            copies,
        } = ready;
        Ok(skald::job::JobStart {
            spec,
            end: Box::new(move |b| {
                drop(status);
                copies.end(b);
                None
            }),
        })
    })
}

/// The launcher of the pack job's compiler: the same full tier and refusals, running `THIS-BINARY packs build …` with a
/// copy of the source tree readable and one private folder writable; the library is copied to the job's folder after.
pub fn build_launch(b: &saman::Blocking, env: &runstav::paths::Env) -> skald::job::BuildLaunch {
    match sandboxed(b, env) {
        Err(why) => Arc::new(move |_, _| Err(why.clone())),
        Ok(sb) => build_launch_on(sb),
    }
}

/// [`build_launch`] on a given sandbox.
pub fn build_launch_on(sb: Sandboxed) -> skald::job::BuildLaunch {
    Arc::new(move |b, job| sb.building(b, job))
}

/// The launcher of the pack job's git: the same full tier and refusals, running `THIS-BINARY packs fetch …` with one
/// private folder writable and a network that reaches the repository's host alone, through a proxy of that one fetch;
/// the checked out tree is copied to the job's folder after.
pub fn fetch_launch(b: &saman::Blocking, env: &runstav::paths::Env) -> skald::job::FetchLaunch {
    match sandboxed(b, env) {
        Err(why) => Arc::new(move |_, _| Err(why.clone())),
        Ok(sb) => fetch_launch_on(sb),
    }
}

/// [`fetch_launch`] on a given sandbox.
pub fn fetch_launch_on(sb: Sandboxed) -> skald::job::FetchLaunch {
    Arc::new(move |b, job| sb.fetching(b, job))
}

/// The parser set the lock, the installed packs and the grammar libraries name now: the built-in packs' grammars loaded, the
/// fetched packs' workers under LAUNCH (started on first use). Nothing is held process-wide: the hub's owner keeps the
/// result in its `Parsers` (the doctor and the eval build their own).
pub fn load_with(
    b: &saman::Blocking,
    env: &runstav::paths::Env,
    launch: Arc<dyn Launch>,
) -> villa::Result<hrafn::chunk::ParserSet> {
    load_of(b, env, kinds_now(b, env), launch)
}

/// The languages as the record and the folders of ENV have them now.
fn kinds_now(b: &saman::Blocking, env: &runstav::paths::Env) -> Arc<hrafn::chunk::Kinds> {
    let release = skald::builtin::release_folder();
    Arc::new(hrafn::chunk::Kinds::new(skald::builtin::read_now(
        b,
        &runstav::paths::data_dir(env),
        &runstav::paths::config_dir(env),
        release.as_deref(),
    )))
}

/// [`load_with`] with the languages KINDS.
pub fn load_of(
    b: &saman::Blocking,
    env: &runstav::paths::Env,
    kinds: Arc<hrafn::chunk::Kinds>,
    launch: Arc<dyn Launch>,
) -> villa::Result<hrafn::chunk::ParserSet> {
    let (lock, grammars) = skald::registry::grammar_paths(
        &runstav::paths::config_dir(env),
        &runstav::paths::data_dir(env),
    );
    let loaded = skald::registry::Grammars::load_lock(b, &lock, &grammars)?;
    Ok(hrafn::chunk::ParserSet::build_of(
        kinds,
        loaded,
        fetched(b, env),
        launch,
    ))
}

/// The set of the grammars `DRGNX_PACK_LOCK` and `DRGNX_PACK_GRAMMARS` name (a test run's libraries, built beforehand by
/// `test/packs/hub-grammars.sh`), with no fetched pack. Panics when they are not set: for tests.
pub fn test_set(b: &saman::Blocking) -> hrafn::chunk::ParserSet {
    let lock = PathBuf::from(stig::var_os("DRGNX_PACK_LOCK").expect("DRGNX_PACK_LOCK"));
    let grammars = PathBuf::from(stig::var_os("DRGNX_PACK_GRAMMARS").expect("DRGNX_PACK_GRAMMARS"));
    hrafn::chunk::ParserSet::of_grammars(
        skald::registry::Grammars::load_lock(b, &lock, &grammars).expect("the tests' grammars"),
    )
}

/// A holder of a new [`test_set`]: for the tests' stores and projects.
pub fn test_parsers(b: &saman::Blocking) -> Arc<hrafn::chunk::Parsers> {
    Arc::new(hrafn::chunk::Parsers::new(test_set(b)))
}

/// The launcher of a built-in pack's grammar: the fetched packs' sandbox where this machine has one, else this binary
/// started plainly. A built-in grammar is shipped code: the process is there so that its fault costs no more than one
/// file.
struct BuiltIn {
    sandbox: Option<Sandboxed>,
    exe: PathBuf,
    /// The user's settings, for `search.cpu-limit`; none in a tool.
    reads: Option<Arc<dyn hattr::reads::Reads>>,
}

/// The built-in workers at once on a machine of CORES: half of them, and no more than the share of `search.cpu-limit`.
fn workers_at_once(cores: usize, cpu_percent: Option<u32>) -> usize {
    let half = (cores / 2).max(1);
    cpu_percent.map_or(half, |p| {
        half.min((cores * p as usize).div_ceil(100).max(1))
    })
}

impl Launch for BuiltIn {
    fn at_once(&self) -> usize {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let limit = self.reads.as_ref().and_then(|r| {
            crate::search::reads::logged(crate::search::reads::CPU_LIMIT.get(&**r)).flatten()
        });
        workers_at_once(cores, limit)
    }

    fn start(&self, b: &saman::Blocking, w: &WorkerSpec) -> Result<Started, String> {
        if let Some(s) = &self.sandbox {
            // a built-in grammar is shipped code: its worker ends with its pass and is not stopped
            match s.worker(b, w, false, false) {
                Ok(started) => return Ok(started),
                Err(e) => tracing::warn!("a parse worker starts with no sandbox: {e}"),
            }
        }
        let args = [
            "hrafn-parse".into(),
            "--lib".into(),
            w.lib.clone().into_os_string(),
            "--grammar".into(),
            w.grammar.clone().into(),
            "--sha256".into(),
            w.sha256.clone().into(),
        ];
        Sandboxed::spawned(
            draugr::Spec {
                program: self.exe.clone(),
                args: args.into(),
                env: vec![
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("LANG".into(), "C.UTF-8".into()),
                ],
                cwd: Some(PathBuf::from("/")),
                stdin_null: false,
                pass_fds: Vec::new(),
                new_session: false,
            },
            None,
            false,
            false,
        )
    }
}

/// [`load_with`] with the hub's own launchers: the workers of fetched packs under the sandbox where it is usable, and
/// a worker for each built-in grammar, so the hub parses no file of a project for the index, the folds, inline values
/// or a structural search. A lock that cannot be read gives the text-only set, logged: every file reads as text.
pub fn load(
    b: &saman::Blocking,
    env: &runstav::paths::Env,
    reads: Option<Arc<dyn hattr::reads::Reads>>,
) -> hrafn::chunk::ParserSet {
    let launch: Arc<dyn Launch> = if fetched(b, env).is_empty() {
        Arc::new(Unavailable("no fetched pack".into()))
    } else {
        launcher(b, env)
    };
    let kinds = kinds_now(b, env);
    match load_of(b, env, kinds.clone(), launch) {
        Ok(set) => match std::env::current_exe() {
            Ok(exe) => set.isolate(Arc::new(BuiltIn {
                sandbox: sandboxed(b, env).ok(),
                exe,
                reads,
            })),
            Err(e) => {
                tracing::warn!("no path for the hub's binary, so the hub parses itself: {e}");
                set
            }
        },
        Err(e) => {
            tracing::warn!("no grammars ({e}): every file reads as text");
            hrafn::chunk::ParserSet::build_of(
                kinds,
                Default::default(),
                Vec::new(),
                Arc::new(Unavailable("no grammars".into())),
            )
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
                still: Box::new(|_, _| Ok(())),
            })
        }
    }

    /// The set of the tests' lock and grammars (`DRGNX_PACK_LOCK`, `DRGNX_PACK_GRAMMARS`) with the pack `PACK` claiming
    /// `.EXT` added: its worker runs in this process. Each caller owns its set, so tests need no turns.
    pub fn install_csharp(b: &saman::Blocking, pack: &str, ext: &str) -> hrafn::chunk::ParserSet {
        let lock = PathBuf::from(stig::var_os("DRGNX_PACK_LOCK").expect("DRGNX_PACK_LOCK"));
        let grammars =
            PathBuf::from(stig::var_os("DRGNX_PACK_GRAMMARS").expect("DRGNX_PACK_GRAMMARS"));
        let loaded = skald::registry::Grammars::load_lock(b, &lock, &grammars).unwrap();
        let entry = skald::registry::from_lock(&eitri::fs::read(b, lock).unwrap(), &grammars)
            .unwrap()
            .into_iter()
            .find(|e| e.name() == "c-sharp")
            .expect("c-sharp is in the lock");
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs/csharp");
        let m = skald::builtin::get("csharp").expect("the csharp pack");
        let read = |f: &str| eitri::fs::read_to_string(b, dir.join(f)).unwrap();
        hrafn::chunk::ParserSet::build(
            loaded,
            vec![Fetched {
                spec: WorkerSpec {
                    pack: pack.into(),
                    lib: entry.lib().to_path_buf(),
                    grammar: "c-sharp".into(),
                    sha256: entry.sha256().to_owned(),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// test-pattern: example rows. Task bl-rymk9: half the cores, and no more than the share of the CPU limit.
    #[test]
    fn the_workers_follow_the_cores_and_the_cpu_limit() {
        let cases = [
            (1, None, 1),
            (16, None, 8),
            (16, Some(25), 4),
            (16, Some(100), 8),
            (16, Some(1), 1),
        ];
        for (cores, limit, at_once) in cases {
            assert_eq!(workers_at_once(cores, limit), at_once, "{cores} {limit:?}");
        }
    }

    /// test-pattern: example rows. Catches: the end of a parser's process panics on a thread with no runtime (the
    /// second one of a set at rest then ends the hub), and the private copy of its library stays.
    #[test]
    fn parsers_at_rest_that_end_on_a_thread_with_no_runtime_take_their_copies_with_them() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let lib = dir.path().join("parser.so");
            eitri::fs::write(b, &lib, b"a library").unwrap();
            let (mut kills, mut own) = (Vec::new(), Vec::new());
            for _ in 0..2 {
                let lib = std::slice::from_ref(&lib);
                let copies = Copies::make(b, &dir.path().join("copies"), lib).unwrap();
                assert!(eitri::fs::is_file(b, &copies.files[0]));
                own.push(copies.dir.clone());
                kills.push(and_end(Box::new(|| {}), copies));
            }
            // as `Pool::rest` ends them
            let ended = saman::spawn_thread("hrafn-pool-end", move |_b| {
                for kill in &mut kills {
                    kill();
                    kill();
                }
            })
            .unwrap();
            saman::join(b, ended).unwrap();
            for own in own {
                assert!(!eitri::fs::present(b, &own), "{}", own.display());
            }
        })
        .unwrap();
    }

    /// test-pattern: example rows. Catches: the copies of a hub that was killed stay, or those of a living process go.
    #[test]
    fn the_copies_of_a_process_that_is_gone_are_removed_at_the_start() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("copies");
            runstav::paths::private_dir(b, &root).unwrap();
            // no system gives a process this id
            let left = root.join("2000000000-0");
            let live = root.join(format!("{}-0", std::process::id()));
            let other = root.join("notes");
            for d in [&left, &live, &other] {
                runstav::paths::private_dir(b, d).unwrap();
            }
            eitri::fs::write(b, left.join("0-parser.so"), b"a library").unwrap();
            remove_left_copies(b, &root);
            assert!(!eitri::fs::present(b, &left));
            assert!(eitri::fs::present(b, &live));
            assert!(eitri::fs::present(b, &other));
        })
        .unwrap();
    }

    /// test-pattern: example rows. Catches: a hub with other process numbers loses its copies to another hub's start, or
    /// the copies of an ended one stay because a process here has its number.
    #[test]
    fn the_lock_says_whether_the_maker_of_copies_lives() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("copies");
            runstav::paths::private_dir(b, &root).unwrap();
            // no system gives a process this id
            let elsewhere = root.join("2000000001-0");
            let ended = root.join(format!("{}-1", std::process::id()));
            // one that was being made when its maker ended, and one that is being made now
            let half = root.join("2000000001-2.new");
            let making = root.join("2000000001-3.new");
            for d in [&elsewhere, &ended, &half, &making] {
                runstav::paths::private_dir(b, d).unwrap();
            }
            let lock = held(b, &elsewhere).unwrap();
            let made = held(b, &making).unwrap();
            drop(held(b, &ended).unwrap());
            drop(held(b, &half).unwrap());
            remove_left_copies(b, &root);
            assert!(eitri::fs::present(b, &elsewhere), "its lock is held");
            assert!(eitri::fs::present(b, &making), "its lock is held");
            assert!(!eitri::fs::present(b, &ended), "nobody holds its lock");
            assert!(!eitri::fs::present(b, &half), "nobody holds its lock");
            drop((lock, made));
            remove_left_copies(b, &root);
            assert!(!eitri::fs::present(b, &elsewhere));
            assert!(!eitri::fs::present(b, &making));
        })
        .unwrap();
    }

    /// test-pattern: example rows. Catches: the start follows a link in the folder of the copies, or removes what is no
    /// folder of copies.
    #[test]
    fn a_link_and_a_file_with_the_name_of_copies_stay() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("copies");
            let away = dir.path().join("away");
            for d in [&root, &away] {
                runstav::paths::private_dir(b, d).unwrap();
            }
            eitri::fs::write(b, away.join("kept"), b"not a copy").unwrap();
            let link = root.join("2000000002-0");
            eitri::fs::symlink(b, &away, &link).unwrap();
            let file = root.join("2000000003-0");
            eitri::fs::write(b, &file, b"a file").unwrap();
            remove_left_copies(b, &root);
            assert!(eitri::fs::present(b, away.join("kept")));
            assert!(eitri::fs::symlink_metadata(b, &link).is_ok());
            assert!(eitri::fs::present(b, &file));
        })
        .unwrap();
    }

    /// test-pattern: example rows. git's child gets the address of the fetch's own proxy and no other word of a proxy.
    #[test]
    fn the_fetchs_child_hears_of_no_proxy_but_ours() {
        let mut spec = spec_of(vec![], &[], gleipnir::Target::LinuxBwrap);
        let certificates = [("SSL_CERT_FILE", PathBuf::from("/c/ca.pem"))];
        fetch_shape(
            &mut spec,
            Path::new("/w"),
            Path::new("/r"),
            FETCH_PORT,
            true,
            &certificates,
        );
        let proxies: Vec<_> = spec
            .env
            .iter()
            .filter(|(name, _)| name.to_ascii_lowercase().contains("proxy"))
            .collect();
        assert_eq!(
            proxies,
            [&("HTTPS_PROXY".to_owned(), "http://127.0.0.1:3128".to_owned())]
        );
    }

    /// test-pattern: example rows. git's child has no home of the user, no agent's socket and no other variable that
    /// carries a name or a key: its environment is built from nothing, and its home is the work folder.
    #[test]
    fn no_credential_leaves_the_machine() {
        let mut spec = spec_of(vec![], &[], gleipnir::Target::LinuxBwrap);
        fetch_shape(
            &mut spec,
            Path::new("/w"),
            Path::new("/r"),
            FETCH_PORT,
            true,
            &[],
        );
        let names: Vec<&str> = spec.env.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            ["PATH", "LANG", "TMPDIR", stig::HOME_VAR, "HTTPS_PROXY"]
        );
        // both folders are the fetch's own, not the user's
        for name in ["TMPDIR", stig::HOME_VAR] {
            assert!(spec.env.contains(&(name.to_owned(), "/w".to_owned())));
        }
        assert_eq!(spec.home, None);
        assert_eq!(spec.sockets, [PathBuf::from("/r").join(FETCH_SOCKET)]);
    }

    /// Why a fetch was stopped is told in words: the size limit first, then the address, then the user's proxy.
    #[test]
    fn a_stopped_fetch_says_why() {
        let why = |over, private, up| why_stopped("h.test", over, private, up, None);
        let lost = Some(("h.test".to_owned(), FailWhy::LookupFailed));
        assert_eq!(
            why_stopped("h.test", false, false, None, lost).as_deref(),
            Some("h.test: the name lookup failed")
        );
        assert_eq!(why(false, false, None), None);
        assert!(why(true, true, None).is_some_and(|w| w.contains("size limit")));
        assert!(why(false, true, None).is_some_and(|w| w.contains("private address")));
        assert_eq!(
            why(false, false, Some(UpstreamFailure::NeedsCredentials)).as_deref(),
            Some("h.test: the proxy wants a user name and a password (https_proxy)")
        );
    }

    /// What a child left where its library goes is taken only when it is a regular file.
    #[test]
    fn a_link_where_the_library_goes_is_not_followed() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (built, to) = (d.path().join("lib"), d.path().join("out"));
            assert_eq!(take_library(b, &built, &to), Ok(()));
            eitri::fs::symlink(b, "/etc/passwd", &built).unwrap();
            assert!(take_library(b, &built, &to).is_err());
            assert!(!eitri::fs::present(b, &to));
        })
        .unwrap();
    }

    /// A home with the default folders: `~/.local/share/drgnx` is the data folder.
    fn home(b: &saman::Blocking) -> (tempfile::TempDir, runstav::paths::Env) {
        let dir = tempfile::Builder::new().prefix("prs-").tempdir().unwrap();
        let top = eitri::fs::canonicalize(b, dir.path()).unwrap();
        for d in ["home", "run", "t"] {
            eitri::fs::create_dir_all(b, top.join(d)).unwrap();
        }
        let s = |rel: &str| top.join(rel).to_str().unwrap().to_owned();
        let env = runstav::paths::Env::new(
            &[
                (stig::HOME_VAR, &s("home")),
                (stig::SYSTEM_RUNTIME_VAR, &s("run")),
                ("TMPDIR", &s("t")),
                ("PATH", "/usr/bin:/bin"),
            ],
            rustix::process::geteuid().as_raw(),
        );
        (dir, env)
    }

    /// [D] `packs install` in the default data folder was refused: "is inside a closed directory". The pack job's work
    /// folder and the installed libraries are in the data folder, and that folder stays closed: the child reads copies.
    #[test]
    fn a_library_in_the_data_folder_is_read_as_a_copy_and_the_folder_stays_closed() {
        saman::entry(|b| {
            let (_dir, env) = home(b);
            let work = runstav::paths::data_dir(&env).join("grammars/.staging-1/.work-1");
            let (lib, query) = (work.join("lib-rust/lib.so"), work.join("query-rust-0.scm"));
            eitri::fs::create_dir_all(b, lib.parent().unwrap()).unwrap();
            eitri::fs::write(b, &lib, "library").unwrap();
            eitri::fs::write(b, &query, "query").unwrap();
            let ctx = crate::sandbox::context_for(b, &env, None);
            let target = gleipnir::Target::LinuxBwrap;
            let valid = |read: Vec<PathBuf>| {
                gleipnir::validate(b, spec_of(read, &[], target), &ctx, target)
            };

            let Err(refused) = valid(vec![lib.clone()]) else {
                panic!("the data folder is open to a sandbox");
            };
            assert!(
                refused.message.contains("closed directory"),
                "{}",
                refused.message
            );

            let copies = Copies::make(b, &copies_root(&env), &[lib, query]).unwrap();
            if let Err(r) = valid(copies.files.clone()) {
                panic!("{}", r.message);
            }
            let text: Vec<String> = copies
                .files
                .iter()
                .map(|f| eitri::fs::read_to_string(b, f).unwrap())
                .collect();
            assert_eq!(text, ["library", "query"]);
            let made = copies.files.clone();
            copies.end(b);
            assert!(made.iter().all(|f| !eitri::fs::present(b, f)));
        })
        .unwrap();
    }
}
