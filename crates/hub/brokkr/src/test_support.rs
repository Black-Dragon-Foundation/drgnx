//! Test plugins, built from `runtime/plugins/fixtures` at test time (never committed as binaries).
//!
//! `fixture(name)` returns an install folder (`plugin.json` and `plugin.wasm`) that `scan` reads. The first call in
//! a process builds every fixture with one `cargo build --target wasm32-wasip2 --release`, under a lock file, so
//! parallel tests and parallel test binaries build once. The target must be installed (`rustup target add
//! wasm32-wasip2`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use draugr::Spec;
use rustix::fs::{FlockOperation, flock};

/// How long one fixture build may run before its process group is ended.
const BUILD_DEADLINE: Duration = Duration::from_secs(30 * 60);

/// How many times this process ran the fixtures' build.
static BUILDS: AtomicUsize = AtomicUsize::new(0);
static FIXTURES: OnceLock<Result<(), String>> = OnceLock::new();
static TEMPLATE: OnceLock<Result<(), String>> = OnceLock::new();

/// The hub's crate group (`crates/hub`), which holds `plugins/`.
fn runtime_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn fixtures_dir() -> PathBuf {
    runtime_dir().join("plugins/fixtures")
}

fn out_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/plugin-fixtures")
}

/// The install folder of the fixture `name` (a file of `plugins/fixtures/manifests`, without `.json`).
pub fn fixture(b: &saman::Blocking, name: &str) -> PathBuf {
    let manifest = fixtures_dir()
        .join("manifests")
        .join(format!("{name}.json"));
    assert!(eitri::fs::is_file(b, &manifest), "no fixture {name}");
    FIXTURES
        .get_or_init(|| {
            BUILDS.fetch_add(1, Ordering::SeqCst);
            build(b, &fixtures_dir(), "fixtures", install_fixtures)
        })
        .as_ref()
        .unwrap_or_else(|e| panic!("building the fixtures: {e}"));
    out_dir().join("plugins").join(name)
}

/// The install folder of the template plugin (`plugins/template`), built the same way.
pub fn template(b: &saman::Blocking) -> PathBuf {
    TEMPLATE
        .get_or_init(|| {
            build(
                b,
                &runtime_dir().join("plugins/template"),
                "template",
                |b, out| {
                    let dir = out.join("plugins/my-plugin");
                    let release = out.join("build/wasm32-wasip2/release");
                    copy(
                        b,
                        &runtime_dir().join("plugins/template/plugin.json"),
                        &dir.join("plugin.json"),
                    )?;
                    copy(b, &release.join("my_plugin.wasm"), &dir.join("plugin.wasm"))
                },
            )
        })
        .as_ref()
        .unwrap_or_else(|e| panic!("building the template: {e}"));
    out_dir().join("template/plugins/my-plugin")
}

