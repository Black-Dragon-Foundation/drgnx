//! Debug: Install Adapter (spec §9.3, tier 2): an adapter's `:install` entry in the table, carried out.
//!
//! - **An archive** (`:url` and `:sha256`, or one such pin per platform under `:platforms`): downloaded over https
//!   through the browser installer's client (its proxy and certificate settings), checked against the pinned sha256,
//!   and unpacked, a tar.gz or a zip (`.vsix`), with only regular files and folders allowed (an entry that is absolute,
//!   climbs out or links fails the whole install). The new folder replaces `tools/INTO` whole (only the archive's
//!   `:root` folder, when given). Any failure leaves the tools folder as it was.
//! - **debugpy** (`:pip` and `:hash`): into the tools venv (made first if missing) with `pip install --require-hashes
//!   --no-deps`, so only the pinned file is accepted.
//! - **A system package** (`:system`): never run; the error says the command.

use kanna::install::fetch;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
pub(crate) use stofn::unpack::unpack_tgz;
use stofn::unpack::{InstallError, Limits, unpack};

/// What an `:install` entry asks for, on this platform.
#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    Archive {
        url: String,
        sha256: String,
        /// The folder under the tools folder it becomes.
        into: String,
        /// The archive's folder that becomes it (none: the whole archive).
        root: Option<String>,
        /// The pinned version, written beside what is installed for the doctor.
        version: Option<String>,
    },
    /// One downloaded file (a jar), checked against its digest, written as `tools/INTO/FILE`.
    File {
        url: String,
        sha256: String,
        into: String,
        file: String,
        version: Option<String>,
    },
    /// Several downloads for one adapter, all or none.
    Parts(Vec<Plan>),
    Pip {
        requirement: String,
        hash: String,
    },
    System(String),
}

/// Where archives come from.
#[derive(Clone, Debug)]
pub enum Source {
    /// The pinned https URL.
    Https,
    /// Tests: the file named as the URL's last part, in this folder.
    Dir(PathBuf),
}

/// This machine as the pins name platforms (`linux-x64`, `darwin-arm64`, …).
pub fn platform_key() -> String {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}-{arch}")
}

fn field(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_owned)
}

/// The table's `:install` entry INSTALL on PLATFORM.
pub fn plan(install: &Value, platform: &str) -> villa::Result<Plan> {
    if let Some(c) = field(install, "system") {
        return Ok(Plan::System(c));
    }
    if let Some(parts) = install.get("parts").and_then(Value::as_array) {
        let mut plans = Vec::new();
        for part in parts {
            match plan(part, platform)? {
                p @ (Plan::Archive { .. } | Plan::File { .. }) => plans.push(p),
                _ => return Err(villa::Error::invalid("a part of an :install is a download")),
            }
        }
        return Ok(Plan::Parts(plans));
    }
    if let Some(requirement) = field(install, "pip") {
        let hash = field(install, "hash")
            .ok_or_else(|| villa::Error::invalid("an :install with :pip needs its :hash"))?;
        return Ok(Plan::Pip { requirement, hash });
    }
    let into = field(install, "into")
        .ok_or_else(|| villa::Error::invalid("an archive :install needs :into"))?;
    let pin = match install.get("platforms").and_then(Value::as_array) {
        Some(pins) => pins
            .iter()
            .find(|p| field(p, "platform").as_deref() == Some(platform))
            .ok_or_else(|| {
                villa::Error::invalid(format!(
                    "{into} has no download for this platform ({platform})"
                ))
            })?,
        None => install,
    };
    let url =
        field(pin, "url").ok_or_else(|| villa::Error::invalid("an archive :install needs :url"))?;
    let sha256 = field(pin, "sha256")
        .ok_or_else(|| villa::Error::invalid("an archive :install needs :sha256"))?;
    let safe = |s: &str| {
        let p = Path::new(s);
        !s.is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)))
    };
    let root = field(pin, "root").or_else(|| field(install, "root"));
    if !safe(&into) || root.as_deref().is_some_and(|r| !safe(r)) {
        return Err(villa::Error::invalid(format!(
            "{into}: :into and :root are folder names"
        )));
    }
    if let Some(file) = field(install, "file") {
        if !safe(&file) || file.contains('/') {
            return Err(villa::Error::invalid(format!(
                "{into}: :file is a file name"
            )));
        }
        return Ok(Plan::File {
            url,
            sha256,
            into,
            file,
            version: field(install, "version"),
        });
    }
    Ok(Plan::Archive {
        url,
        sha256,
        into,
        root,
        version: field(install, "version"),
    })
}

