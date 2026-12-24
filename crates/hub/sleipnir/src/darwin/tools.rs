//! A Mac runner's language toolchains: the project's pins (`rust@1.95`) installed by `mise` into the runner root, at
//! `runner add` and at a health check, as the runner account and outside any job sandbox (`sleipnir tools`). Each pin
//! leaves a record, `<root>/tools/env/NAME@VER.json`: the folders it puts on `PATH` and the variables it sets. The probe
//! offers `tool:NAME@VER` for each record, and a job placed with that feature gets the record in its environment and
//! reads `<root>/tools`. `mise` is the user's, from Homebrew; nothing is installed outside the root.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The variables a job's sandbox sets itself: a tool's record never overrides them.
pub const JOB_OWNED: &[&str] = &[
    stig::HOME_VAR,
    "TMPDIR",
    "PATH",
    "LANG",
    super::memwatch::MARKER,
];

/// What a pin puts in a job's environment.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// Folders put before the job's `PATH`, in order.
    pub path: Vec<String>,
    /// Other variables, as `mise env` gave them.
    pub env: Vec<(String, String)>,
}

/// `rust@1.95` → (`rust`, `1.95`): a lowercase name, then a version of letters, digits, `.`, `-`, `_` and `+`.
pub fn parse_pin(pin: &str) -> Option<(&str, &str)> {
    let (name, ver) = pin.split_once('@')?;
    let name_ok = name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'));
    let ver_ok = ver.starts_with(|c: char| c.is_ascii_alphanumeric())
        && ver
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'));
    (name_ok && ver_ok).then_some((name, ver))
}

/// The records' folder under ROOT.
pub fn env_dir(root: &Path) -> PathBuf {
    root.join("tools").join("env")
}

/// The features of the records' file names: `rust@1.95.json` → `tool:rust@1.95` (anything else is skipped).
pub fn features(files: &[String]) -> Vec<String> {
    let mut f: Vec<String> = files
        .iter()
        .filter_map(|n| n.strip_suffix(".json"))
        .filter(|p| parse_pin(p).is_some())
        .map(|p| format!("tool:{p}"))
        .collect();
    f.sort();
    f
}

