//! A fork's tree and its sealed session on Linux (spec §19.3, items 1–3).
//!
//! - [`DirTrees`]: a fork's folder under the runs root, `<runs>/debug-forks/<fork>/` with the tree in `w/` (the run's
//!   launch snapshot restored into an empty folder: no git branch is made) and the session's temp in `tmp/`. A
//!   trace's tree is the same (`t<n>/`); a plain run in a caller's tree has only its temp here (`r<n>/tmp`); D5's
//!   bisect slots live under [`slots_root`]. None of it outlives the hub: [`sweep`] clears it all at the hub's start.
//! - [`Sealed`]: the adapter and the program inside Gleipnir's full tier with an isolated network and its own loopback
//!   (`net.isolated.loopback`, no relay: nothing gets out), writing only the tree and the temp. The hub speaks to a
//!   small shim on stdio ([`super::fork_mux`]) that starts the adapter inside, in the adapter's own runtime (the hub's
//!   program and its folder stay closed to sandboxes): `debug-fork-shim.py` for debugpy (one adapter per
//!   connection: sub-processes too), `debug-fork-shim.js` for js-debug (one connection to its server per session).
//!   The project's `.env` files and the configuration's `envFile` are bound into the tree read-only, at their places:
//!   the program reads them, and they are never copied.

use super::adapters::{self, Found, Table};
use super::fork_hub::{Sealer, Trees};
use super::fork_mux::Mux;
use super::record::RunInfo;
use super::session::NoProc;
use super::{BoxFut, Connected, Launcher};
use gleipnir::{Bind, Layers, Mode, Net, Spec, Target, Trace};
use serde_json::Value;
use skald::builtin::Languages;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// debugpy's shim of LANGUAGES.
pub(crate) fn shim_py(languages: &Languages) -> &str {
    languages.helper("python", "debug-fork-shim.py")
}
/// js-debug's shim of LANGUAGES.
pub(crate) fn shim_js(languages: &Languages) -> &str {
    languages.helper("javascript", "debug-fork-shim.js")
}
/// How long the sandbox has to say it started.
pub const STATUS_WITHIN: Duration = Duration::from_secs(10);

/// The most files a fork's tree is compared by.
pub const MANIFEST_MAX: usize = 100_000;

/// Forks' folders under ROOT (`<runs>/debug-forks`), with each tree's files as restored (relative name, hash): what a
/// code what-if changed is measured from them.
pub struct DirTrees {
    pub root: PathBuf,
    /// The hub's checkpoints, for the rule of the trees that a fork's restore writes.
    checkpoints: Option<eykt::snapshot::Checkpoints>,
    /// The user's deny list: what it keeps private now is not written into a tree.
    deny: norn::deny::SharedDeny,
    made: Mutex<HashMap<PathBuf, BTreeMap<String, u64>>>,
}

/// The forks' root: `<runs>/debug-forks`.
pub fn forks_root(env: &runstav::paths::Env) -> PathBuf {
    crate::sandbox::runs_root(env).join("debug-forks")
}

/// Where D5's bisect slots are made (`<forks root>/slots/<bisect>/slot-N/`, …): the only trees a plain run takes.
pub fn slots_root(env: &runstav::paths::Env) -> PathBuf {
    forks_root(env).join("slots")
}

/// Everything under ROOT (the forks' root) goes: an earlier hub's forks, traces and slots, none of which outlives it.
/// The folder is moved aside at once (a fork made right after starts empty) and removed in the background.
pub fn sweep(b: &saman::Blocking, root: &Path) {
    if !eitri::fs::present(b, root) {
        return;
    }
    let aside = root.with_extension(format!("swept-{}", std::process::id()));
    if let Err(e) = eitri::fs::rename(b, root, &aside) {
        tracing::warn!(target: "drgnx::debug", "the forks' folder {} stays: {e}", root.display());
        return;
    }
    crate::clock::spawn("debug:fork-sweep", async move {
        annall::done(
            crate::clock::blocking(move |b| eitri::fs::remove_dir_all(b, aside)).await,
            "crate::clock::blocking",
        );
    });
}

