//! The commands that ask a running hub (or the machine) something: `status`, `doctor --json` and `restart`.
//!
//! `doctor --json` is
//! `{binary: {path, commit, test_hooks}, running: {commit, pid}?, gateway: {port, registrations, providers, keys_held,
//! warnings, keys_refused?}?, store: {schema, writer, failed, instance?, reset?}?, watch: {max_user_watches?, projects: [{root, watched, error?}]}?,
//! degraded: [{part, kind, why}]? (the parts that are reduced and still answer: `runners/local` on `probe-down` or
//! `probe-missing`, `search/embed` on `cpu-fallback`; absent when every part works),
//! deny_list: {state, problem, mark, holds}? (the search is `stopped` by a problem of the user's deny file, or `bypassed`),
//! pressure: [{store, state, why?, since_s?}]? (the store threads' pressure facts from the change bus: `normal`, `elevated`
//! or `saturated`, the reason, and the seconds since the state was entered; a store that never left `normal` is not listed),
//! socket_dir: {path, mode, ok}, sqlite,
//! engine ({installed, asset, missing_libs, devices, backend, gpu, why_not} of the first installed build, `asset` null with none; and
//! assets: [{asset, backend, installed, bytes, ...its check}], vendors, plan, more_gpus, on_battery, limits, settings_errors}),
//! job_agents, exe_mode (`private-table`, `lock` or `direct`: how a file written and run is kept from ETXTBSY), sandbox: {backend, version, ok, reason, fix, landlock_abi, in_use, pins_note}}`.  `store` is the running hub's
//! work.db: why it could not be made, its `instance` and (after a reset) what it was made again from; and from files
//! (also with no hub, when work.db exists) `nocow: [{file, path, nocow}]` (each derived store file that exists and its NOCOW
//! flag: true or false on btrfs, null on a file system with no such flag), `wal_bytes`, `last_backup`, `backup_ok`, `backup_age_s`, `deny_list:
//! {opted_in, warnings}` and `warnings` (a WAL above 64 MiB, a backup older than 48 h or
//! one that failed its check, the opt-in file's problems).
//! `gateway` is the running hub's (its `status`): `keys_held` names providers only,
//! `warnings` are its clear-text providers (the settings' provider table), and `keys_refused` (only when there is one) says why
//! the hub takes no key: it could not keep other processes out of its memory (on macOS, started under a debugger). `sandbox` is the job sandbox's check
//! (`gleipnir::check`), `in_use` true (every session starts in it).
//! `browser` is what an agent session's browser would get here: `{found, fix, tier, landlock_abi, verdict, modes, cap,
//! proxy_refusals: [{target, refused}], last_check, age_warning}`.  `found` is the program `browser::resolve` finds (or
//! null, with `fix`), `verdict` says whether Mode A runs on this tier and ABI, `cap` is `systemd` where a memory cap
//! can be set, `proxy_refusals` are the web policy's hard refusals judged in-process (a `refused: false` is a failure),
//! `last_check` is the cached `browser/check` result (`browser::check`) and `age_warning` a downloaded browser more
//! than 28 days old.
//! `commands` is the user's command links (`{dir, on_path, path_line, links: [{name, link, state, what?, fix?}], warnings}`;
//! docs/guide/update.md, "Your commands").
//! `socket_dir.ok` is true when the directory is the user's own with mode 0700, and also while it does not exist yet
//! (the hub makes it private at its first start); `mode` is then null.

use crate::client::{self, Client};
use crate::front::JOB_AGENTS;
use crate::sandbox;
use gleipnir::Tier;
use gleipnir::check::Check;
use runstav::paths::{self, Env};
use runstav::stores::Stores;
use serde_json::{Value, json};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

const ASK: Duration = Duration::from_secs(5);

/// `doctor`'s whole ask of a running hub (the user connection and its `status`),
/// and the least a ping after it gets: together under the 2 s the editor's doctor waits for the report (review M2),
/// so a slow hub is reported as running, not as a binary that gave no answer.
const DOCTOR_ASK: Duration = Duration::from_millis(1500);
const DOCTOR_PING: Duration = Duration::from_millis(300);
/// The sandbox check inside `doctor`, run beside the hub ask: a slow probe is reported as one that did not finish.
const DOCTOR_CHECK: Duration = Duration::from_millis(1400);
// core/drgnx-doctor.el waits 2 s for `doctor --json`
const _: () = assert!(DOCTOR_ASK.as_millis() + DOCTOR_PING.as_millis() < 2000);

/// The running hub's pid and commit, and its `status`'s `gateway` and `store`, for the report.
pub struct Running {
    pub pid: u32,
    pub commit: Option<String>,
    pub gateway: Option<Value>,
    pub store: Option<Value>,
    /// Its `watch`: Hrafn's file watches.
    pub watch: Option<Value>,
    /// Its `pressure`: the store threads' pressure facts from the change bus, with the reason and the age of the move.
    pub pressure: Option<Value>,
    /// Its `degraded`: the parts that are reduced and still answer (`part`, `kind`, `why`).
    pub degraded: Option<Value>,
    /// Its `deny_list`: the search is stopped by a problem of the user's file, or the user bypasses it.
    pub deny_list: Option<Value>,
    /// Its answer to which browser sessions get (`browser/found`): the hub is the one owner, with the login shell's `PATH`.
    pub browser: crate::browser::resolve::Hub,
}

/// The socket directory's state.
fn socket_dir(b: &saman::Blocking, socket: &Path, uid: u32) -> Value {
    let dir = socket.parent().unwrap_or(Path::new("/"));
    match eitri::fs::symlink_metadata(b, dir) {
        Ok(m) => {
            let mode = m.permissions().mode() & 0o777;
            json!({
                "path": dir,
                "mode": format!("{mode:04o}"),
                "ok": m.is_dir() && mode == 0o700 && m.uid() == uid,
            })
        }
        Err(_) => json!({"path": dir, "mode": null, "ok": true}),
    }
}

/// The local engine section: the check of the first installed asset (libraries, device, why no GPU; `asset` null and
/// `installed` false when none is installed), and for the pool the vendor builds (`assets`, each with its own check and
/// the bytes its download costs), the plan (the pinned devices, or why none runs and the user's options), the limits
/// and any setting that is refused.
fn engine_section(b: &saman::Blocking, env: &Env) -> Value {
    use muninn::search::{engine_doctor, engine_pick, engine_setup};
    let values = crate::settings::Settings::load(
        b,
        &paths::config_dir(env),
        &crate::settings::Kv::default(),
    )
    .values;
    let st = engine_setup::EngineSettings::from_values(&values);
    let machine = engine_pick::Machine::read(b);
    let on_battery = muninn::search::power::on_battery(b, Path::new(muninn::search::power::SYS));
    let cache = paths::cache_dir(env);
    // the doctor runs without the hub, so it checks what is unpacked on disk (the hub runs only what its install row
    // names)
    let on_disk: Vec<String> = hrafn_embed::models::ENGINES
        .iter()
        .filter(|a| {
            muninn::search::engine_install::installed(
                b,
                a,
                &muninn::search::engine_install::dir_for(&cache, a),
            )
            .is_some()
        })
        .map(|a| a.id())
        .collect();
    let r = engine_setup::resolve(
        b,
        &cache,
        &machine,
        &engine_pick::Visible::from_env(),
        &st,
        on_battery,
        &on_disk,
    );
    let host = engine_doctor::Host::read(b);
    let mut assets = Vec::new();
    let mut first: Option<Value> = None;
    for s in &r.assets {
        let mut a = json!({
            "asset": s.asset.id(),
            "backend": s.asset.backend,
            "installed": s.exe.is_some(),
            "bytes": s.asset.total_bytes(),
        });
        if let Some(exe) = &s.exe {
            let mut c =
                engine_doctor::check(b, exe, s.asset.backend, Path::new("ldd"), &host).json();
            c["asset"] = json!(s.asset.id());
            for (k, v) in c.as_object().cloned().unwrap_or_default() {
                a[k.as_str()] = v;
            }
            first.get_or_insert(c);
        }
        assets.push(a);
    }
    let mut v = first.unwrap_or_else(|| {
        json!({"asset": null, "missing_libs": [], "devices": [], "backend": null, "gpu": false, "why_not": []})
    });
    v["installed"] = json!(!assets.is_empty() && v["asset"].is_string());
    v["assets"] = json!(assets);
    v["vendors"] = json!(r.picks.iter().map(|p| json!({
        "vendor": p.vendor.name(), "gpus": p.gpus, "asset": p.asset.id(), "fallback": p.fallback,
    })).collect::<Vec<_>>());
    v["plan"] = r.plan.json();
    v["more_gpus"] = json!(
        engine_setup::more_gpus(&r.plan, &st.cfg)
            .iter()
            .map(|d| format!("{}: {}", d.id, d.name))
            .collect::<Vec<_>>()
    );
    v["on_battery"] = json!(on_battery);
    v["limits"] = json!({
        "cpu_percent": st.limits.cpu_percent, "memory_mib": st.limits.memory_mib,
        "vram_mib": st.limits.vram_mib, "gpu_busy": st.limits.gpu_busy,
        "cgroup": st.limits.cpu_percent.is_some() || st.limits.memory_mib.is_some(),
    });
    v["keep_warm"] = json!(st.keep_warm.name());
    v["settings_errors"] = json!(st.errors);
    v
}

/// The job sandbox section: what the check found. `in_use` is true: every session starts in it
/// (`agents::launch`), so where the check fails no session starts.
fn sandbox_section(c: &Check) -> Value {
    json!({
        "backend": c.backend.name(),
        "version": c.version,
        "ok": c.ok,
        "reason": c.reason,
        "fix": c.fix,
        "landlock_abi": c.landlock_abi,
        "in_use": true,
        "pins_note": crate::sandbox_settings::pins_note(c.backend),
    })
}

/// The doctor's text line about the sandbox. It says what works here; it never says a job is "sandboxed". On the reduced tier it adds that pins cannot hold there.
pub fn sandbox_line(c: &Check) -> String {
    let line = sandbox_state(c);
    match crate::sandbox_settings::pins_note(c.backend) {
        Some(note) => format!("{line}; {note}"),
        None => line,
    }
}

fn sandbox_state(c: &Check) -> String {
    if c.ok {
        let name = match &c.version {
            Some(v) => format!("{} {v}", c.backend.name()),
            None => c.backend.name().to_string(),
        };
        format!(
            "job sandbox backend: {name} works here ({})",
            c.layers_text()
        )
    } else {
        let mut out = format!(
            "job sandbox backend: not available here: {}",
            c.reason.as_deref().unwrap_or("unknown")
        );
        if let Some(fix) = &c.fix {
            out.push_str(&format!(" \u{2014} {fix}"));
        }
        out
    }
}

