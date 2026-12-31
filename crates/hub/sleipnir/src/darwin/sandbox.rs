//! A Mac job's sandbox: the Gleipnir spec its Seatbelt profile is made from. It reads the job's source, writes its
//! attempt folder (and the source, for a job that writes its tree), has its home and temporary folder in the attempt
//! folder, and no network but its proxy's loopback port when the hub granted it hosts ([`super::proxy`]). It runs Homebrew read-only (no update or cleanup; its cache, logs and temporary files in the
//! attempt's tmp). A job placed with `tool:` features reads the runner's toolchains and has them in its
//! environment ([`jord::darwin::tools`]). It reads the runner's programs, and its `brew` is the runner's shim
//! ([`jord::darwin::brew`]).
//! Pure: the rows run on Linux.

use gleipnir::spec::{Bind, Layers, Mode, Net, Spec, Target};
use jord::darwin::memwatch::MARKER;
use jord::darwin::tools;
use std::path::{Path, PathBuf};

/// The `PATH` a Mac job gets: Homebrew's, then the system's.
pub const PATH: &str = "/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin";

/// What a Mac attempt's sandbox is made from.
pub struct Job<'a> {
    /// The attempt's folder (`<root>/jobs/<id>.<attempt>`).
    pub dir: &'a Path,
    /// The job's source (its slot or the attempt's own copy).
    pub src: &'a Path,
    /// Its working directory, relative to SRC (`.`: SRC).
    pub cwd: &'a Path,
    /// Whether the job writes its tree.
    pub writes_tree: bool,
    /// The attempt's marker value (`<hub>/<job>/<attempt>`).
    pub marker: &'a str,
    /// The runner's toolchains folder (`<root>/tools`) and the records of the job's `tool:` pins; read only when there
    /// are some.
    pub tools_dir: &'a Path,
    pub tools: &'a [tools::Record],
    /// The runner's programs (`<root>/bin`): read, and its brew shim ([`jord::darwin::brew`]) first in the job's PATH.
    pub bin: &'a Path,
    /// A networked job's proxy (job-exec's, on this loopback port, [`super::proxy`]): its only network.
    pub proxy_port: Option<u16>,
}

/// The Seatbelt context of a Mac runner's job: the developer dir by true name, and the build addition with the
/// account's per-user folder (DARWIN_USER_DIR, `/var/folders/xx/yyy/0/`: its parent, by true name). Every job a Mac
/// runner takes is a build or a test, so every one gets the addition; a per-user folder that can't be resolved refuses
/// the launch.
pub fn mac_context(
    b: &saman::Blocking,
    developer_dir: &str,
    darwin_user_dir: &str,
) -> villa::Result<gleipnir::sbpl::MacContext> {
    let u = Path::new(darwin_user_dir.trim());
    let user_dir = u
        .parent()
        .filter(|_| u.is_absolute())
        .and_then(|p| eitri::fs::canonicalize(b, p).ok())
        .ok_or_else(|| {
            villa::Error::unavailable(format!(
                "the account's per-user folder {darwin_user_dir:?} can't be resolved"
            ))
        })?;
    Ok(gleipnir::sbpl::MacContext {
        developer_dir: eitri::fs::canonicalize(b, developer_dir.trim()).ok(),
        build: Some(gleipnir::sbpl::MacBuild { user_dir }),
        ..Default::default()
    })
}

/// The attempt's home and temporary folder, inside its folder.
pub fn home_tmp(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("home"), dir.join("tmp"))
}

/// The output folders of one attempt as a Mac job sees them ([`link_pooled`]).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PooledLinks {
    /// The folders the pool lent, which the job writes through its links.
    pub write: Vec<PathBuf>,
    /// The variables of the outputs that name their folder by one: the link's path.
    pub env: Vec<(String, String)>,
}

/// The file in an attempt's folder that names the links [`link_pooled`] made, one path per line ([`unlink_pooled`]).
const POOLED_LINKS: &str = "pooled.links";