impl DirTrees {
    pub fn new(
        root: PathBuf,
        checkpoints: Option<eykt::snapshot::Checkpoints>,
        deny: norn::deny::SharedDeny,
    ) -> DirTrees {
        DirTrees {
            root,
            checkpoints,
            deny,
            made: Mutex::default(),
        }
    }
}

/// A `.env` file's name: bound over an empty file in a tree, never compared.
fn env_name(n: &str) -> bool {
    n == ".env" || n.starts_with(".env.")
}

/// TREE's regular files (relative names) and their contents' hashes; links and `.env` files are left out.
pub fn manifest(b: &saman::Blocking, tree: &Path) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![tree.to_path_buf()];
    while let Some(d) = dirs.pop() {
        let Ok(rd) = eitri::fs::read_dir(b, &d) else {
            continue;
        };
        for e in rd.flatten() {
            let (p, Ok(t)) = (e.path(), e.file_type()) else {
                continue;
            };
            if t.is_dir() {
                dirs.push(p);
            } else if t.is_file()
                && !e.file_name().to_str().is_some_and(env_name)
                && out.len() < MANIFEST_MAX
                && let (Ok(rel), Ok(bytes)) = (p.strip_prefix(tree), eitri::fs::read(b, &p))
            {
                out.insert(
                    rel.to_string_lossy().into_owned(),
                    xxhash_rust::xxh3::xxh3_64(&bytes),
                );
            }
        }
    }
    out
}

/// The names whose files differ between manifests A and B (changed, added or gone), sorted.
pub fn differ(a: &BTreeMap<String, u64>, b: &BTreeMap<String, u64>) -> Vec<String> {
    let mut out: Vec<String> = a
        .iter()
        .filter(|(k, v)| b.get(*k) != Some(v))
        .map(|(k, _)| k.clone())
        .chain(b.keys().filter(|k| !a.contains_key(*k)).cloned())
        .collect();
    out.sort();
    out
}

impl Trees for DirTrees {
    fn make<'a>(&'a self, run: &'a RunInfo, id: &'a str) -> BoxFut<'a, villa::Result<PathBuf>> {
        Box::pin(async move {
            let snap = run
                .snapshot
                .clone()
                .ok_or("the run has no launch snapshot")
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let dir = self.root.join(id);
            let (w, tmp) = (dir.join("w"), dir.join("tmp"));
            for d in [&w, &tmp] {
                crate::make_dirs(d)
                    .await
                    .map_err(|e| format!("{}: {e}", d.display()))
                    .map_err(|e| villa::Error::invalid(e.to_string()))?;
            }
            let target = w.clone();
            let trees = self
                .checkpoints
                .as_ref()
                .ok_or_else(|| villa::Error::invalid("the store is not open yet".to_string()))?
                .at(snap.checkpoints.clone());
            let list = super::agent::private_list(Some(self.deny.clone())).await?;
            let r = crate::clock::blocking(move |b| {
                let what = crate::timeline::snapshot::Restore {
                    to: &snap.tree,
                    only: None,
                    extra: &[],
                    restorable: &|p| {
                        let at = snap.source.join(p);
                        let listed = list.refusal(b, &at);
                        las::restorable(p, &[]) && norn::deny::why_private(b, &at, listed).is_none()
                    },
                };
                crate::timeline::snapshot::restore_into(b, &trees, &snap.source, &target, &what)
            })
            .await
            .map_err(|e| villa::Error::invalid(e.to_string()))??;
            if !r.skipped.is_empty() {
                tracing::info!(target: "drgnx::debug", fork = id, skipped = ?r.skipped, "the fork's tree leaves paths out");
            }
            let at = w.clone();
            let m = crate::clock::blocking(move |b| manifest(b, &at))
                .await
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            saman::lock(&self.made).insert(w.clone(), m);
            Ok(w)
        })
    }

    fn changed<'a>(&'a self, tree: &'a Path) -> BoxFut<'a, Vec<String>> {
        Box::pin(async move {
            let Some(before) = saman::lock(&self.made).get(tree).cloned() else {
                return vec![];
            };
            let at = tree.to_path_buf();
            crate::clock::blocking(move |b| differ(&before, &manifest(b, &at)))
                .await
                .unwrap_or_default()
        })
    }

    fn scratch(&self, b: &saman::Blocking, id: &str) -> villa::Result<PathBuf> {
        let tmp = self.root.join(id).join("tmp");
        eitri::fs::create_dir_all(b, &tmp)
            .map_err(|e| villa::Error::io(format!("{}: {e}", tmp.display())))?;
        Ok(tmp)
    }

    fn remove<'a>(&'a self, tree: &'a Path) -> BoxFut<'a, ()> {
        Box::pin(async move {
            saman::lock(&self.made).remove(tree);
            // the fork's own folder (the tree's parent), never anything outside the forks' root
            if let Some(dir) = tree
                .parent()
                .filter(|d| d.starts_with(&self.root) && *d != self.root)
            {
                let dir = dir.to_path_buf();
                annall::done(
                    crate::clock::blocking(move |b| eitri::fs::remove_dir_all(b, dir)).await,
                    "crate::clock::blocking",
                );
            }
        })
    }
}