/// The doctor's report for ENV, with RUNNING when a hub answered.
pub fn report(
    b: &saman::Blocking,
    env: &Env,
    binary: &Path,
    running: Option<Running>,
    sandbox: &Check,
) -> Value {
    let languages = skald::builtin::read_now(
        b,
        &paths::data_dir(env),
        &paths::config_dir(env),
        skald::builtin::release_folder().as_deref(),
    );
    let socket = paths::socket_path(b, env);
    let mut v = json!({
        "binary": {
            "path": binary,
            "commit": crate::version::commit(),
            "test_hooks": cfg!(feature = "test-hooks"),
        },
        "socket_dir": socket_dir(b, &socket, env.uid),
        "sqlite": crate::version::sqlite(),
        "sqlite_wal_fixed": urdr::wal_reset_fixed(urdr::sqlite_version_number()),
        "job_agents": JOB_AGENTS,
        "exe_mode": hlaup::mode().name(),
        "sandbox": sandbox_section(sandbox),
        "engine": engine_section(b, env),
        "tei": muninn::search::tei_support::section(
            &muninn::search::engine_pick::Machine::read(b),
            &muninn::search::engine_pick::nvidia_compute_caps(b),
        ),
        "packs": packs_section(b, env),
        "commands": commands_section(b, env),
        "agent_files": agent_files_section(b, env),
        "debug_adapters": debug_adapters_section(b, env, &languages),
        "servers": servers_section(&languages, meminfo(b)),
        // the agent kit in your user files and in the folder doctor runs in (`ratatoskr agents setup`)
        "agents": crate::agents_kit::setup::report(
            b,
            Path::new(env.home().unwrap_or("/")),
            std::env::current_dir().ok().as_deref(),
            &crate::update::links::layout_of(env).stable_of(b),
        ),
    });
    let hub_browser = running
        .as_ref()
        .map_or(crate::browser::resolve::Hub::None, |r| r.browser.clone());
    if let Some(r) = running {
        // each process's own memory and largest owners; the allocator is not asked (`drgnx debug memory` asks it)
        v["memory"] = kvedja::heap_cli::own_section(b, env);
        v["running"] = json!({"pid": r.pid, "commit": r.commit});
        if let Some(g) = r.gateway {
            v["gateway"] = json!({
                "port": g["port"],
                "registrations": g["registrations"],
                "providers": g["providers"],
                "keys_held": g.get("keys_held").cloned().unwrap_or_else(|| json!([])),
                "warnings": g.get("warnings").cloned().unwrap_or_else(|| json!([])),
            });
            if let Some(why) = g.get("keys_refused").filter(|w| w.is_string()) {
                v["gateway"]["keys_refused"] = why.clone();
            }
        }
        if let Some(w) = r.watch {
            v["watch"] = w;
        }
        if let Some(p) = r.pressure {
            v["pressure"] = p;
        }
        if let Some(d) = r.degraded {
            v["degraded"] = d;
        }
        if let Some(d) = r.deny_list {
            v["deny_list"] = d;
        }
        if let Some(s) = r.store {
            v["store"] = json!({
                "schema": s["schema"],
                "writer": s["writer"],
                "failed": s.get("failed").cloned().unwrap_or(Value::Null),
            });
            for k in [
                "instance",
                "rebuilt",
                "not_ready",
                "stores",
                "wal_bytes",
                "last_backup",
                "backup_ok",
            ] {
                if let Some(x) = s.get(k) {
                    v["store"][k] = x.clone();
                }
            }
        }
    }
    store_files(b, env, &mut v, now_secs());
    v["container_net"] = json!(container_net_verdict(
        jord::linux::confined::refusal(b),
        crate::exec::unit::find_on_path(b, "podman").map(|podman| {
            jord::linux::podman::check_limits(
                b,
                &podman,
                &crate::exec::container::podman_env(&crate::shell_env::ShellEnv::default()),
                std::time::Duration::from_secs(10),
            )
            .map_err(|e| e.to_string())
        })
    ));
    let values = crate::settings::Settings::load(
        b,
        &paths::config_dir(env),
        &crate::settings::Kv::default(),
    )
    .values;
    // the hub's answer when a hub runs (only it has the login shell's PATH); this shell's PATH only with no hub
    let found = match &hub_browser {
        crate::browser::resolve::Hub::Answered(found) => found.clone(),
        crate::browser::resolve::Hub::Silent(why) => Err(crate::browser::resolve::NotFound {
            fix: format!("the hub gave no answer to which browser sessions get: {why}"),
        }),
        crate::browser::resolve::Hub::None => crate::browser::resolve::resolve(
            b,
            &values,
            env,
            &crate::shell_env::ShellEnv::default(),
        ),
    };
    v["browser"] = browser_section(
        &found,
        sandbox,
        v["gateway"]["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok()),
        crate::browser::check::read(b, env),
        crate::exec::unit::systemd_user(b),
        now_secs(),
    );
    v["browser"]["from"] = json!(hub_browser.said());
    v
}

/// Whether a networked container job can run here (design §6's checks under Q8): CONFINED is why this login can't run
/// containers at all (a `user_u` login, `jord::linux::confined`), INFO `podman info`'s answer (or why it failed),
/// none when podman isn't on the PATH.
pub fn container_net_verdict(
    confined: Option<String>,
    info: Option<Result<Value, String>>,
) -> String {
    if let Some(why) = confined {
        return why;
    }
    match info {
        None => "no podman on the PATH: container jobs are refused".into(),
        Some(Err(e)) => e,
        Some(Ok(i)) => match jord::linux::netcheck::net_ready(&i) {
            Ok(()) => "ok (rootless podman 5.0 or newer)".into(),
            Err(e) => e.to_string(),
        },
    }
}

/// A downloaded browser older than this many days warns.
const BROWSER_AGE_WARN_DAYS: u64 = crate::browser::check::AGE_WARN_DAYS;

/// `browser`: what an agent session would get, the tier and the kernel's Landlock ABI, the proxy's refusals (judged
/// here, in-process), whether a memory cap can be set (SYSTEMD: a user systemd answers), the last cached smoke check
/// and the age warning.  `gateway_port` is the running hub's gateway; a stand-in port is judged without one.
pub fn browser_section(
    found: &Result<crate::browser::resolve::Found, crate::browser::resolve::NotFound>,
    c: &Check,
    gateway_port: Option<u16>,
    last_check: Option<crate::browser::check::CheckResult>,
    systemd: bool,
    now: u64,
) -> Value {
    use gleipnir::BackendKind;
    let abi = c.landlock_abi;
    let floor = gleipnir::LANDLOCK_FLOOR_BROWSER;
    let (tier, verdict, modes) = match c.backend {
        BackendKind::Bwrap if abi >= floor => ("full", "full tier: Mode A".to_owned(), vec!["A"]),
        BackendKind::Bwrap => (
            "full",
            format!(
                "refused: Landlock ABI {abi} < {floor} (fix: run a newer kernel, one with Landlock ABI {floor} or later)"
            ),
            vec![],
        ),
        BackendKind::Reduced => (
            "reduced",
            "reduced tier: not yet (phase 2)".to_owned(),
            vec![],
        ),
        BackendKind::Seatbelt => ("macos", "macOS: not yet".to_owned(), vec![]),
        BackendKind::None => ("none", "none: no sandbox".to_owned(), vec![]),
    };
    let age_warning = match found {
        Ok(f) => match &f.source {
            crate::browser::resolve::Source::Downloaded { released } => {
                let day = format!("{released}T00:00:00Z");
                parse_rfc3339(&day)
                    .is_some_and(|t| now.saturating_sub(t) > BROWSER_AGE_WARN_DAYS * 86_400)
            }
            _ => false,
        },
        Err(_) => false,
    };
    json!({
        "found": found.as_ref().ok(),
        "fix": found.as_ref().err().map(|n| n.fix.clone()),
        "tier": tier,
        "landlock_abi": abi,
        "verdict": verdict,
        "modes": modes,
        "cap": if systemd { "systemd" } else { "none" },
        "proxy_refusals": proxy_refusals(gateway_port.unwrap_or(4100)),
        "last_check": last_check,
        "age_warning": age_warning,
    })
}

/// The web policy's hard refusals, judged in-process (`gleipnir::net::policy::judge`): each target below must be
/// refused, and `refused: false` is a doctor `fail`.
pub fn proxy_refusals(gateway_port: u16) -> Vec<Value> {
    use gleipnir::net::host::parse_target;
    use gleipnir::net::policy::{
        HostAddrs, Judgement, NeverSet, Pre, PrivateGrant, PrivateTarget, WebCtx, judge,
        pre_resolve,
    };
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    let host_addrs = HostAddrs::default();
    let never = NeverSet {
        loopback_ports: [gateway_port].into_iter().collect(),
    };
    let gateway = format!("host.drgnx.internal:{gateway_port}");
    let test_grant = |t: &str| PrivateGrant {
        target: PrivateTarget::HostPort(parse_target(t).expect("a target")),
        expires: None,
    };
    let both = [
        PrivateGrant {
            target: PrivateTarget::AllPrivate,
            expires: None,
        },
        test_grant("10.0.0.1:80"),
    ];
    let gateway_grant = [test_grant(&gateway)];
    let public = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 22);
    let cases: [(&str, &[PrivateGrant], &[SocketAddr]); 4] = [
        ("host.drgnx.internal:1", &[], &[]),
        ("example.com:22", &[], &[public]),
        ("169.254.169.254:80", &both, &[]),
        (&gateway, &gateway_grant, &[]),
    ];
    cases
        .iter()
        .map(|(target, grants, answer)| {
            let ctx = WebCtx {
                web: true,
                deny_hosts: &[],
                grants,
                now: now_secs() as f64,
                host_addrs: &host_addrs,
                never: &never,
            };
            let refused = parse_target(target).is_ok_and(|t| {
                let answer: Vec<SocketAddr> = match pre_resolve(&t, &ctx) {
                    Pre::Refuse(_) => return true,
                    Pre::Fixed(a) => a,
                    Pre::Resolve => answer.to_vec(),
                };
                !matches!(judge(&t, &answer, &ctx), Judgement::Connect(_))
            });
            json!({"target": target, "refused": refused})
        })
        .collect()
}

/// work.db's WAL above this size warns: an editor that keeps a read open stops it being checkpointed.
pub const WAL_WARN: u64 = 64 << 20;

/// A backup older than this warns (the nightly one is at 03:00).
pub const BACKUP_STALE: u64 = 48 * 3600;

fn now_secs() -> u64 {
    crate::clock::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

use stund::parse_rfc3339;

/// Each derived store file under ENV that exists, and whether it has NOCOW (`chattr +C`): `true` or `false` on btrfs,
/// `null` where the file system has no such flag. NOCOW is set when a derived store's file is made, so a file made before
/// that stays copy-on-write (`false`) until the store is made again (`ratatoskr store reset`). Source and live stores keep
/// copy-on-write and are not listed.
fn derived_nocow(b: &saman::Blocking, env: &Env, stores: &Stores) -> Vec<Value> {
    let mut out = Vec::new();
    for s in urdr::schema::all().filter(|s| s.class == urdr::schema::Class::Derived) {
        let paths = match crate::update::plan::files_at(b, env, stores, s) {
            Ok(paths) => paths,
            Err(e) => {
                out.push(json!({"file": s.file, "error": e.message()}));
                continue;
            }
        };
        for path in paths {
            // a file that is not made yet has no flag to tell
            let Ok(flag) = eitri::nocow_of(b, &path) else {
                continue;
            };
            out.push(json!({"file": s.file, "path": path.display().to_string(), "nocow": flag}));
        }
    }
    out
}

/// The sessions whose conversation files could not be kept ([`dromi::not_kept`]): one line each.
fn agent_files_section(b: &saman::Blocking, env: &Env) -> Value {
    let all = paths::state_dir(env).join("hub").join("agent-files");
    let mut warnings: Vec<String> = eitri::fs::read_dir(b, &all)
        .into_iter()
        .flat_map(|rd| rd.flatten())
        .filter(|e| e.path().extension().is_some_and(|x| x == "failed"))
        .map(|e| {
            let sid = e.path().file_stem().map(|s| s.to_string_lossy().into_owned());
            let why = eitri::fs::read_to_string(b, e.path()).unwrap_or_default();
            format!(
                "agents: the conversation of session {} is only in the temporary folder, which a restart of the computer \
                 empties: {why}",
                sid.unwrap_or_default()
            )
        })
        .collect();
    warnings.sort();
    json!({ "warnings": warnings })
}

/// The store section's facts that live in files, and its warnings: the WAL's size, the newest dated copy, the
/// personal-notes opt-in file (norn's deny-list as it loads now).  The section appears when the hub told its `store` or `work.db` exists.
/// The FTS and integrity checks run on each nightly copy before it is kept (`backup_ok`); the live file is never
/// opened here (one writer, and `integrity-check` is a write).
fn store_files(b2: &saman::Blocking, env: &Env, v: &mut Value, now: u64) {
    let stores = match Stores::of(b2, env) {
        Ok(stores) => stores,
        Err(e) => {
            v["store"]["warnings"] = json!([format!("the stores were not looked at: {e}")]);
            return;
        }
    };
    let (data, work) = (stores.data(), stores.file(runstav::stores::Kind::Work));
    if v.get("store").is_none() && !eitri::fs::present(b2, &work) {
        return;
    }
    if v.get("store").is_none() {
        v["store"] = json!({});
    }
    let mut warnings: Vec<String> = Vec::new();
    v["store"]["nocow"] = json!(derived_nocow(b2, env, &stores));
    // the WAL
    if v["store"].get("wal_bytes").is_none() {
        let mut wal = work.as_os_str().to_owned();
        wal.push("-wal");
        if let Ok(m) = eitri::fs::metadata(b2, &wal) {
            v["store"]["wal_bytes"] = json!(m.len());
        }
    }
    if let Some(b) = v["store"]["wal_bytes"].as_u64().filter(|b| *b > WAL_WARN) {
        warnings.push(format!(
            "work.db-wal is {} MiB (above {} MiB): close idle editors so it can be checkpointed",
            b >> 20,
            WAL_WARN >> 20
        ));
    }
    // the last backup: the hub's word, else the newest dated copy on disk
    let backup = data.join("backup");
    let mut dated: Vec<(u64, String)> = eitri::fs::read_dir(b2, &backup)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let at = e.metadata().ok()?.modified().ok()?;
            let at = at.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
            (name.starts_with("work-") && name.ends_with(".db")).then_some((at, name))
        })
        .collect();
    dated.sort();
    let at = v["store"]["last_backup"]
        .as_str()
        .and_then(parse_rfc3339)
        .or_else(|| dated.last().map(|(t, _)| *t));
    if v["store"].get("last_backup").is_none()
        && let Some(t) = at
    {
        v["store"]["last_backup"] = json!(stund::rfc3339(t));
    }
    if let Some(t) = at {
        v["store"]["backup_age_s"] = json!(now.saturating_sub(t));
    }
    match at {
        Some(t) if now.saturating_sub(t) > BACKUP_STALE => warnings.push(format!(
            "the last backup is {} hours old (the nightly one runs at 03:00): `drgnx graph backup`",
            now.saturating_sub(t) / 3600
        )),
        None if eitri::fs::present(b2, &work) => {
            warnings.push("work.db has no backup yet: `drgnx graph backup`".into())
        }
        _ => {}
    }
    if v["store"]["backup_ok"] == false {
        warnings.push(
            "the last backup failed its integrity or full-text check; the older copy was kept: see the hub log"
                .into(),
        );
    }
    // the personal-notes opt-in file, as it loads now
    if let Some(home) = env
        .vars
        .get(stig::HOME_VAR)
        .filter(|h| Path::new(h).is_absolute())
    {
        let deny = norn::deny::DenyList::report(b2, Path::new(home), &paths::config_dir(env));
        v["store"]["deny_list"] = json!({
            "opted_in": deny.opted_in,
            "warnings": deny.warnings,
        });
        warnings.extend(deny.warnings);
        warnings.extend(deny.waits);
    }
    v["store"]["warnings"] = json!(warnings);
}