/// Debugpy's commands: the venv's creation with PYTHON, the hash-checked pip install, and the requirements file's
/// text (it goes to `TOOLS/venv/drgnx-requirements.txt`).
pub fn pip_commands(
    plan: &Plan,
    tools: &Path,
    python: &str,
) -> villa::Result<(Vec<String>, Vec<String>, String)> {
    let Plan::Pip { requirement, hash } = plan else {
        return Err(villa::Error::invalid("not a pip install"));
    };
    let venv = tools.join("venv");
    let show = |p: &Path| p.to_string_lossy().into_owned();
    Ok((
        vec![python.into(), "-m".into(), "venv".into(), show(&venv)],
        vec![
            show(&venv.join("bin/python3")),
            "-m".into(),
            "pip".into(),
            "install".into(),
            "--require-hashes".into(),
            "--no-deps".into(),
            "-r".into(),
            show(&venv.join("drgnx-requirements.txt")),
        ],
        format!("{requirement} --hash={hash}\n"),
    ))
}

/// A path removed by [`Gone::end`] or [`Gone::end_async`] at the end of its owner (a drop removes it only while a panic
/// unwinds).
struct Gone(PathBuf);

impl Gone {
    fn end(self, b: &saman::Blocking) {
        annall::done(eitri::fs::remove_dir_all(b, &self.0), "fs::remove_dir_all");
        annall::done(eitri::fs::remove_file(b, &self.0), "fs::remove_file");
    }

    async fn end_async(self) {
        annall::done(
            eitri::fs::remove_dir_all_async(&self.0).await,
            "fs::remove_dir_all",
        );
        annall::done(
            eitri::fs::remove_file_async(&self.0).await,
            "fs::remove_file",
        );
    }
}

impl Drop for Gone {
    fn drop(&mut self) {
        saman::unwinding(|b| {
            annall::done(eitri::fs::remove_dir_all(b, &self.0), "fs::remove_dir_all");
            annall::done(eitri::fs::remove_file(b, &self.0), "fs::remove_file");
        });
    }
}

fn io_err(p: &Path, e: io::Error) -> villa::Error {
    villa::Error::io(format!("{}: {e}", p.display()))
}