/// The project's files a fork's program may read but never gets a copy of: `.env` and `.env.*` at ROOT and in the
/// configuration's cwd, and its `envFile`; as (source in ROOT, place in TREE).
pub fn env_files(
    b: &saman::Blocking,
    root: &Path,
    tree: &Path,
    config: &Value,
) -> Vec<(PathBuf, PathBuf)> {
    let mut dirs = vec![root.to_path_buf()];
    if let Some(cwd) = config.get("cwd").and_then(Value::as_str) {
        let back = PathBuf::from(super::fork::from_tree(cwd, root, tree));
        if back.starts_with(root) && !dirs.contains(&back) {
            dirs.push(back);
        }
    }
    let mut out: Vec<(PathBuf, PathBuf)> = vec![];
    let mut add = |src: PathBuf| {
        if eitri::fs::is_file(b, &src)
            && !eitri::fs::is_symlink(b, &src)
            && !out.iter().any(|(s, _)| *s == src)
        {
            let dst = PathBuf::from(super::fork::into_tree(&src.to_string_lossy(), root, tree));
            if dst != src {
                out.push((src, dst));
            }
        }
    };
    for d in dirs {
        if let Ok(rd) = eitri::fs::read_dir(b, &d) {
            let mut names: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(env_name))
                .collect();
            names.sort();
            names.into_iter().for_each(&mut add);
        }
    }
    if let Some(f) = config.get("envFile").and_then(Value::as_str) {
        let src = PathBuf::from(super::fork::from_tree(f, root, tree));
        if src.starts_with(root) {
            add(src);
        }
    }
    out
}

/// What a fork's spec is made of.
pub struct Shape<'a> {
    pub tree: &'a Path,
    pub tmp: &'a Path,
    /// Read-only roots beside the system's: the adapter's and its runtime's installs.
    pub read: Vec<PathBuf>,
    /// (source, place in the tree) of [`env_files`].
    pub env_files: Vec<(PathBuf, PathBuf)>,
    pub path: String,
    pub cwd: PathBuf,
}

/// The system folders a fork reads, by their true names, found once: Gleipnir takes no path with a link in it, and a
/// system may put one above them (macOS's `/etc` is `/private/etc`). One that is not there is left out.
fn system_roots(b: &saman::Blocking) -> &'static [PathBuf] {
    static ROOTS: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    ROOTS.get_or_init(|| {
        ["/usr", "/etc", "/opt"]
            .iter()
            .filter_map(|p| eitri::fs::canonicalize(b, p).ok())
            .collect()
    })
}

