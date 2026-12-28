//! The install gate (`test/jobs/install-gate.sh`, the `install-gate` stage; the runner audit of 2026-12-18, gate
//! additions 2 and 3): the built runner bundle copied with the hub's own copy code ([`Registry::upgrade_bundle`], so
//! `copy_bundle`) into a runner folder that holds the state files the last installed release wrote
//! (`test/runner-state/root/`), the copied `sleipnir serve` started on it over pipes and asked for its `hello-ok` and its
//! probe ([`Registry::probe_serve`]), and each helper of the copy started once. Then the last release's `serve` (the
//! runner's installed bundle, which the stage asks for as the runner feature `installed-bundle`) asked the same way on
//! the folder the new one used: the other direction. Without that bundle the row fails; it never skips.
//!
//! It runs only beside a built bundle (`#[ignore = "install-gate"]`):
//!
//! ```text
//! DRGNX_TEST_BUNDLES=target/bundle DRGNX_TEST_RUNNER_STATE=test/runner-state/root DRGNX_TEST_INSTALLED_BUNDLE=DIR \
//!   cargo nextest run -p leidangr --run-ignored only -E 'test(/install_gate::/)'
//! ```
//!
//! What a job container cannot hold (systemd's user manager, podman) is no part of it: `serve`'s contract may name
//! those as missing. The gate fails on what an install broke before: a file of the bundle that the copy left out, a
//! binary that does not start (a link of the wrong libc), and a state file that the new `serve` (or the old one, after
//! the new) cannot read.

use super::super::local::{Admission, LocalRunner};
use super::super::queue::QueueCfg;
use super::super::transport::Channel;
use super::*;
use mimir::BoxFuture;
use std::path::Path;

/// The variables a started process gets: what `sh`, `serve` and its tools need, nothing else of the test's.
const ENV: &[&str] = &[
    "PATH",
    stig::HOME_VAR,
    stig::SYSTEM_RUNTIME_VAR,
    "TMPDIR",
    "LANG",
];

/// How long one helper may take to start and end.
const HELPER_LIMIT: Duration = Duration::from_secs(60);

/// A transport to a runner on this machine: a `sh -c SCRIPT` is a local `sh`, and any other command (`serve`) is the
/// local program with its arguments; their stdin and stdout are the control channel. The processes are kept until the
/// transport goes.
#[derive(Default)]
struct LocalShell {
    children: Mutex<Vec<draugr::Child>>,
}

impl Transport for LocalShell {
    fn open<'a>(&'a self, r: &'a RunnerCfg) -> BoxFuture<'a, Result<Channels, LinkError>> {
        Box::pin(async move {
            let Some((program, args)) = r.remote.control.split_first() else {
                return Err(LinkError::Refused("no command".into()));
            };
            let spec = draugr::Spec {
                program: program.into(),
                args: args.iter().map(Into::into).collect(),
                env: draugr::env::build(ENV, &[], &[]),
                cwd: None,
                stdin_null: false,
                pass_fds: Vec::new(),
                new_session: false,
            };
            let mut child = draugr::spawn(spec)
                .await
                .map_err(|e| LinkError::Refused(format!("{program}: {e}")))?;
            let (Some(stdin), Some(stdout)) = (child.take_stdin(), child.take_stdout()) else {
                return Err(LinkError::Refused(format!("{program} has no pipes")));
            };
            saman::lock(&self.children).push(child);
            let idle = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
            Ok(Channels {
                control: Channel::new(Box::new(stdin), Box::new(stdout)),
                bulk_in: idle(),
                bulk_out: idle(),
            })
        })
    }
    fn round_trip<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Duration, LinkError>> {
        Box::pin(async { Ok(Duration::ZERO) })
    }
    fn replace_master<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), LinkError>> {
        Box::pin(async { Ok(()) })
    }
    fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

fn need(var: &str) -> PathBuf {
    PathBuf::from(
        stig::var(var).unwrap_or_else(|| {
            panic!("{var} is not set: this row runs only beside a built bundle")
        }),
    )
}

/// The files under FROM copied to TO, `@ROOT@` in each one replaced by ROOT.
fn put_state(b: &saman::Blocking, from: &Path, to: &Path, root: &str) {
    eitri::fs::create_dir_all(b, to).unwrap();
    for e in eitri::fs::read_dir(b, from).unwrap().flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            put_state(b, &src, &dst, root);
        } else {
            let text = eitri::fs::read(b, &src).unwrap();
            let text = String::from_utf8(text).unwrap().replace("@ROOT@", root);
            eitri::replace_file(b, &dst, text.as_bytes()).unwrap();
        }
    }
}