/// A Mac has no mounts, so each folder the pool lent is a link at its output's path under SRC (where a container's mount
/// would be). A link that an earlier attempt left there is removed, also for an output with no lent folder: the job would
/// else write into a folder that was not lent to it. A real folder there is moved into the attempt's folder DIR: the link
/// hides it, as a mount does. A folder under a layer is refused: a Mac has no overlays.
pub fn link_pooled(
    b: &saman::Blocking,
    dir: &Path,
    src: &Path,
    cwd: &Path,
    decls: &[forseti::OutputDecl],
    pooled: &[crate::sync::outputs::Pooled],
) -> villa::Result<PooledLinks> {
    let failed = |at: &Path, e: std::io::Error| villa::Error::io(format!("{}: {e}", at.display()));
    let mut out = PooledLinks::default();
    let mut made = String::new();
    for d in decls {
        let contract = forseti::outputs::contract(cwd, d);
        let link = src.join(contract.inside.trim_start_matches("/work/"));
        let there = eitri::fs::symlink_metadata(b, &link).ok();
        if there.as_ref().is_some_and(|m| m.file_type().is_symlink()) {
            eitri::fs::remove_file(b, &link).map_err(|e| failed(&link, e))?;
        }
        let Some(lent) = pooled.iter().find(|p| p.name == d.name) else {
            continue;
        };
        if lent.layer.is_some() {
            return Err(villa::Error::unavailable(format!(
                "output {}: a Mac has no overlay, so it cannot use a folder under a layer",
                d.name
            )));
        }
        if there.is_some_and(|m| !m.file_type().is_symlink()) {
            let aside = dir.join("aside");
            eitri::fs::create_dir_all(b, &aside).map_err(|e| failed(&aside, e))?;
            eitri::fs::rename(b, &link, aside.join(&d.name)).map_err(|e| failed(&link, e))?;
        }
        if let Some(parent) = link.parent() {
            eitri::fs::create_dir_all(b, parent).map_err(|e| failed(parent, e))?;
        }
        eitri::fs::symlink(b, &lent.path, &link).map_err(|e| failed(&link, e))?;
        out.write.push(lent.path.clone());
        out.env.extend(
            contract
                .env
                .into_iter()
                .map(|(name, _)| (name, link.display().to_string())),
        );
        made.push_str(&format!("{}\n", link.display()));
    }
    if !made.is_empty() {
        let list = dir.join(POOLED_LINKS);
        eitri::replace_file(b, &list, made.as_bytes())
            .map_err(|e| villa::Error::io(format!("{}: {e}", list.display())))?;
    }
    Ok(out)
}

/// Removes the links [`link_pooled`] made for the attempt in DIR (its job ended: the folders are no longer lent to it).
pub fn unlink_pooled(b: &saman::Blocking, dir: &Path) -> villa::Result<()> {
    let list = dir.join(POOLED_LINKS);
    let text = match eitri::read_string(b, &list, eitri::SMALL_FILE) {
        Ok(text) => text,
        Err(_) if !eitri::fs::present(b, &list) => return Ok(()),
        Err(e) => return Err(villa::Error::io(format!("{}: {e}", list.display()))),
    };
    for link in text.lines().map(Path::new) {
        if eitri::fs::symlink_metadata(b, link).is_ok_and(|m| m.file_type().is_symlink()) {
            eitri::fs::remove_file(b, link)
                .map_err(|e| villa::Error::io(format!("{}: {e}", link.display())))?;
        }
    }
    Ok(())
}

