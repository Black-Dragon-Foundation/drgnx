//! Kanna, the browser an agent session gets (docs/guide/agent-browser.md): where to find one ([`resolve`]) and
//! `ratatoskr browser install | list` ([`install`]), which `bin/drgnx browser` runs with the same arguments; in the
//! hub, what no grant opens to a browser session ([`nevers`]).  Each session's web proxy (`browser::web`) and
//! `browser check` stay in the hub, which reaches this crate as `ratatoskr::browser`.
//!
//! Nothing of the commands runs by itself: the download happens only when the user runs `browser install`, and no command reads
//! from the terminal.  Exit 0 when it did what was asked, 1 when it could not (the text is on stderr), 2 for
//! arguments that do not parse.
//!
//! `ratatoskr browser-host` ([`host`], Linux only) is the other end: the process inside a session's sandbox that runs
//! Chromium over its pipe for the hub ([`host_main`]). [`broker`] is the hub's side: the agent's websocket on the
//! session's `cdp.sock`, brokered to that host.
//!
//! [`recipe`] is the installer of every other pinned program (the debugger's adapters; the language packs), on the same
//! download.

pub mod broker;
#[cfg(target_os = "linux")]
pub mod host;
pub mod install;
pub mod nevers;
pub mod recipe;
pub mod resolve;

// the hub's modules these files were written against, from the crates they moved to
use eykt::clock;
use hattr as settings;
use stofn::proc;

/// The two names a session's CDP endpoint is given under. The hub sets both; an editor's value for either is dropped.
pub const ENDPOINT_ENV: [&str; 2] = ["PLAYWRIGHT_MCP_CDP_ENDPOINT", "DRGNX_BROWSER_CDP"];

/// A session's CDP secret: 32 random bytes. It travels in the agent's environment only: its `Debug` never shows it,
/// and nothing logs the endpoint's path.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub [u8; 32]);

impl Secret {
    /// 32 fresh bytes from the kernel.
    pub fn new(b2: &saman::Blocking) -> std::io::Result<Secret> {
        use std::io::Read;
        let mut b = [0u8; 32];
        eitri::fs::open(b2, "/dev/urandom")?.read_exact(&mut b)?;
        Ok(Secret(b))
    }

