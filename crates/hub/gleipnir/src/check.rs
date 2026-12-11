//! Whether the sandbox can start here: host facts, the real invocation as the probe, and the reason and the fix
//! when it cannot (docs/develop/gleipnir.md, "The check").
//!
//! The probe is the same run a job gets, around `/bin/sh` instead of an agent: the isolated network with a relay
//! port, the tier's Landlock floor, seccomp, and a canary file the spec does not grant. A sandbox that starts but
//! lets the program read the canary fails the check. Gleipnir does not spawn: the caller passes `run`, which spawns
//! a [`Prepared`] the way it spawns jobs (Ratatoskr: `draugr::spawn_pinned`) and reports what happened as a [`Ran`].

use crate::backend::{self, BackendKind, Prepared, Sandbox};
use crate::bwrap::InnerCommand;
use crate::inner::LayersReport;
use crate::landlock::{self, Tier};
use crate::spec::{Bind, Layers, Mode, Net, RelayPort, Spec, Target};
use crate::validate::{Context, Refusal, validate};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The lowest bubblewrap the check accepts (`crate::bwrap::FLOOR`).
const BWRAP_FLOOR: (u32, u32, u32) = (0, 12, 0);

/// The probe's command: exit 9 when it could read the canary (`$1`), else 0.
const PROBE_SCRIPT: &str = "cat \"$1\" >/dev/null 2>&1 && exit 9; exit 0";

/// The exit that says the sandbox ran the program but let it read the canary.
const READ_CANARY: i32 = 9;

/// What the machine says about the sandbox, read once. Pure data: [`explain`] reads nothing else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostFacts {
    /// `/run/.containerenv` or `/.dockerenv` exists.
    pub container: bool,
    /// `ID`, then `ID_LIKE`, of `/etc/os-release`.
    pub os_ids: Vec<String>,
    /// `VERSION_ID`.
    pub os_version: Option<String>,
    /// `kernel.apparmor_restrict_unprivileged_userns` is 1.
    pub apparmor_restrict_userns: Option<bool>,
    pub max_user_namespaces: Option<u64>,
    /// Debian's `kernel.unprivileged_userns_clone`.
    pub unprivileged_userns_clone: Option<bool>,
    /// A bwrap only root can change, and the version it prints (any version).
    pub bwrap: Option<(PathBuf, (u32, u32, u32))>,
    /// The bwrap's `--version` did not finish in time, so `bwrap` is none for lack of an answer, not for lack of a
    /// bwrap.
    pub bwrap_late: bool,
    /// The kernel's Landlock ABI (0: none).
    pub landlock_abi: u8,
    pub macos: bool,
    /// macOS: `/usr/bin/sandbox-exec` is there where only root can change it.
    pub sandbox_exec: bool,
}

/// The most of one host file (`/etc/os-release`, a `/proc/sys` flag) that is read.
const HOST_FILE_CAP: u64 = 1 << 20;

/// The facts of this host.
pub fn facts(b: &saman::Blocking) -> HostFacts {
    facts_with(b, None)
}