/// The record files under ROOT, by name (none when there is no folder).
pub fn installed(b: &saman::Blocking, root: &Path) -> Vec<String> {
    eitri::fs::read_dir(b, env_dir(root))
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// The text of every record under ROOT, in the names' order: what each pin really gave (its folders and variables).
pub fn record_texts(b: &saman::Blocking, root: &Path) -> String {
    let mut names = installed(b, root);
    names.sort();
    let mut all = String::new();
    for name in names {
        let file = env_dir(root).join(name);
        if let Ok(bytes) = eitri::read_file(b, &file, eitri::SMALL_FILE) {
            all.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    all
}

/// The record of `mise env --json`'s ENV, run with BASE_PATH as its `PATH`: the `PATH` folders mise put before
/// BASE_PATH, and every other variable but mise's own and the job's. A tool's own homes are whatever `mise env` reports
/// for its pin, for any language.
pub fn record(env: &serde_json::Map<String, serde_json::Value>, base_path: &str) -> Record {
    let base: Vec<&str> = base_path.split(':').collect();
    let path = env
        .get("PATH")
        .and_then(|p| p.as_str())
        .map(|p| {
            p.split(':')
                .filter(|d| !d.is_empty() && !base.contains(d))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let mut vars: Vec<(String, String)> = env
        .iter()
        .filter(|(k, _)| !k.starts_with("MISE_") && !JOB_OWNED.contains(&k.as_str()))
        .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
        .collect();
    vars.sort();
    Record { path, env: vars }
}

/// BASE (a job's own environment) with RECORDS: their folders before its `PATH`, their other variables where BASE has
/// none (a job's own never change).
pub fn job_env(mut base: Vec<(String, String)>, records: &[Record]) -> Vec<(String, String)> {
    let dirs: Vec<&str> = records
        .iter()
        .flat_map(|r| r.path.iter().map(String::as_str))
        .collect();
    if !dirs.is_empty() {
        for (k, v) in base.iter_mut() {
            if k == "PATH" {
                *v = format!("{}:{v}", dirs.join(":"));
            }
        }
    }
    for r in records {
        for (k, v) in &r.env {
            if !JOB_OWNED.contains(&k.as_str()) && !base.iter().any(|(x, _)| x == k) {
                base.push((k.clone(), v.clone()));
            }
        }
    }
    base
}

/// The records of FEATURES' `tool:` pins under ROOT; a pin without one is named in the error.
pub fn records_for(
    b2: &saman::Blocking,
    root: &Path,
    features: &[String],
) -> villa::Result<Vec<Record>> {
    features
        .iter()
        .filter_map(|f| f.strip_prefix("tool:"))
        .map(|pin| {
            let file = env_dir(root).join(format!("{pin}.json"));
            eitri::read_file(b2, std::path::Path::new(&file), eitri::SMALL_FILE)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .ok_or_else(|| {
                    villa::Error::not_found(format!(
                        "no {pin} on this Mac (`ratatoskr runner check` installs the project's pins)"
                    ))
                })
        })
        .collect()
}

/// The user's `mise`, from Homebrew.
pub fn find_mise(b: &saman::Blocking) -> Option<PathBuf> {
    ["/opt/homebrew/bin/mise", "/usr/local/bin/mise"]
        .into_iter()
        .map(PathBuf::from)
        .find(|p| eitri::fs::is_file(b, p))
}

/// One pin's outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub pin: String,
    /// None: installed and recorded; else why not.
    pub failed: Option<String>,
}

/// The most one `mise` call may take: a toolchain's download and build.
const MISE_LIMIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// PINS installed by MISE into ROOT, each recorded (`mise install`, then `mise env --json`), with BASE_PATH as their
/// `PATH`. mise's data, cache, state and config are under ROOT, and so is the HOME mise runs with (`tools/home`): a
/// tool that keeps its own home in `$HOME` (`~/.name`) keeps it there, for any language, and nothing lands in the
/// account's own home. What a tool exports comes back through `mise env`.
pub fn install(
    b: &saman::Blocking,
    mise: &Path,
    root: &Path,
    base_path: &str,
    pins: &[String],
) -> Vec<Outcome> {
    let tools = root.join("tools");
    let vars: Vec<(String, String)> = [
        ("MISE_DATA_DIR", tools.join("mise")),
        ("MISE_STATE_DIR", tools.join("mise-state")),
        ("MISE_CONFIG_DIR", tools.join("mise-config")),
        (
            "MISE_GLOBAL_CONFIG_FILE",
            tools.join("mise-config").join("config.toml"),
        ),
        ("MISE_CACHE_DIR", root.join("cache").join("mise")),
        ("MISE_CEILING_PATHS", root.to_path_buf()),
        (stig::HOME_VAR, tools.join("home")),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.display().to_string()))
    .chain([
        ("MISE_YES".to_string(), "1".to_string()),
        ("PATH".to_string(), base_path.to_string()),
    ])
    .collect();
    let run = |args: &[&str]| -> Result<String, String> {
        // the account's own HOME, USER, LOGNAME and LANG, then the install's variables
        let set: Vec<(&str, &std::ffi::OsStr)> = vars
            .iter()
            .map(|(k, v)| (k.as_str(), std::ffi::OsStr::new(v.as_str())))
            .collect();
        let spec = draugr::Spec {
            program: mise.to_path_buf(),
            args: args.iter().map(std::ffi::OsString::from).collect(),
            env: draugr::env::build(&["USER", "LOGNAME", "LANG"], &[], &set),
            cwd: Some(root.to_path_buf()),
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        };
        let out = draugr::run(b, spec, MISE_LIMIT).map_err(|e| format!("mise: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            let err = out.stderr_text();
            let last = err
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("");
            Err(format!(
                "mise {}: {} ({})",
                args.join(" "),
                last.trim(),
                out.status
            ))
        }
    };
    let dir = env_dir(root);
    pins.iter()
        .map(|pin| {
            let failed = (|| -> Result<(), String> {
                parse_pin(pin).ok_or_else(|| format!("{pin:?} is not NAME@VERSION"))?;
                for d in [&dir, &tools.join("home")] {
                    eitri::fs::create_dir_all(b, d).map_err(|e| format!("{}: {e}", d.display()))?;
                }
                run(&["install", pin])?;
                let out = run(&["env", "--json", pin])?;
                let env: serde_json::Map<String, serde_json::Value> =
                    serde_json::from_str(&out).map_err(|e| format!("mise env: {e}"))?;
                let rec = record(&env, base_path);
                let file = dir.join(format!("{pin}.json"));
                eitri::replace_file(
                    b,
                    std::path::Path::new(&file),
                    AsRef::<[u8]>::as_ref(&serde_json::to_vec(&rec).expect("record")),
                )
                .map_err(|e| format!("{}: {e}", file.display()))
            })()
            .err();
            Outcome {
                pin: pin.clone(),
                failed,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] Pins: a name and a version; anything else is refused.
    #[test]
    fn pins() {
        assert_eq!(parse_pin("rust@1.95"), Some(("rust", "1.95")));
        assert_eq!(parse_pin("node@22.11.0"), Some(("node", "22.11.0")));
        assert_eq!(parse_pin("rust"), None);
        assert_eq!(parse_pin("rust@"), None);
        assert_eq!(parse_pin("../x@1"), None);
        assert_eq!(parse_pin("rust@1;rm"), None);
        assert_eq!(parse_pin("Rust@1"), None);
    }

    /// [D] The records' names are the features; part files and strays are not.
    #[test]
    fn features_are_the_records() {
        let files = [
            "rust@1.95.json",
            "node@22.json",
            "rust@1.96.json.part",
            "notes.txt",
            "x.json",
        ]
        .map(String::from);
        assert_eq!(features(&files), ["tool:node@22", "tool:rust@1.95"]);
    }

    /// [D] A record keeps the folders mise put before the base PATH and its own variables, never mise's or the job's.
    #[test]
    fn a_record_is_what_mise_adds() {
        let env = serde_json::json!({
            "PATH": "/r/tools/cargo/bin:/r/tools/mise/installs/rust/1.95/bin:/opt/homebrew/bin:/usr/bin:/bin",
            "RUSTUP_TOOLCHAIN": "1.95",
            "MISE_SHELL": "zsh",
            "HOME": "/Users/x",
            "CARGO_HOME": "/r/tools/home/.cargo"
        });
        let rec = record(env.as_object().unwrap(), "/opt/homebrew/bin:/usr/bin:/bin");
        assert_eq!(
            rec.path,
            ["/r/tools/cargo/bin", "/r/tools/mise/installs/rust/1.95/bin"]
        );
        assert_eq!(
            rec.env,
            [
                ("CARGO_HOME".to_string(), "/r/tools/home/.cargo".to_string()),
                ("RUSTUP_TOOLCHAIN".to_string(), "1.95".to_string())
            ]
        );
    }

    /// [D] (Task B4) No language is special: a Go pin's record carries `GOPATH` and `GOROOT` from `mise env` with no
    /// code that knows Go, and no tool's variable is the job's own but the sandbox's own five.
    #[test]
    fn a_go_pin_record_carries_gopath_from_mise_env() {
        let env = serde_json::json!({
            "PATH": "/r/tools/mise/installs/go/1.24/bin:/usr/bin:/bin",
            "GOPATH": "/r/tools/home/go",
            "GOROOT": "/r/tools/mise/installs/go/1.24",
            "MISE_SHELL": "zsh",
            "TMPDIR": "/evil"
        });
        let rec = record(env.as_object().unwrap(), "/usr/bin:/bin");
        assert_eq!(rec.path, ["/r/tools/mise/installs/go/1.24/bin"]);
        assert_eq!(
            rec.env,
            [
                ("GOPATH".to_string(), "/r/tools/home/go".to_string()),
                (
                    "GOROOT".to_string(),
                    "/r/tools/mise/installs/go/1.24".to_string()
                )
            ]
        );
    }

    /// [D] A job's environment: the tools' folders first on PATH, their variables added, the job's own unchanged.
    #[test]
    fn a_job_gets_its_tools() {
        let base = vec![
            (stig::HOME_VAR.to_string(), "/a/home".to_string()),
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ];
        let recs = [
            Record {
                path: vec!["/r/rust/bin".into()],
                env: vec![
                    ("RUSTUP_TOOLCHAIN".into(), "1.95".into()),
                    (stig::HOME_VAR.into(), "/evil".into()),
                ],
            },
            Record {
                path: vec!["/r/node/bin".into()],
                env: vec![],
            },
        ];
        let env = job_env(base.clone(), &recs);
        assert!(env.contains(&(
            "PATH".into(),
            "/r/rust/bin:/r/node/bin:/usr/bin:/bin".into()
        )));
        assert!(env.contains(&(stig::HOME_VAR.into(), "/a/home".into())));
        assert!(env.contains(&("RUSTUP_TOOLCHAIN".into(), "1.95".into())));
        assert_eq!(job_env(base.clone(), &[]), base);
    }

    /// [D] A job's records: each pin's file; a pin with none is named.
    #[test]
    fn records_by_feature() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            eitri::fs::create_dir_all(b, env_dir(root.path())).unwrap();
            let rec = Record {
                path: vec!["/x/bin".into()],
                env: vec![],
            };
            eitri::replace_file(
                b,
                std::path::Path::new(&env_dir(root.path()).join("rust@1.95.json")),
                AsRef::<[u8]>::as_ref(&serde_json::to_vec(&rec).unwrap()),
            )
            .unwrap();
            let f = ["xcode-clt", "tool:rust@1.95"].map(String::from);
            assert_eq!(records_for(b, root.path(), &f).unwrap(), [rec]);
            let why = records_for(b, root.path(), &["tool:node@22".into()]).unwrap_err();
            assert!(why.message().contains("no node@22"), "{why}");
            assert_eq!(installed(b, root.path()), ["rust@1.95.json"]);
        })
        .unwrap();
    }

    /// [C] macOS CI (`--ignored`, after `brew install mise`): a pinned Rust (`SLEIPNIR_TOOLS_PIN`, default
    /// `rust@1.95`) installed by the user's mise into a root, then a job's Seatbelt profile with that pin finds
    /// `cargo --version` from the root, at the pinned version; and in the same job `brew --prefix --installed` answers
    /// (the runner's brew shim, `SLEIPNIR_BIN`: a built sleipnir), as a configure asks it, and `brew install` fails
    /// naming the shim; and the account's real home can't be listed. A `/bin/sh` here-document works in a job that
    /// doesn't write its tree (Gleipnir's `BUILD_HEREDOCS`), and no other file can be made in /tmp or /var/tmp.
    #[cfg(all(target_os = "macos", feature = "runner"))]
    #[test]
    #[ignore = "macos-tools"]
    fn a_pinned_rust_runs_in_a_job() {
        saman::entry(pinned_rust_in_a_job).unwrap();
    }

    /// [`a_pinned_rust_runs_in_a_job`]'s body, with the test thread's token.
    #[cfg(all(target_os = "macos", feature = "runner"))]
    fn pinned_rust_in_a_job(b: &saman::Blocking) {
        use crate::darwin::sandbox;
        use std::path::PathBuf;
        let pin = stig::var("SLEIPNIR_TOOLS_PIN").unwrap_or_else(|| "rust@1.95".into());
        let ver = parse_pin(&pin).expect("a pin").1.to_string();
        let t = tempfile::tempdir().unwrap();
        let root = eitri::fs::canonicalize(b, t.path()).unwrap();
        let mise = find_mise(b).expect("mise: brew install mise");
        let out = install(b, &mise, &root, sandbox::PATH, std::slice::from_ref(&pin));
        assert_eq!(out[0].failed, None, "{out:?}");
        let records = records_for(b, &root, &[format!("tool:{pin}")]).unwrap();
        let (dir, src) = (root.join("jobs/j1.1"), root.join("slots/s1"));
        let (home, tmp) = sandbox::home_tmp(&dir);
        for d in [&src, &home, &tmp] {
            eitri::fs::create_dir_all(b, d).unwrap();
        }
        let tools_dir = root.join("tools");
        // the brew shim links to the runner's sleipnir, inside the root's bin (the bundle, as staging puts it)
        let exe = PathBuf::from(stig::var("SLEIPNIR_BIN").expect("SLEIPNIR_BIN: a built sleipnir"));
        let staged = root.join("bin/b1/sleipnir");
        eitri::fs::create_dir_all(b, staged.parent().unwrap()).unwrap();
        hlaup::copy(b, &exe, &staged).unwrap();
        let shim = crate::darwin::brew::ensure_shim(b, &root, &staged).unwrap();
        let spec = sandbox::spec(&sandbox::Job {
            dir: &dir,
            src: &src,
            cwd: Path::new("."),
            writes_tree: false,
            marker: "hub/j1/1",
            tools_dir: &tools_dir,
            tools: &records,
            bin: &root.join("bin"),
            proxy_port: None,
        });
        let ctx = gleipnir::Context {
            home: stig::var_os(stig::HOME_VAR)
                .map(PathBuf::from)
                .unwrap_or_default(),
            closed: vec![],
            open_inside_closed: vec![],
            user_sockets: vec![],
            run_parents: vec![],
            program_dirs: sandbox::PATH
                .split(':')
                .map(PathBuf::from)
                .chain([shim])
                .chain(
                    records
                        .iter()
                        .flat_map(|r| r.path.iter().map(PathBuf::from)),
                )
                .collect(),
            env_deny: vec![],
        };
        let valid = gleipnir::validate(b, spec, &ctx, gleipnir::spec::Target::Macos).unwrap();
        let tool = |program: &str, args: &[&str]| {
            crate::linux::run::limited(
                b,
                Path::new(program),
                args,
                &[],
                std::time::Duration::from_secs(30),
            )
            .unwrap()
        };
        let dev =
            String::from_utf8_lossy(&tool("/usr/bin/xcode-select", &["-p"]).stdout).to_string();
        let user = tool("/usr/bin/getconf", &["DARWIN_USER_DIR"]);
        let mac =
            super::super::sandbox::mac_context(b, &dev, &String::from_utf8_lossy(&user.stdout))
                .unwrap();
        let profile = gleipnir::sbpl::profile(&valid, &mac).unwrap();
        let sb = dir.join("job.sb");
        eitri::replace_file(b, &sb, AsRef::<[u8]>::as_ref(&profile)).unwrap();
        // a command inside the job's profile, with exactly the job's environment, in its working directory
        let in_job = |args: &[&str]| {
            let mut a: Vec<std::ffi::OsString> = vec!["-f".into(), sb.clone().into()];
            a.extend(args.iter().map(std::ffi::OsString::from));
            draugr::run(
                b,
                draugr::Spec {
                    program: "/usr/bin/sandbox-exec".into(),
                    args: a,
                    env: valid
                        .spec()
                        .env
                        .iter()
                        .map(|(k, v)| (k.into(), v.into()))
                        .collect(),
                    cwd: Some(PathBuf::from(&valid.spec().chdir)),
                    stdin_null: true,
                    pass_fds: vec![],
                    new_session: false,
                },
                std::time::Duration::from_secs(300),
            )
            .unwrap()
        };
        let run = in_job(&["cargo", "--version"]);
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&run.stdout),
            run.stderr_text()
        );
        assert!(run.status.success(), "{said}");
        assert!(said.starts_with(&format!("cargo {ver}")), "{said}");

        // a configure asks brew where a package is: brew runs in the job, read-only (mise is installed, from Homebrew)
        let brew = in_job(&["brew", "--prefix", "--installed", "mise"]);
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&brew.stdout),
            brew.stderr_text()
        );
        assert!(brew.status.success(), "{said}");
        assert!(said.trim().ends_with("/opt/mise"), "{said}");

        // what needs the network or writes Homebrew fails loudly, naming the shim
        let install = in_job(&["brew", "install", "gmp"]);
        let said = install.stderr_text();
        assert!(
            !install.status.success() && said.contains("brew shim"),
            "{said}"
        );

        // the account's real home is out of reach: listing it fails (read only; nothing is written there)
        let real_home = stig::var(stig::HOME_VAR).expect("the home variable");
        let ls = in_job(&["/bin/ls", &real_home]);
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&ls.stdout),
            ls.stderr_text()
        );
        assert!(
            !ls.status.success() && said.contains("Operation not permitted"),
            "{said}"
        );

        // a job that doesn't write its tree: /bin/sh's here-document (bash 3.2 makes it in /tmp, whatever TMPDIR
        // says) works, and the job still can't make any other file in /tmp or /var/tmp, nor one inside an `sh-thd`
        // folder
        let sh = |script: &str| {
            let o = in_job(&["/bin/sh", "-c", script]);
            (
                o.status.success(),
                format!("{}{}", String::from_utf8_lossy(&o.stdout), o.stderr_text()),
            )
        };
        // from `/`, which nobody writes: this row's root is in the account's per-user folder, which a build writes, so
        // bash's last resort (the working directory) would hide a /tmp that doesn't work
        let (_, dirs) = sh("for d in /tmp /var/tmp /private/tmp /private/var/tmp; do \
                            if [ -w $d ]; then echo \"$d w\"; else echo \"$d not-w\"; fi; done");
        let (ok, said) = sh("cd / && cat <<EOF\nfrom a here-document\nEOF");
        assert!(
            ok && said == "from a here-document\n",
            "{said} (access: {dirs})"
        );
        let tag = std::process::id();
        for path in [
            format!("/private/tmp/drgnx-job-{tag}"),
            format!("/private/var/tmp/drgnx-job-{tag}"),
            format!("/tmp/drgnx-job-{tag}"),
            format!("/private/tmp/sh-thd-dir-{tag}/inside"),
        ] {
            let (ok, said) = sh(&format!(
                "mkdir -p \"$(dirname '{path}')\" 2>/dev/null; : > '{path}'"
            ));
            assert!(
                !ok && said.contains("Operation not permitted"),
                "{path}: {said}"
            );
            assert!(!eitri::fs::present(b, &path), "{path}");
        }
        // the folder may never have been made (the job could not): nothing to clean up then
        drop(eitri::fs::remove_dir(
            b,
            format!("/private/tmp/sh-thd-dir-{tag}"),
        ));
    }

    /// [D] The install: mise runs in the root with its folders and its HOME there, and each pin is recorded; a
    /// failing pin is named with mise's last line and leaves no record (a fake `mise`, on Linux).
    #[cfg(unix)]
    #[test]
    fn install_records_each_pin() {
        saman::entry(|b2| {
        let dir = tempfile::tempdir().unwrap();
        // by its true name: macOS's temporary folder is under /var, a link to /private/var, and mise sees $PWD resolved
        let root = eitri::fs::canonicalize(b2, dir.path()).unwrap();
        let bin = tempfile::tempdir().unwrap();
        let mise = bin.path().join("mise");
        hlaup::write(b2,
            &mise,
            "#!/bin/sh\n\
             echo \"$PWD|$MISE_DATA_DIR|$HOME|${CARGO_HOME-unset}${RUSTUP_HOME-unset}${MISE_CARGO_HOME-unset}|$*\" >> \"$MISE_DATA_DIR.log\"\n\
             case \"$1 $2\" in\n\
             'install bad@1') echo 'downloading'; echo 'no such version' >&2; exit 1;;\n\
             'env --json') printf '{\"PATH\":\"%s/installs/x/bin:%s\",\"X_HOME\":\"1\"}' \"$MISE_DATA_DIR\" \"$PATH\";;\n\
             esac\n",
        )
        .unwrap();
        eitri::fs::create_dir_all(b2, root.as_path().join("tools")).unwrap();
        let out = saman::entry(|b| {
            install(
                b,
                &mise,
                root.as_path(),
                "/usr/bin:/bin",
                &["rust@1.95".into(), "bad@1".into(), "x".into()],
            )
        })
        .unwrap();
        assert_eq!(
            out[0],
            Outcome {
                pin: "rust@1.95".into(),
                failed: None
            }
        );
        assert!(
            out[1]
                .failed
                .as_deref()
                .unwrap()
                .contains("no such version"),
            "{out:?}"
        );
        assert!(
            out[2].failed.as_deref().unwrap().contains("NAME@VERSION"),
            "{out:?}"
        );
        assert_eq!(features(&installed(b2, root.as_path())), ["tool:rust@1.95"]);
        let rec = records_for(b2, root.as_path(), &["tool:rust@1.95".into()])
            .unwrap()
            .remove(0);
        let tools = root.as_path().join("tools");
        assert_eq!(
            rec.path,
            [format!("{}/installs/x/bin", tools.join("mise").display())]
        );
        assert_eq!(rec.env, [("X_HOME".to_string(), "1".to_string())]);
        // mise's own folders and its HOME are under the root, and no language's variable is set by name
        let log = eitri::read_string(b2,
            std::path::Path::new(&tools.join("mise.log")),
            eitri::SMALL_FILE,
        )
        .unwrap();
        let first = log.lines().next().unwrap();
        assert_eq!(
            first,
            format!(
                "{}|{}|{}|unsetunsetunset|install rust@1.95",
                root.as_path().display(),
                tools.join("mise").display(),
                tools.join("home").display(),
            )
        );
    }).unwrap();
    }
}