/// A registry over [`LocalShell`] whose hub bundles are BUNDLES (`<arch>/` folders), its queue a test's.
async fn registry(
    b2: &saman::Blocking,
    dir: &Path,
    bundles: PathBuf,
) -> (Arc<Registry>, saman::tree::Tree) {
    let at = dir.to_path_buf();
    let local = saman::blocking::FS
        .run("leidangr-install-gate", move |b| {
            eitri::fs::create_dir_all(b, &at).unwrap();
            LocalRunner::new(b, Admission::Fixed(1), &at)
        })
        .await
        .unwrap();
    let (q, links) = Queue::for_test(
        b2,
        QueueCfg {
            hub_id: "h".into(),
            exec_root: dir.join("exec"),
            local,
            store: dir.join("jobs.db"),
            store_must_exist: false,
            disks: urdr::disk::Disks::default(),
        },
    );
    drop(links);
    q.restore_owned(crate::runners::queue::Kept::default(), Default::default())
        .await
        .unwrap();
    // the runner is the queue's, as a recorded runner is at the hub's start
    q.proven("gate", 0);
    let reg = Arc::new(Registry::new(Cfg {
        transport: Arc::new(LocalShell::default()),
        store: Arc::new(MemStore::default()),
        queue: q.clone(),
        hub_id: "h".into(),
        hub_boot_id: String::new(),
        runtime_dir: dir.to_path_buf(),
        bundles,
        bundle_foreign: None,
        images: Arc::new(Vec::<String>::new),
        toolchains: Arc::new(Vec::<String>::new),
    }));
    let owners = saman::tree::Tree::strict("install-gate", saman::tree::Mode::InOrder);
    reg.start(&owners);
    (reg, owners)
}

/// The runner `gate` at ROOT, its recorded bundle BUNDLE.
fn record(root: &Path, bundle: &str) -> Record {
    serde_json::from_value(serde_json::json!({
        "name": "gate", "host": "localhost", "trust": "mine", "role": "dedicated", "accept": "all",
        "root": root.display().to_string(), "prefix": "drgnx-gate-", "bundle": bundle,
        "arch": std::env::consts::ARCH, "os": "linux", "cores": 1, "mem_mib": 1024,
        "disk_free_gb": 1, "podman": "", "linger": true, "landlock_abi": 0
    }))
    .unwrap()
}

/// REC's bundle from BUNDLES copied by the hub's copy code to ROOT, every file whole; then `serve` asked once: what it
/// says it cannot read of the runner's state files.
async fn install_and_hello(
    b: &saman::Blocking,
    dir: &Path,
    bundles: PathBuf,
    root: &Path,
    from: &str,
) -> (String, Vec<String>) {
    let (reg, _owners) = registry(b, &dir.join(from), bundles.clone()).await;
    let rec = record(root, from);
    reg.cfg.store.put(&rec).await.unwrap();
    let new = reg
        .upgrade_bundle(&rec)
        .await
        .unwrap_or_else(|e| panic!("the copy of the {from} bundle failed: {e:?}"))
        .unwrap_or_else(|| panic!("the {from} bundle was not copied"));
    let arch = std::env::consts::ARCH;
    for file in bundle::files(arch, false) {
        let want = eitri::fs::read(b, bundles.join(arch).join(&file)).unwrap();
        let got = eitri::fs::read(b, root.join("bin").join(&new.bundle).join(&file))
            .unwrap_or_else(|e| panic!("{from}: the copy left out {file}: {e}"));
        assert!(got == want, "{from}: {file} differs from the hub's");
    }
    let unreadable = hello(&reg, &new, from).await;
    (new.bundle, unreadable)
}

/// REC's `serve` started over pipes and asked for its `hello-ok` and probe: what it says it cannot read of the runner's
/// state files.
async fn hello(reg: &Registry, rec: &Record, from: &str) -> Vec<String> {
    let probe = reg
        .probe_serve(rec)
        .await
        .unwrap_or_else(|e| panic!("{from}: serve gave no hello-ok and probe: {e:?}"));
    probe
        .missing
        .iter()
        .filter(|m| m.what.contains("state file"))
        .map(|m| m.what.clone())
        .collect()
}