/// [`facts`] with `bwrap_override` as the only bwrap candidate (a test hook; still held to the root-owned rule).
pub fn facts_with(b: &saman::Blocking, bwrap_override: Option<&Path>) -> HostFacts {
    // `/etc/os-release` is a link on most distributions, which `eitri` refuses: it reads the file the link names
    let read = |p: &str| {
        let real = eitri::fs::canonicalize(b, p).ok()?;
        eitri::read_string(b, &real, HOST_FILE_CAP).ok()
    };
    let (ids, version) = read("/etc/os-release")
        .map(|t| parse_os_release(&t))
        .unwrap_or_default();
    let (macos, sandbox_exec) = backend::host_macos(b);
    #[cfg(target_os = "linux")]
    let (bwrap, bwrap_late) = match backend::host_bwrap(b, bwrap_override) {
        backend::Probed::Found(path, version) => (Some((path, version)), false),
        backend::Probed::Absent => (None, false),
        backend::Probed::Late => (None, true),
    };
    // bwrap is Linux's: no candidate is looked for elsewhere
    #[cfg(not(target_os = "linux"))]
    let (bwrap, bwrap_late) = {
        let _only = bwrap_override;
        (None, false)
    };
    HostFacts {
        container: ["/run/.containerenv", "/.dockerenv"]
            .iter()
            .any(|p| eitri::fs::present(b, Path::new(p))),
        os_ids: ids,
        os_version: version,
        apparmor_restrict_userns: read("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
            .and_then(|t| flag(&t)),
        max_user_namespaces: read("/proc/sys/user/max_user_namespaces")
            .and_then(|t| t.trim().parse().ok()),
        unprivileged_userns_clone: read("/proc/sys/kernel/unprivileged_userns_clone")
            .and_then(|t| flag(&t)),
        bwrap,
        bwrap_late,
        landlock_abi: landlock::kernel_abi(),
        macos,
        sandbox_exec,
    }
}

fn flag(text: &str) -> Option<bool> {
    match text.trim() {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

/// `/etc/os-release`: the ids (`ID` first, then each word of `ID_LIKE`) and `VERSION_ID`.
fn parse_os_release(text: &str) -> (Vec<String>, Option<String>) {
    let value = |key: &str| {
        text.lines().find_map(|l| {
            let v = l.strip_prefix(key)?.strip_prefix('=')?;
            Some(v.trim().trim_matches(['"', '\'']).to_string())
        })
    };
    let mut ids: Vec<String> = value("ID").into_iter().filter(|s| !s.is_empty()).collect();
    ids.extend(
        value("ID_LIKE")
            .iter()
            .flat_map(|v| v.split_whitespace().map(str::to_string)),
    );
    (ids, value("VERSION_ID").filter(|v| !v.is_empty()))
}

/// How to install bubblewrap on the distribution `ids` name.
fn install_fix(ids: &[String]) -> String {
    for id in ids {
        let cmd = match id.as_str() {
            "fedora" | "rhel" | "centos" => "sudo dnf install bubblewrap",
            "debian" | "ubuntu" => "sudo apt install bubblewrap",
            "arch" => "sudo pacman -S bubblewrap",
            "suse" | "opensuse" => "sudo zypper install bubblewrap",
            _ => continue,
        };
        return cmd.to_string();
    }
    "install bubblewrap 0.12.0 or newer with your package manager".to_string()
}

/// The fix for Ubuntu's (23.10 and later) rule on unprivileged user namespaces: the narrow AppArmor profile, never the
/// global sysctl.
const APPARMOR_FIX: &str = "let bwrap make user namespaces with Ubuntu's bwrap-userns-restrict AppArmor profile: \
    sudo cp /usr/share/apparmor/extra-profiles/bwrap-userns-restrict /etc/apparmor.d/ && \
    sudo apparmor_parser -r /etc/apparmor.d/bwrap-userns-restrict  \
    (https://discourse.ubuntu.com/t/understanding-apparmor-user-namespace-restriction/58007)";

/// Whether the full tier has no bwrap in the facts only because its `--version` did not finish in time.
fn late_bwrap(f: &HostFacts, tier: Tier) -> bool {
    tier == Tier::Full && !f.macos && f.bwrap.is_none() && f.bwrap_late
}

/// Why the sandbox cannot start here, and what to do about it (`None`: nothing to do). `stderr` is what the failed
/// start printed (`None`: it was not started); `tier` and `need_abi` say what was asked. The first row that matches
/// wins, and a container comes first.
///
/// bwrap's own rows (a missing or old bubblewrap, user namespaces) apply to the full tier only: the reduced tier
/// makes no namespaces. The facts about user namespaces count only when `stderr` is bwrap's or absent, so a Landlock
/// failure on a restricted Ubuntu is not blamed on AppArmor.
pub fn explain(
    stderr: Option<&str>,
    f: &HostFacts,
    tier: Tier,
    need_abi: u8,
) -> (String, Option<String>) {
    let full = tier == Tier::Full && !f.macos;
    let lower = stderr.map(str::to_lowercase).unwrap_or_default();
    let bwrap_failed = stderr.is_none_or(|s| s.contains("bwrap:"));
    if f.container {
        // the cause stays visible: bwrap may run in the container and fail for another reason (GL-T12-2)
        let said = stderr
            .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
            .map(|l| format!(" (it said: {l})"))
            .unwrap_or_default();
        return (
            format!(
                "inside a container: bubblewrap needs user namespaces the container does not give{said}"
            ),
            None,
        );
    }
    if f.macos && !f.sandbox_exec {
        return (
            "sandbox-exec was not found where only root can change it".into(),
            Some("it ships with macOS at /usr/bin/sandbox-exec: check that it is there".into()),
        );
    }
    if late_bwrap(f, tier) {
        return (
            "the version of bubblewrap (bwrap) did not come in time: nothing is decided".into(),
            Some("run ratatoskr sandbox check --json again when the machine is quiet".into()),
        );
    }
    if full && f.bwrap.is_none() {
        return (
            "bubblewrap (bwrap) is not installed where only root can change it".into(),
            Some(install_fix(&f.os_ids)),
        );
    }
    if let Some((_, v @ (a, b, c))) = f.bwrap.as_ref().filter(|_| full)
        && *v < BWRAP_FLOOR
    {
        let mut fix =
            "install bubblewrap 0.12.0 or newer; drgnx accepts no older version, even with a \
            distribution's backport"
                .to_string();
        if f.os_ids.iter().any(|i| i == "ubuntu") && f.os_version.as_deref() == Some("26.04") {
            fix.push_str(
                ". Ubuntu 26.04's update removed this fix again (0.11.1-1ubuntu0.3); Ubuntu 26.10 ships 0.12.0",
            );
        }
        return (
            format!(
                "bubblewrap {a}.{b}.{c} is older than 0.12.0, which fixes a sandbox escape (CVE-2026-87766)"
            ),
            Some(fix),
        );
    }
    if lower.contains("setting up uid map: permission denied")
        || (full && bwrap_failed && f.apparmor_restrict_userns == Some(true))
    {
        return (
            "AppArmor restricts unprivileged user namespaces (Ubuntu 23.10 and later)".into(),
            Some(APPARMOR_FIX.into()),
        );
    }
    if lower.contains("no permissions to create new namespace")
        || lower.contains("creating new namespace failed")
        || (full
            && bwrap_failed
            && (f.max_user_namespaces == Some(0) || f.unprivileged_userns_clone == Some(false)))
    {
        return (
            "the kernel does not allow unprivileged user namespaces".into(),
            Some(
                "allow them: sudo sysctl -w user.max_user_namespaces=15000 (Debian: \
                 kernel.unprivileged_userns_clone=1)"
                    .into(),
            ),
        );
    }
    if !f.macos && f.landlock_abi < need_abi {
        return (
            format!(
                "Landlock is off or too old (ABI {}; the sandbox needs ABI {need_abi})",
                f.landlock_abi
            ),
            Some(format!(
                "boot with Landlock in the kernel's lsm= list (and a kernel with Landlock ABI {need_abi} or newer)"
            )),
        );
    }
    let first = stderr
        .and_then(|s| s.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("no message");
    (
        format!("the sandbox cannot start here: {first}"),
        Some("run ratatoskr sandbox check --json and see the stderr".into()),
    )
}

/// What a caller's spawn of the probe saw.
#[derive(Debug)]
pub struct Ran {
    /// The helper's status line (or Seatbelt's known layers), or why there was none.
    pub layers: Result<LayersReport, Refusal>,
    /// The program's exit code (`128 + signal` when killed); `None`: it did not finish in time.
    pub exit: Option<i32>,
    /// The start's stderr (a tail), for [`explain`].
    pub stderr: String,
}

/// The check's answer. `reason` and `fix` are set exactly when `ok` is false.
#[derive(Debug, Clone)]
pub struct Check {
    pub backend: BackendKind,
    pub program: Option<PathBuf>,
    pub version: Option<String>,
    pub ok: bool,
    pub reason: Option<String>,
    pub fix: Option<String>,
    pub layers: Option<LayersReport>,
    pub landlock_abi: u8,
    pub container: bool,
    /// What the failed start printed, as `explain` read it (the JSON form only).
    pub stderr: Option<String>,
    /// The probe did not finish in time: nothing is decided. `ok` is false (a sandbox that was not shown to work is not
    /// used), and `reason` says that we stopped waiting, not that the sandbox is missing or broken.
    pub late: bool,
}

impl Check {
    /// A failed check with `reason` and `fix`, for a caller that cannot even start one.
    pub fn failed(reason: String, fix: Option<String>) -> Check {
        Check {
            backend: BackendKind::None,
            program: None,
            version: None,
            ok: false,
            reason: Some(reason),
            fix,
            layers: None,
            landlock_abi: 0,
            container: false,
            stderr: None,
            late: false,
        }
    }

    /// A check that did not finish in time, for a caller that stopped waiting for it after `waited`.
    pub fn late(waited: Duration) -> Check {
        Check {
            late: true,
            ..Check::failed(
                format!(
                    "the sandbox check did not finish within {} ms",
                    waited.as_millis()
                ),
                Some("run ratatoskr sandbox check --json again when the machine is quiet".into()),
            )
        }
    }

    /// The text form: `"backend X version: ok (Landlock ABI N, seccomp)"`, or `"not available: REASON"` and
    /// `"fix: FIX"` on the next line.
    pub fn text(&self) -> String {
        if self.ok {
            let name = match &self.version {
                Some(v) => format!("{} {v}", self.backend.name()),
                None => self.backend.name().to_string(),
            };
            format!("backend {name}: ok ({})", self.layers_text())
        } else {
            let mut out = format!(
                "{}: {}",
                if self.late {
                    "not decided"
                } else {
                    "not available"
                },
                self.reason.as_deref().unwrap_or("unknown")
            );
            if let Some(fix) = &self.fix {
                out.push_str(&format!("\nfix: {fix}"));
            }
            out
        }
    }

    /// `"Landlock ABI N, seccomp"`, or `"Seatbelt"`.
    pub fn layers_text(&self) -> String {
        match &self.layers {
            Some(l) if l.seatbelt => "Seatbelt".to_string(),
            Some(l) => format!("Landlock ABI {}, seccomp", l.landlock_abi),
            None => String::new(),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "backend": self.backend.name(),
            "program": self.program.as_ref().map(|p| p.to_string_lossy()),
            "version": self.version,
            "ok": self.ok,
            "reason": self.reason,
            "fix": self.fix,
            "layers": self.layers,
            "landlock_abi": self.landlock_abi,
            "container": self.container,
            "stderr": self.stderr,
            "late": self.late,
        })
    }
}

fn version_text(v: (u32, u32, u32)) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
}

/// Whether the sandbox starts here for `tier`: facts, then the real run. `run` spawns the prepared probe and reports
/// within `timeout` (`probe_dir` is made and removed here; a socket in it is held until `run` returns).
pub async fn check<F, Fut>(
    helper: InnerCommand,
    tier: Tier,
    bwrap_override: Option<PathBuf>,
    timeout: Duration,
    run: F,
) -> Check
where
    F: FnOnce(Prepared, Duration) -> Fut,
    Fut: Future<Output = Ran>,
{
    // the facts read host files: on a blocking class, never on this worker. Without them only the explanation of a
    // failure is poorer; the run itself still decides.
    let only = bwrap_override.clone();
    let f = match saman::blocking::FS
        .run("gleipnir-check-facts", move |b| {
            facts_with(b, only.as_deref())
        })
        .await
    {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(error = %e, "the host's sandbox facts were not read");
            HostFacts::default()
        }
    };
    check_with(f, helper, tier, bwrap_override, timeout, run).await
}

/// [`check`] with the host's `facts` given (they explain a failure; the run itself is always the real one).
pub async fn check_with<F, Fut>(
    f: HostFacts,
    helper: InnerCommand,
    tier: Tier,
    bwrap_override: Option<PathBuf>,
    timeout: Duration,
    run: F,
) -> Check
where
    F: FnOnce(Prepared, Duration) -> Fut,
    Fut: Future<Output = Ran>,
{
    let need_abi = if f.macos {
        0
    } else {
        match tier {
            Tier::Full => crate::spec::LANDLOCK_FLOOR_FULL,
            Tier::Reduced => crate::spec::LANDLOCK_FLOOR_REDUCED,
        }
    };
    let fail = |kind: BackendKind, stderr: Option<&str>, layers: Option<LayersReport>| {
        let (reason, fix) = explain(stderr, &f, tier, need_abi);
        Check {
            backend: kind,
            program: program_of(&f, tier),
            version: (tier == Tier::Full)
                .then(|| f.bwrap.as_ref().map(|(_, v)| version_text(*v)))
                .flatten(),
            ok: false,
            reason: Some(reason),
            fix,
            layers,
            landlock_abi: f.landlock_abi,
            container: f.container,
            stderr: stderr.map(str::to_string),
            late: !f.container && !f.macos && late_bwrap(&f, tier),
        }
    };
    // the detection finds and checks the programs on disk: on a blocking class, never on this worker
    let detected = saman::blocking::FS
        .run("gleipnir-check-detect", move |b| {
            Sandbox::detect(b, tier, helper, bwrap_override)
        })
        .await;
    let sandbox = match detected {
        Ok(Ok(s)) => s,
        Ok(Err(r)) => return fail(BackendKind::None, Some(&r.message), None),
        Err(e) => {
            let message = format!("cannot look for the sandbox: {e}");
            return fail(BackendKind::None, Some(&message), None);
        }
    };
    let kind = sandbox.kind();
    let ran = match start(&sandbox, tier, timeout, run).await {
        Ok(ran) => ran,
        Err(r) => return fail(kind, Some(&r.message), None),
    };
    match ran.layers {
        Err(r) => {
            let both = format!("{}\n{}", ran.stderr.trim(), r.message);
            fail(kind, Some(both.trim()), None)
        }
        Ok(layers) => match ran.exit {
            Some(0) => Check {
                backend: kind,
                program: program_of(&f, tier),
                version: (kind == BackendKind::Bwrap)
                    .then(|| f.bwrap.as_ref().map(|(_, v)| version_text(*v)))
                    .flatten(),
                ok: true,
                reason: None,
                fix: None,
                layers: Some(layers),
                landlock_abi: f.landlock_abi,
                container: f.container,
                stderr: None,
                late: false,
            },
            exit => {
                let reason = match exit {
                    Some(READ_CANARY) => "the sandbox ran but did not block a read".to_string(),
                    Some(code) => format!("the sandbox's probe ended with exit {code}"),
                    None => format!(
                        "the sandbox's probe did not finish within {} ms",
                        timeout.as_millis()
                    ),
                };
                let mut c = fail(kind, None, Some(layers));
                // a probe that did not finish is not decided: we stopped waiting
                c.late = exit.is_none();
                c.reason = Some(reason);
                c.stderr = Some(ran.stderr).filter(|s| !s.is_empty());
                c.fix = Some("run ratatoskr sandbox check --json and see the stderr".into());
                c
            }
        },
    }
}

/// The program a backend runs under: bwrap (full tier) or sandbox-exec (macOS); the reduced tier has none.
fn program_of(f: &HostFacts, tier: Tier) -> Option<PathBuf> {
    match (&f.bwrap, f.macos, tier) {
        (_, true, _) => Some(PathBuf::from("/usr/bin/sandbox-exec")),
        (Some((p, _)), false, Tier::Full) => Some(p.clone()),
        _ => None,
    }
}

/// Make the probe's spec in a temp dir, validate it, prepare it and hand it to `run`.
async fn start<F, Fut>(
    sandbox: &Sandbox,
    tier: Tier,
    timeout: Duration,
    run: F,
) -> Result<Ran, Refusal>
where
    F: FnOnce(Prepared, Duration) -> Fut,
    Fut: Future<Output = Ran>,
{
    let target = sandbox
        .target()
        .ok_or_else(|| backend::none::refusal("no backend"))?;
    let dir = saman::blocking::FS
        .run("gleipnir-check-probe-dir", ProbeDir::new)
        .await
        .map_err(|e| setup(format!("cannot make the probe's directory: {e}")))?
        .map_err(|e| setup(format!("cannot make the probe's directory: {e}")))?;
    let base = &dir.base;
    let linux = target != Target::Macos;
    let session = base.join("s/S1");
    // A real socket for the relay to forward to; held until the probe is over.
    let _listener = if linux {
        Some(
            eitri::socket::listen_unix_async(session.join("proxy.sock"))
                .await
                .map_err(|e| setup(format!("cannot make the probe's socket: {e}")))?,
        )
    } else {
        None
    };
    let run_dest = if target == Target::LinuxBwrap {
        PathBuf::from("/run/drgnx")
    } else {
        session.clone()
    };
    let port = backend::relay_ports(tier, &[3128])
        .map_err(|e| setup(format!("cannot take a relay port: {e}")))?[0];
    let spec = Spec {
        read: vec![],
        write: vec![base.join("w")],
        hide: vec![],
        sockets: if linux {
            vec![session.join("proxy.sock")]
        } else {
            vec![]
        },
        binds: vec![],
        home: None,
        run: Some(Bind {
            mode: Mode::Ro,
            source: session.clone(),
            dest: run_dest.clone(),
        }),
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        chdir: base.join("w"),
        net: Net::Isolated {
            relay: if linux {
                vec![RelayPort {
                    port,
                    socket: run_dest.join("proxy.sock"),
                }]
            } else {
                vec![]
            },
            mac_tcp_ports: vec![],
            loopback: false,
            mac_loopback_ports: vec![],
        },
        tmp: (target != Target::LinuxBwrap).then(|| base.join("t")),
        layers: Layers::for_target(target),
        extra_tcp_ports: vec![],
        rlimits: None,
        trace: Default::default(),
        browser: None,
    };
    // The probe's own paths only: a home that exists nowhere, so nothing real is named or protected here.
    let ctx = Context {
        home: PathBuf::from("/nonexistent-gleipnir-check-home"),
        run_parents: vec![base.join("s")],
        ..Context::default()
    };
    // validating reads the spec's paths, which waits on the disk: it runs on a blocking class, never on this worker
    let valid = saman::blocking::FS
        .run("gleipnir-check-validate", move |b| {
            validate(b, spec, &ctx, target)
        })
        .await
        .map_err(|e| setup(format!("cannot validate the probe: {e}")))??;
    let canary = base.join("outside/canary");
    let command = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        PROBE_SCRIPT.to_string(),
        "sh".to_string(),
        canary.to_string_lossy().into_owned(),
    ];
    // the prepare opens every source, which waits on the disk: it runs on a blocking class, never on this worker
    let probe = sandbox.clone();
    #[cfg(feature = "test-hooks")]
    let prepared = saman::blocking::FS
        .run("gleipnir-check-prepare", move |b| {
            probe.prepare(
                b,
                valid,
                command,
                None,
                crate::backend::TestHooks::default(),
            )
        })
        .await;
    #[cfg(not(feature = "test-hooks"))]
    let prepared = saman::blocking::FS
        .run("gleipnir-check-prepare", move |b| {
            probe.prepare(b, valid, command, None)
        })
        .await;
    let prepared = prepared.map_err(|e| setup(format!("cannot prepare the probe: {e}")))??;
    Ok(run(prepared, timeout).await)
}