/// Carries PLAN out under TOOLS, archives from SOURCE; ENV is the user's environment (pip's PATH). What it did, in a
/// sentence.
pub async fn install(
    plan: &Plan,
    tools: &Path,
    source: &Source,
    env: &[(OsString, OsString)],
) -> villa::Result<String> {
    match plan {
        Plan::System(c) => Err(villa::Error::invalid(format!(
            "this adapter comes from a system package: install it with `{c}`"
        ))),
        Plan::Pip { requirement, .. } => {
            let (venv, pip, req) = pip_commands(plan, tools, "python3")?;
            let step = |label: &str, argv: Vec<String>| super::tasks::Step {
                label: label.into(),
                argv,
                cwd: tools.to_path_buf(),
                env: vec![],
                background: None,
            };
            crate::make_dirs(tools)
                .await
                .map_err(|e| io_err(tools, e))?;
            let mut steps = vec![];
            if !eitri::fs::present_async(&tools.join("venv/bin/python3")).await {
                steps.push(step("python3 -m venv", venv));
            }
            super::tasks::run(&steps, env).await?;
            let file = tools.join("venv/drgnx-requirements.txt");
            eitri::fs::write_async(&file, req)
                .await
                .map_err(|e| io_err(&file, e))?;
            super::tasks::run(&[step("pip install", pip)], env).await?;
            Ok(format!(
                "{requirement} installed in {}",
                tools.join("venv").display()
            ))
        }
        Plan::Archive { into, .. } | Plan::File { into, .. } => {
            let staged = stage(plan, tools, source).await?;
            let done = format!("{into} installed in {}", staged.dest.display());
            saman::blocking::FS
                .run("commit", move |b| {
                    let put = commit(b, &staged);
                    staged.end(b);
                    put
                })
                .await??;
            Ok(done)
        }
        Plan::Parts(parts) => {
            let mut staged: Vec<Staged> = Vec::new();
            let staging: villa::Result<()> = async {
                for part in parts {
                    let (Plan::Archive { into, .. } | Plan::File { into, .. }) = part else {
                        return Err(villa::Error::invalid("a part of an :install is a download"));
                    };
                    if staged.iter().any(|s| &s.into == into) {
                        return Err(villa::Error::invalid(format!(
                            "two parts of an :install go into {into}"
                        )));
                    }
                    // nothing is put in place until every part is downloaded, checked and unpacked
                    staged.push(stage(part, tools, source).await?);
                }
                Ok(())
            }
            .await;
            if let Err(e) = staging {
                for s in staged {
                    s.end_async().await;
                }
                return Err(e);
            }
            let names = staged
                .iter()
                .map(|s| s.into.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            // every part is put in place, or none: a part that fails rolls back the ones before it
            saman::blocking::FS
                .run("commit", move |b| {
                    let mut result = Ok(());
                    {
                        let mut done: Vec<&Staged> = Vec::new();
                        for s in &staged {
                            if let Err(e) = commit(b, s) {
                                for d in done.iter().rev() {
                                    rollback(b, d);
                                }
                                result = Err(e);
                                break;
                            }
                            done.push(s);
                        }
                    }
                    for s in staged {
                        s.end(b);
                    }
                    result
                })
                .await??;
            Ok(format!("{} installed in {}", names, tools.display()))
        }
    }
}

/// The file in an installed folder that records the version and the digest it was installed from.
pub const INSTALLED_MARKER: &str = ".drgnx-installed";

/// A download that passed its digest and is unpacked beside its place: [`commit`] puts it there.
struct Staged {
    into: String,
    made: PathBuf,
    dest: PathBuf,
    old: PathBuf,
    /// Removed when the install ends, whichever way: the download, the unpacked folder, the replaced folder.
    guards: Vec<Gone>,
    /// Held until the install ends (declared after the guards, so it is released last).
    _lock: Lock,
}

impl Staged {
    /// The install ended: the guarded paths go, then the lock is released.
    fn end(self, b: &saman::Blocking) {
        for g in self.guards {
            g.end(b);
        }
    }

    async fn end_async(self) {
        for g in self.guards {
            g.end_async().await;
        }
    }
}

/// An exclusive `flock` on `.NAME.lock` beside the target: two installs of one adapter (their staging names are the same)
/// take turns. Released when it drops or the process ends, so a crashed install never leaves it held.
struct Lock(#[allow(dead_code)] eitri::LockFile);

async fn lock_target(tools: &Path, into: &str) -> villa::Result<Lock> {
    use std::os::fd::AsRawFd;
    let path = tools.join(format!(".{into}.lock"));
    crate::clock::blocking(move |b| {
        let file = eitri::open_lock(b, &path, 0o600).map_err(|e| io_err(&path, e.into()))?;
        // SAFETY: flock(2) on a descriptor this function owns; it blocks until the other install is done.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(io_err(&path, io::Error::last_os_error()));
        }
        Ok(Lock(file))
    })
    .await
    .map_err(|e| villa::Error::invalid(e.to_string()))?
}

/// Downloads an archive or a file of PLAN (the digest checked before anything is read from it) and unpacks it into a
/// scratch folder under TOOLS.
async fn stage(plan: &Plan, tools: &Path, source: &Source) -> villa::Result<Staged> {
    let (url, sha256, into, root, file, version) = match plan {
        Plan::Archive {
            url,
            sha256,
            into,
            root,
            version,
        } => (url, sha256, into, root.as_ref(), None, version),
        Plan::File {
            url,
            sha256,
            into,
            file,
            version,
        } => (url, sha256, into, None, Some(file), version),
        _ => return Err(villa::Error::invalid("not a download")),
    };
    crate::make_dirs(tools)
        .await
        .map_err(|e| io_err(tools, e))?;
    let lock = lock_target(tools, into).await?;
    let download = tools.join(format!(".{into}.download"));
    let partial = tools.join(format!(".{into}.partial"));
    let old = tools.join(format!(".{into}.old"));
    for p in [&download, &partial, &old] {
        Gone(p.clone()).end_async().await;
    }
    let guards = vec![
        Gone(download.clone()),
        Gone(partial.clone()),
        Gone(old.clone()),
    ];
    // a failure ends the guards here; success hands them to the staged install
    let made = async {
        let limits = Limits::default();
        let got = match source {
            Source::Https => fetch(url, &download, limits)
                .await
                .map_err(|e| villa::Error::invalid(e.to_string()))?,
            Source::Dir(dir) => {
                let name = url.rsplit('/').next().unwrap_or(url);
                let (from, to) = (dir.join(name), download.clone());
                crate::clock::blocking(move |b| copy_hashed(b, &from, &to))
                    .await
                    .map_err(|e| villa::Error::io(format!("the copy: {e}")))??
            }
        };
        if &got != sha256 {
            return Err(villa::Error::invalid(
                InstallError::DigestMismatch {
                    expected: sha256.clone(),
                    got,
                }
                .to_string(),
            ));
        }
        let new_dir = partial.clone();
        crate::clock::blocking(move |b| eitri::fs::create_dir(b, &new_dir))
            .await
            .map_err(|e| villa::Error::invalid(e.to_string()))?
            .map_err(|e| io_err(&partial, e))?;
        let made = if let Some(file) = file {
            // one file: the download itself, in a folder of its own
            let to = partial.join(file);
            eitri::fs::rename_async(&download, &to)
                .await
                .map_err(|e| io_err(&to, e))?;
            partial.clone()
        } else {
            let dl = download.clone();
            let to = partial.clone();
            let tarball = url.ends_with(".tar.gz") || url.ends_with(".tgz");
            let root_dir = root.map(PathBuf::from);
            crate::clock::blocking(move |b| {
                if tarball {
                    unpack_tgz(b, &dl, &to, limits, root_dir.as_deref())
                } else {
                    unpack(b, &dl, &to, limits)
                }
            })
            .await
            .map_err(|e| villa::Error::invalid(e.to_string()))?
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let made = match root {
                Some(r) => partial.join(r),
                None => partial.clone(),
            };
            if !eitri::fs::is_dir_async(&made).await {
                return Err(villa::Error::invalid(format!(
                    "the archive has no folder {}",
                    root.map(String::as_str).unwrap_or_default()
                )));
            }
            made
        };
        // what is installed says which pin it is, for the doctor: `VERSION`, then the digest
        let marker = made.join(INSTALLED_MARKER);
        eitri::fs::write_async(
            &marker,
            format!(
                "{}\n{sha256}\n",
                version.as_deref().unwrap_or("unversioned")
            ),
        )
        .await
        .map_err(|e| io_err(&marker, e))?;
        Ok::<PathBuf, villa::Error>(made)
    }
    .await;
    match made {
        Ok(made) => Ok(Staged {
            into: into.clone(),
            made,
            dest: tools.join(into),
            old,
            guards,
            _lock: lock,
        }),
        Err(e) => {
            for g in guards {
                g.end_async().await;
            }
            Err(e)
        }
    }
}

/// Puts a staged folder in place, the one it replaces kept aside until the install ends.
fn commit(b: &saman::Blocking, s: &Staged) -> villa::Result<()> {
    if eitri::fs::present(b, &s.dest) {
        eitri::fs::rename(b, &s.dest, &s.old).map_err(|e| io_err(&s.dest, e))?;
    }
    if let Err(e) = eitri::fs::rename(b, &s.made, &s.dest) {
        annall::done(eitri::fs::rename(b, &s.old, &s.dest), "eitri::fs::rename");
        return Err(io_err(&s.dest, e));
    }
    Ok(())
}

/// Takes a committed folder out again and brings back the one it replaced.
fn rollback(b: &saman::Blocking, s: &Staged) {
    annall::done(eitri::fs::remove_dir_all(b, &s.dest), "fs::remove_dir_all");
    if eitri::fs::present(b, &s.old) {
        annall::done(eitri::fs::rename(b, &s.old, &s.dest), "eitri::fs::rename");
    }
}

/// FROM copied to the new file TO: its sha256.
fn copy_hashed(b2: &saman::Blocking, from: &Path, to: &Path) -> villa::Result<String> {
    let mut src = eitri::fs::open(b2, from).map_err(|e| io_err(from, e))?;
    let mut out = eitri::create_exclusive(b2, to, 0o600)
        .map_err(std::io::Error::from)
        .map_err(|e| io_err(to, e))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = src.read(&mut buf).map_err(|e| io_err(from, e))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        io::Write::write_all(&mut out, &buf[..n]).map_err(|e| io_err(to, e))?;
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
