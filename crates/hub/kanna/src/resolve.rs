//! Finding the browser an agent session gets, in the order of the design (§6.2): the `agents.browser-program`
//! setting, a system headless shell, a system Chromium or Chrome, then the newest download of `drgnx browser install`.
//! Pure lookups on the file system: nothing is started but the setting's own program, once, for `--version`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::settings::RuntimeValues;

/// The headless shell packages put here (Fedora's `chromium-headless`).
const SYSTEM_SHELL: &str = "/usr/lib64/chromium-browser/headless_shell";
/// The shell's name on PATH (Chrome for Testing's, and some distros').
const SHELL_ON_PATH: &str = "chrome-headless-shell";
/// Full browsers, in order.
const SYSTEM_FULL: [&str; 3] = [
    "/usr/lib64/chromium-browser/chromium-browser",
    "/usr/lib/chromium/chromium",
    "/opt/google/chrome/chrome",
];
/// How long the setting's `--version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// A headless shell has no UI and needs no `--headless`; a full Chromium or Chrome does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    HeadlessShell,
    Full,
}

/// Where a found browser came from.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// `agents.browser-program`.
    Setting,
    /// A distro package.
    System,
    /// `drgnx browser install`; RELEASED is the pin's release date (the doctor's age warning counts from it).
    Downloaded { released: String },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Found {
    pub path: PathBuf,
    pub kind: Kind,
    /// Known for the setting's program (its `--version`) and for a download; not for a system package.
    pub version: Option<String>,
    pub source: Source,
}

/// What the running hub says of the browser (`browser/found`), as the command-line side takes it: the one owner of "which
/// browser does this machine have" is the hub, which alone has the login shell's `PATH`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hub {
    /// The hub's answer.
    Answered(Result<Found, NotFound>),
    /// A hub runs and gave no usable answer (too slow, an older hub, a refusal): WHY.
    Silent(String),
    /// No hub runs: the caller looks in its own environment and says so.
    None,
}

impl Hub {
    /// The hub's `browser/found` RESULT (`found`, `fix`) read back.
    pub fn from_wire(result: &serde_json::Value) -> Hub {
        match (result.get("found"), result["fix"].as_str()) {
            (Some(f), _) if !f.is_null() => match serde_json::from_value::<Found>(f.clone()) {
                Ok(f) => Hub::Answered(Ok(f)),
                Err(e) => Hub::Silent(format!("an answer this binary cannot read: {e}")),
            },
            (_, Some(fix)) => Hub::Answered(Err(NotFound {
                fix: fix.to_owned(),
            })),
            _ => Hub::Silent("an answer with neither a browser nor a fix".into()),
        }
    }

    /// Where an answer came from, in the words the doctor and `browser list` print.
    pub fn said(&self) -> &'static str {
        match self {
            Hub::Answered(_) | Hub::Silent(_) => "the hub",
            Hub::None => "no hub: from this shell's PATH",
        }
    }
}

/// No browser anywhere; FIX says what to do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotFound {
    pub fix: String,
}

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no browser for agent sessions: {}", self.fix)
    }
}

const FIX: &str = "install a distro package (Fedora: `dnf install chromium-headless`), set \
`agents.browser-program`, or run `drgnx browser install`";

/// Where the system paths live: `/` for real, a fixture folder in tests.
struct Roots {
    prefix: PathBuf,
    path: Vec<PathBuf>,
}

/// The browser for a session: see the module comment.  The one answer to "which browser does this machine have",
/// for the session start, the hub's browser check, the doctor and `drgnx browser list`.  ENV gives drgnx's data
/// folder; SHELL gives the folder system programs are under and the PATH searched: the hub's own shell environment
/// (`PATH` as the login shell's directories, then the hub's own), or, in a command line process that has no
/// overlay, `ShellEnv::default()` (the process's PATH).
pub fn resolve(
    b: &saman::Blocking,
    values: &RuntimeValues,
    env: &runstav::paths::Env,
    shell: &stofn::shell_env::ShellEnv,
) -> Result<Found, NotFound> {
    let path = shell
        .var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    resolve_in(
        b,
        values.agents_browser_program.as_deref(),
        &Roots {
            prefix: shell.system_root(),
            path,
        },
        &runstav::paths::data_dir(env),
    )
}