/// A fork's Gleipnir spec: the system and S's roots read-only, the tree and the temp writable, the `.env` files bound
/// read-only over empty files in the tree, an isolated network with its own loopback and no relay.
pub fn spec(b: &saman::Blocking, s: &Shape<'_>, target: Target) -> Spec {
    let mut read: Vec<PathBuf> = system_roots(b).to_vec();
    for r in &s.read {
        if !read.iter().any(|x| r.starts_with(x)) {
            read.push(r.clone());
        }
    }
    let tmp = s.tmp.display().to_string();
    Spec {
        read,
        write: vec![s.tree.to_path_buf(), s.tmp.to_path_buf()],
        hide: vec![],
        sockets: vec![],
        binds: s
            .env_files
            .iter()
            .map(|(src, dst)| Bind {
                mode: Mode::Ro,
                source: src.clone(),
                dest: dst.clone(),
            })
            .collect(),
        home: None,
        run: None,
        env: vec![
            ("PATH".into(), s.path.clone()),
            (stig::HOME_VAR.into(), tmp.clone()),
            ("TMPDIR".into(), tmp),
            ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
        ],
        chdir: s.cwd.clone(),
        net: Net::Isolated {
            relay: vec![],
            mac_tcp_ports: vec![],
            loopback: true,
            mac_loopback_ports: vec![],
        },
        tmp: Some(s.tmp.to_path_buf()),
        layers: Layers::for_target(target),
        extra_tcp_ports: vec![],
        rlimits: None,
        private: None,
        trace: Trace::Off,
        browser: None,
    }
}

/// A fork's Seatbelt spec on macOS (spec §21): as [`spec`], with PORTS (the session's block) its only loopback ports
/// and each `.env` file pinned read-only where it is (no mount namespace: the tree has a link to it,
/// [`link_env_files`]).
pub fn mac_spec(b: &saman::Blocking, s: &Shape<'_>, ports: &[u16]) -> Spec {
    let mut out = spec(b, s, Target::Macos);
    out.binds = s
        .env_files
        .iter()
        .map(|(src, _)| Bind {
            mode: Mode::Ro,
            source: src.clone(),
            dest: src.clone(),
        })
        .collect();
    out.net = Net::Isolated {
        relay: vec![],
        mac_tcp_ports: vec![],
        loopback: true,
        mac_loopback_ports: ports.to_vec(),
    };
    out
}

/// Each `.env` file's place in the tree a link to it (macOS: read where it is, never copied). A link already there
/// stays; anything else at that place in the tree is replaced by the link.
pub fn link_env_files(b: &saman::Blocking, files: &[(PathBuf, PathBuf)]) -> villa::Result<()> {
    for (src, dst) in files {
        let shown = |e: std::io::Error| format!("{}: {e}", dst.display());
        if let Ok(m) = eitri::fs::symlink_metadata(b, dst) {
            if m.file_type().is_symlink() && eitri::fs::read_link(b, dst).is_ok_and(|t| &t == src) {
                continue;
            }
            eitri::fs::remove_file(b, dst)
                .map_err(shown)
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
        }
        if let Some(dir) = dst.parent() {
            eitri::fs::create_dir_all(b, dir)
                .map_err(shown)
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
        }
        eitri::fs::symlink(b, src, dst)
            .map_err(shown)
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
    }
    Ok(())
}