/// The runner's installed bundle (the feature `installed-bundle`, the last release's from the gate's view) put as the
/// bundle `installed` of ROOT, each of its files as it is (its own list, which may be older than this tree's); then its
/// `serve` asked once on the folder the new one used.
async fn installed_hello(b: &saman::Blocking, dir: &Path, root: &Path) -> Vec<String> {
    let Some(installed) = stig::var("DRGNX_TEST_INSTALLED_BUNDLE").map(PathBuf::from) else {
        panic!(
            "DRGNX_TEST_INSTALLED_BUNDLE is not set: the stage must ask for the runner feature `installed-bundle` \
             (the last release's bundle), and this row never passes without it"
        );
    };
    let to = root.join("bin").join("installed");
    eitri::fs::create_dir_all(b, &to).unwrap();
    let files = eitri::fs::read_dir(b, &installed)
        .unwrap_or_else(|e| panic!("the installed bundle {}: {e}", installed.display()));
    for e in files.flatten() {
        eitri::fs::copy(b, e.path(), to.join(e.file_name()))
            .unwrap_or_else(|err| panic!("the installed bundle's {:?}: {err}", e.file_name()));
    }
    let (reg, _owners) = registry(b, &dir.join("installed"), installed).await;
    hello(&reg, &record(root, "installed"), "installed").await
}

/// The exit code and the output of HELPER with ARGS (ENV beside the test's own few).
fn helper(
    b: &saman::Blocking,
    helper: &Path,
    args: &[&str],
    env: &[(&str, &Path)],
) -> (Option<i32>, String) {
    let extra: Vec<(&str, &std::ffi::OsStr)> =
        env.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
    let out = draugr::run(
        b,
        draugr::Spec {
            program: helper.to_path_buf(),
            args: args.iter().map(Into::into).collect(),
            env: draugr::env::build(ENV, &[], &extra),
            cwd: None,
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        },
        HELPER_LIMIT,
    )
    .unwrap_or_else(|e| panic!("{} did not start: {e}", helper.display()));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code(), text)
}

// [D] (the runner audit of 2026-12-18: three failures reached an install that no gate saw, a musl link, an old
// `register.json` the new `serve` could not read, and a bundle copy with 3 of its 4 files): the built bundle copied with
// the hub's copy code into a folder of the last release's state, every file whole; its `serve` reads every state file;
// each helper starts (`drgnx-key` with no key socket ends 75, `drgnx-njosn` with no helper runs its command, the relay
// sidecar says its version); and the last release's `serve` reads the folder the new one used.
#[test]
#[ignore = "install-gate"]
fn the_new_bundle_installs_over_the_last_releases_state_and_back() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (bundles, state) = (need("DRGNX_TEST_BUNDLES"), need("DRGNX_TEST_RUNNER_STATE"));
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("runner");
            let shown = root.display().to_string();
            saman::blocking::FS
                .run("install-gate-state", {
                    let (state, root) = (state.clone(), root.clone());
                    move |b| put_state(b, &state, &root, &shown)
                })
                .await
                .unwrap();
            let (version, unreadable) =
                install_and_hello(b, dir.path(), bundles, &root, "new").await;
            assert!(
                unreadable.is_empty(),
                "the new serve cannot read: {unreadable:?}"
            );
            let bin = root.join("bin").join(&version);
            let none = dir.path().join("no-socket");
            let px = format!("drgnx-px-{}-linux-musl", std::env::consts::ARCH);
            let (key, said) = helper(
                b,
                &bin.join("drgnx-key"),
                &["get", "NONE"],
                &[("DRGNX_KEY_SOCK", &none)],
            );
            assert_eq!(key, Some(75), "drgnx-key: {said}");
            let none_s = none.display().to_string();
            let (njosn, said) = helper(
                b,
                &bin.join("drgnx-njosn"),
                &["record", "--sock", &none_s, "--", "true"],
                &[],
            );
            assert_eq!(njosn, Some(0), "drgnx-njosn: {said}");
            let (sidecar, said) = helper(b, &bin.join(&px), &["--version"], &[]);
            assert_eq!(sidecar, Some(0), "{px}: {said}");
            assert!(said.starts_with("drgnx-px "), "{px}: {said}");
            // the other direction: the runner's installed bundle (the last release's) on the folder the new one used
            let unreadable = installed_hello(b, dir.path(), &root).await;
            assert!(
                unreadable.is_empty(),
                "the last release's serve cannot read what the new one left: {unreadable:?}"
            );
        })
    })
    .unwrap();
}