fn resolve_in(
    b: &saman::Blocking,
    setting: Option<&str>,
    roots: &Roots,
    data_dir: &Path,
) -> Result<Found, NotFound> {
    if let Some(program) = setting {
        let path = PathBuf::from(program);
        // an explicit choice that cannot run is not silently replaced
        if !runnable(b, &path) {
            return Err(NotFound {
                fix: format!(
                    "`agents.browser-program` names {program}, which is not an executable file"
                ),
            });
        }
        // a program that is still running its `--version` is neither a shell nor a full browser as far as we know:
        // nothing is chosen for it
        let Ok(text) = version_output(b, &path, VERSION_TIMEOUT) else {
            return Err(NotFound {
                fix: format!(
                    "`{program} --version` did not finish within {} ms, so its kind is not known: run again when the machine is quiet",
                    VERSION_TIMEOUT.as_millis()
                ),
            });
        };
        let kind = if text
            .as_deref()
            .is_some_and(|t| t.contains("HeadlessChrome"))
        {
            Kind::HeadlessShell
        } else {
            Kind::Full
        };
        return Ok(Found {
            path,
            kind,
            version: text.as_deref().and_then(version_of),
            source: Source::Setting,
        });
    }
    let system = |path: PathBuf, kind| {
        usable(b, roots, &path).map(|path| Found {
            path,
            kind,
            version: None,
            source: Source::System,
        })
    };
    if let Some(f) = system(roots.under(SYSTEM_SHELL), Kind::HeadlessShell) {
        return Ok(f);
    }
    for dir in &roots.path {
        if let Some(f) = system(dir.join(SHELL_ON_PATH), Kind::HeadlessShell) {
            return Ok(f);
        }
    }
    for p in SYSTEM_FULL {
        if let Some(f) = system(roots.under(p), Kind::Full) {
            return Ok(f);
        }
    }
    if let Some(f) = downloaded(b, data_dir) {
        return Ok(f);
    }
    Err(NotFound { fix: FIX.into() })
}

impl Roots {
    fn under(&self, absolute: &str) -> PathBuf {
        self.prefix.join(absolute.trim_start_matches('/'))
    }
}

/// A regular file with an execute bit.
fn runnable(b: &saman::Blocking, path: &Path) -> bool {
    eitri::fs::metadata(b, path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// PATH (a candidate under ROOTS) when it runs and is not a snap: a snap's browser cannot be confined by us.
fn usable(b: &saman::Blocking, roots: &Roots, path: &Path) -> Option<PathBuf> {
    let logical = |p: &Path| -> String {
        p.strip_prefix(&roots.prefix)
            .map(|r| format!("/{}", r.display()))
            .unwrap_or_else(|_| p.display().to_string())
    };
    if !runnable(b, path) || logical(path).starts_with("/snap/") {
        return None;
    }
    if let Ok(real) = eitri::fs::canonicalize(b, path) {
        let prefix =
            eitri::fs::canonicalize(b, &roots.prefix).unwrap_or_else(|_| roots.prefix.clone());
        let real = real
            .strip_prefix(&prefix)
            .map_or(real.clone(), |r| Path::new("/").join(r));
        if real.starts_with("/snap/") {
            return None;
        }
    }
    Some(path.to_path_buf())
}

/// The first line `PROGRAM --version` prints: none when it did not run or printed nothing; `Elapsed` when it was still
/// running after LIMIT ([`VERSION_TIMEOUT`]; it is stopped then: nothing is known of what it would have printed).  Its
/// environment is empty.
fn version_output(
    b: &saman::Blocking,
    program: &Path,
    limit: Duration,
) -> Result<Option<String>, stund::Elapsed> {
    let Ok(mut child) = crate::proc::Command::new(program)
        .arg("--version")
        .env_clear()
        .spawn(
            b,
            crate::proc::Io::Null,
            crate::proc::Io::Pipe,
            crate::proc::Io::Null,
        )
    else {
        return Ok(None);
    };
    // the program's end is the event; LIMIT is the one bound, on the real clock (a virtual one would never end it)
    // timer: deadline — the program may never end; its end wakes this sooner
    match crate::proc::wait_within(&mut child, limit) {
        Ok(Some(_)) => {}
        Ok(None) => {
            annall::done(child.kill(), "resolve");
            annall::done(child.wait(), "resolve");
            return Err(stund::Elapsed);
        }
        Err(_) => {
            annall::done(child.kill(), "resolve");
            annall::done(child.wait(), "resolve");
            return Ok(None);
        }
    }
    let Ok(out) = child.wait_with_output() else {
        return Ok(None);
    };
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text.lines().next().map(|l| l.trim().to_string()))
}

/// The version number in a `--version` line ("HeadlessChrome 157.0.8103.38", "Chromium 120.0.1 fedora").
fn version_of(line: &str) -> Option<String> {
    line.split_whitespace()
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.'))
        .map(String::from)
}

/// A version as numbers, for ordering; none for a name that is not one (a `.partial` folder, anything else).
pub(crate) fn version_key(name: &str) -> Option<Vec<u64>> {
    let parts: Option<Vec<u64>> = name.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| p.len() == 4)
}