/// The seal of a fork's processes on macOS: each in Seatbelt under SPEC (its environment and folder the process's),
/// checked against CTX.
fn seatbelt(spec: Spec, ctx: gleipnir::Context) -> super::blocked::Seal {
    let (spec, ctx) = (Arc::new(spec), Arc::new(ctx));
    Arc::new(move |d: draugr::Spec| {
        let (spec, ctx) = (spec.clone(), ctx.clone());
        Box::pin(async move {
            let sb = dromi::detect()
                .await
                .map_err(|r| r.message)
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let target = sb
                .target()
                .ok_or("no sandbox here")
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let mut s = (*spec).clone();
            s.env = d
                .env
                .iter()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
                .collect();
            if let Some(cwd) = &d.cwd {
                s.chdir = cwd.clone();
            }
            let ctx = ctx.clone();
            let valid = saman::blocking::FS
                .run("skyggna-validate", move |b| {
                    gleipnir::validate(b, s, &ctx, target)
                })
                .await?
                .map_err(|r| format!("the fork's sandbox: {}", r.message))
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let mut argv = vec![d.program.display().to_string()];
            argv.extend(d.args.iter().map(|a| a.to_string_lossy().into_owned()));
            // the sandbox is prepared on a blocking thread (it writes the profile)
            let prepared = crate::clock::blocking(move |b| sb.prepare(b, valid, argv, None))
                .await?
                .map_err(|r| format!("the fork's sandbox: {}", r.message))
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            Ok(crate::sandbox::to_draugr(prepared.invocation))
        })
    })
}

/// The hub's sealer: the adapters found as `debug/start` finds them (PATH, the tools folder).
pub struct Sealed {
    /// The hub's parser set holder: the owner of the languages in use now.
    pub parsers: Arc<hrafn::chunk::Parsers>,
    pub env: runstav::paths::Env,
    pub path: Vec<PathBuf>,
    pub tools: PathBuf,
    /// Where the sessions it makes write their process groups as they start (the macOS fork row's sweep reads it).
    pub groups: Option<super::blocked::Groups>,
}

/// The install root of PROGRAM: `PREFIX` of `PREFIX/bin/x`.
fn prefix_of(b: &saman::Blocking, program: &Path) -> Option<PathBuf> {
    let real = eitri::fs::canonicalize(b, program).ok()?;
    real.parent()?.parent().map(Path::to_path_buf)
}

impl Sealer for Sealed {
    fn languages(&self) -> Arc<Languages> {
        self.parsers.current().kinds().languages().clone()
    }