/// What the schema manager did to each store file this hub opened and did not find current, as the wire has it
/// (`status.store.stores`): migrated, rebuilt or refused, with the numbers, the reason and the backup.
pub fn store_outcomes() -> Vec<runstav::methods::hub::StoreOutcome> {
    store_outcomes_of(urdr::schema::outcomes())
}

/// The notices of the hub's start, one for each store file made again or refused: what the editors are told at once
/// (`key` is `store-rebuilt` or `store-refused`; the text names the file, the outcome and the reason).
pub fn store_notices(outcomes: &[runstav::methods::hub::StoreOutcome]) -> Vec<Value> {
    outcomes
        .iter()
        .filter_map(|o| {
            let why = o.why.as_deref().unwrap_or("schema");
            let (key, text) = match o.outcome.as_str() {
                "rebuilt" => (
                    "store-rebuilt",
                    format!(
                        "{} was rebuilt ({why}); the old file is in the backup folder",
                        o.file
                    ),
                ),
                "refused" if newer_streams(&o.file, why) => (
                    "store-refused",
                    format!(
                        "{} is of a newer version: {}",
                        o.file,
                        kvedja::update::guard::STREAMS_OFF
                    ),
                ),
                "refused" => (
                    "store-refused",
                    format!(
                        "{} is refused ({why}) and left as it is: `drgnx doctor` names the fix",
                        o.file
                    ),
                ),
                _ => return None,
            };
            Some(json!({"source": "hub", "level": "warning", "key": key,
                        "life": "event", "text": text, "file": o.file, "outcome": o.outcome}))
        })
        .collect()
}

/// [`store_outcomes`] of the outcomes OUTS.
pub fn store_outcomes_of(
    outs: Vec<urdr::schema::Outcome>,
) -> Vec<runstav::methods::hub::StoreOutcome> {
    use urdr::schema::Opened;
    outs.into_iter()
        .map(|o| {
            let (why, backup) = match &o.opened {
                Opened::Migrated { backup, .. } => (None, backup.as_ref()),
                Opened::Rebuilt { why, backup, .. } => (Some(format!("{why:?}")), backup.as_ref()),
                Opened::Refused { why, .. } => (Some(format!("{why:?}")), None),
                Opened::Fresh | Opened::Current => (None, None),
            };
            runstav::methods::hub::StoreOutcome {
                file: o.file.to_string(),
                outcome: o.opened.word().to_string(),
                from: o.from.map(u64::from),
                to: u64::from(o.to),
                why,
                backup: backup.map(|b| b.path.display().to_string()),
            }
        })
        .collect()
}

/// Whether the store FILE is refused (WHY) because a newer version made the streams' store: a roll back leaves it so.
fn newer_streams(file: &str, why: &str) -> bool {
    file == spor::SCHEMA_CHAIN.file && why == "NewerSource"
}

/// The lines of `outcomes` for the doctor: one per file, naming the fix of a refused one.
pub fn outcome_lines(outcomes: &[Value]) -> String {
    let mut out = String::new();
    for row in outcomes {
        let file = row["file"].as_str().unwrap_or("?");
        let (from, to) = (row["from"].as_u64(), row["to"].as_u64().unwrap_or(0));
        let from = from.map_or_else(|| "an unreadable file".to_string(), |n| n.to_string());
        let why = row["why"].as_str().unwrap_or("");
        let backup = row["backup"]
            .as_str()
            .map(|b| format!("; the old file is kept in {b}"))
            .unwrap_or_default();
        match row["outcome"].as_str().unwrap_or("") {
            "refused" if newer_streams(file, why) => out.push_str(&format!(
                "\n{file}: made by a newer version (found {from}, this binary reads {to}): {}",
                kvedja::update::guard::STREAMS_OFF
            )),
            // no way back with no jobs store: it would bring back older permissions
            "refused"
                if why.starts_with("Missing(")
                    && file.strip_suffix(".db") == Some(runstav::stores::Kind::Jobs.name()) =>
                out.push_str(&format!(
                "\n{file}: the file is missing or empty ({why}); it must be there, so it is not made again. Put it back \
                 with `drgnx store restore jobs.db FILE` (your own backup, or the older copy that an update keeps: \
                 `jobs.db` or `stores/jobs.N/jobs.db` in the hub's state folder) and start the hub again"
            )),
            "refused" if why.starts_with("Missing(") => out.push_str(&format!(
                "\n{file}: the file, or a file that it needs, is missing or empty ({why}); it must be there, so it is not \
                  made again. Put it back and start the hub again. When the last update changed this store, `drgnx update \
                  --back` serves its older copy"
            )),
            "refused" if why == "NeedsUpdate" => out.push_str(&format!(
                "\n{}",
                urdr::schema::needs_update(
                    file,
                    u32::try_from(row["from"].as_u64().unwrap_or(0)).unwrap_or(0),
                    u32::try_from(to).unwrap_or(0)
                )
            )),
            "refused" => out.push_str(&format!(
                "\n{file}: refused (found {from}, this binary makes {to}: {why}); it does not serve. \
                 `drgnx update --back` goes back to the version before; `drgnx store reset {file}` \
                 backs the file up and makes it again"
            )),
            "rebuilt" => out.push_str(&format!(
                "\n{file}: rebuilt from {from} to {to} ({why}){backup}"
            )),
            "migrated" => out.push_str(&format!("\n{file}: migrated from {from} to {to}{backup}")),
            _ => {}
        }
    }
    out
}

/// What the doctor and `status` say of work.db beyond "ready": a file that could not be made, a file that was rebuilt
/// (the schema manager backed it up, the records are imported again), and each store file's end at open.
fn store_lines(store: &Value) -> String {
    let mut out = String::new();
    if let Some(why) = store.get("failed").and_then(Value::as_str) {
        out.push_str(&format!("\nwork.db: {why}"));
    }
    if let Some(rebuilt) = store.get("rebuilt").and_then(Value::as_str) {
        let instance = store.get("instance").and_then(Value::as_str).unwrap_or("?");
        out.push_str(&format!(
            "\nwork.db: made again ({rebuilt}, instance {instance}): the old file is in the backup folder, its records are imported \
             again from the docs"
        ));
    }
    if let Some(rows) = store.get("stores").and_then(Value::as_array) {
        out.push_str(&outcome_lines(rows));
    }
    for w in store
        .get("warnings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        out.push_str(&format!("\nwork.db: {w}"));
    }
    out
}

/// `status`: the hub's `status` (with `"running": true`), or `{"running": false}` and exit 1 when none answers.
pub fn status(b: &saman::Blocking, env: &Env, json_out: bool) -> i32 {
    let socket = paths::socket_path(b, env);
    if let Some(why) = client::refused(b, &socket) {
        if json_out {
            annall::out_line(&(json!({"running": false, "error": why})).to_string());
        }
        annall::err_line(&format!("drgnx status: {why}"));
        return 1;
    }
    // the control socket first (it answers while the hub's runtime is blocked): a hub it says is stalled is told at once,
    // with the beats, instead of after the main socket's timeout
    if let Some(c) = kvedja::control::client::try_ask(b, &socket, "status", Duration::from_secs(1))
        && c["stalled"] == json!(true)
    {
        let late = stalled_beats(&c);
        if json_out {
            annall::out_line(
                &(json!({"running": true, "pid": c["pid"], "stalled": true, "control": c}))
                    .to_string(),
            );
        } else {
            annall::out_line(&format!(
                "running (pid {}), but the hub is stalled: {late}",
                c["pid"]
            ));
        }
        return 1;
    }
    let asked = Client::user(b, env, ASK).and_then(|mut c| c.call("status", json!({}), ASK));
    match asked {
        Ok(mut v) => {
            if json_out {
                v["running"] = json!(true);
                annall::out_line(&v.to_string());
            } else {
                annall::out_line(&format!("{}{}", summary(&v), unlisted_lines(b, env)));
            }
            0
        }
        Err(e) => match client::ping(b, &socket, Duration::from_secs(1)) {
            // a hub answers but would not tell: say so rather than "not running"
            client::Ping::Answered(pid) => {
                if json_out {
                    annall::out_line(
                        &(json!({"running": true, "pid": pid, "error": e.message()})).to_string(),
                    );
                } else {
                    annall::out_line(&format!("running (pid {pid}), but status failed: {e}"));
                }
                1
            }
            // it took the ping and did not answer in time: a busy hub, and not "not running"
            client::Ping::Silent => {
                if json_out {
                    annall::out_line(&(json!({"running": true, "error": e.message()})).to_string());
                } else {
                    annall::out_line(&format!("running, but it did not answer in time: {e}"));
                }
                1
            }
            client::Ping::Absent => {
                if json_out {
                    annall::out_line(&(json!({"running": false})).to_string());
                } else {
                    annall::out_line("not running");
                }
                1
            }
        },
    }
}

/// Each numbered folder of a store that the record of the install does not name: it is not in use, and only the user can
/// say what it is (a record put back from a backup leaves the newer folders so).
fn unlisted_lines(b: &saman::Blocking, env: &Env) -> String {
    let data = paths::data_dir(env);
    let Ok(Some(state)) = runstav::install::read(b, &data) else {
        return String::new();
    };
    runstav::stores::unlisted_folders(b, &state, &data, &runstav::stores::hub_dir(env))
        .into_iter()
        .map(|folder| {
            format!(
                "\n{}: this folder of a store is not in {}; no version uses it, and nothing removes it",
                folder.display(),
                runstav::install::path(&data).display()
            )
        })
        .collect()
}

/// The beats the control socket's `status` C calls stale, one phrase (the `stale` ones, each with its label and age).
fn stalled_beats(c: &Value) -> String {
    let late: Vec<String> = c["beats"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["stale"] == json!(true))
        .map(|b| {
            format!(
                "{} ({} for {} ms)",
                b["name"].as_str().unwrap_or("?"),
                b["label"].as_str().unwrap_or("?"),
                b["age_ms"]
            )
        })
        .collect();
    if late.is_empty() {
        "a beat stands still".into()
    } else {
        late.join(", ")
    }
}