    /// The bytes as 64 lower-case hex digits, as the URL carries them.
    pub fn hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The endpoint the agent connects to through its CDP relay PORT: `ws://127.0.0.1:PORT/devtools/browser/HEX`.
    pub fn endpoint(&self, port: u16) -> String {
        format!("ws://127.0.0.1:{port}{}{}", broker::PATH_PREFIX, self.hex())
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// A session's memory cap (`agents-session-memory`: digits and an optional K, M, G or T, powers of 1024) in bytes.
pub fn memory_bytes(text: &str) -> Option<u64> {
    let (digits, unit) = match text.char_indices().last()? {
        (i, c) if c.is_ascii_alphabetic() => (&text[..i], c),
        _ => (text, 'B'),
    };
    let n: u64 = digits.parse().ok().filter(|n| *n > 0)?;
    let shift = match unit {
        'B' => 0,
        'K' => 10,
        'M' => 20,
        'G' => 30,
        'T' => 40,
        _ => return None,
    };
    n.checked_mul(1 << shift)
}

/// HIGH percent of CAP, in bytes: the mark above which the browser stops.
pub fn high_mark(cap: u64, high: u32) -> u64 {
    u64::try_from(u128::from(cap) * u128::from(high) / 100).unwrap_or(u64::MAX)
}

/// The `high` count of a cgroup's `memory.events` text: how many times its use went above `memory.high`.
pub fn high_events(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("high "))
        .and_then(|n| n.trim().parse().ok())
}

/// The most memory that UNIT's cgroup held so far, in bytes, as systemd says it; none once the unit is gone.
pub async fn scope_peak(unit: &str) -> Option<u64> {
    let out = crate::clock::timeout(
        std::time::Duration::from_secs(2),
        crate::proc::Command::new("systemctl")
            .args(["--user", "show", "-P", "MemoryPeak", unit])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output_async(),
    )
    .await;
    match out {
        Ok(Ok(o)) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().parse().ok(),
        _ => None,
    }
}

/// A browser session's memory watch (Linux, with a user systemd): its scope's cgroup is read once (`systemctl --user
/// show -P ControlGroup UNIT`, within 2 s) and given `MemoryHigh` at HIGH percent of CAP (`systemctl --user
/// set-property`); the kernel then counts each crossing in the cgroup's `memory.events` and announces it as a change of
/// that file, so nothing looks at the use. Each crossing calls STOP (`BrokerHandle::stop("memory")`, which does nothing
/// while the browser is not running). It ends when the cgroup goes, or when STOP says the session is gone (false).
pub async fn memory_watch(unit: String, cap: u64, high: u32, stop: impl Fn() -> bool) {
    let cg = crate::clock::timeout(
        std::time::Duration::from_secs(2),
        crate::proc::Command::new("systemctl")
            .args(["--user", "show", "-P", "ControlGroup", &unit])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output_async(),
    )
    .await;
    let cg = match cg {
        Ok(Ok(o)) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_owned(),
        _ => {
            tracing::info!(unit = %unit, "no memory watch: the scope's cgroup is not known");
            return;
        }
    };
    if !cg.starts_with('/') {
        tracing::info!(unit = %unit, "no memory watch: the scope has no cgroup");
        return;
    }
    let mark = crate::clock::timeout(
        std::time::Duration::from_secs(2),
        crate::proc::Command::new("systemctl")
            .args([
                "--user",
                "set-property",
                &unit,
                &format!("MemoryHigh={}", high_mark(cap, high)),
            ])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output_async(),
    )
    .await;
    if !matches!(mark, Ok(Ok(ref o)) if o.status.success()) {
        tracing::info!(unit = %unit, "no memory watch: the scope's memory mark was not set");
        return;
    }
    let file = std::path::Path::new("/sys/fs/cgroup")
        .join(cg.trim_start_matches('/'))
        .join("memory.events");
    watch_memory_events(&file, |_| stop()).await;
}

/// The watch's loop on FILE (a cgroup's `memory.events`): STOP each time its `high` count rises, with the count that
/// was read, when the file is changed (the kernel announces it; its folder is watched, so a file made again by a rename
/// is seen too). It ends when FILE cannot be read (the cgroup went) or STOP says false.
pub async fn watch_memory_events(file: &std::path::Path, stop: impl Fn(u64) -> bool) {
    use eitri::watch::{Kinds, Spec, watch_with};
    let (Some(dir), Some(name)) = (
        file.parent(),
        file.file_name().map(std::ffi::OsStr::to_owned),
    ) else {
        return;
    };
    let (tx, mut changed) = tokio::sync::mpsc::unbounded_channel();
    // a subscriber of the process's one OS watch; it ends with this function
    let _os = match watch_with(
        Spec {
            path: dir.to_path_buf(),
            kinds: Kinds::CHANGES,
            recursive: false,
        },
        move |ev| {
            if tx.send(ev.path).is_err() {
                tracing::debug!("a memory watch ended");
            }
        },
    ) {
        Ok(w) => w,
        Err(e) => {
            tracing::info!(dir = %dir.display(), "no memory watch: {e}");
            return;
        }
    };
    let read = || async {
        tokio::fs::read_to_string(file)
            .await
            .ok()
            .and_then(|t| high_events(&t))
    };
    let Some(mut seen) = read().await else { return };
    while let Some(path) = changed.recv().await {
        if path.file_name() != Some(name.as_os_str()) {
            continue;
        }
        let Some(now) = read().await else { return };
        if now > seen {
            seen = now;
            if !stop(now) {
                return;
            }
        }
    }
}

use std::ffi::OsString;

/// `ratatoskr browser-host …` ([`host::main`]); its exit code. Not Linux: 1, as there is no browser host there.
pub fn host_main(b: &saman::Blocking, args: Vec<OsString>) -> i32 {
    #[cfg(target_os = "linux")]
    {
        host::main(b, args)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _only_when_used_elsewhere = (b, &args);
        annall::err_line("drgnx browser-host: the browser host is Linux only");
        1
    }
}

use runstav::paths::{Env, config_dir, data_dir};
use serde_json::json;

use crate::settings::{Kv, Settings};

#[derive(Debug, PartialEq, Eq)]
pub struct BrowserCommand {
    pub sub: Sub,
    pub json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Sub {
    /// `install [--version V]`.
    Install { version: Option<String> },
    /// `list`: the browser sessions would get, the downloads, and the pinned versions.
    List,
}

/// The arguments after `browser`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<BrowserCommand> {
    use lexopt::Arg::{Long, Value};
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let name = match p.next().map_err(e)? {
        Some(Value(v)) => v.string().map_err(e)?,
        Some(other) => return Err(villa::Error::invalid(other.unexpected().to_string())),
        None => {
            return Err(villa::Error::invalid(
                "browser needs a subcommand: install or list",
            ));
        }
    };
    let (mut json, mut version) = (false, None);
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("json") => json = true,
            Long("version") if name == "install" => {
                version = Some(p.value().map_err(e)?.string().map_err(e)?);
            }
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let sub = match name.as_str() {
        "install" => Sub::Install { version },
        "list" => Sub::List,
        other => {
            return Err(villa::Error::invalid(format!(
                "unknown browser subcommand {other:?}"
            )));
        }
    };
    Ok(BrowserCommand { sub, json })
}

/// Run the command; the exit code. `hub` asks the running hub which browser sessions get (`browser/found`): `list` says
/// that answer, and looks in this shell's `PATH` only when no hub runs, and says so.
pub fn run(
    b: &saman::Blocking,
    env: &Env,
    cmd: BrowserCommand,
    hub: impl FnOnce() -> resolve::Hub,
) -> i32 {
    let data = data_dir(env);
    match cmd.sub {
        Sub::Install { version } => {
            let log = |line: &str| {
                if !cmd.json {
                    annall::err_line(line);
                }
            };
            // the command's own pool, driven on this thread (the log callback stays here: it is not `Sync`)
            let runtime = match saman::Executor::new(1) {
                Ok(r) => r,
                Err(e) => {
                    annall::err_line(&format!("drgnx browser install: no async runtime: {e}"));
                    return 1;
                }
            };
            match runtime.drive(install::install(&data, version.as_deref(), &log)) {
                Ok(done) if cmd.json => {
                    annall::out_line(&(json!({"ok": true, "installed": done})).to_string());
                    0
                }
                Ok(done) => {
                    let how = if done.already {
                        "already installed"
                    } else {
                        "installed"
                    };
                    annall::out_line(&format!(
                        "{how}: chrome-headless-shell {} (released {}) at {}",
                        done.version,
                        done.released,
                        done.binary.display()
                    ));
                    0
                }
                Err(e) => {
                    if cmd.json {
                        annall::out_line(
                            &(json!({"ok": false, "error": e.to_string()})).to_string(),
                        );
                    } else {
                        annall::err_line(&format!("drgnx browser install: {e}"));
                    }
                    1
                }
            }
        }
        Sub::List => {
            let asked = hub();
            let found = match &asked {
                resolve::Hub::Answered(found) => found.clone(),
                resolve::Hub::Silent(why) => Err(resolve::NotFound {
                    fix: format!("the hub gave no answer to which browser sessions get: {why}"),
                }),
                resolve::Hub::None => {
                    let values = Settings::load(b, &config_dir(env), &Kv::default()).values;
                    resolve::resolve(b, &values, env, &stofn::shell_env::ShellEnv::default())
                }
            };
            let from = asked.said();
            let downloads = resolve::installed(b, &data);
            let pins = install::pins(b);
            let platform = install::platform_key();
            if cmd.json {
                let pinned: Vec<_> = pins
                    .iter()
                    .map(|p| {
                        let ready = platform
                            .and_then(|k| p.platforms.get(k))
                            .is_some_and(|x| x.sha256.is_some());
                        json!({"version": p.version, "released": p.released, "installable": ready})
                    })
                    .collect();
                let installed: Vec<_> = downloads
                    .iter()
                    .map(|(dir, f)| json!({"version": f.version, "released": f.released, "dir": dir}))
                    .collect();
                let (browser, fix) = match &found {
                    Ok(f) => (json!(f), json!(null)),
                    Err(n) => (json!(null), json!(n.fix)),
                };
                annall::out_line(&(json!({"browser": browser, "fix": fix, "from": from, "installed": installed, "pinned": pinned})).to_string());
            } else {
                annall::out_line(&format!("answered by: {from}"));
                match &found {
                    Ok(f) => annall::out_line(&format!(
                        "sessions get: {} ({:?}, {})",
                        f.path.display(),
                        f.kind,
                        f.version.as_deref().unwrap_or("version unknown")
                    )),
                    Err(n) => annall::out_line(&format!("sessions get: no browser; {}", n.fix)),
                }
                for (dir, f) in &downloads {
                    annall::out_line(&format!(
                        "downloaded: {} (released {}) in {}",
                        f.version,
                        f.released,
                        dir.display()
                    ));
                }
                for p in &pins {
                    let ready = platform
                        .and_then(|k| p.platforms.get(k))
                        .is_some_and(|x| x.sha256.is_some());
                    annall::out_line(&format!(
                        "pinned: {} (released {}){}",
                        p.version,
                        p.released,
                        if ready {
                            ""
                        } else {
                            ", not installable on this platform yet"
                        }
                    ));
                }
            }
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }

    #[test]
    fn parsing() {
        assert_eq!(
            parse(args(&["install"])).unwrap(),
            BrowserCommand {
                sub: Sub::Install { version: None },
                json: false
            }
        );
        assert_eq!(
            parse(args(&["install", "--version", "1.2.3.4", "--json"])).unwrap(),
            BrowserCommand {
                sub: Sub::Install {
                    version: Some("1.2.3.4".into())
                },
                json: true
            }
        );
        assert_eq!(parse(args(&["list", "--json"])).unwrap().sub, Sub::List);
        assert!(parse(args(&[])).is_err());
        assert!(parse(args(&["list", "--version", "1"])).is_err());
        assert!(parse(args(&["frob"])).is_err());
        assert!(parse(args(&["install", "extra"])).is_err());
    }

    #[test]
    fn the_secret_is_never_shown_and_the_memory_mark_is_a_share_of_the_cap() {
        saman::entry(|b| {
            let s = Secret([0xab; 32]);
            assert_eq!(format!("{s:?}"), "Secret(…)");
            assert!(!format!("{:?}", Some(&s)).contains("ab"));
            assert_eq!(
                s.endpoint(9222),
                format!("ws://127.0.0.1:9222/devtools/browser/{}", "ab".repeat(32))
            );
            assert_ne!(Secret::new(b).unwrap(), Secret::new(b).unwrap());
            assert_eq!(memory_bytes("4G"), Some(4 << 30));
            assert_eq!(memory_bytes("512M"), Some(512 << 20));
            assert_eq!(memory_bytes("1000"), Some(1000));
            for bad in ["", "0", "4 G", "G", "4X", "-1G"] {
                assert_eq!(memory_bytes(bad), None, "{bad}");
            }
            assert_eq!(high_mark(4 << 30, 75), 3 << 30);
            assert_eq!(high_mark(u64::MAX, 100), u64::MAX);
            assert_eq!(
                high_events("low 0\nhigh 7\nmax 2\noom 0\noom_kill 0\n"),
                Some(7)
            );
            assert_eq!(high_events("max 2\n"), None);
        })
        .unwrap();
    }

    /// The watch stops the browser each time the cgroup's `high` count rises, and ends with its cgroup.
    #[test]
    fn the_memory_watch_stops_at_each_rise_of_the_high_count_and_ends_with_its_cgroup() {
        saman::block_on_current(async move {
            use std::sync::Arc;
            use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
            use std::time::Duration;
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("memory.events");
            // the whole file, as the kernel gives it: made again by a rename
            let count = Arc::new(AtomicU64::new(0));
            // the file is written on the blocking class, never on the test's runtime thread
            let set = {
                let (dir, count) = (dir.path().to_path_buf(), count.clone());
                move |high: u64| {
                    count.store(high, Ordering::SeqCst);
                    let dir = dir.clone();
                    async move {
                        crate::clock::blocking(move |b| {
                            let tmp = dir.join("memory.tmp");
                            eitri::fs::write(
                                b,
                                &tmp,
                                format!("low 0\nhigh {high}\nmax 0\noom 0\n"),
                            )
                            .unwrap();
                            eitri::fs::rename(b, &tmp, dir.join("memory.events")).unwrap();
                        })
                        .await
                        .unwrap();
                    }
                }
            };
            set(0).await;
            let stops = Arc::new(AtomicUsize::new(0));
            let seen = stops.clone();
            // the count of the last stop: the watch is done with what was written when it is the last one
            let handled = Arc::new(AtomicU64::new(0));
            let read = handled.clone();
            let watch = crate::clock::spawn_untracked(module_path!(), {
                let file = file.clone();
                async move {
                    watch_memory_events(&file, move |high| {
                        read.store(high, Ordering::SeqCst);
                        seen.fetch_add(1, Ordering::SeqCst);
                        true
                    })
                    .await;
                }
            });
            // each wait ends once the watch did what it waits for: the count is raised at each look until the watch,
            // which may not be up yet, has seen a rise, and then the last count that was written (10 s bounds a failure
            // only)
            let until = |n: usize| {
                let (stops, handled, count, set) =
                    (stops.clone(), handled.clone(), count.clone(), set.clone());
                async move {
                    skuld::wait_until_async("the watch stopped the browser", 10, || {
                        let (stops, handled, count, set) =
                            (stops.clone(), handled.clone(), count.clone(), set.clone());
                        async move {
                            if stops.load(Ordering::SeqCst) >= n {
                                return (handled.load(Ordering::SeqCst)
                                    == count.load(Ordering::SeqCst))
                                .then_some(());
                            }
                            set(count.load(Ordering::SeqCst) + 1).await;
                            None
                        }
                    })
                    .await
                }
            };
            until(1).await;
            // nothing written, nothing stopped
            let after_first = stops.load(Ordering::SeqCst);
            crate::clock::blocking(move |_b| {
                skuld::window(Duration::from_millis(200), "no stop while the count stays")
            })
            .await
            .unwrap();
            assert_eq!(stops.load(Ordering::SeqCst), after_first);
            until(after_first + 1).await;
            // the cgroup goes: the watch ends
            eitri::fs::remove_file_async(&file).await.unwrap();
            stund::real::timeout(Duration::from_secs(10), watch)
                .await
                .expect("the watch ended")
                .unwrap();
        })
    }
}