/// Runs ARGV, a stage's listing of its units, as the job's own command runs: under SANDBOX_EXEC with the job's PROFILE,
/// in CHDIR, with the job's environment ENV and no other. The project's code never runs outside the profile.
pub fn listing(
    b: &saman::Blocking,
    sandbox_exec: &Path,
    profile: &Path,
    env: &[(String, String)],
    chdir: &Path,
    argv: &[String],
    limit: std::time::Duration,
) -> villa::Result<draugr::Output> {
    if argv.is_empty() {
        return Err(villa::Error::invalid("the units command is empty"));
    }
    let spec = draugr::Spec {
        program: sandbox_exec.to_path_buf(),
        args: ["-f".into(), profile.into()]
            .into_iter()
            .chain(argv.iter().map(Into::into))
            .collect(),
        env: env.iter().map(|(k, v)| (k.into(), v.into())).collect(),
        cwd: Some(chdir.to_path_buf()),
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    draugr::run::run_supervised(b, spec, limit)
        .map_err(|e| villa::Error::unavailable(format!("the units command: {e}")))
}

/// The spec of JOB, for [`Target::Macos`].
pub fn spec(job: &Job) -> Spec {
    let (home, tmp) = home_tmp(job.dir);
    // its home and tmp (the spec's own, below), never the attempt folder: its pid files and result are job-exec's
    let mut write = vec![];
    if job.writes_tree {
        write.push(job.src.to_path_buf());
    }
    let chdir = if job.cwd == Path::new(".") || job.cwd.as_os_str().is_empty() {
        job.src.to_path_buf()
    } else {
        job.src.join(job.cwd)
    };
    let mut read = vec![job.src.to_path_buf(), job.bin.to_path_buf()];
    if !job.tools.is_empty() {
        read.push(job.tools_dir.to_path_buf());
    }
    let mut env = vec![
        (stig::HOME_VAR.into(), home.display().to_string()),
        ("TMPDIR".into(), format!("{}/", tmp.display())),
        // the brew shim first: Homebrew can't answer a package's prefix offline (jord::darwin::brew)
        (
            "PATH".into(),
            format!("{}/brew-shim:{PATH}", job.bin.display()),
        ),
        ("LANG".into(), "en_US.UTF-8".into()),
        (MARKER.into(), job.marker.into()),
        // Homebrew read-only: a configure asks `brew` where a package is, and the profile lets no job write Homebrew
        ("HOMEBREW_NO_AUTO_UPDATE".into(), "1".into()),
        ("HOMEBREW_NO_INSTALL_CLEANUP".into(), "1".into()),
        ("HOMEBREW_NO_ANALYTICS".into(), "1".into()),
        ("HOMEBREW_NO_ENV_HINTS".into(), "1".into()),
        // formulae from the installed kegs, never the JSON API: with an empty cache brew would fetch it (no network)
        // under a download lock in Homebrew's var (denied), and fail
        ("HOMEBREW_NO_INSTALL_FROM_API".into(), "1".into()),
        (
            "HOMEBREW_CACHE".into(),
            format!("{}/brew-cache", tmp.display()),
        ),
        (
            "HOMEBREW_LOGS".into(),
            format!("{}/brew-logs", tmp.display()),
        ),
        ("HOMEBREW_TEMP".into(), tmp.display().to_string()),
    ];
    if let Some(port) = job.proxy_port {
        let url = format!("http://127.0.0.1:{port}");
        for k in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            env.push((k.into(), url.clone()));
        }
        for k in ["NO_PROXY", "no_proxy"] {
            env.push((k.into(), "localhost,127.0.0.1,::1".into()));
        }
    }
    Spec {
        read,
        write,
        hide: vec![],
        sockets: vec![],
        binds: vec![],
        home: Some(Bind {
            mode: Mode::Rw,
            source: home.clone(),
            dest: home.clone(),
        }),
        run: None,
        env: tools::job_env(env, job.tools),
        chdir,
        net: Net::Isolated {
            relay: vec![],
            mac_tcp_ports: job.proxy_port.into_iter().collect(),
            loopback: false,
            mac_loopback_ports: vec![],
        },
        tmp: Some(tmp),
        layers: Layers::for_target(Target::Macos),
        extra_tcp_ports: vec![],
        rlimits: None,
        private: None,
        trace: Default::default(),
        browser: None,
    }
}