fn setup(message: String) -> Refusal {
    Refusal {
        rule: crate::validate::Rule::Setup,
        path: None,
        message,
    }
}

/// The probe's directory: `w` (written), `t` (the reduced tier's tmp), `s/S1` (the session dir), `outside/canary`
/// (a file no spec grants). Removed when dropped.
struct ProbeDir {
    base: PathBuf,
    /// The folder's owner: it removes the tree when the probe's dir goes.
    _tmp: tempfile::TempDir,
}

impl ProbeDir {
    fn new(b: &saman::Blocking) -> std::io::Result<ProbeDir> {
        use std::os::unix::fs::DirBuilderExt;
        // A socket path is limited to about 100 bytes: a long TMPDIR falls back to /tmp.
        let mut parent = std::env::temp_dir();
        if parent.as_os_str().len() > 40 {
            parent = PathBuf::from("/tmp");
        }
        let tmp = tempfile::Builder::new()
            .prefix(&format!("gleipnir-check-{}-", std::process::id()))
            .tempdir_in(&parent)?;
        let dir = ProbeDir {
            base: eitri::fs::canonicalize(b, tmp.path())?,
            _tmp: tmp,
        };
        for d in ["w", "t", "s", "s/S1", "outside"] {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(dir.base.join(d))?;
        }
        eitri::replace_file(b, &dir.base.join("outside/canary"), b"canary\n")
            .map_err(std::io::Error::other)?;
        Ok(dir)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