fn install_fixtures(b: &saman::Blocking, out: &Path) -> Result<(), String> {
    let manifests = fixtures_dir().join("manifests");
    let release = out.join("build/wasm32-wasip2/release");
    let entries =
        eitri::fs::read_dir(b, &manifests).map_err(|e| format!("{}: {e}", manifests.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let dir = out.join("plugins").join(name);
        copy(b, &path, &dir.join("plugin.json"))?;
        copy(
            b,
            &release.join(format!("{name}.wasm")),
            &dir.join("plugin.wasm"),
        )?;
    }
    Ok(())
}

/// Installs FROM at TO by a rename of a full copy, never by rewriting TO in place, and not at all when TO already holds
/// the same bytes: every test process installs the fixtures again (its first `fixture` call), while tests of other
/// processes read them (`scan` hashes the files, `load` reads them again and compares), and a copy over the file
/// truncated it under them (an empty `plugin.wasm`: "unexpected end-of-file"; or "changed on disk since it was
/// approved").
fn copy(b: &saman::Blocking, from: &Path, to: &Path) -> Result<(), String> {
    let new = eitri::fs::read(b, from).map_err(|e| format!("{}: {e}", from.display()))?;
    if eitri::fs::read(b, to).is_ok_and(|old| old == new) {
        return Ok(());
    }
    let dir = to
        .parent()
        .ok_or_else(|| format!("{}: no folder", to.display()))?;
    eitri::fs::create_dir_all(b, dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    eitri::replace_file(b, to, &new).map_err(|e| format!("{}: {e}", to.display()))
}

/// The environment of a child a test starts (the fixtures' build, a test binary run again): the toolchain's and the cache's
/// variables of SOURCE, nothing else of the test run's environment (a key in it never reaches the child), then SET.
pub fn child_env(
    source: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    set: &[(&str, &std::ffi::OsStr)],
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    draugr::env::build_from(
        source,
        &[
            "PATH",
            stig::HOME_VAR,
            "TMPDIR",
            "USER",
            "RUSTC",
            "RUSTFLAGS",
            "RUSTDOC",
        ],
        &[
            "CARGO", "RUSTUP", "SCCACHE", "MISE_", "DRGNX_", "LC_", "LANG",
        ],
        set,
    )
}

/// Builds the crate at `crate_dir` into `<out>/<label>`, then runs `install` on that folder, all under the lock.
fn build(
    b2: &saman::Blocking,
    crate_dir: &Path,
    label: &str,
    install: impl FnOnce(&saman::Blocking, &Path) -> Result<(), String>,
) -> Result<(), String> {
    let root = out_dir();
    let out = if label == "fixtures" {
        root.clone()
    } else {
        root.join(label)
    };
    eitri::fs::create_dir_all(b2, &root).map_err(|e| format!("{}: {e}", root.display()))?;
    let lock = eitri::open_lock(b2, &root.join(format!("{label}.lock")), 0o644)
        .map_err(|e| format!("{label}.lock: {e}"))?;
    flock(&lock, FlockOperation::LockExclusive).map_err(|e| format!("lock: {e}"))?;
    // DRGNX_WASM_CARGO: a cargo that has the wasm32-wasip2 standard library, when the one running the tests (a
    // distribution's packaged Rust, say) has none
    let program = std::env::var_os("DRGNX_WASM_CARGO")
        .or_else(|| std::env::var_os("CARGO"))
        .unwrap_or_else(|| "cargo".into());
    let mut args: Vec<std::ffi::OsString> = [
        "build",
        "--release",
        "--target",
        "wasm32-wasip2",
        "--manifest-path",
    ]
    .map(Into::into)
    .into();
    args.push(crate_dir.join("Cargo.toml").into());
    args.push("--target-dir".into());
    args.push(out.join("build").into());
    if eitri::fs::is_file(b2, crate_dir.join("Cargo.lock")) {
        args.push("--locked".into());
    }
    let env = child_env(std::env::vars_os(), &[]);
    let spec = Spec {
        program: program.into(),
        args,
        env,
        cwd: None,
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    // on a thread of its own: `fixture` is also called from inside a test's runtime, which `draugr::run` cannot start in
    let run = saman::join(
        b2,
        saman::spawn_thread("fixtures-build", move |b| {
            draugr::run(b, spec, BUILD_DEADLINE)
        })
        .map_err(|e| format!("starting the build: {e}"))?,
    )
    .map_err(|_| "the fixtures' build thread panicked".to_string())?
    .map_err(|e| format!("running cargo: {e}"))?;
    if !run.status.success() {
        return Err(format!(
            "cargo build of {label} failed ({}); is the wasm32-wasip2 target installed?\n{}",
            run.status,
            run.stderr_text()
        ));
    }
    install(b2, &out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse, scan};

    // Pattern D (pure): a made-up environment in, the child's out; no process.
    #[test]
    fn a_variable_outside_the_allowlist_never_reaches_a_test_child() {
        use std::ffi::{OsStr, OsString};
        let source = [
            ("OPENROUTER_API_KEY", "canary"),
            ("CARGO_HOME", "/cargo"),
            ("PATH", "/bin"),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let env = child_env(source, &[("BROKKR_CHILD", OsStr::new("1"))]);
        let names: Vec<_> = env.iter().map(|(k, _)| k.to_string_lossy()).collect();
        assert!(
            !names.iter().any(|k| k == "OPENROUTER_API_KEY"),
            "{names:?}"
        );
        assert!(names.iter().any(|k| k == "CARGO_HOME"), "{names:?}");
        assert!(names.iter().any(|k| k == "PATH"), "{names:?}");
        assert!(names.iter().any(|k| k == "BROKKR_CHILD"), "{names:?}");
    }

    // Pattern D (pure): reads files and parses them; no build, no clock.
    #[test]
    fn every_fixture_manifest_parses_and_has_its_binary() {
        saman::entry(|b| {
            let manifests = fixtures_dir().join("manifests");
            let mut seen = 0;
            for entry in eitri::fs::read_dir(b, &manifests).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_stem().unwrap().to_str().unwrap().to_string();
                let m = parse(&eitri::fs::read(b, &path).unwrap())
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                assert_eq!(m.name.as_str(), name, "a manifest is named after its file");
                assert!(
                    eitri::fs::is_file(b, fixtures_dir().join(format!("src/bin/{name}.rs"))),
                    "{name} has no source"
                );
                seen += 1;
            }
            // the plugin plan's 11 and the shaping hooks' 4 (change-edit, deny-edit, change-tool-arg, http-commit-hook)
            assert_eq!(seen, 15, "the fixtures the plans name");
        })
        .unwrap();
    }

    #[test]
    fn the_template_manifest_parses() {
        saman::entry(|b| {
            let raw =
                eitri::fs::read(b, runtime_dir().join("plugins/template/plugin.json")).unwrap();
            let m = parse(&raw).unwrap();
            assert_eq!((m.abilities.len(), m.hooks.len()), (1, 1));
        })
        .unwrap();
    }

    // Pattern B (gate): the lock file and the per-process once decide who builds; every thread waits on the same
    // result.
    #[test]
    fn fixtures_build_once() {
        saman::entry(|b| {
            let folders: Vec<PathBuf> = std::thread::scope(|s| {
                let hs: Vec<_> = (0..8)
                    .map(|i| {
                        // each scoped thread is a plain thread: it takes its own token
                        s.spawn(move || {
                            saman::entry(|b| {
                                fixture(
                                    b,
                                    if i % 2 == 0 {
                                        "echo-ability"
                                    } else {
                                        "slow-hook"
                                    },
                                )
                            })
                        })
                    })
                    .collect();
                hs.into_iter().map(|h| h.join().unwrap().unwrap()).collect()
            });
            assert_eq!(BUILDS.load(Ordering::SeqCst), 1, "built more than once");
            assert!(
                folders
                    .iter()
                    .all(|f| eitri::fs::is_file(b, f.join("plugin.wasm")))
            );
            // every fixture is a component, and `scan` reads the folder it was installed to
            let root = out_dir().join("plugins");
            let found = scan(b, &root);
            let manifests = eitri::fs::read_dir(b, fixtures_dir().join("manifests"))
                .unwrap()
                .count();
            assert_eq!(
                found.len(),
                manifests,
                "{:?}",
                found
                    .iter()
                    .filter_map(|r| r.as_ref().err())
                    .collect::<Vec<_>>()
            );
            for r in found {
                let installed = r.unwrap();
                let wasm = eitri::fs::read(b, installed.dir.join("plugin.wasm")).unwrap();
                // magic, version 0x0d, layer 1: a component, not a core module
                assert_eq!(
                    wasm[..8],
                    [0, b'a', b's', b'm', 0x0d, 0, 0x01, 0],
                    "{}",
                    installed.dir.display()
                );
            }
        })
        .unwrap();
    }

    #[test]
    fn the_template_builds() {
        saman::entry(|b| {
            let folder = template(b);
            let found = scan(b, folder.parent().unwrap());
            assert_eq!(found.len(), 1);
            assert_eq!(
                found[0].as_ref().unwrap().manifest.name.as_str(),
                "my-plugin"
            );
        })
        .unwrap();
    }
}