#[cfg(all(test, target_os = "macos"))]
mod pinned_rust_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] A job reads its source and writes only its home and tmp (and its source when it writes its tree); its
    /// home and tmp are the attempt's, its only writes (never the attempt folder: its pid files and result are
    /// job-exec's); no network; every process carries the marker.
    #[test]
    fn a_mac_job_reads_its_source_and_writes_its_home_and_tmp() {
        let dir = Path::new("/runner/.drgnx-runner.noindex/jobs/j1.1");
        let src = Path::new("/runner/.drgnx-runner.noindex/slots/s1");
        let job = Job {
            dir,
            src,
            cwd: Path::new("sub"),
            writes_tree: false,
            marker: "hubA/j1/1",
            tools_dir: Path::new("/runner/.drgnx-runner.noindex/tools"),
            tools: &[],
            bin: Path::new("/runner/.drgnx-runner.noindex/bin"),
            proxy_port: None,
        };
        let s = spec(&job);
        assert_eq!(
            s.read,
            vec![
                src.to_path_buf(),
                PathBuf::from("/runner/.drgnx-runner.noindex/bin")
            ]
        );
        assert!(s.write.is_empty(), "{:?}", s.write);
        assert_eq!(s.chdir, src.join("sub"));
        assert_eq!(s.tmp, Some(dir.join("tmp")));
        assert_eq!(s.home.as_ref().unwrap().source, dir.join("home"));
        assert!(
            matches!(&s.net, Net::Isolated { relay, mac_tcp_ports, .. } if relay.is_empty() && mac_tcp_ports.is_empty())
        );
        assert!(
            s.env
                .contains(&(MARKER.to_string(), "hubA/j1/1".to_string()))
        );
        let w = spec(&Job {
            writes_tree: true,
            cwd: Path::new("."),
            ..job
        });
        assert_eq!(w.write, vec![src.to_path_buf()]);
        assert_eq!(w.chdir, src.to_path_buf());
    }

    /// [D] A job with a pinned toolchain reads the runner's tools folder (never writes it) and finds the tool first on
    /// its PATH; without one it doesn't read the folder.
    #[test]
    fn a_job_with_a_toolchain_reads_the_tools_folder() {
        let dir = Path::new("/r/jobs/j1.1");
        let src = Path::new("/r/slots/s1");
        let tools_dir = Path::new("/r/tools");
        let rec = jord::darwin::tools::Record {
            path: vec!["/r/tools/cargo/bin".into()],
            env: vec![("RUSTUP_HOME".into(), "/r/tools/rustup".into())],
        };
        let job = Job {
            dir,
            src,
            cwd: Path::new("."),
            writes_tree: true,
            marker: "h/j1/1",
            tools_dir,
            tools: std::slice::from_ref(&rec),
            bin: Path::new("/r/bin"),
            proxy_port: None,
        };
        let s = spec(&job);
        assert_eq!(
            s.read,
            vec![
                src.to_path_buf(),
                PathBuf::from("/r/bin"),
                tools_dir.to_path_buf()
            ]
        );
        assert!(!s.write.iter().any(|w| w.starts_with(tools_dir)));
        assert!(s.env.contains(&(
            "PATH".into(),
            format!("/r/tools/cargo/bin:/r/bin/brew-shim:{PATH}")
        )));
        assert!(
            s.env
                .contains(&("RUSTUP_HOME".into(), "/r/tools/rustup".into()))
        );
        assert_eq!(
            spec(&Job { tools: &[], ..job }).read,
            vec![src.to_path_buf(), PathBuf::from("/r/bin")]
        );
    }

    /// [D] A job runs the brew shim: the runner's programs read (never written), its shim folder first on PATH, before
    /// Homebrew's own brew.
    #[test]
    fn a_job_runs_the_brew_shim_first() {
        let dir = Path::new("/r/jobs/j1.1");
        let s = spec(&Job {
            dir,
            src: Path::new("/r/slots/s1"),
            cwd: Path::new("."),
            writes_tree: true,
            marker: "h/j1/1",
            tools_dir: Path::new("/r/tools"),
            tools: &[],
            bin: Path::new("/r/bin"),
            proxy_port: None,
        });
        assert!(s.read.contains(&PathBuf::from("/r/bin")));
        assert!(!s.write.iter().any(|w| w.starts_with("/r/bin")));
        assert!(
            s.env
                .contains(&("PATH".into(), format!("/r/bin/brew-shim:{PATH}")))
        );
        assert_eq!(
            jord::darwin::brew::shim_dir(Path::new("/r")),
            Path::new("/r/bin/brew-shim")
        );
    }

    /// [D] A networked job reaches its proxy's loopback port and nothing else: the port is its spec's only network
    /// (Gleipnir's profile allows outbound to `localhost` on those ports only: its row
    /// `isolated_only_listed_localhost_ports_and_no_trustd`), and the proxy variables name it; a job without one has
    /// neither.
    #[test]
    fn a_networked_job_reaches_only_its_proxy_port() {
        let job = Job {
            dir: Path::new("/r/jobs/j1.1"),
            src: Path::new("/r/slots/s1"),
            cwd: Path::new("."),
            writes_tree: false,
            marker: "h/j1/1",
            tools_dir: Path::new("/r/tools"),
            tools: &[],
            bin: Path::new("/r/bin"),
            proxy_port: Some(41234),
        };
        let s = spec(&job);
        assert!(
            matches!(&s.net, Net::Isolated { relay, mac_tcp_ports, loopback: false, .. }
                if relay.is_empty() && mac_tcp_ports == &[41234]),
            "{:?}",
            s.net
        );
        for k in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            assert!(
                s.env.contains(&(k.into(), "http://127.0.0.1:41234".into())),
                "{k}"
            );
        }
        assert!(
            s.env
                .contains(&("NO_PROXY".into(), "localhost,127.0.0.1,::1".into()))
        );
        let none = spec(&Job {
            proxy_port: None,
            ..job
        });
        assert!(!none.env.iter().any(|(k, _)| k.ends_with("_PROXY")));
        assert!(
            matches!(&none.net, Net::Isolated { mac_tcp_ports, .. } if mac_tcp_ports.is_empty())
        );
    }

    /// [D] A job's Seatbelt context: the build addition with the per-user folder (DARWIN_USER_DIR's parent) by true
    /// name; one that can't be resolved, or isn't absolute, refuses.
    #[test]
    fn a_jobs_context_has_the_build_addition() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            eitri::fs::create_dir_all(b, d.path().join("0")).unwrap();
            let darwin = format!("{}/0/", d.path().display());
            let m = mac_context(b, "/nowhere/Developer", &darwin).unwrap();
            assert_eq!(
                m.build.unwrap().user_dir,
                eitri::fs::canonicalize(b, d.path()).unwrap()
            );
            assert_eq!(m.developer_dir, None);
            assert!(mac_context(b, "", "").is_err());
            assert!(mac_context(b, "", "var/folders/x/0/").is_err());
            assert!(mac_context(b, "", "/nowhere/at/all/0/").is_err());
        })
        .unwrap();
    }

    fn decl(name: &str, path: &str, point: forseti::outputs::Point) -> forseti::OutputDecl {
        forseti::OutputDecl {
            name: name.into(),
            path: path.into(),
            point,
            mtime: false,
            reuse: forseti::outputs::Reuse::Always,
            trim: Default::default(),
        }
    }

    fn lent(name: &str, path: PathBuf) -> crate::sync::outputs::Pooled {
        crate::sync::outputs::Pooled {
            name: name.into(),
            path,
            layer: None,
        }
    }

    /// [D] A Mac job sees each lent pool folder at its output's path: a link under its source, the variable of an env
    /// output naming the link, the folder itself writable. A real folder there moves into the attempt's folder; the links
    /// go when the attempt ends; a folder under a layer is refused.
    #[test]
    fn a_mac_job_reaches_its_lent_folders_at_their_output_paths() {
        use forseti::outputs::Point;
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (dir, src) = (d.path().join("jobs/j1.1"), d.path().join("slot"));
            let (one, two) = (d.path().join("pool/1"), d.path().join("pool/2"));
            for made in [&dir, &src.join("sub/target"), &one, &two] {
                eitri::fs::create_dir_all(b, made).unwrap();
            }
            eitri::replace_file(b, &src.join("sub/target/old"), b"x").unwrap();
            let decls = [
                decl("cargo", "target", Point::Mount),
                decl("zig", "./cache", Point::Env("ZIG_DIR".into())),
            ];
            let pooled = [lent("cargo", one.clone()), lent("zig", two.clone())];
            let links = link_pooled(b, &dir, &src, Path::new("sub"), &decls, &pooled).unwrap();
            let cache = src.join("sub/cache");
            assert_eq!(links.write, vec![one.clone(), two.clone()]);
            assert_eq!(
                links.env,
                vec![("ZIG_DIR".to_string(), cache.display().to_string())]
            );
            assert_eq!(
                eitri::fs::read_link(b, src.join("sub/target")).unwrap(),
                one
            );
            assert_eq!(eitri::fs::read_link(b, &cache).unwrap(), two);
            assert!(eitri::fs::present(b, dir.join("aside/cargo/old")));
            unlink_pooled(b, &dir).unwrap();
            assert!(!eitri::fs::present(b, &cache));
            assert!(eitri::fs::present(b, &two));
            let layered = [crate::sync::outputs::Pooled {
                layer: Some(crate::sync::outputs::Layer::at_for_test("/layer")),
                ..lent("cargo", one.clone())
            }];
            assert!(link_pooled(b, &dir, &src, Path::new("sub"), &decls, &layered).is_err());
        })
        .unwrap();
    }

    /// [D] A link that an earlier attempt left at an output's path is removed for a job with no lent folder.
    #[test]
    fn a_mac_job_without_a_lent_folder_follows_no_earlier_link() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (dir, src) = (d.path().join("jobs/j1.2"), d.path().join("slot"));
            let other = d.path().join("pool/1");
            for made in [&dir, &src, &other] {
                eitri::fs::create_dir_all(b, made).unwrap();
            }
            eitri::fs::symlink(b, &other, src.join("target")).unwrap();
            let decls = [decl("cargo", "target", forseti::outputs::Point::Mount)];
            let links = link_pooled(b, &dir, &src, Path::new("."), &decls, &[]).unwrap();
            assert_eq!(links, PooledLinks::default());
            assert!(eitri::fs::symlink_metadata(b, src.join("target")).is_err());
        })
        .unwrap();
    }

    /// [D] A job runs Homebrew read-only: no update, cleanup, analytics or JSON API, and its cache, logs and temporary files in
    /// the attempt's tmp (a configure that asks `brew` where a package is, under a profile that can't write Homebrew).
    #[test]
    fn a_job_runs_homebrew_read_only() {
        let dir = Path::new("/r/jobs/j1.1");
        let s = spec(&Job {
            dir,
            src: Path::new("/r/slots/s1"),
            cwd: Path::new("."),
            writes_tree: false,
            marker: "h/j1/1",
            tools_dir: Path::new("/r/tools"),
            tools: &[],
            bin: Path::new("/r/bin"),
            proxy_port: None,
        });
        let tmp = dir.join("tmp").display().to_string();
        for (k, v) in [
            ("HOMEBREW_NO_AUTO_UPDATE", "1".to_string()),
            ("HOMEBREW_NO_INSTALL_CLEANUP", "1".to_string()),
            ("HOMEBREW_NO_ANALYTICS", "1".to_string()),
            ("HOMEBREW_NO_ENV_HINTS", "1".to_string()),
            ("HOMEBREW_NO_INSTALL_FROM_API", "1".to_string()),
            ("HOMEBREW_CACHE", format!("{tmp}/brew-cache")),
            ("HOMEBREW_LOGS", format!("{tmp}/brew-logs")),
            ("HOMEBREW_TEMP", tmp.clone()),
        ] {
            assert!(
                s.env.contains(&(k.to_string(), v.clone())),
                "{k}={v}: {:?}",
                s.env
            );
        }
    }

    /// [D] A stage's listing is the project's own code: it runs under the job's profile, in the job's folder, with the
    /// job's environment and no variable of the runner's. (A shell stands in for `sandbox-exec -f PROFILE`.)
    #[test]
    fn a_mac_listing_runs_under_the_jobs_profile_with_the_jobs_environment_only() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let profile = d.path().join("job.sb");
            eitri::replace_file(b, &profile, b"echo \"$@\"; pwd -P; /usr/bin/env\n").unwrap();
            let chdir = eitri::fs::canonicalize(b, d.path()).unwrap();
            let env = [
                ("PATH".to_string(), "/usr/bin:/bin".to_string()),
                ("JOB_ONLY".to_string(), "1".to_string()),
            ];
            let out = listing(
                b,
                Path::new("/bin/sh"),
                &profile,
                &env,
                &chdir,
                &["/bin/echo".to_string(), "units".to_string()],
                std::time::Duration::from_secs(30),
            )
            .unwrap();
            let said = String::from_utf8(out.stdout).unwrap();
            let lines: Vec<&str> = said.lines().collect();
            assert_eq!(lines.first(), Some(&"/bin/echo units"), "{said}");
            assert_eq!(lines.get(1).copied(), chdir.to_str(), "{said}");
            assert!(lines.contains(&"JOB_ONLY=1"), "{said}");
            assert!(
                !lines
                    .iter()
                    .any(|l| l.starts_with("HOME=") || l.starts_with("USER=")),
                "{said}"
            );
        })
        .unwrap();
    }

    /// [D] A listing builds the project's test programs, so its limit is the window of `draugr`'s supervised run, not a
    /// deadline: a listing that hangs is killed within it (it would end by itself after 30 s, with success), in the words
    /// that only that run has. That a slow child which works outlives its window is the rule of that run, and `draugr`'s
    /// own test.
    #[test]
    fn a_mac_listing_that_hangs_is_ended_by_the_supervised_run_with_the_limit_as_its_window() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let profile = d.path().join("job.sb");
            eitri::replace_file(b, &profile, b"exec sleep 30\n").unwrap();
            let chdir = eitri::fs::canonicalize(b, d.path()).unwrap();
            let e = listing(
                b,
                Path::new("/bin/sh"),
                &profile,
                &[("PATH".to_string(), "/usr/bin:/bin".to_string())],
                &chdir,
                &["units".to_string()],
                std::time::Duration::from_millis(300),
            )
            .unwrap_err();
            assert!(
                e.to_string()
                    .contains("the units command: the child made no progress for"),
                "another run ended it: {e}"
            );
        })
        .unwrap();
    }
}