    fn launcher(
        &self,
        b: &saman::Blocking,
        languages: &Languages,
        adapter: &str,
        run: &RunInfo,
        tree: &Path,
        config: &Value,
        tmp: &Path,
    ) -> villa::Result<Arc<dyn Launcher>> {
        let table = Table::of(languages);
        let a = table
            .0
            .iter()
            .find(|a| a.id == adapter)
            .ok_or_else(|| villa::Error::invalid(format!("no adapter {adapter}")))?;
        let env = adapters::Env {
            path: self.path.clone(),
            tools: self.tools.clone(),
        };
        let found = adapters::find(b, a, &env)
            .ok_or_else(|| villa::Error::invalid(format!("{} is not installed", a.name)))?;
        eitri::fs::create_dir_all(b, tmp)
            .map_err(|e| villa::Error::io(format!("{}: {e}", tmp.display())))?;
        let mut read = vec![];
        let argv: Vec<String> = match (adapter, &found) {
            ("debugpy", Found::Python(py)) => {
                let shim = tmp.join("drgnx-debug-fork-shim.py");
                eitri::fs::write(b, &shim, shim_py(languages))
                    .map_err(|e| villa::Error::io(format!("{}: {e}", shim.display())))?;
                read.extend(prefix_of(b, py));
                // the venv itself (its site-packages), besides the Python it links to
                read.extend(py.parent().and_then(Path::parent).map(Path::to_path_buf));
                vec![py.display().to_string(), shim.display().to_string()]
            }
            ("js-debug", Found::Program(server)) => {
                // its true place: the release folder is bound, not a link to it
                let server = eitri::fs::canonicalize(b, server).unwrap_or_else(|_| server.clone());
                let node = self
                    .path
                    .iter()
                    .map(|d| d.join("node"))
                    .find(|p| eitri::fs::is_file(b, p))
                    .ok_or_else(|| villa::Error::invalid("node is not on PATH"))?;
                let shim = tmp.join("drgnx-debug-fork-shim.js");
                eitri::fs::write(b, &shim, shim_js(languages))
                    .map_err(|e| villa::Error::io(format!("{}: {e}", shim.display())))?;
                read.extend(prefix_of(b, &node));
                // js-debug's whole release (src/ and its dependencies)
                read.extend(
                    server
                        .parent()
                        .and_then(Path::parent)
                        .map(Path::to_path_buf),
                );
                vec![
                    node.display().to_string(),
                    shim.display().to_string(),
                    server.display().to_string(),
                ]
            }
            _ => {
                return Err(villa::Error::invalid(format!(
                    "{adapter} does not run in a fork"
                )));
            }
        };
        let cwd = config
            .get("cwd")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .filter(|c| c.starts_with(tree))
            .unwrap_or_else(|| tree.to_path_buf());
        let path = std::env::join_paths(&self.path)
            .ok()
            .and_then(|p| p.into_string().ok())
            .unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into());
        let env_files = env_files(b, Path::new(&run.root), tree, config);
        if cfg!(target_os = "macos") {
            // Seatbelt has no namespaces: the session keeps to a port block (spec §21), the .env files are read in
            // place, each by its true name (Gleipnir takes no path through a link)
            let env_files: Vec<(PathBuf, PathBuf)> = env_files
                .into_iter()
                .map(|(src, dst)| (eitri::fs::canonicalize(b, &src).unwrap_or(src), dst))
                .collect();
            link_env_files(b, &env_files)?;
            let shape = Shape {
                tree,
                tmp,
                read,
                env_files,
                path,
                cwd,
            };
            return self.in_block(b, languages, a, &found, config, &shape);
        }
        // empty files for the binds to land on (the tree never holds their text)
        for (_, dst) in &env_files {
            if !eitri::fs::present(b, dst) {
                eitri::fs::write(b, dst, b"")
                    .map_err(|e| villa::Error::io(format!("{}: {e}", dst.display())))?;
            }
        }
        let shape = Shape {
            tree,
            tmp,
            read,
            env_files,
            path,
            cwd,
        };
        let mut ctx = crate::sandbox::context(b, &self.env);
        // the adapters drgnx installed are read inside, nothing else of its data folder
        ctx.open_inside_closed.push(self.tools.clone());
        Ok(Arc::new(SealedLauncher {
            spec: spec(b, &shape, Target::LinuxBwrap),
            ctx,
            argv,
            mux: Mutex::new(None),
        }))
    }
}

impl Sealed {
    /// macOS: ADAPTER's session for CONFIG in SHAPE inside a port block of its own (`debug::blocked`: debugpy
    /// listening for its program, js-debug attached to `--inspect-brk`), the adapter and the program each in Seatbelt
    /// with the block as their only loopback ports.
    fn in_block(
        &self,
        b: &saman::Blocking,
        languages: &Languages,
        adapter: &adapters::Adapter,
        found: &Found,
        config: &Value,
        shape: &Shape<'_>,
    ) -> villa::Result<Arc<dyn Launcher>> {
        let block = super::ports::machine().claim(b)?;
        let ports = block.ports();
        let preload = shape.tmp.join(super::blocked::PRELOAD_NAME);
        eitri::fs::write(b, &preload, super::blocked::preload(languages))
            .map_err(|e| villa::Error::io(format!("{}: {e}", preload.display())))?;
        let env = adapters::Env {
            path: self.path.clone(),
            tools: self.tools.clone(),
        };
        let plan = super::blocked::plan(adapter, found, &env, config, &ports, shape.tmp, &preload)?;
        let spec = mac_spec(b, shape, &ports);
        let base = spec.env.iter().map(|(k, v)| (k.into(), v.into())).collect();
        let mut ctx = crate::sandbox::context(b, &self.env);
        ctx.open_inside_closed.push(self.tools.clone());
        let mut launcher = super::blocked::Blocked::new(plan, base, shape.cwd.clone(), Some(block))
            .sealed(seatbelt(spec, ctx));
        if let Some(g) = &self.groups {
            launcher = launcher.recording(g.clone());
        }
        Ok(Arc::new(launcher))
    }
}

