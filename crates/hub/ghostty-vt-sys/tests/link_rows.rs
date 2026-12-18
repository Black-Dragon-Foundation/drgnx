//! The link rows: the engine's static library, built by Zig, in a Rust test binary. `no_duplicate_compiler_rt_symbols`
//! and `no_libstdcxx_reference` read the binary with `nm` (and `readelf` / `otool`); `builds_offline` builds the crate
//! in a network namespace of its own from the pinned tarballs.
#![cfg(feature = "ghostty")]

use ghostty_vt_sys::bindings::*;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

/// A child of the test through draugr: only the names of ENV_ALLOW reach it, plus SET.
fn run(
    program: &str,
    args: Vec<std::ffi::OsString>,
    allow: &[&str],
    set: &[(&str, &std::ffi::OsStr)],
    wait: Duration,
) -> std::io::Result<draugr::Output> {
    saman::entry(|b| {
        draugr::run(
            b,
            draugr::Spec {
                program: program.into(),
                args,
                env: draugr::env::build(allow, &[], set),
                cwd: None,
                stdin_null: true,
                pass_fds: vec![],
                new_session: false,
            },
            wait,
        )
    })
    .map_err(std::io::Error::other)?
}

fn tool(name: &str, args: &[&str], file: &str) -> String {
    let mut all: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    all.push(file.into());
    let out = run(name, all, &["PATH", "LANG"], &[], Duration::from_secs(300))
        .unwrap_or_else(|e| panic!("{name}: {e} (binutils in the image?)"));
    assert!(
        out.status.success(),
        "{name} {args:?} {file}: {}",
        out.stderr_text()
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn links_and_creates_a_terminal() {
    let mut term: GhosttyTerminal = core::ptr::null_mut();
    let mut fmt: GhosttyFormatter = core::ptr::null_mut();
    let mut buf = [0u8; 256];
    let mut written = 0usize;
    // SAFETY: the documented call sequence of ghostty/vt/terminal.h and formatter.h; the handles are freed below.
    unsafe {
        assert_eq!(
            ghostty_terminal_new(core::ptr::null(), &mut term, 80, 24),
            GHOSTTY_SUCCESS
        );
        ghostty_terminal_vt_write(term, b"hi".as_ptr(), 2);
        assert_eq!(
            ghostty_formatter_terminal_new(core::ptr::null(), &mut fmt, term),
            GHOSTTY_SUCCESS
        );
        assert_eq!(
            ghostty_formatter_format_buf(fmt, buf.as_mut_ptr(), buf.len(), &mut written),
            GHOSTTY_SUCCESS
        );
        ghostty_formatter_free(fmt);
        ghostty_terminal_free(term);
    }
    assert_eq!(&buf[..written], b"hi");
}

#[test]
fn the_library_is_the_version_this_crate_was_written_for() {
    let v = ghostty_vt_sys::ghostty_vt_check().expect("ghostty_vt_check");
    assert!(
        v.starts_with(ghostty_vt_sys::PINNED_VERSION) || option_env!("GHOSTTY_VT_LIB").is_some(),
        "{v}"
    );
}

/// A symbol as the C and Rust sources name it: Mach-O puts a `_` before every name (`___addtf3` is `__addtf3`, `__ZN3hwy…`
/// is the C++ name `_ZN3hwy…`), ELF does not.
fn source_name(name: &str) -> &str {
    if cfg!(target_os = "macos") {
        name.strip_prefix('_').unwrap_or(name)
    } else {
        name
    }
}

/// The global code symbols FILE defines: each one's source name, whether the linker may keep another definition in its
/// place, and its `nm` line. ELF's `nm` says `T` or `W`, and only `W` may be replaced. Mach-O's prints every definition
/// as `T`, so there it is read from `nm -m`: a `weak` one, or a `private external` one (hidden: Zig gives compiler_rt
/// that on macOS, `(__TEXT,__text) private external ___addtf3`, not weak), which never leaves the image it is linked
/// into, while ld64 refuses a second definition at link time (and the linked binary is checked for one below).
fn code_globals(file: &str) -> Vec<(String, bool, String)> {
    if cfg!(target_os = "macos") {
        tool("nm", &["-m", "--defined-only", "-g"], file)
            .lines()
            .filter(|l| l.contains("(__TEXT,"))
            .filter_map(|l| {
                let name = source_name(l.split_whitespace().last()?).to_string();
                let yields =
                    l.split_whitespace().any(|w| w == "weak") || l.contains(" private external ");
                Some((name, yields, l.to_string()))
            })
            .collect()
    } else {
        tool("nm", &["--defined-only", "-g"], file)
            .lines()
            .filter_map(|l| {
                let mut w = l.split_whitespace().rev();
                let name = w.next()?.to_string();
                match w.next()? {
                    "T" => Some((name, false, l.to_string())),
                    "W" => Some((name, true, l.to_string())),
                    _ => None,
                }
            })
            .collect()
    }
}

#[test]
fn no_duplicate_compiler_rt_symbols() {
    // The archive's compiler_rt must not clash with Rust's compiler_builtins: every global symbol it defines under a
    // compiler_rt name yields (weak; on macOS hidden), so the linker keeps one; and the linked test binary defines no
    // name twice.
    let archive = env!("GHOSTTY_VT_ARCHIVE");
    let strong: BTreeSet<(String, String)> = code_globals(archive)
        .into_iter()
        .filter(|(name, yields, _)| {
            !yields
                && name.starts_with("__")
                && !name.starts_with("__cxa")
                && !name.starts_with("__zig")
        })
        .map(|(name, _, line)| (name, line))
        .collect();
    assert!(
        strong.is_empty(),
        "the archive defines {} strong compiler_rt-style symbols: {:?}; their nm lines begin: {:?}",
        strong.len(),
        strong.iter().map(|(n, _)| n).collect::<Vec<_>>(),
        strong.iter().take(5).map(|(_, l)| l).collect::<Vec<_>>()
    );
    let exe = std::env::current_exe().unwrap();
    let mut seen = BTreeSet::new();
    let dup: Vec<String> = tool("nm", &["--defined-only", "-g"], exe.to_str().unwrap())
        .lines()
        .filter_map(|l| {
            l.split_whitespace()
                .last()
                .map(|n| source_name(n).to_string())
        })
        .filter(|n| n.starts_with("__") && !seen.insert(n.clone()))
        .collect();
    assert!(
        dup.is_empty(),
        "symbols defined twice in the test binary: {dup:?}"
    );
}

#[test]
fn no_libstdcxx_reference() {
    let exe = std::env::current_exe().unwrap();
    let exe = exe.to_str().unwrap();
    // libc++'s names are _ZNSt3__1…; libstdc++'s are _ZNSt…, _ZNKSt…, _ZSt… without the __1 inline namespace
    let undefined = tool("nm", &["--undefined-only"], exe);
    let bad: Vec<&str> = undefined
        .lines()
        .filter_map(|l| l.split_whitespace().last())
        .filter(|n| {
            (n.starts_with("_ZNSt") || n.starts_with("_ZNKSt") || n.starts_with("_ZSt"))
                && !n.contains("St3__1")
        })
        .collect();
    assert!(bad.is_empty(), "undefined libstdc++ symbols: {bad:?}");
    let needed = if cfg!(target_os = "macos") {
        tool("otool", &["-L"], exe)
    } else {
        tool("readelf", &["-d"], exe)
    };
    assert!(
        !needed.contains("libstdc++") && !needed.contains("libc++"),
        "the test binary needs a C++ runtime library:\n{needed}"
    );
}

/// How long the offline build may take: the test ends itself with its reason before nextest's end for this test
/// (`.config/nextest.toml`, 15 minutes) ends it with none.
#[cfg(target_os = "linux")]
const BUILD_BOUND: Duration = Duration::from_secs(840);

/// Linux only: macOS has no network namespace to build in (`unshare` is util-linux). The build reads the same pinned
/// tarballs there, so this row on Linux covers both.
#[cfg(target_os = "linux")]
#[test]
fn builds_offline() {
    saman::entry(|b| {
    // A network namespace needs `unshare(2)`, which Docker's default seccomp profile refuses (EPERM): there the row says
    // so and stops; the escape-host job (runtime.yml: a runner, not a container) sets DRGNX_REQUIRE_NETNS=1, and a
    // namespace it cannot make is a failure, so the row runs where it can and never passes by default.
    let can = run(
        "unshare",
        ["--net", "--map-root-user", "true"]
            .map(Into::into)
            .to_vec(),
        &["PATH"],
        &[],
        Duration::from_secs(60),
    )
    .is_ok_and(|o| o.status.success());
    if !can {
        assert!(
            stig::var_os("DRGNX_REQUIRE_NETNS").is_none(),
            "DRGNX_REQUIRE_NETNS is set and this machine cannot make a network namespace"
        );
        tracing::warn!(
            "builds_offline: no network namespace here (unshare refused); the escape-host job runs this row"
        );
        return;
    }
    // The same crate, built in a network namespace of its own (no interface at all) from the pinned tarballs.
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let tarballs = stig::var_os("GHOSTTY_VT_TARBALLS")
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("tarballs"));
    let target = std::env::temp_dir().join(format!("ghostty-offline-{}", std::process::id()));
    let cargo = stig::var("CARGO").unwrap_or_else(|| "cargo".into());
    let mut args: Vec<std::ffi::OsString> =
        ["--net", "--map-root-user", "--"].map(Into::into).to_vec();
    args.push(cargo.into());
    args.extend(
        [
            "build",
            "--locked",
            "--offline",
            "-p",
            "ghostty-vt-sys",
            "--lib",
            "--manifest-path",
        ]
        .map(Into::into),
    );
    args.push(dir.join("Cargo.toml").into());
    // a compiler cache (sccache) is a client of a server it cannot reach from an empty namespace: its variables are
    // not among the names the child may have
    let st = run(
        "unshare",
        args,
        &[
            "PATH",
            stig::HOME_VAR,
            "TMPDIR",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
        ],
        &[
            ("CARGO_TARGET_DIR", target.as_os_str()),
            ("GHOSTTY_VT_TARBALLS", tarballs.as_os_str()),
        ],
        BUILD_BOUND,
    )
    .unwrap_or_else(|e| {
        panic!(
            "the offline build did not end in {} s (it builds the engine with Zig from source in an empty cache, 270 s to 680 s \
             on a loaded runner), or `unshare` (util-linux) is missing: {e}",
            BUILD_BOUND.as_secs()
        )
    })
    .status;
    if let Err(e) = eitri::fs::remove_dir_all(b, &target) {
        tracing::warn!("removing {}: {e}", target.display());
    }
    assert!(st.success(), "the offline build failed: {st}");
}).unwrap();
}

#[test]
fn notice_matches_pin() {
    saman::entry(|b| {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let pin = eitri::read_string(b, &dir.join("pin.toml"), 1 << 20).unwrap();
        let notice = eitri::read_string(b, &dir.join("NOTICE"), 1 << 20).unwrap();
        let files: Vec<&str> = pin
            .lines()
            .filter_map(|l| l.trim().strip_prefix("file = \""))
            .filter_map(|l| l.strip_suffix('"'))
            .collect();
        assert_eq!(
            files.len(),
            2,
            "pin.toml names a source and a deps tarball: {files:?}"
        );
        for f in files {
            assert!(notice.contains(f), "NOTICE does not name {f}");
        }
        for name in [
            "libghostty-vt",
            "simdutf",
            "Highway",
            "Wuffs",
            "uucode",
            "aro",
            "translate_c",
            "shell integration",
        ] {
            assert!(notice.contains(name), "NOTICE does not mention {name}");
        }
    })
    .unwrap();
}