/// The lines `status` prints without `--json`.
fn summary(v: &Value) -> String {
    let text = |p: &Value| p.as_str().unwrap_or("?").to_string();
    let mut out = format!(
        "running: pid {}, commit {}, socket {}",
        v["pid"],
        text(&v["runtime"]["commit"]),
        text(&v["socket"])
    );
    if let Some(n) = v.get("read_only") {
        out.push_str(&format!(
            "\nread-only: work.db is schema {n}, newer than this hub's"
        ));
    }
    if let Some(s) = v.get("store") {
        out.push_str(&store_lines(s));
    }
    out.push_str(&keys_refused_line(&v["gateway"]));
    for d in v["degraded"].as_array().into_iter().flatten() {
        out.push_str(&format!("\n{}: {}", text(&d["part"]), text(&d["why"])));
    }
    out.push_str(&format!("\njob agents: {}", text(&v["job_agents"])));
    out
}

/// A check running on a thread of its own, awaited by [`Bounded::wait`] for at most what is left of `limit`
/// since it started: the facts it gathers first (`bwrap --version`, up to 2 s) are inside the bound too, and a
/// check that does not answer is a failed one (GL-T12-1), never a doctor that is late. The thread is not joined: a
/// hung one ends with the process.
struct Bounded<T> {
    rx: std::sync::mpsc::Receiver<T>,
    started: stund::real::Instant,
    limit: Duration,
}

fn bounded<T: Send + 'static>(
    limit: Duration,
    f: impl FnOnce(&saman::Blocking) -> T + Send + 'static,
) -> Bounded<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    let started = crate::clock::real_now();
    annall::done(
        saman::spawn_thread("ratatoskr:doctor", move |b| {
            annall::done(tx.send(f(b)), "tx send");
        }),
        "thread",
    );
    Bounded { rx, started, limit }
}

impl<T> Bounded<T> {
    /// The answer, when it comes in what is left of the limit.
    fn answer(&self, b: &saman::Blocking) -> Result<T, std::sync::mpsc::RecvTimeoutError> {
        let left = self.limit.saturating_sub(self.started.elapsed());
        saman::recv_timeout(b, &self.rx, left)
    }
}

impl Bounded<Check> {
    fn wait(self, b: &saman::Blocking) -> Check {
        match self.answer(b) {
            Ok(check) => check,
            // we stopped waiting: the check is not decided, and the report says so
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Check::late(self.limit),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Check::failed(
                "the sandbox check's thread ended without an answer".into(),
                None,
            ),
        }
    }
}

/// `doctor`: `--json` is the report; without it, a few lines of text. The sandbox check runs beside the hub ask, so
/// the two together stay under the editor's 2 s.
pub fn doctor(b: &saman::Blocking, env: &Env, json_out: bool) -> i32 {
    let socket = paths::socket_path(b, env);
    let binary = crate::idle::resolve_exe(b)
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let deadline = crate::clock::real_now() + DOCTOR_ASK;
    let left = || deadline.saturating_duration_since(crate::clock::real_now());
    let check = bounded(DOCTOR_CHECK, |own| {
        sandbox::check_blocking(own, Tier::Full, None, DOCTOR_CHECK)
    });
    let layout = crate::update::links::layout_of(env);
    let editor = bounded(DOCTOR_CHECK, move |own| {
        crate::update::editor::doctor(own, &layout, DOCTOR_CHECK)
    });
    let running = Client::user(b, env, left())
        .and_then(|mut c| {
            let status = c.call("status", json!({}), left())?;
            // the same connection: the hub's own answer to which browser sessions get (it alone has the login shell's PATH)
            Ok((status, c.browser_found(left())))
        })
        .ok()
        .map(|(s, browser)| Running {
            browser,
            pid: s["pid"]
                .as_u64()
                .and_then(|p| u32::try_from(p).ok())
                .unwrap_or(0),
            commit: s["runtime"]["commit"].as_str().map(str::to_string),
            gateway: s.get("gateway").cloned(),
            store: s.get("store").cloned(),
            watch: s.get("watch").cloned(),
            pressure: s.get("pressure").cloned(),
            degraded: s.get("degraded").cloned(),
            deny_list: s.get("deny_list").cloned(),
        })
        .or_else(|| {
            // a hub that took the ping and did not answer in time is there (busy), its pid not known: 0
            let pid = match client::ping(b, &socket, left().max(DOCTOR_PING)) {
                client::Ping::Answered(pid) => pid,
                client::Ping::Silent => 0,
                client::Ping::Absent => return None,
            };
            Some(Running {
                pid,
                commit: None,
                gateway: None,
                store: None,
                watch: None,
                pressure: None,
                degraded: None,
                deny_list: None,
                browser: crate::browser::resolve::Hub::Silent("it took no question in time".into()),
            })
        });
    let sandbox = check.wait(b);
    // a directory (or another kind of file) at the lock's path stops every start: say it and the one command
    let lock_path = paths::lock_path(&socket);
    if eitri::fs::symlink_metadata(b, &lock_path).is_ok_and(|m| !m.is_file()) {
        annall::err_line(&format!(
            "drgnx doctor: {} is not a hub lock file: remove it with `rm -r {}`",
            lock_path.display(),
            lock_path.display()
        ));
    }
    let answered = running.is_some();
    let mut v = report(b, env, &binary, running, &sandbox);
    if answered
        && let Ok(cwd) = std::env::current_dir()
        && let Some(note) = crate::agents_cli::records_note(b, env, &cwd, left().max(DOCTOR_PING))
    {
        v["records"] = json!(note);
    }
    if let Some(said) = editor
        .answer(b)
        .unwrap_or_else(|_| Some(crate::update::editor::unknown()))
    {
        v["editor"] = said;
    }
    if json_out {
        annall::out_line(&v.to_string());
    } else {
        annall::out_line(&format!("{}{}", text(&v, &sandbox), unlisted_lines(b, env)));
    }
    0
}

/// What `exe_mode` means to a reader: how a file the hub writes and then runs is kept from ETXTBSY.
fn exe_mode_line(mode: &Value) -> String {
    match mode.as_str() {
        Some("private-table") => "a private file table per write".into(),
        Some("lock") => {
            "a process-wide lock (this system refuses unshare, as Docker's default profile does)"
                .into()
        }
        Some("direct") => "plain writes (no ETXTBSY here)".into(),
        _ => "?".into(),
    }
}

/// The packs whose grammar the hub parses with and whether each library is built and loads: `[{pack, built, why?,
/// removed?}]`. A pack that is not built reads as text until `drgnx packs sync` has built it; one you removed stays
/// removed (`removed: true`).
fn packs_section(b2: &saman::Blocking, env: &Env) -> Value {
    let removed = eitri::fs::read(b2, paths::config_dir(env).join(skald::lock::FILE))
        .map(|b| skald::registry::removed_from_lock(&b))
        .unwrap_or_default();
    // the doctor loads the set itself, as the hub's next start would (the hub's own is its `search.packs`)
    let set = crate::parse_worker::load(b2, env, None);
    let mut rows: Vec<Value> = set
        .packs()
        .into_iter()
        .map(|(pack, grammar)| {
            if removed.iter().any(|r| r == pack) {
                return json!({"pack": pack, "built": false, "removed": true});
            }
            match grammar {
                Ok(()) => json!({"pack": pack, "built": true}),
                Err(m) => json!({"pack": pack, "built": false, "why": m.why.to_string()}),
            }
        })
        .collect();
    // a fetched pack whose worker cannot run (the reduced tier, no sandbox, repeated failures): its files read as text
    rows.extend(
        set.unavailable(b2)
            .into_iter()
            .filter_map(|(pack, why)| match why {
                hrafn::chunk::Unavailable::Worker(why) => {
                    Some(json!({"pack": pack, "built": false, "why": why, "fetched": true}))
                }
                _ => None,
            }),
    );
    Value::Array(rows)
}

/// `/proc/meminfo`'s total and available memory, in MiB; none where it cannot be read.
fn meminfo(b: &saman::Blocking) -> Option<(u64, u64)> {
    let text =
        eitri::read_string(b, Path::new(crate::platform::MEMINFO), eitri::SMALL_FILE).ok()?;
    let mem = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
            .map(|kib| kib / 1024)
    };
    Some((mem("MemTotal:")?, mem("MemAvailable:")?))
}

/// Each language server that a pack names, with the memory that the pack says it needs and whether that is free now
/// (`[{server, pack, need, fits}]`).
fn servers_section(languages: &skald::builtin::Languages, memory: Option<(u64, u64)>) -> Value {
    let Some((total, free)) = memory else {
        return Value::Array(Vec::new());
    };
    Value::Array(
        languages
            .manifests()
            .iter()
            .flat_map(|m| m.servers.iter().map(move |s| (&m.pack, s)))
            .map(|(pack, s)| {
                let need = tulkr::server::memory::need(None, None, s.memory, total);
                json!({"server": s.id, "pack": pack, "need": need, "fits": need <= free})
            })
            .collect(),
    )
}

/// One line per language server that does not fit.
fn server_lines(servers: &Value) -> String {
    let mut out = String::new();
    for s in servers.as_array().into_iter().flatten() {
        if s["fits"] == json!(false) {
            out.push_str(&format!(
                "\nlanguage server {} of the pack {}: it needs {} MiB, which are not free",
                s["server"].as_str().unwrap_or("?"),
                s["pack"].as_str().unwrap_or("?"),
                s["need"]
            ));
        }
    }
    out
}

/// The adapters that live inside a language server, each with the downloads it needs: what the table pins and what is
/// installed (`[{adapter, parts: [{part, pinned, installed}]}]`; `installed: null` is a part that is not there).
fn debug_adapters_section(
    b: &saman::Blocking,
    env: &Env,
    languages: &skald::builtin::Languages,
) -> Value {
    let tools = paths::data_dir(env).join("debug-adapters");
    Value::Array(
        crate::debug::adapters::Table::of(languages)
            .0
            .iter()
            .filter(|a| a.start.as_ref().is_some_and(|s| s.lsp_command.is_some()))
            .map(|a| {
                let parts: Vec<Value> = crate::debug::adapters::parts(b, a, &tools)
                    .into_iter()
                    .map(|p| json!({"part": p.part, "pinned": p.pinned, "installed": p.installed}))
                    .collect();
                json!({"adapter": a.id, "parts": parts})
            })
            .collect(),
    )
}

/// One line per part of an adapter that is missing or is not the pinned version.
fn debug_adapter_lines(adapters: &Value) -> String {
    let mut out = String::new();
    for a in adapters.as_array().into_iter().flatten() {
        let id = a["adapter"].as_str().unwrap_or("?");
        for p in a["parts"].as_array().into_iter().flatten() {
            let part = p["part"].as_str().unwrap_or("?");
            let pinned = p["pinned"].as_str().unwrap_or("?");
            match p["installed"].as_str() {
                None => out.push_str(&format!(
                    "\ndebug adapter {id}: {part} not installed (pinned {pinned}): Debug: Install Adapter"
                )),
                Some(have) if have != pinned => out.push_str(&format!(
                    "\ndebug adapter {id}: {part} pinned {pinned}, installed {have}: Debug: Install Adapter"
                )),
                Some(_) => {}
            }
        }
    }
    out
}

/// One line per pack that is not built: `pack X not built (why)`, then, when a built-in one is among them, the command
/// that builds them.
fn pack_lines(packs: &Value) -> String {
    let mut out = String::new();
    let mut unbuilt = false;
    for p in packs
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["built"] == false)
    {
        let name = p["pack"].as_str().unwrap_or("?");
        if p["removed"] == true {
            out.push_str(&format!(
                "\npack {name} removed by you; `drgnx packs install {name}` to get it back: its files read as text"
            ));
            continue;
        }
        unbuilt |= p["fetched"] != true;
        out.push_str(&format!(
            "\npack {name} not built ({}): its files read as text",
            p["why"].as_str().unwrap_or("?")
        ));
    }
    if unbuilt {
        out.push_str(
            "\n`drgnx packs install` builds the hub's grammars (it needs git, the network and a C compiler); a running hub is told to read them (`search/packs-reload`) and parses with them at once",
        );
    }
    out
}