/// A fork's session in its sandbox: the first connection starts it, the rest (child sessions) share its shim.
pub struct SealedLauncher {
    spec: Spec,
    ctx: gleipnir::Context,
    argv: Vec<String>,
    mux: Mutex<Option<Mux>>,
}

impl SealedLauncher {
    fn open(
        mux: &Mux,
    ) -> (
        vor::Client,
        tokio::sync::mpsc::UnboundedReceiver<vor::Incoming>,
    ) {
        let (r, w) = mux.open();
        vor::Client::new(r, w)
    }
}

impl Launcher for SealedLauncher {
    fn connect(&self) -> BoxFut<'_, villa::Result<Connected>> {
        Box::pin(async move {
            let sb = dromi::detect()
                .await
                .map_err(|r| villa::Error::unavailable(r.message))?;
            if sb.tier() != gleipnir::Tier::Full {
                return Err(villa::Error::unavailable(
                    "a fork needs Gleipnir's full tier (a network namespace of its own); this host runs the reduced tier",
                ));
            }
            let target = sb
                .target()
                .ok_or_else(|| villa::Error::unavailable("no sandbox here"))?;
            let (spec, ctx) = (self.spec.clone(), self.ctx.clone());
            let valid = saman::blocking::FS
                .run("skyggna-validate", move |b| {
                    gleipnir::validate(b, spec, &ctx, target)
                })
                .await?
                .map_err(|r| villa::Error::invalid(format!("the fork's sandbox: {}", r.message)))?;
            // the sandbox is prepared on a blocking thread (it writes the profile)
            let argv = self.argv.clone();
            let prepared = crate::clock::blocking(move |b| sb.prepare(b, valid, argv, None))
                .await?
                .map_err(|r| villa::Error::invalid(format!("the fork's sandbox: {}", r.message)))?;
            let mut spec = crate::sandbox::to_draugr(prepared.invocation);
            spec.stdin_null = false;
            let mut child = draugr::spawn_pinned(spec).await.map_err(|e| {
                villa::Error::unavailable(format!("the fork's sandbox did not start: {e}"))
            })?;
            if let Some(fd) = prepared.status {
                let r = crate::clock::blocking(move |_b| {
                    gleipnir::inner::read_status_for(fd, &|_| String::new(), STATUS_WITHIN, false)
                })
                .await
                .map_err(|e| villa::Error::internal(e.to_string()))?;
                if let Err(r) = r {
                    let tail = child.stderr_tail();
                    super::session::Proc::signal(&mut child, super::session::Sig::Kill);
                    annall::done(child.wait().await, "fork_seal");
                    return Err(villa::Error::unavailable(format!(
                        "the fork's sandbox did not start: {} {tail}",
                        r.message
                    )));
                }
            }
            let (Some(stdin), Some(stdout)) = (child.take_stdin(), child.take_stdout()) else {
                return Err(villa::Error::unavailable("the fork's sandbox has no stdio"));
            };
            let mux = Mux::new(stdout, stdin);
            let (client, incoming) = Self::open(&mux);
            *saman::lock(&self.mux) = Some(mux);
            Ok(Connected {
                client,
                incoming,
                proc: Box::new(child),
            })
        })
    }

    fn child(&self) -> BoxFut<'_, villa::Result<Connected>> {
        Box::pin(async move {
            let mux = saman::lock(&self.mux)
                .clone()
                .ok_or_else(|| villa::Error::unavailable("the fork's sandbox is not running"))?;
            let (client, incoming) = Self::open(&mux);
            Ok(Connected {
                client,
                incoming,
                proc: Box::new(NoProc),
            })
        })
    }
}