/// What `installed.json` of a finished install holds.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct InstalledFile {
    pub version: String,
    pub released: String,
    pub sha256: String,
    /// Seconds since the epoch.
    pub at: u64,
    /// The browser's path inside the version's folder.
    pub binary: String,
}

/// The folder of the downloads.
pub(crate) fn browsers_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("browsers")
}

/// The finished installs, newest first: a folder named by a version that holds `installed.json`.  A `.partial` folder
/// is never one of them.
pub(crate) fn installed(b2: &saman::Blocking, data_dir: &Path) -> Vec<(PathBuf, InstalledFile)> {
    let Ok(read) = eitri::fs::read_dir(b2, browsers_dir(data_dir)) else {
        return Vec::new();
    };
    let mut found: Vec<(Vec<u64>, PathBuf, InstalledFile)> = read
        .flatten()
        .filter_map(|e| {
            let key = version_key(e.file_name().to_str()?)?;
            let dir = e.path();
            let text = eitri::fs::read_to_string(b2, dir.join("installed.json")).ok()?;
            let file: InstalledFile = serde_json::from_str(&text).ok()?;
            Some((key, dir, file))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, d, f)| (d, f)).collect()
}

fn downloaded(b: &saman::Blocking, data_dir: &Path) -> Option<Found> {
    installed(b, data_dir).into_iter().find_map(|(dir, file)| {
        let path = dir.join(&file.binary);
        // `binary` comes from our own file, but a path that leaves the folder is not ours
        if file.binary.split('/').any(|c| c == ".." || c.is_empty()) || !runnable(b, &path) {
            return None;
        }
        Some(Found {
            path,
            kind: Kind::HeadlessShell,
            version: Some(file.version),
            source: Source::Downloaded {
                released: file.released,
            },
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(b: &saman::Blocking, path: &Path, body: &str) {
        eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
        hlaup::write(b, path, format!("#!/bin/sh\n{body}\n")).unwrap();
    }

    fn roots(root: &Path) -> Roots {
        Roots {
            prefix: root.to_path_buf(),
            path: vec![root.join("bin")],
        }
    }

    fn install(b: &saman::Blocking, data: &Path, version: &str, released: &str) {
        let dir = browsers_dir(data).join(version);
        script(b, &dir.join("shell/chrome-headless-shell"), "echo x");
        let file = InstalledFile {
            version: version.into(),
            released: released.into(),
            sha256: "0".repeat(64),
            at: 1,
            binary: "shell/chrome-headless-shell".into(),
        };
        eitri::fs::write(
            b,
            dir.join("installed.json"),
            serde_json::to_string(&file).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn the_hub_answer_is_read_back_whole_and_a_bad_one_is_silent_not_a_guess() {
        let found = serde_json::json!({"found": {"path": "/h/chrome-headless-shell", "kind": "headless-shell",
            "version": null, "source": "system"}, "fix": null});
        match Hub::from_wire(&found) {
            Hub::Answered(Ok(f)) => {
                assert_eq!(f.path, PathBuf::from("/h/chrome-headless-shell"));
                assert_eq!(f.kind, Kind::HeadlessShell);
                assert_eq!(f.source, Source::System);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            Hub::from_wire(&serde_json::json!({"found": null, "fix": "install one"})),
            Hub::Answered(Err(NotFound {
                fix: "install one".into()
            }))
        );
        assert!(matches!(
            Hub::from_wire(&serde_json::json!({"found": {"path": 3}, "fix": null})),
            Hub::Silent(_)
        ));
        assert!(matches!(
            Hub::from_wire(&serde_json::json!({"found": null, "fix": null})),
            Hub::Silent(_)
        ));
        assert_eq!(Hub::None.said(), "no hub: from this shell's PATH");
        assert_eq!(Hub::Silent("x".into()).said(), "the hub");
    }

    #[test]
    fn order_table() {
        saman::entry(|b| {
            let tmp = tempfile::tempdir().unwrap();
            let (root, data) = (tmp.path().join("root"), tmp.path().join("data"));
            eitri::fs::create_dir_all(b, &root).unwrap();
            let r = roots(&root);
            // nothing anywhere
            let nf = resolve_in(b, None, &r, &data).unwrap_err();
            assert!(nf.fix.contains("drgnx browser install"), "{}", nf.fix);
            assert!(nf.fix.contains("dnf install chromium-headless"));
            // 4: a download (the newest, by number: 157.0.9 < 157.0.10 as text would say otherwise)
            install(b, &data, "157.0.9.1", "2026-10-01");
            install(b, &data, "157.0.10.1", "2026-11-03");
            eitri::fs::create_dir_all(b, browsers_dir(&data).join("999.0.0.1.partial")).unwrap();
            let f = resolve_in(b, None, &r, &data).unwrap();
            assert_eq!(f.version.as_deref(), Some("157.0.10.1"));
            assert_eq!(f.kind, Kind::HeadlessShell);
            assert_eq!(
                f.source,
                Source::Downloaded {
                    released: "2026-11-03".into()
                }
            );
            // 3: a system Chromium wins over the download
            script(b, &root.join("usr/lib/chromium/chromium"), "echo c");
            let f = resolve_in(b, None, &r, &data).unwrap();
            assert_eq!((f.kind, f.source.clone()), (Kind::Full, Source::System));
            assert!(f.path.ends_with("usr/lib/chromium/chromium"));
            script(b, &root.join("opt/google/chrome/chrome"), "echo c");
            assert!(
                resolve_in(b, None, &r, &data)
                    .unwrap()
                    .path
                    .ends_with("usr/lib/chromium/chromium")
            );
            // 2: a headless shell on PATH, then the packaged one, win over a Chromium
            script(b, &root.join("bin/chrome-headless-shell"), "echo s");
            let f = resolve_in(b, None, &r, &data).unwrap();
            assert_eq!(f.kind, Kind::HeadlessShell);
            assert!(f.path.ends_with("bin/chrome-headless-shell"));
            script(
                b,
                &root.join("usr/lib64/chromium-browser/headless_shell"),
                "echo s",
            );
            assert!(
                resolve_in(b, None, &r, &data)
                    .unwrap()
                    .path
                    .ends_with("headless_shell")
            );
            // 1: the setting wins over all of them, and its kind and version come from `--version`
            let mine = root.join("mine/browser");
            script(b, &mine, "echo 'HeadlessChrome 12.0.1.2'");
            let f = resolve_in(b, mine.to_str(), &r, &data).unwrap();
            assert_eq!(f.source, Source::Setting);
            assert_eq!(f.kind, Kind::HeadlessShell);
            assert_eq!(f.version.as_deref(), Some("12.0.1.2"));
            let full = root.join("mine/full");
            script(b, &full, "echo 'Chromium 120.0.6099.1 fedora'");
            let f = resolve_in(b, full.to_str(), &r, &data).unwrap();
            assert_eq!(
                (f.kind, f.version.as_deref()),
                (Kind::Full, Some("120.0.6099.1"))
            );
            // a setting that cannot run is an error, not a silent fallback
            let nf = resolve_in(b, Some("/no/such/browser"), &r, &data).unwrap_err();
            assert!(nf.fix.contains("agents.browser-program"), "{}", nf.fix);
        })
        .unwrap();
    }

    #[test]
    fn a_snap_is_skipped() {
        saman::entry(|b| {
            let tmp = tempfile::tempdir().unwrap();
            let (root, data) = (tmp.path().join("root"), tmp.path().join("data"));
            // a PATH entry that is a link into /snap, and a package path that is itself under /snap
            script(
                b,
                &root.join("snap/chromium/current/chrome-headless-shell"),
                "echo s",
            );
            eitri::fs::create_dir_all(b, root.join("bin")).unwrap();
            eitri::fs::symlink(
                b,
                root.join("snap/chromium/current/chrome-headless-shell"),
                root.join("bin/chrome-headless-shell"),
            )
            .unwrap();
            let r = Roots {
                prefix: root.clone(),
                path: vec![root.join("bin"), root.join("snap/chromium/current")],
            };
            assert!(resolve_in(b, None, &r, &data).is_err());
            // a plain one after it is found
            script(b, &root.join("usr/bin2/chrome-headless-shell"), "echo s");
            let r = Roots {
                path: vec![root.join("bin"), root.join("usr/bin2")],
                ..r
            };
            assert!(
                resolve_in(b, None, &r, &data)
                    .unwrap()
                    .path
                    .ends_with("usr/bin2/chrome-headless-shell")
            );
        })
        .unwrap();
    }

    #[test]
    fn a_download_without_its_file_or_with_a_bad_path_is_skipped() {
        saman::entry(|b| {
            let tmp = tempfile::tempdir().unwrap();
            let (root, data) = (tmp.path().join("root"), tmp.path().join("data"));
            eitri::fs::create_dir_all(b, &root).unwrap();
            let dir = browsers_dir(&data).join("1.0.0.1");
            eitri::fs::create_dir_all(b, &dir).unwrap();
            let file = InstalledFile {
                version: "1.0.0.1".into(),
                released: "x".into(),
                sha256: String::new(),
                at: 0,
                binary: "../../escape".into(),
            };
            eitri::fs::write(
                b,
                dir.join("installed.json"),
                serde_json::to_string(&file).unwrap(),
            )
            .unwrap();
            assert!(resolve_in(b, None, &roots(&root), &data).is_err());
        })
        .unwrap();
    }

    /// A `--version` that is still running at the limit is late, not "no version": the program's kind stays undecided.
    #[test]
    fn a_version_that_does_not_come_is_late_not_absent() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let slow = dir.path().join("slow");
            script(b, &slow, "exec /bin/sleep 30");
            let says = dir.path().join("says");
            script(b, &says, "echo 'HeadlessChrome 157.0.8103.38'");
            let silent = dir.path().join("silent");
            script(b, &silent, "exit 0");
            assert_eq!(
                version_output(b, &slow, Duration::from_millis(200)),
                Err(stund::Elapsed)
            );
            assert_eq!(
                version_output(b, &says, Duration::from_secs(10)),
                Ok(Some("HeadlessChrome 157.0.8103.38".into()))
            );
            assert_eq!(
                version_output(b, &silent, Duration::from_secs(10)),
                Ok(None)
            );
            assert_eq!(
                version_output(b, &dir.path().join("none"), Duration::from_secs(1)),
                Ok(None)
            );
        })
        .unwrap();
    }

    #[test]
    fn version_lines() {
        assert_eq!(
            version_of("Google Chrome 157.0.8103.38 ").as_deref(),
            Some("157.0.8103.38")
        );
        assert_eq!(version_of("no number"), None);
        assert_eq!(version_key("157.0.8103.38"), Some(vec![157, 0, 8103, 38]));
        assert_eq!(version_key("157.0.8103.38.partial"), None);
        assert_eq!(version_key("latest"), None);
    }

    /// The one lookup (`resolve`, which the session start, the hub's browser check, the doctor and `browser list` all
    /// call) searches the PATH of the shell environment it is given: a login shell's directory that the process's own
    /// PATH lacks finds the browser, and the same lookup with the other environment does not.
    #[test]
    fn the_lookup_searches_the_path_of_the_shell_environment_it_is_given() {
        saman::entry(|b| {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let values = crate::settings::Settings::load(
                b,
                &root.join("config"),
                &crate::settings::Kv::default(),
            )
            .values;
            script(b, &root.join("login/chrome-headless-shell"), "echo s");
            // the process's side: PATH has no such directory (and nothing is under the system root)
            let process = stofn::shell_env::ShellEnv::isolated(root);
            let env = process.paths_env();
            assert!(resolve(b, &values, &env, &process).is_err());
            // the hub's side: the login shell's PATH names it
            let login = stofn::shell_env::ShellEnv::isolated(root);
            let login_dir = root.join("login").to_string_lossy().into_owned();
            assert_eq!(login.set(vec![("PATH".into(), login_dir)], &[]), ["PATH"]);
            let found = resolve(b, &values, &env, &login).unwrap();
            assert!(
                found.path.ends_with("login/chrome-headless-shell"),
                "{found:?}"
            );
            // each answer is the environment's, whichever caller asks
            assert!(resolve(b, &values, &env, &process).is_err());
        })
        .unwrap();
    }
}