/// The lines `doctor` prints without `--json`.
fn text(v: &Value, sandbox: &Check) -> String {
    let t = |p: &Value| p.as_str().unwrap_or("?").to_string();
    let mut out = format!(
        "binary: {} (commit {})\nsocket dir: {} (mode {}, {})",
        t(&v["binary"]["path"]),
        t(&v["binary"]["commit"]),
        t(&v["socket_dir"]["path"]),
        t(&v["socket_dir"]["mode"]),
        if v["socket_dir"]["ok"] == true {
            "ok"
        } else {
            "not private"
        },
    );
    if let Some(r) = v.get("running") {
        out.push_str(&format!("\nrunning: pid {}", r["pid"]));
    }
    if let Some(s) = v.get("store") {
        out.push_str(&store_lines(s));
    }
    out.push_str(&keys_refused_line(&v["gateway"]));
    out.push_str(&format!(
        "\nsqlite: {} ({})",
        t(&v["sqlite"]),
        if v["sqlite_wal_fixed"] == true {
            "WAL-reset bug fixed"
        } else {
            "in the WAL-reset corruption range: update"
        }
    ));
    out.push_str(&format!("\njob agents: {}", t(&v["job_agents"])));
    out.push_str(&kvedja::heap_cli::own_lines(&v["memory"]));
    out.push_str(&format!(
        "\nfiles run after writing: {}",
        exe_mode_line(&v["exe_mode"])
    ));
    out.push_str(&format!("\n{}", sandbox_line(sandbox)));
    out.push_str(&format!(
        "\nagent browser: {} (answered by: {})",
        t(&v["browser"]["verdict"]),
        t(&v["browser"]["from"])
    ));
    out.push_str(&format!(
        "\nnetworked container jobs: {}",
        t(&v["container_net"])
    ));
    if v["engine"].is_object() {
        out.push_str(&muninn::search::engine_doctor::section_lines(&v["engine"]));
    }
    if v["tei"].is_object() {
        out.push_str(&muninn::search::tei_support::section_lines(&v["tei"]));
    }
    out.push_str(&deny_list_line(&v["deny_list"]));
    out.push_str(&watch_lines(&v["watch"]));
    for l in v["commands"]["warnings"].as_array().into_iter().flatten() {
        out.push_str(&format!("\n{}", t(l)));
    }
    for l in v["agent_files"]["warnings"]
        .as_array()
        .into_iter()
        .flatten()
    {
        out.push_str(&format!("\n{}", t(l)));
    }
    if let Some(line) = v["editor"]["line"].as_str() {
        out.push_str(&format!("\n{line}"));
    }
    if let Some(line) = v["records"].as_str() {
        out.push_str(&format!("\n{line}"));
    }
    out.push_str(&pack_lines(&v["packs"]));
    out.push_str(&debug_adapter_lines(&v["debug_adapters"]));
    out.push_str(&server_lines(&v["servers"]));
    for l in v["agents"].as_array().into_iter().flatten() {
        out.push_str(&format!("\n{}", t(l)));
    }
    out
}

/// `commands`: the user's command links (`ratatoskr update` makes them, `crate::update::links`): `{dir, on_path,
/// links: [{name, link, state: "ours"|"missing"|"foreign", what?, fix?}], warnings: [line]}`. `warnings` are the lines
/// that need the user: a place that is not ours (with the one command that fixes it) and a folder that is not in `PATH`
/// (with the line that adds it). Read only.
fn commands_section(b: &saman::Blocking, env: &Env) -> Value {
    use crate::update::links::{self, Place};
    let r = links::inspect(b, env, &links::layout_of(env));
    let rows: Vec<Value> = r
        .commands
        .iter()
        .map(|c| {
            let mut row = json!({"name": c.name, "link": c.link});
            match &c.place {
                Place::Ours => row["state"] = json!("ours"),
                Place::Free => {
                    row["state"] = json!("missing");
                    row["fix"] = json!(c.fix());
                }
                Place::Foreign(what) => {
                    row["state"] = json!("foreign");
                    row["what"] = json!(what);
                    row["fix"] = json!(c.fix());
                }
            }
            row
        })
        .collect();
    json!({
        "dir": r.dir,
        "on_path": r.dir.is_some() && r.path_line.is_none(),
        "path_line": r.path_line,
        "links": rows,
        "warnings": r.warnings(),
    })
}

/// `deny_list`: a problem of the user's deny file, and what the search does about it; nothing while the file is right.
fn deny_list_line(deny: &Value) -> String {
    let problem = deny["problem"].as_str().unwrap_or("?");
    match deny["state"].as_str() {
        Some("stopped") => format!(
            "\ndeny-list: the search is stopped: {problem}: repair the file, or `drgnx search bypass-deny`"
        ),
        Some("bypassed") => format!(
            "\ndeny-list: the search goes on past a problem, as you said: {problem}: it can show a file that you keep \
             out, and it makes no new vectors; repair the file, or `drgnx search bypass-deny --off`"
        ),
        _ => String::new(),
    }
}

/// `watch`: the inotify budget and the open projects' watches; a project that runs unwatched is named with why.
fn watch_lines(watch: &Value) -> String {
    let Some(projects) = watch["projects"].as_array().filter(|p| !p.is_empty()) else {
        return String::new();
    };
    let dirs: u64 = projects.iter().filter_map(|p| p["watched"].as_u64()).sum();
    let mut out = format!("\nwatch: {dirs} directories in {} projects", projects.len());
    if let Some(max) = watch["max_user_watches"].as_u64() {
        out.push_str(&format!(
            " (inotify budget {max}, fs.inotify.max_user_watches)"
        ));
    }
    for p in projects {
        if let Some(why) = p["error"].as_str() {
            out.push_str(&format!(
                "\nwatch: {} runs unwatched: {why}",
                p["root"].as_str().unwrap_or("?")
            ));
        }
    }
    out
}

/// A line for a running hub that refuses keys (its GATEWAY status says why), else nothing.
fn keys_refused_line(gateway: &Value) -> String {
    gateway["keys_refused"]
        .as_str()
        .map(|why| format!("\nkeys: refused, this hub cannot protect keys: {why}"))
        .unwrap_or_default()
}

/// `restart`: ask the running hub to restart (it answers, then exits 75 or re-executes itself).
pub fn restart(b: &saman::Blocking, env: &Env) -> i32 {
    // the control socket first: it answers while the hub's runtime is blocked, and ends the hub even then
    let socket = paths::socket_path(b, env);
    if kvedja::control::client::try_ask(b, &socket, "restart", Duration::from_secs(2)).is_some() {
        annall::out_line("restarting");
        return 0;
    }
    match Client::user(b, env, ASK).and_then(|mut c| c.call("restart", json!({}), ASK)) {
        Ok(_) => {
            annall::out_line("restarting");
            0
        }
        Err(e) => {
            annall::err_line(&format!("drgnx restart: {e}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GL-T12-1: a check that does not answer in time (its facts included) is a failed check at the bound, not a
    /// doctor that is late.  The check here blocks until the test lets it go, so the answer can only have come from
    /// the bound, with the check still running: no elapsed time is asserted.
    #[test]
    fn a_slow_check_is_a_failed_one_at_the_bound() {
        saman::entry(|b| {
            let (release, held) = std::sync::mpsc::channel::<()>();
            let slow = bounded(Duration::from_millis(20), move |own| {
                annall::done(saman::recv(own, &held), "doctor");
                Check::failed("late".into(), None)
            })
            .wait(b);
            assert!(!slow.ok);
            assert!(slow.late);
            assert!(slow.reason.unwrap().contains("did not finish within 20 ms"));
            drop(release);
            let fast = bounded(Duration::from_secs(5), |_own| {
                Check::failed("quick".into(), None)
            })
            .wait(b);
            assert_eq!(fast.reason.as_deref(), Some("quick"));
        })
        .unwrap();
    }

    #[test]
    fn doctor_names_the_networked_jobs_check() {
        let old =
            json!({"version": {"Version": "4.9.3"}, "host": {"security": {"rootless": true}}});
        assert!(container_net_verdict(None, Some(Ok(old))).contains("podman 5.0 or newer"));
        let ok = json!({"version": {"Version": "5.4.2"}, "host": {"security": {"rootless": true}}});
        assert!(container_net_verdict(None, Some(Ok(ok.clone()))).starts_with("ok"));
        assert!(container_net_verdict(None, None).contains("no podman"));
        // a user_u login is refused first, whatever podman says
        let why = jord::linux::confined::refusal_for("user_u:user_r:user_t:s0");
        assert_eq!(
            container_net_verdict(why.clone(), Some(Ok(ok))),
            why.unwrap()
        );
    }

    #[test]
    fn the_report_has_every_key_and_judges_the_socket_dir() {
        saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let run = dir.path().join("r");
        eitri::fs::create_dir(b, &run).unwrap();
        eitri::fs::set_permissions(b, &run, std::fs::Permissions::from_mode(0o700)).unwrap();
        let uid = rustix::process::geteuid().as_raw();
        let p = |s: &str| dir.path().join(s).to_string_lossy().into_owned();
        let env = Env::new(
            &[
                (stig::SYSTEM_RUNTIME_VAR, &p("r")),
                ("DRGNX_DATA_DIR", &p("d")),
                (stig::Xdg::State.var(), &p("s")),
                (stig::HOME_VAR, &p("h")),
            ],
            uid,
        );
        let sock_dir = paths::socket_path(b, &env).parent().unwrap().to_path_buf();
        eitri::fs::create_dir_all(b, &sock_dir).unwrap();
        eitri::fs::set_permissions(b, &sock_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let v = report(b, &env, Path::new("/opt/drgnx"), None, &working());
        assert_eq!(v["binary"]["path"], "/opt/drgnx");
        assert_eq!(v["binary"]["commit"], crate::version::commit());
        assert_eq!(v["binary"]["test_hooks"], cfg!(feature = "test-hooks"));
        assert_eq!(v["socket_dir"]["mode"], "0700");
        assert_eq!(v["socket_dir"]["ok"], true);
        assert!(v["sqlite"].as_str().unwrap().starts_with("3."));
        assert_eq!(v["sqlite_wal_fixed"], true);
        assert!(text(&v, &working()).contains("WAL-reset bug fixed"));
        assert_eq!(v["job_agents"], JOB_AGENTS);
        // the agent kit: nothing set up in the empty home, so the hint
        assert!(
            text(&v, &working()).contains("drgnx agents setup"),
            "{}",
            v["agents"]
        );
        // which way a file the hub writes and runs is kept from ETXTBSY: the probe's answer, in both forms
        assert_eq!(v["exe_mode"], hlaup::mode().name());
        assert!(text(&v, &working()).contains("files run after writing: "));
        assert!(!text(&v, &working()).contains("writing: ?"));
        assert!(v.get("running").is_none());
        // too open: not ok
        eitri::fs::set_permissions(b, &sock_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let open = report(b, &env, Path::new("/b"), None, &working());
        assert_eq!(open["socket_dir"]["ok"], false);
        assert_eq!(open["socket_dir"]["mode"], "0755");
        let up = report(b,
            &env,
            Path::new("/b"),
            Some(Running {
                pid: 7,
                commit: Some("abc".into()),
                gateway: Some(
                    json!({"port": 4100, "registrations": 2, "requests": 9, "providers": 3,
                    "keys_held": ["openrouter"],
                    "warnings": [{"provider": "lan", "text": "lan's key travels in clear text over http://192.0.2.10; use https"}]}),
                ),
                store: Some(json!({"schema": 6, "writer": "not-ready", "writes": 0,
                    "failed": "work.db: cannot make the schema: x", "instance": "i1", "rebuilt": "{\"from\":19}"})),
                watch: Some(watch_json()),
                pressure: Some(json!([{"store": "code/ab.db", "state": "elevated",
                    "why": "commits take 400 ms", "since_s": 40}])),
                degraded: Some(json!([{"part": "runners/local", "kind": "probe-down",
                    "why": "the probe failed: jobs are admitted by count"}])),
                deny_list: Some(json!({"state": "bypassed", "holds": "good-entries", "mark": "ab",
                    "problem": "personal-notes-deny.json: entry 2: the kind is not file, folder or glob"})),
                browser: crate::browser::resolve::Hub::None,
            }),
            &working(),
        );
        assert_eq!(up["degraded"][0]["part"], "runners/local");
        assert_eq!(up["degraded"][0]["kind"], "probe-down");
        // a bypass is said as long as it lasts, and a stopped search names the way out
        let said = text(&up, &working());
        assert!(said.contains("the search goes on past a problem") && said.contains("entry 2"), "{said}");
        let stopped = json!({"state": "stopped", "problem": "personal-notes-deny.json: not JSON"});
        let said = deny_list_line(&stopped);
        assert!(said.contains("the search is stopped") && said.contains("bypass-deny"), "{said}");
        assert_eq!(deny_list_line(&Value::Null), "");
        assert_eq!(up["watch"], watch_json());
        assert_eq!(up["pressure"][0]["state"], "elevated");
        assert_eq!(up["pressure"][0]["since_s"], 40);
        for (k, want) in [
            ("schema", json!(6)),
            ("writer", json!("not-ready")),
            ("failed", json!("work.db: cannot make the schema: x")),
            ("instance", json!("i1")),
            ("rebuilt", json!("{\"from\":19}")),
            ("warnings", json!([])),
        ] {
            assert_eq!(up["store"][k], want, "{k}");
        }
        assert_eq!(
            up["store"]["deny_list"],
            json!({"opted_in": 0, "warnings": []})
        );
        let lines = store_lines(&up["store"]);
        assert!(lines.contains("cannot make the schema: x"), "{lines}");
        assert!(
            lines.contains("made again ({\"from\":19}, instance i1)"),
            "{lines}"
        );
        assert_eq!(up["running"], json!({"pid": 7, "commit": "abc"}));
        // the gateway's ids and warnings only, never its traffic
        assert_eq!(
            up["gateway"],
            json!({"port": 4100, "registrations": 2, "providers": 3, "keys_held": ["openrouter"],
                   "warnings": [{"provider": "lan", "text": "lan's key travels in clear text over http://192.0.2.10; use https"}]})
        );
        assert!(open.get("gateway").is_none());
    }).unwrap();
    }

    /// `doctor` only reads: with no hub running, a `settings.el` of an earlier install and a `settings.toml` beside it
    /// stay byte for byte, and nothing is added to or taken from the config folder (the install migration is the
    /// hub's start, never the doctor's).
    #[test]
    fn the_doctor_leaves_the_settings_files_as_they_are() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let p = |s: &str| dir.path().join(s).to_string_lossy().into_owned();
            let env = Env::new(
                &[
                    (stig::SYSTEM_RUNTIME_VAR, &p("r")),
                    ("DRGNX_DATA_DIR", &p("d")),
                    (stig::Xdg::State.var(), &p("s")),
                    (stig::HOME_VAR, &p("h")),
                ],
                rustix::process::geteuid().as_raw(),
            );
            let config = paths::config_dir(&env);
            eitri::fs::create_dir_all(b, &config).unwrap();
            let el = "(settings :version 1 (drgnx-agents-silent-after 5))\n";
            let toml = "[work]\nonly-user-closes = true\n";
            eitri::replace_file(b, &config.join("settings.el"), el.as_bytes()).unwrap();
            eitri::replace_file(b, &config.join("settings.toml"), toml.as_bytes()).unwrap();
            let listing = || {
                let mut names: Vec<String> = eitri::fs::read_dir(b, &config)
                    .unwrap()
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                names
            };
            let before = listing();
            assert_eq!(doctor(b, &env, true), 0);
            assert_eq!(listing(), before);
            let read = |name: &str| eitri::read_string(b, &config.join(name), 1 << 20).unwrap();
            assert_eq!(read("settings.el"), el);
            assert_eq!(read("settings.toml"), toml);
        })
        .unwrap();
    }

    /// The kit is judged against the install's stable path, not against the path of the version that runs the doctor:
    /// a kit set up with the stable path is current whichever version answers.
    #[test]
    fn the_doctor_calls_a_kit_with_the_stable_path_current_from_any_version() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let p = |s: &str| dir.path().join(s).to_string_lossy().into_owned();
            let env = Env::new(
                &[
                    (stig::SYSTEM_RUNTIME_VAR, &p("r")),
                    ("DRGNX_DATA_DIR", &p("d")),
                    (stig::Xdg::State.var(), &p("s")),
                    (stig::HOME_VAR, &p("h")),
                ],
                rustix::process::geteuid().as_raw(),
            );
            let stable = crate::update::links::layout_of(&env).stable();
            let s = crate::agents_kit::setup::Setup {
                kind: crate::agents_kit::setup::Kind::Zed,
                scope: crate::agents_kit::setup::Scope::User,
                home: p("h").into(),
                bin: stable,
                code: Vec::new(),
            };
            let plan = crate::agents_kit::setup::plan(b, &s).unwrap();
            crate::agents_kit::setup::apply(b, &plan).unwrap();
            let running_version = Path::new("/data/versions/abc-1/bin/drgnx");
            let v = report(b, &env, running_version, None, &working());
            let lines = v["agents"].to_string();
            assert!(lines.contains("zed in your user files: current"), "{lines}");
        })
        .unwrap();
    }

    #[test]
    fn rfc3339_reads_back_what_the_log_writes() {
        for secs in [0, 86_399, 19_782 * 86_400 + 3_661, 1_800_000_000] {
            assert_eq!(parse_rfc3339(&stund::rfc3339(secs)), Some(secs));
        }
        assert_eq!(parse_rfc3339("yesterday"), None);
    }

    /// The store section from files alone: a big WAL, a stale backup and a bad opt-in file.
    #[test]
    fn the_store_section_warns_from_files() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let (data, home, config) = (
                dir.path().join("d"),
                dir.path().join("h"),
                dir.path().join("c"),
            );
            eitri::fs::create_dir_all(b, data.join("backup")).unwrap();
            eitri::fs::create_dir_all(b, home.join("org")).unwrap();
            eitri::fs::create_dir_all(b, &config).unwrap();
            eitri::fs::write(b, data.join("work.db"), b"x").unwrap();
            let wal = eitri::create_exclusive(b, &data.join("work.db-wal"), 0o666)
                .map_err(std::io::Error::from)
                .unwrap();
            wal.set_len(WAL_WARN + (1 << 20)).unwrap();
            eitri::fs::write(b, data.join("backup/work-20200101.db"), b"x").unwrap();
            // an opt-in file anyone can write is refused with a warning
            let allow = config.join("personal-notes-allow.json");
            eitri::fs::write(b, &allow, "[]").unwrap();
            eitri::fs::set_permissions(b, &allow, std::fs::Permissions::from_mode(0o666)).unwrap();
            let path = |p: &Path| p.to_string_lossy().into_owned();
            let env = Env::new(
                &[
                    ("DRGNX_DATA_DIR", &path(&data)),
                    ("DRGNX_CONFIG_DIR", &path(&config)),
                    (stig::HOME_VAR, &path(&home)),
                ],
                1000,
            );
            let mut v = json!({});
            let long_after = now_secs() + 3 * 86_400;
            store_files(b, &env, &mut v, long_after);
            let s = &v["store"];
            let w = s["warnings"].to_string();
            assert!(w.contains("close idle editors"), "{w}");
            assert!(w.contains("hours old"), "{w}");
            assert!(
                w.contains("writable") || w.contains("personal-notes-allow"),
                "{w}"
            );
            assert!(w.contains("nothing is removed from the work graph"), "{w}");
            assert!(s.get("copies").is_none());
            assert_eq!(s["deny_list"]["opted_in"], 0);
            assert!(s["backup_age_s"].as_u64().unwrap() > BACKUP_STALE);
            // no work.db and no hub: no section
            let mut none = json!({});
            let empty = Env::new(&[("DRGNX_DATA_DIR", &path(&dir.path().join("none")))], 1000);
            store_files(b, &empty, &mut none, 0);
            assert!(none.get("store").is_none());
        })
        .unwrap();
    }

    /// `doctor` names the NOCOW flag of each derived store file: set on a store made by this binary, not set on one that an
    /// older binary made (copy-on-write until the store is made again), nothing for a source store. The folder is the
    /// test binary's own (the build's disk: btrfs on the desktop's check container, any file system elsewhere, where the
    /// flag is `null`).
    #[test]
    fn the_store_section_tells_the_nocow_flag_of_each_derived_store_file() {
        saman::entry(|b| {
            let here = std::env::current_exe().unwrap();
            let dir = tempfile::tempdir_in(here.parent().unwrap()).unwrap();
            let path = |p: &Path| p.to_string_lossy().into_owned();
            let (data, state) = (dir.path().join("d"), dir.path().join("s"));
            eitri::fs::create_dir_all(b, &data).unwrap();
            let env = Env::new(
                &[
                    ("DRGNX_DATA_DIR", &path(&data)),
                    (stig::Xdg::State.var(), &path(&state)),
                ],
                1000,
            );
            eitri::fs::write(b, data.join("work.db"), b"x").unwrap();
            let code = paths::state_dir(&env).join("code");
            eitri::fs::create_dir_all(b, &code).unwrap();
            let install = urdr::schema::Install {
                commit: "c0",
                backup_root: data.join("scratch-backup"),
                by: urdr::schema::By::HubStart,
                log: urdr::schema::Log::default(),
            };
            // one made by this binary, one by an older one (plain, copy-on-write)
            let (made, older) = (code.join("made.db"), code.join("older.db"));
            let (conn, opened) =
                urdr::schema::open(b, &hrafn::schema::SCHEMA_CHAIN, &made, &install).unwrap();
            let _kept = conn.unwrap_or_else(|| panic!("{opened:?}"));
            eitri::create_new(b, &older, 0o600).unwrap();
            let probe = data.join("probe");
            eitri::create_new(b, &probe, 0o600).unwrap();
            let on_btrfs = eitri::nocow_of(b, &probe).unwrap().is_some();
            let mut v = json!({});
            store_files(b, &env, &mut v, 0);
            let listed = v["store"]["nocow"].as_array().unwrap();
            let flag_of = |p: &Path| {
                listed
                    .iter()
                    .find(|e| e["path"] == path(p))
                    .unwrap_or_else(|| panic!("{} not listed: {listed:?}", p.display()))["nocow"]
                    .clone()
            };
            assert_eq!(
                flag_of(&made),
                if on_btrfs { json!(true) } else { json!(null) }
            );
            assert_eq!(
                flag_of(&older),
                if on_btrfs { json!(false) } else { json!(null) }
            );
            assert!(
                listed.iter().all(|e| e["file"] != "work.db"),
                "a source store is not listed: {listed:?}"
            );
        })
        .unwrap();
    }

    #[test]
    fn a_missing_socket_dir_is_fine_until_the_first_start() {
        saman::entry(|b| {
            let env = Env::new(
                &[
                    (stig::Xdg::State.var(), "/nonexistent/s"),
                    (stig::HOME_VAR, "/nonexistent/h"),
                ],
                1000,
            );
            let v = report(b, &env, Path::new("/b"), None, &working());
            assert_eq!(v["socket_dir"]["ok"], true);
            assert!(v["socket_dir"]["mode"].is_null());
        })
        .unwrap();
    }

    /// The text has the line of an editor that fails, and nothing for one that works.
    #[test]
    fn doctor_prints_the_line_of_the_editor() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let home = d.path().to_string_lossy().into_owned();
            let env = Env::new(&[(stig::HOME_VAR, &home)], 1000);
            let mut v = report(b, &env, Path::new("/b"), None, &working());
            v["editor"] = json!({"state": "works"});
            let fine = text(&v, &working());
            v["editor"] = json!({"state": "fails", "line": "WARNING: libxkbcommon.so.0"});
            let said = text(&v, &working());
            assert_eq!(said.replace("\nWARNING: libxkbcommon.so.0", ""), fine);
            assert_ne!(said, fine);
        })
        .unwrap();
    }

    /// `commands` names a missing link, a foreign file and a bin folder that is not in `PATH`, each with its fix; it
    /// reads only (the doctor makes no link).
    #[test]
    fn doctor_names_the_command_links_and_a_missing_path_entry() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let p = |s: &str| d.path().join(s).to_string_lossy().into_owned();
            let env = Env::new(
                &[
                    ("DRGNX_DATA_DIR", &p("data")),
                    (stig::HOME_VAR, &p("home")),
                    ("PATH", "/usr/bin"),
                ],
                1000,
            );
            let layout = crate::update::links::layout_of(&env);
            eitri::fs::create_dir_all(b, layout.version("v1").join("bin")).unwrap();
            let program = layout
                .version("v1")
                .join("bin")
                .join(crate::update::swap::OLD_PROGRAM);
            eitri::fs::write(b, program, "x").unwrap();
            crate::update::swap::swap(b, &layout, "v1").unwrap();
            let bin = d.path().join("home/.local/bin");
            let c = commands_section(b, &env);
            assert_eq!(c["links"][0]["state"], "missing", "{c}");
            assert_eq!(c["on_path"], false);
            let line = format!("export PATH=\"{}:$PATH\"", bin.display());
            let said: Vec<&str> = c["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            assert!(said.iter().any(|w| w.contains(&line)), "{said:?}");
            assert!(said.iter().any(|w| w.contains("ln -sfn")), "{said:?}");
            assert!(
                !eitri::fs::present(b, bin.join(crate::update::swap::OLD_PROGRAM)),
                "read only"
            );
            // a file that is not ours is named foreign, with the fix
            eitri::fs::create_dir_all(b, &bin).unwrap();
            eitri::fs::write(b, bin.join(crate::update::swap::OLD_PROGRAM), "mine").unwrap();
            let c = commands_section(b, &env);
            assert_eq!(c["links"][0]["state"], "foreign", "{c}");
            assert!(
                c["links"][0]["fix"]
                    .as_str()
                    .unwrap()
                    .starts_with("ln -sfn")
            );
            // our link, and the folder in PATH: nothing to say
            eitri::fs::remove_file(b, bin.join(crate::update::swap::OLD_PROGRAM)).unwrap();
            crate::update::links::ensure(b, &env, &layout).unwrap();
            let on = Env::new(
                &[
                    ("DRGNX_DATA_DIR", &p("data")),
                    (stig::HOME_VAR, &p("home")),
                    ("PATH", &bin.to_string_lossy()),
                ],
                1000,
            );
            let c = commands_section(b, &on);
            assert_eq!(c["links"][0]["state"], "ours", "{c}");
            assert_eq!(c["warnings"].as_array().unwrap().len(), 0, "{c}");
        })
        .unwrap();
    }

    fn working() -> Check {
        Check {
            backend: gleipnir::BackendKind::Bwrap,
            program: Some("/usr/bin/bwrap".into()),
            version: Some("0.12.0".into()),
            ok: true,
            reason: None,
            fix: None,
            layers: Some(gleipnir::LayersReport {
                landlock_abi: 10,
                landlock: "enforced".into(),
                seccomp: true,
                no_new_privs: true,
                new_session: true,
                relay: true,
                seatbelt: false,
                browser: false,
            }),
            landlock_abi: 10,
            container: false,
            stderr: None,
            late: false,
        }
    }

    fn broken() -> Check {
        Check {
            ok: false,
            backend: gleipnir::BackendKind::None,
            reason: Some(
                "AppArmor restricts unprivileged user namespaces (Ubuntu 23.10 and later)".into(),
            ),
            fix: Some("load the profile".into()),
            layers: None,
            ..working()
        }
    }

    fn report_of(b: &saman::Blocking, c: &Check) -> Value {
        let env = Env::new(&[(stig::HOME_VAR, "/nonexistent/h")], 1000);
        report(b, &env, Path::new("/b"), None, c)
    }

    fn found(source: crate::browser::resolve::Source) -> crate::browser::resolve::Found {
        crate::browser::resolve::Found {
            path: "/usr/bin/chrome-headless-shell".into(),
            kind: crate::browser::resolve::Kind::HeadlessShell,
            version: Some("157.0.8103.38".into()),
            source,
        }
    }

    #[test]
    fn a_removed_pack_is_said_removed_not_not_built() {
        let lines = pack_lines(&json!([
            {"pack": "go", "built": false, "removed": true},
            {"pack": "java", "built": false, "why": "no lock"},
            {"pack": "c", "built": true}
        ]));
        assert!(lines.contains("pack go removed by you; `drgnx packs install go` to get it back"));
        assert!(lines.contains("pack java not built (no lock)"));
        // the command that builds it, once, after the packs
        assert_eq!(
            lines.matches("`drgnx packs install` builds").count(),
            1,
            "{lines}"
        );
        assert!(!lines.contains("pack c"));
    }

    #[test]
    fn the_report_names_the_browser_the_hub_answered_and_not_its_own_lookup() {
        use crate::browser::resolve::{Hub, NotFound, Source};
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let p = |s: &str| dir.path().join(s).to_string_lossy().into_owned();
            let env = Env::new(
                &[
                    (stig::SYSTEM_RUNTIME_VAR, &p("r")),
                    ("DRGNX_DATA_DIR", &p("d")),
                    (stig::Xdg::State.var(), &p("s")),
                    (stig::HOME_VAR, &p("h")),
                ],
                rustix::process::geteuid().as_raw(),
            );
            let up = |browser| Running {
                pid: 7,
                commit: None,
                gateway: None,
                store: None,
                watch: None,
                pressure: None,
                degraded: None,
                deny_list: None,
                browser,
            };
            let said = |hub: Option<Hub>| {
                report(b, &env, Path::new("/b"), hub.map(up), &working())["browser"].clone()
            };
            // the hub found one on its login shell's PATH: that is the answer, whatever this process's PATH holds
            let hub = said(Some(Hub::Answered(Ok(found(Source::System)))));
            assert_eq!(hub["found"]["path"], "/usr/bin/chrome-headless-shell");
            assert_eq!(hub["from"], "the hub");
            // the hub found none: the fix is its, and no local lookup fills the gap
            let none = said(Some(Hub::Answered(Err(NotFound {
                fix: "install one".into(),
            }))));
            assert!(none["found"].is_null());
            assert_eq!(none["fix"], "install one");
            assert_eq!(none["from"], "the hub");
            // a hub that did not answer is said so, never replaced by a guess
            let silent = said(Some(Hub::Silent("too slow".into())));
            assert!(silent["found"].is_null());
            assert!(silent["fix"].as_str().unwrap().contains("too slow"));
            // no hub: the local lookup, and the report says so
            assert_eq!(said(None)["from"], "no hub: from this shell's PATH");
        })
        .unwrap();
    }

    #[test]
    fn browser_section_shape() {
        use crate::browser::resolve::{NotFound, Source};
        let now = parse_rfc3339("2026-11-04T00:00:00Z").unwrap();
        let ok = browser_section(
            &Ok(found(Source::System)),
            &working(),
            Some(4100),
            None,
            true,
            now,
        );
        assert_eq!(ok["tier"], "full");
        assert_eq!(ok["verdict"], "full tier: Mode A");
        assert_eq!(ok["modes"], json!(["A"]));
        assert_eq!(ok["cap"], "systemd");
        assert_eq!(ok["landlock_abi"], 10);
        assert_eq!(ok["found"]["kind"], "headless-shell");
        assert!(ok["last_check"].is_null());
        assert_eq!(ok["age_warning"], false);
        assert_eq!(ok["proxy_refusals"].as_array().unwrap().len(), 4);
        // ABI 8: refused, with the fix, and no mode
        let old = Check {
            landlock_abi: 8,
            ..working()
        };
        let v = browser_section(
            &Err(NotFound {
                fix: "install one".into(),
            }),
            &old,
            None,
            None,
            false,
            now,
        );
        assert!(
            v["verdict"]
                .as_str()
                .unwrap()
                .starts_with("refused: Landlock ABI 8 < 9 (fix")
        );
        assert_eq!(v["modes"], json!([]));
        assert!(v["found"].is_null());
        assert_eq!(v["fix"], "install one");
        assert_eq!(v["cap"], "none");
        // the other tiers
        let tier = |backend| {
            let c = Check {
                backend,
                ..working()
            };
            let v = browser_section(&Ok(found(Source::System)), &c, None, None, true, now);
            (
                v["tier"].as_str().unwrap().to_owned(),
                v["verdict"].as_str().unwrap().to_owned(),
            )
        };
        assert_eq!(
            tier(gleipnir::BackendKind::Reduced),
            ("reduced".into(), "reduced tier: not yet (phase 2)".into())
        );
        assert_eq!(
            tier(gleipnir::BackendKind::Seatbelt),
            ("macos".into(), "macOS: not yet".into())
        );
        assert_eq!(
            tier(gleipnir::BackendKind::None),
            ("none".into(), "none: no sandbox".into())
        );
        // a download more than 28 days old warns, 28 days exactly does not
        let released = |d: &str| Source::Downloaded { released: d.into() };
        let age = |d: &str| {
            browser_section(&Ok(found(released(d))), &working(), None, None, true, now)["age_warning"].clone()
        };
        assert_eq!(age("2026-10-07"), false);
        assert_eq!(age("2026-10-06"), true);
        assert_eq!(age("2026-11-03"), false);
    }

    #[test]
    fn proxy_refusals_all_hold() {
        let all = proxy_refusals(4100);
        let targets: Vec<&str> = all.iter().map(|r| r["target"].as_str().unwrap()).collect();
        assert_eq!(
            targets,
            [
                "host.drgnx.internal:1",
                "example.com:22",
                "169.254.169.254:80",
                "host.drgnx.internal:4100"
            ]
        );
        for r in &all {
            assert_eq!(r["refused"], true, "{r}");
        }
    }

    #[test]
    fn the_doctor_names_a_server_that_does_not_fit() {
        let languages = skald::builtin::opened();
        let fits = servers_section(&languages, Some((64 * 1024, 32 * 1024)));
        assert_eq!(server_lines(&fits), "");
        let tight = servers_section(&languages, Some((64 * 1024, 100)));
        assert!(
            server_lines(&tight).contains("rust-analyzer of the pack rust"),
            "{tight}"
        );
    }

    #[test]
    fn sandbox_section_shape() {
        saman::entry(|b| {
        let v = report_of(b, &working());
        assert_eq!(
            v["sandbox"],
            json!({
                "backend": "bwrap", "version": "0.12.0", "ok": true, "reason": null, "fix": null,
                "landlock_abi": 10, "in_use": true, "pins_note": null,
            })
        );
        let v = report_of(b, &broken());
        assert_eq!(v["sandbox"]["backend"], "none");
        assert_eq!(v["sandbox"]["ok"], false);
        assert!(
            v["sandbox"]["reason"]
                .as_str()
                .unwrap()
                .starts_with("AppArmor")
        );
        assert_eq!(v["sandbox"]["fix"], "load the profile");
        assert_eq!(v["sandbox"]["in_use"], true);
        assert_eq!(
            sandbox_line(&working()),
            "job sandbox backend: bwrap 0.12.0 works here (Landlock ABI 10, seccomp)"
        );
        assert_eq!(
            sandbox_line(&broken()),
            "job sandbox backend: not available here: AppArmor restricts unprivileged user namespaces (Ubuntu 23.10 and later) \u{2014} load the profile"
        );
    }).unwrap();
    }

    /// The doctor's sandbox line adds that pins cannot hold on the reduced tier, and only there (the note itself is
    /// `dromi`'s: `sandbox_settings::pins_note`).
    #[test]
    fn the_sandbox_line_says_the_reduced_tier_cannot_pin() {
        let check = |backend| Check {
            backend,
            ok: true,
            ..Check::failed(String::new(), None)
        };
        for b in [
            gleipnir::BackendKind::Bwrap,
            gleipnir::BackendKind::Seatbelt,
            gleipnir::BackendKind::None,
        ] {
            assert!(!sandbox_line(&check(b)).contains("cannot pin"), "{b:?}");
        }
        let note = crate::sandbox_settings::REDUCED_CANNOT_PIN;
        let line = sandbox_line(&check(gleipnir::BackendKind::Reduced));
        assert!(
            line.starts_with("job sandbox backend: reduced works here"),
            "{line}"
        );
        assert!(line.ends_with(&format!("; {note}")), "{line}");
    }

    /// Every session starts in the sandbox, so the doctor says so in the job-agents line whatever the check found, and
    /// the sandbox line itself says only what works here.
    #[test]
    fn sandbox_line_says_what_works_and_agents_line_says_they_run_in_it() {
        saman::entry(|b| {
            let seatbelt = Check {
                backend: gleipnir::BackendKind::Seatbelt,
                version: None,
                layers: Some(gleipnir::LayersReport::seatbelt()),
                ..working()
            };
            for c in [
                working(),
                broken(),
                seatbelt,
                Check::failed("x".into(), None),
            ] {
                let line = sandbox_line(&c);
                let section = report_of(b, &c)["sandbox"].clone();
                let text = text(&report_of(b, &c), &c);
                assert!(line.starts_with("job sandbox backend: "), "{line}");
                assert_eq!(section["in_use"], true, "{section}");
                assert!(
                    text.contains(&format!("job agents: {JOB_AGENTS}")),
                    "{text}"
                );
            }
            assert!(!sandbox_line(&working()).contains("phase 6"));
        })
        .unwrap();
    }

    /// Review m2: a hub that refuses keys (on macOS, started under a debugger) says why in `doctor` and `status`.
    #[test]
    fn a_hub_that_refuses_keys_says_so() {
        saman::entry(|b| {
        let env = Env::new(
            &[
                (stig::Xdg::State.var(), "/nonexistent/s"),
                (stig::HOME_VAR, "/nonexistent/h"),
            ],
            1000,
        );
        let why = "cannot deny debuggers the hub: Operation not permitted (os error 1)";
        let up = report(b,
            &env,
            Path::new("/b"),
            Some(Running {
                pid: 7,
                commit: None,
                gateway: Some(
                    json!({"port": 4100, "registrations": 0, "providers": 0, "keys_refused": why}),
                ),
                store: None,
                watch: None,
                pressure: None,
                degraded: None,
                deny_list: None,
                browser: crate::browser::resolve::Hub::None,
            }),
            &working(),
        );
        assert_eq!(up["gateway"]["keys_refused"], why);
        let line = format!("keys: refused, this hub cannot protect keys: {why}");
        assert!(text(&up, &working()).contains(&line));
        let s = summary(
            &json!({"pid": 5, "socket": "/s", "runtime": {"commit": "c1"},
                                "gateway": {"keys_refused": why}, "job_agents": JOB_AGENTS}),
        );
        assert!(s.contains(&line), "{s}");
        // a hub that takes keys: no such key, no such line
        let fine = report(b,
            &env,
            Path::new("/b"),
            Some(Running {
                pid: 7,
                commit: None,
                gateway: Some(json!({"port": 4100, "registrations": 0, "providers": 0})),
                store: None,
                watch: None,
                pressure: None,
                degraded: None,
                deny_list: None,
                browser: crate::browser::resolve::Hub::None,
            }),
            &working(),
        );
        assert!(fine["gateway"].get("keys_refused").is_none());
        assert!(!text(&fine, &working()).contains("keys: refused"));
    }).unwrap();
    }

    fn watch_json() -> Value {
        json!({"max_user_watches": 132648, "projects": [
            {"root": "/p/a", "watched": 410},
            {"root": "/p/b", "watched": 0,
             "error": "the inotify watch limit is spent (ENOSPC; raise fs.inotify.max_user_watches): x"}]})
    }

    #[test]
    fn the_watch_row_names_an_unwatched_project() {
        let l = watch_lines(&watch_json());
        assert!(l.contains("410 directories in 2 projects"), "{l}");
        assert!(l.contains("132648"), "{l}");
        assert!(l.contains("/p/b runs unwatched"), "{l}");
        assert!(l.contains("ENOSPC"), "{l}");
        assert!(!l.contains("/p/a runs unwatched"), "{l}");
        // no hub, no row
        assert_eq!(watch_lines(&Value::Null), "");
    }

    #[test]
    fn doctor_names_a_refused_store_and_its_fix() {
        let rows = json!([
            {"file": "work.db", "outcome": "refused", "from": 99, "to": 20, "why": "NewerSource"},
            {"file": "runtime.db", "outcome": "rebuilt", "from": 6, "to": 7, "why": "BelowBase",
             "backup": "/d/backup/pre-abc/hub/runtime.db"},
            {"file": "code.db", "outcome": "migrated", "from": 13, "to": 14},
        ]);
        let t = outcome_lines(rows.as_array().unwrap());
        assert!(
            t.contains("work.db: refused (found 99, this binary makes 20"),
            "{t}"
        );
        assert!(t.contains("drgnx update --back"), "{t}");
        assert!(t.contains("drgnx store reset work.db"), "{t}");
        assert!(
            t.contains("runtime.db: rebuilt from 6 to 7")
                && t.contains("/d/backup/pre-abc/hub/runtime.db"),
            "{t}"
        );
        assert!(t.contains("code.db: migrated from 13 to 14"), "{t}");
        assert_eq!(outcome_lines(&[]), "");
    }

    /// A store that must be there and is not: the line names the file that is missing, and never the command that would
    /// make an empty store in its place.
    #[test]
    fn a_missing_store_is_named_and_no_reset_is_offered() {
        let why = urdr::schema::RefuseWhy::Missing("/d/stores/streams.2/seal.key".into());
        let rows = json!([{"file": "streams.db", "outcome": "refused", "from": null, "to": 6, "why": format!("{why:?}")}]);
        let t = outcome_lines(rows.as_array().unwrap());
        assert!(t.contains("/d/stores/streams.2/seal.key"), "{t}");
        assert!(t.contains("missing or empty"), "{t}");
        assert!(t.contains("drgnx update --back"), "{t}");
        assert!(!t.contains("store reset"), "{t}");

        // no way back with no jobs store: the line never names one
        let why = urdr::schema::RefuseWhy::Missing("/d/hub/jobs.db".into());
        let rows = json!([{"file": "jobs.db", "outcome": "refused", "from": null, "to": 6, "why": format!("{why:?}")}]);
        let t = outcome_lines(rows.as_array().unwrap());
        assert!(t.contains("store restore jobs.db"), "{t}");
        assert!(!t.contains("update --back"), "{t}");
    }

    // the update, `store` and the hub agree on where a store is: each schema of a kept store gives the place of number 0
    #[test]
    fn every_kept_store_has_its_place_from_the_owner_of_the_paths() {
        use runstav::stores::Kind;
        use urdr::schema::{Class, Place, Root};
        let mut kinds: Vec<Kind> = urdr::schema::all()
            .filter(|s| s.class != Class::Derived)
            .map(|s| match s.place {
                Place::One(root, rel) => Kind::placed(root == Root::Data, rel)
                    .unwrap_or_else(|| panic!("{} has no kind in runstav::stores", s.file)),
                Place::Pattern(..) => panic!("{}: a kept store is one file", s.file),
            })
            .collect();
        kinds.sort();
        assert_eq!(kinds, Kind::ALL);
    }

    // after a roll back the streams' store is newer than the hub: a reset or a way back would cost the history of edits, so
    // neither is named
    #[test]
    fn a_streams_store_of_a_newer_version_is_told_as_off_with_nothing_lost() {
        let row = |why: &str| json!([{"file": spor::SCHEMA_CHAIN.file, "outcome": "refused", "from": 7, "to": 6, "why": why}]);
        let t = outcome_lines(row("NewerSource").as_array().unwrap());
        assert!(t.contains("found 7, this binary reads 6"), "{t}");
        assert!(
            t.contains("off until an update to a version that knows"),
            "{t}"
        );
        assert!(t.contains("Nothing is lost"), "{t}");
        assert!(!t.contains("store reset") && !t.contains("--back"), "{t}");
        assert_eq!(t.trim().lines().count(), 1, "one line: {t}");
        // refused for another reason, it is told as every store is
        let t = outcome_lines(row("DiskFull").as_array().unwrap());
        assert!(t.contains("store reset"), "{t}");
        let notices = store_notices(&[runstav::methods::hub::StoreOutcome {
            file: spor::SCHEMA_CHAIN.file.into(),
            outcome: "refused".into(),
            from: Some(7),
            to: 6,
            why: Some("NewerSource".into()),
            backup: None,
        }]);
        let text = notices[0]["text"].as_str().unwrap();
        assert!(text.contains("off until an update"), "{text}");
    }

    /// A start where one store file is rebuilt (a derived one of a newer number) and one is refused (work.db, a source
    /// store, of a newer number): the real opens end in two outcomes, and each is one notice that names the file, the
    /// outcome and the reason.
    #[test]
    fn a_start_with_a_rebuilt_and_a_refused_store_sends_each_notice_once() {
        saman::entry(|b| {
            use urdr::schema::{By, Cfg, Install, Log, Schema, open_with};
            static DERIVED: Schema = Schema::once("n.db", || "create table t(x);".into());
            let dir = tempfile::tempdir().unwrap();
            let log = Log::default();
            let install = Install {
                commit: "test",
                backup_root: dir.path().join("backup"),
                by: By::HubStart,
                log: log.clone(),
            };
            let derived = dir.path().join("n.db");
            urdr::open_fixture(&derived)
                .unwrap()
                .execute_batch(
                    "create table meta(key text primary key, value text not null); \
                 insert into meta values ('schema', '9'); create table t(x);",
                )
                .unwrap();
            let (_c, opened) = open_with(b, &DERIVED, &derived, &install, Cfg::default()).unwrap();
            assert_eq!(opened.word(), "rebuilt", "{opened:?}");
            let work = dir.path().join("work.db");
            norn::schema::make_file(b, &work).unwrap();
            urdr::open_fixture(&work)
                .unwrap()
                .execute("update meta set value = '99' where key = 'schema'", [])
                .unwrap();
            let (none, opened) =
                open_with(b, &norn::schema::CHAIN, &work, &install, Cfg::default()).unwrap();
            assert!(none.is_none(), "{opened:?}");

            let notices = store_notices(&store_outcomes_of(log.outcomes()));
            assert_eq!(notices.len(), 2, "{notices:?}");
            let by_key =
                |key: &str| -> Vec<&Value> { notices.iter().filter(|n| n["key"] == key).collect() };
            let (rebuilt, refused) = (by_key("store-rebuilt"), by_key("store-refused"));
            assert_eq!((rebuilt.len(), refused.len()), (1, 1), "{notices:?}");
            let (r, f) = (rebuilt[0], refused[0]);
            assert_eq!(
                (r["file"].as_str(), r["outcome"].as_str()),
                (Some("n.db"), Some("rebuilt"))
            );
            let text = r["text"].as_str().unwrap();
            assert!(
                text.contains("n.db") && text.contains("rebuilt") && text.contains("Newer"),
                "{text}"
            );
            assert_eq!(
                (f["file"].as_str(), f["outcome"].as_str()),
                (Some("work.db"), Some("refused"))
            );
            let text = f["text"].as_str().unwrap();
            assert!(
                text.contains("work.db")
                    && text.contains("refused")
                    && text.contains("NewerSource"),
                "{text}"
            );
            // a store that was only migrated or kept says nothing
            assert!(store_notices(&[]).is_empty());
        })
        .unwrap();
    }

    /// [D] pure: each reduced part has its line in the text, as the guide says of `ratatoskr status`; none has none
    #[test]
    fn the_summary_says_each_reduced_part_with_why() {
        let base = json!({"pid": 5, "socket": "/s", "runtime": {"commit": "c1"}, "job_agents": ""});
        let mut v = base.clone();
        v["degraded"] = json!([
            {"part": "runners", "kind": "store-missing", "why": "jobs.db was missing"},
            {"part": "runners/local", "kind": "jobs-off", "why": "paused by user"},
        ]);
        let s = summary(&v);
        for line in [
            "runners: jobs.db was missing",
            "runners/local: paused by user",
        ] {
            assert!(s.lines().any(|l| l == line), "{line}: {s}");
        }
        assert!(!summary(&base).contains("runners"), "{}", summary(&base));
    }

    #[test]
    fn the_summary_names_pid_commit_and_job_agents() {
        // an older hub's `backend` is not shown: no hub runs one any more
        let s = summary(&json!({
            "pid": 5, "socket": "/s", "runtime": {"commit": "c1"},
            "backend": {"state": "running", "pid": 9}, "job_agents": JOB_AGENTS,
        }));
        assert!(s.contains("pid 5, commit c1, socket /s"), "{s}");
        assert!(!s.contains("backend"), "{s}");
        assert!(s.contains("every session runs in the job sandbox"), "{s}");
    }
}
