//! `ratatoskr runner …`: the runners, from a terminal. A user client of the running hub (`ensure`d
//! first): one call each, so the checks are the hub's.
//!
//! ```text
//! runner list [--json]
//! runner add HOST --trust mine|my-cloud|shared [--name N] [--role dedicated|shared]
//!                 [--accept all|heavy] [--root DIR] [--prefix P] [--allow-own-account] [--allow-admin]
//!                 [--reserve-mib N] [--reserve-threads N] [--away-reserve-mib N]
//!                 [--dedicated-reserve-mib N] [--dedicated-reserve-threads N] [--io-pct N]
//! runner check NAME | bench NAME | unbench NAME
//! runner pause NAME | resume NAME           (no new job there, health checks wait; `local` is this machine)
//! runner upgrade NAME   (the hub's own bundle copied and `serve` started from it; every link does this too)
//! runner trust NAME mine|my-cloud|shared
//! runner profile NAME [--role dedicated|shared] [--reserve-mib N] [--reserve-threads N] [--away-reserve-mib N]
//!                 [--dedicated-reserve-mib N] [--dedicated-reserve-threads N] [--island CPUS] [--io-pct N]
//!                 [--battery-ok on|off]
//!                 (a role, reserve or battery change is applied at once, with no restart; the reserves are the machine's
//!                 `jobs.sizing` keys: these flags write them, for either role; `--battery-ok off`: no job starts there
//!                 on battery, on is the default)
//! runner switch [--battery-ok on|off] [--heavy-for SPAN] [--jobs on|off]
//!                                           (this machine's switches; `--jobs off`: no job runs here, every one goes to a runner)
//! runner feature NAME sandbox|udmabuf|render|build-net|kvm|ptrace|nested-containers on|off --project P   (a container feature for one project's jobs there)
//! runner remove NAME [--yes]
//! runner audit [--key K] [--job J] [--limit N] [--cursor C]   (the keys sent to jobs and read by them, oldest first, a page at a time; the answer's `next` is the next `--cursor`)
//! runner disk [NAME] [--json]               (each runner's disk: free, the quota, btrfs, per kind, every item)
//! runner reclaim NAME [--dry-run]           (its items past their kind's max-age, not pinned or in use, removed; the whole list and its total, a dry run paged)
//! runner pin NAME ID on|off                 (an item kept, or let go)
//! runner net [NAME] [--json]                (each runner's interfaces: kind, MTU, addresses with their class; notes)
//! runner top [NAME] [--every MS]            (live: the machine, its slots and jobs; redrawn until ended)
//! runner telemetry NAME [--since 1h] [--level runner|slot|reservation|job] [--ids A,B] [--step MS] [--json]
//!                                           (the stored history; --json for scripts)
//! runner cloud setup aws --regions R[,R…] --sizes S[,S…] [--hub ID]     (prints the role's policy; no hub call)
//! runner cloud setup gcp --project P [--member user:EMAIL] [--hub ID]   (prints the role and its binding; no hub call)
//! runner cloud cost | rotate-ca | off [--yes]
//! ```
//!
//! The output is plain text in 60 columns ([`format_list`]); a runner that is out of rotation shows its reason, and one
//! whose floor and reserve leave no room for jobs says so (after `add` and `profile` too, on stderr).
//! Exit 0 when the hub did it, 1 when it answered with an error (its text on stderr), 2 for arguments that do not parse.

use std::ffi::OsString;
use std::time::Duration;

use runstav::paths::Env;
use serde_json::{Value, json};

use crate::client::{Client, Process, Wait, is_change, moves_services};
use crate::supervise::ENSURE_TIMEOUT;

/// How long one quick call to the hub may take.
const CALL: Duration = Duration::from_secs(60);
/// How long the live view waits for a jobs service that starts again: each of its waits ends before that.
const COMES_BACK: Duration = Duration::from_secs(120);
/// How long `add`, `upgrade` and `check` may take: the bundle's copy, the pulls, the host's checks and the bench.
const ADD: Duration = Duration::from_secs(3600);

/// How long the call METHOD that a `runner` command makes may take.
fn within(method: &str) -> Duration {
    match method {
        "runners/add" | "runners/upgrade" | "runners/check" => ADD,
        _ => CALL,
    }
}

/// The width the list is wrapped to.
pub const WIDTH: usize = 60;

const TRUSTS: [&str; 3] = ["mine", "my-cloud", "shared"];
const ROLES: [&str; 2] = ["dedicated", "shared"];

/// The reserve flags that take a number, and the wire field each fills.
const RESERVE_FLAGS: [(&str, &str); 3] = [
    ("away-reserve-mib", "away_reserve_mib"),
    ("dedicated-reserve-mib", "dedicated_reserve_mib"),
    ("dedicated-reserve-threads", "dedicated_reserve_threads"),
];
const ACCEPTS: [&str; 2] = ["all", "heavy"];

#[derive(Debug, PartialEq, Eq)]
pub enum RunnerCommand {
    List {
        json: bool,
    },
    /// `disk`: one runner's disk or every runner's, as text ([`format_disk`]) or JSON.
    Disk {
        name: Option<String>,
        json: bool,
    },
    /// `net`: one runner's network facts or every runner's, as text ([`format_net`]) or JSON.
    Net {
        name: Option<String>,
        json: bool,
    },
    /// `top`: a runner's slots and jobs live, redrawn every EVERY_MS (0: the fastest the runner allows) until the user
    /// ends it ([`format_top`]).
    Top {
        name: Option<String>,
        every_ms: u64,
    },
    /// `telemetry`: a runner's stored history of LEVEL over the last SINCE_MS, in STEP_MS points, as JSON for scripts
    /// (or as a short text table).
    Telemetry {
        name: String,
        level: String,
        ids: Vec<String>,
        since_ms: u64,
        step_ms: u64,
        json: bool,
    },
    /// One call to the hub: its method and params.
    Call {
        method: &'static str,
        params: Value,
    },
    /// `remove`, which deletes a folder: without `--yes` it says what it would do.
    Remove {
        name: String,
        yes: bool,
    },
    /// `cloud setup aws`: the IAM policy the user creates for drgnx's role, printed (no hub call; drgnx never creates
    /// IAM itself).
    CloudSetupAws {
        hub: String,
        regions: Vec<String>,
        sizes: Vec<String>,
    },
    /// `cloud off`, which ends machines and deletes images: without `--yes` it says what it would do.
    CloudOff {
        yes: bool,
    },
    /// `cloud setup gcp`: the custom role and the `gcloud` commands that create and bind it, printed (no hub call).
    CloudSetupGcp {
        hub: String,
        project: String,
        member: Option<String>,
    },
}

/// What `cloud setup gcp` prints: the role to save, the command that creates it, and the binding for a project of
/// drgnx's own and for one shared with other VMs (with the condition). MEMBER is who drgnx acts as.
pub fn setup_gcp_text(hub: &str, project: &str, member: Option<&str>) -> String {
    use leidangr::runners::cloud::gcp;
    let member = member.unwrap_or("user:YOUR-ACCOUNT");
    let own = gcp::setup_commands(project, member, false);
    let shared = gcp::setup_commands(project, member, true);
    format!(
        "# drgnx's role in {project}: save it as drgnx-gcp-role.json\n{}\n\
         # create it, then bind it to the account drgnx acts as, in a project of drgnx's own:\n{}\n{}\n\
         # in a project shared with other VMs, bind it with the condition instead (instances named drgnx-… only):\n{}\n\
         # drgnx labels its machines and disks drgnx-hub={hub}; it never creates IAM itself\n",
        gcp::ROLE.trim_end(),
        own[0],
        own[1],
        shared[1]
    )
}

/// A span such as `90s`, `15m`, `1h` or `2d` in milliseconds; a bare number is seconds.
pub fn parse_span(s: &str) -> Option<u64> {
    let text = if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        format!("{s}s")
    } else {
        s.to_owned()
    };
    stund::parse_duration(&text).and_then(|d| u64::try_from(d.as_millis()).ok())
}

/// `runner profile local …` and `runner switch …`: this machine's switches as one `runners/switch` call. LOCAL reads the
/// laptop-only mode from `--heavy-until SPAN` (the mode ends after that span, a day at most; `0` ends it now), else
/// from `--heavy-for SPAN`.
fn switch_call(opt: &dyn Fn(&str) -> Option<String>, local: bool) -> villa::Result<RunnerCommand> {
    let mut params = serde_json::Map::new();
    if let Some(v) = opt("battery-ok") {
        let on = one_of("--battery-ok", v, &["on", "off"])? == "on";
        params.insert("battery_ok".into(), json!(on));
    }
    let span = if local { "heavy-until" } else { "heavy-for" };
    if let Some(v) = opt(span) {
        let ms = if v == "0" {
            0
        } else {
            parse_span(&v).filter(|ms| *ms >= 60_000).ok_or_else(|| {
                villa::Error::invalid(format!(
                    "--{span} is a span of at least a minute like 90m or 2h, or 0, not {v:?}"
                ))
            })?
        };
        let minutes = u32::try_from(ms / 60_000).unwrap_or(u32::MAX);
        if minutes > 24 * 60 {
            return Err(villa::Error::invalid(format!(
                "--{span} is a day at most, not {v:?}"
            )));
        }
        params.insert("heavy_for_min".into(), json!(minutes));
    }
    if let Some(v) = opt("jobs") {
        let on = one_of("--jobs", v, &["on", "off"])? == "on";
        params.insert("jobs".into(), json!(on));
    }
    Ok(RunnerCommand::Call {
        method: "runners/switch",
        params: serde_json::Value::Object(params),
    })
}

/// What `runner top` keeps: the last sample of each (level, id), its values by metric name.
pub type Latest =
    std::collections::BTreeMap<(String, String), std::collections::BTreeMap<String, f64>>;

/// The live view `runner top` redraws: NAME's machine line, then a row per slot and per job from LATEST.
pub fn format_top(name: &str, latest: &Latest) -> String {
    let get = |level: &str, id: &str, metric: &str| {
        latest
            .get(&(level.to_string(), id.to_string()))
            .and_then(|v| v.get(metric))
            .copied()
    };
    let mut out = String::new();
    let machine = |m: &str| get("runner", "runner", m);
    if latest.is_empty() {
        out.push_str(&format!("{name}  no samples yet\n"));
        return out;
    }
    out.push_str(&format!(
        "{name}  cpu {:.1}  avail {:.0}M  psi {:.1}/{:.1}/{:.1}  for jobs {:.0}M\n",
        machine("cpu").unwrap_or(0.0),
        machine("mem_avail_mib").unwrap_or(0.0),
        machine("psi_cpu").unwrap_or(0.0),
        machine("psi_mem").unwrap_or(0.0),
        machine("psi_io").unwrap_or(0.0),
        machine("free_for_jobs_mib").unwrap_or(0.0),
    ));
    out.push_str(&format!(
        "{:<5} {:<14} {:>5} {:>8} {:>8}\n",
        "level", "id", "cpu", "mem MiB", "io MiB/s"
    ));
    for (level, short) in [("slot", "slot"), ("job", "job")] {
        for ((l, id), vals) in latest {
            if l != level {
                continue;
            }
            let v = |m: &str| vals.get(m).copied().unwrap_or(0.0);
            let id: String = id.chars().take(14).collect();
            out.push_str(&format!(
                "{short:<5} {id:<14} {:>5.1} {:>8.0} {:>8.1}\n",
                v("cpu"),
                v("mem_mib"),
                v("io_mibs"),
            ));
        }
    }
    out
}

fn one_of(what: &str, v: String, allowed: &[&str]) -> villa::Result<String> {
    if allowed.contains(&v.as_str()) {
        Ok(v)
    } else {
        Err(villa::Error::invalid(format!(
            "{what} is one of {}, not {v:?}",
            allowed.join(", ")
        )))
    }
}

/// The arguments after `runner`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<RunnerCommand> {
    use lexopt::Arg::{Long, Value as Word};
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let sub = match p.next().map_err(e)? {
        Some(Word(v)) => v.string().map_err(e)?,
        Some(other) => return Err(villa::Error::invalid(other.unexpected().to_string())),
        None => {
            return Err(villa::Error::invalid(
                "runner needs a subcommand (list, add, check, bench, trust, profile, unbench, pause, resume, remove, audit, disk, \
                 top, telemetry, reclaim, pin, cloud, why, uses, graph, switch)",
            ));
        }
    };
    let mut words: Vec<String> = Vec::new();
    let mut opts: Vec<(&'static str, String)> = Vec::new();
    let (mut json_out, mut yes, mut dry_run) = (false, false, false);
    // `add`'s allowances: a Mac account other than drgnx-runner, an administrator's account
    let mut allowed: Vec<&'static str> = Vec::new();
    let known: &[&'static str] = match sub.as_str() {
        "list" => &["json"],
        "add" => &[
            "trust",
            "name",
            "role",
            "accept",
            "root",
            "prefix",
            "allow-own-account",
            "allow-admin",
            "reserve-mib",
            "reserve-threads",
            "away-reserve-mib",
            "dedicated-reserve-mib",
            "dedicated-reserve-threads",
            "io-pct",
            "pin",
        ],
        "profile" => &[
            "role",
            "reserve-mib",
            "reserve-threads",
            "away-reserve-mib",
            "dedicated-reserve-mib",
            "dedicated-reserve-threads",
            "island",
            "io-pct",
            "heavy-until",
            "battery-ok",
        ],
        "why" => &["at"],
        "uses" => &[],
        "graph" => &["around", "depth", "at"],
        "switch" => &["battery-ok", "heavy-for", "jobs"],
        "feature" => &["project"],
        "remove" => &["yes"],
        "audit" => &["key", "job", "limit", "cursor"],
        "disk" | "net" => &["json"],
        "top" => &["every"],
        "telemetry" => &["since", "level", "ids", "step", "json"],
        "reclaim" => &["dry-run"],
        "cloud" => &["hub", "regions", "sizes", "project", "member", "yes"],
        "check" | "bench" | "upgrade" | "trust" | "unbench" | "pause" | "resume" | "pin"
        | "disk-why" => &[],
        other => {
            return Err(villa::Error::invalid(format!(
                "unknown runner subcommand {other:?}"
            )));
        }
    };
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Word(v) => words.push(v.string().map_err(e)?),
            Long("json") if known.contains(&"json") => json_out = true,
            Long("yes") if known.contains(&"yes") => yes = true,
            Long("dry-run") if known.contains(&"dry-run") => dry_run = true,
            Long("allow-own-account") if known.contains(&"allow-own-account") => {
                allowed.push("allow_own_account")
            }
            Long("allow-admin") if known.contains(&"allow-admin") => allowed.push("allow_admin"),
            Long(name) => match known.iter().find(|k| **k == name) {
                Some(k)
                    if !matches!(
                        *k,
                        "json" | "yes" | "dry-run" | "allow-own-account" | "allow-admin"
                    ) =>
                {
                    opts.push((k, p.value().map_err(e)?.string().map_err(e)?))
                }
                _ => {
                    return Err(villa::Error::invalid(format!(
                        "runner {sub}: unknown option --{name}"
                    )));
                }
            },
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let opt = |k: &str| opts.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
    let want = |n: usize, usage: &str| {
        if words.len() == n {
            Ok(())
        } else {
            Err(villa::Error::invalid(format!("usage: runner {usage}")))
        }
    };
    // a machine's reserve for its user, a number of MiB (the hub checks the rest)
    let reserve = || -> villa::Result<Option<u64>> {
        opt("reserve-mib")
            .map(|v| {
                v.parse::<u64>().map_err(|_| {
                    villa::Error::invalid(format!("--reserve-mib is a number of MiB, not {v:?}"))
                })
            })
            .transpose()
    };
    // the reserve's threads, a number (the hub writes it into the machine's `jobs.sizing`, as it does the MiB)
    let reserve_threads = || -> villa::Result<Option<u32>> {
        opt("reserve-threads")
            .map(|v| {
                v.parse::<u32>().map_err(|_| {
                    villa::Error::invalid(format!(
                        "--reserve-threads is a number of threads, not {v:?}"
                    ))
                })
            })
            .transpose()
    };
    // the IO gate's limit, a percent (the hub checks 1 to 100)
    let io_pct = || -> villa::Result<Option<u64>> {
        opt("io-pct")
            .map(|v| {
                v.parse::<u64>()
                    .map_err(|_| villa::Error::invalid(format!("--io-pct is a percent, not {v:?}")))
            })
            .transpose()
    };
    // the three more reserve flags (the away reserve of a shared machine, the two of a dedicated one), each a number
    let more_reserves = |params: &mut Value| -> villa::Result<()> {
        for (flag, field) in RESERVE_FLAGS {
            if let Some(v) = opt(flag) {
                let n = v.parse::<u64>().map_err(|_| {
                    villa::Error::invalid(format!("--{flag} is a number, not {v:?}"))
                })?;
                params[field] = json!(n);
            }
        }
        Ok(())
    };
    let by_name = |method: &'static str, words: &[String]| RunnerCommand::Call {
        method,
        params: json!({"name": words[0]}),
    };
    match sub.as_str() {
        "list" => {
            want(0, "list [--json]")?;
            Ok(RunnerCommand::List { json: json_out })
        }
        "add" => {
            want(
                1,
                "add HOST --trust mine|my-cloud|shared [--name N] [--role R] [--accept A] [--root DIR] [--prefix P] \
                 [--allow-own-account] [--allow-admin] [--reserve-mib N] [--reserve-threads N] \
                 [--away-reserve-mib N] [--dedicated-reserve-mib N] [--dedicated-reserve-threads N] [--io-pct N]",
            )?;
            let trust = opt("trust").ok_or_else(|| {
                villa::Error::invalid("runner add needs --trust mine|my-cloud|shared")
            })?;
            let mut params = json!({"host": words[0], "trust": one_of("--trust", trust, &TRUSTS).map_err(|e| villa::Error::invalid(e.to_string()))?});
            if let Some(v) = opt("name") {
                params["name"] = json!(v);
            }
            if let Some(v) = opt("role") {
                params["role"] = json!(
                    one_of("--role", v, &ROLES)
                        .map_err(|e| villa::Error::invalid(e.to_string()))?
                );
            }
            more_reserves(&mut params)?;
            if let Some(v) = opt("accept") {
                params["accept"] = json!(
                    one_of("--accept", v, &ACCEPTS)
                        .map_err(|e| villa::Error::invalid(e.to_string()))?
                );
            }
            for k in ["root", "prefix"] {
                if let Some(v) = opt(k) {
                    params[k] = json!(v);
                }
            }
            for k in &allowed {
                params[*k] = json!(true);
            }
            if let Some(n) = reserve().map_err(|e| villa::Error::invalid(e.to_string()))? {
                params["reserve_mib"] = json!(n);
            }
            if let Some(n) = reserve_threads().map_err(|e| villa::Error::invalid(e.to_string()))? {
                params["reserve_threads"] = json!(n);
            }
            if let Some(n) = io_pct().map_err(|e| villa::Error::invalid(e.to_string()))? {
                params["io_pct"] = json!(n);
            }
            // the fingerprints of the host keys the user confirmed, one `--pin` each (the hub checks their form)
            let pins: Vec<&String> = opts
                .iter()
                .filter(|(n, _)| *n == "pin")
                .map(|(_, v)| v)
                .collect();
            if !pins.is_empty() {
                params["pin"] = json!(pins);
            }
            Ok(RunnerCommand::Call {
                method: "runners/add",
                params,
            })
        }
        "check" => {
            want(1, "check NAME")?;
            Ok(by_name("runners/check", &words))
        }
        "bench" => {
            want(1, "bench NAME")?;
            Ok(by_name("runners/bench", &words))
        }
        "upgrade" => {
            want(1, "upgrade NAME")?;
            Ok(by_name("runners/upgrade", &words))
        }
        "unbench" => {
            want(1, "unbench NAME")?;
            Ok(by_name("runners/unbench", &words))
        }
        "pause" => {
            want(1, "pause NAME")?;
            Ok(by_name("runners/pause", &words))
        }
        "resume" => {
            want(1, "resume NAME")?;
            Ok(by_name("runners/resume", &words))
        }
        "trust" => {
            want(2, "trust NAME mine|my-cloud|shared")?;
            let trust = one_of("trust", words[1].clone(), &TRUSTS)
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            Ok(RunnerCommand::Call {
                method: "runners/set",
                params: json!({"name": words[0], "trust": trust}),
            })
        }
        // this machine's own switches: `profile local --heavy-until 2h` (the laptop-only mode, for a while) and
        // `--battery-ok on|off`, or `switch` with the same options and `--jobs on|off` (this machine takes jobs at all);
        // the per-job ceiling is the machine's `jobs.sizing` key `max-job-mib`, no switch
        "profile" if words == ["local"] => switch_call(&opt, true),
        "switch" => {
            want(
                0,
                "switch [--battery-ok on|off] [--heavy-for SPAN] [--jobs on|off]",
            )?;
            switch_call(&opt, false)
        }
        "why" => {
            want(1, "why JOB [--at EPOCH_SECONDS]")?;
            let mut params = json!({"job": words[0]});
            if let Some(a) = opt("at") {
                params["at"] = json!(a.parse::<u64>().map_err(|_| {
                    villa::Error::invalid(format!("--at is epoch seconds, not {a:?}"))
                })?);
            }
            Ok(RunnerCommand::Call {
                method: "runners/why",
                params,
            })
        }
        "uses" => {
            want(1, "uses PATH|IMAGE|CACHE")?;
            Ok(RunnerCommand::Call {
                method: "runners/uses",
                params: json!({"item": words[0]}),
            })
        }
        "graph" => {
            want(0, "graph [--around NODE] [--depth N] [--at EPOCH_SECONDS]")?;
            let mut params = serde_json::Map::new();
            if let Some(a) = opt("around") {
                params.insert("around".into(), json!(a));
            }
            for k in ["depth", "at"] {
                if let Some(v) = opt(k) {
                    let n = v.parse::<u64>().map_err(|_| {
                        villa::Error::invalid(format!("--{k} is a number, not {v:?}"))
                    })?;
                    params.insert(k.into(), json!(n));
                }
            }
            Ok(RunnerCommand::Call {
                method: "runners/graph",
                params: Value::Object(params),
            })
        }
        "profile" => {
            want(
                1,
                "profile NAME [--role dedicated|shared] [--reserve-mib N] [--reserve-threads N] [--away-reserve-mib N] \
                 [--dedicated-reserve-mib N] [--dedicated-reserve-threads N] [--island CPUS] [--io-pct N] [--battery-ok on|off]",
            )?;
            let mut params = json!({"name": words[0]});
            if let Some(v) = opt("battery-ok") {
                params["battery_ok"] = json!(one_of("--battery-ok", v, &["on", "off"])? == "on");
            }
            if let Some(v) = opt("role") {
                params["role"] = json!(
                    one_of("--role", v, &ROLES)
                        .map_err(|e| villa::Error::invalid(e.to_string()))?
                );
            }
            more_reserves(&mut params)?;
            if let Some(n) = reserve().map_err(|e| villa::Error::invalid(e.to_string()))? {
                params["reserve_mib"] = json!(n);
            }
            if let Some(n) = reserve_threads().map_err(|e| villa::Error::invalid(e.to_string()))? {
                params["reserve_threads"] = json!(n);
            }
            if let Some(n) = io_pct().map_err(|e| villa::Error::invalid(e.to_string()))? {
                params["io_pct"] = json!(n);
            }
            // the timing island, a CPU list (the runner checks it against its caches)
            if let Some(cpus) = opt("island") {
                params["island"] = json!(cpus);
            }
            Ok(RunnerCommand::Call {
                method: "runners/set",
                params,
            })
        }
        "feature" => {
            want(
                3,
                "feature NAME sandbox|udmabuf|render|build-net|kvm|ptrace|nested-containers on|off --project P",
            )?;
            let feature = one_of(
                "feature",
                words[1].clone(),
                &[
                    "sandbox",
                    "udmabuf",
                    "render",
                    "build-net",
                    "kvm",
                    "ptrace",
                    "fs-matrix",
                    "nested-containers",
                ],
            )
            .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let on = one_of("on|off", words[2].clone(), &["on", "off"])
                .map_err(|e| villa::Error::invalid(e.to_string()))?
                == "on";
            let project = opt("project")
                .ok_or_else(|| villa::Error::invalid("runner feature needs --project P"))?;
            Ok(RunnerCommand::Call {
                method: "runners/feature",
                params: json!({"name": words[0], "project": project, "feature": feature, "on": on}),
            })
        }
        "remove" => {
            want(1, "remove NAME [--yes]")?;
            Ok(RunnerCommand::Remove {
                name: words[0].clone(),
                yes,
            })
        }
        "audit" => {
            want(0, "audit [--key K] [--job J] [--limit N] [--cursor C]")?;
            let mut params = serde_json::Map::new();
            for k in ["key", "job", "cursor"] {
                if let Some(v) = opt(k) {
                    params.insert(k.into(), json!(v));
                }
            }
            if let Some(v) = opt("limit") {
                let n = v.parse::<u32>().map_err(|_| {
                    villa::Error::invalid(format!("--limit is a number, not {v:?}"))
                })?;
                params.insert("limit".into(), json!(n));
            }
            Ok(RunnerCommand::Call {
                method: "runners/audit",
                params: Value::Object(params),
            })
        }
        "disk" => {
            if words.len() > 1 {
                return Err(villa::Error::invalid("usage: runner disk [NAME] [--json]"));
            }
            Ok(RunnerCommand::Disk {
                name: words.first().cloned(),
                json: json_out,
            })
        }
        "net" => {
            if words.len() > 1 {
                return Err(villa::Error::invalid("usage: runner net [NAME] [--json]"));
            }
            Ok(RunnerCommand::Net {
                name: words.first().cloned(),
                json: json_out,
            })
        }
        "top" => {
            if words.len() > 1 {
                return Err(villa::Error::invalid(
                    "usage: runner top [NAME] [--every MS]",
                ));
            }
            let every_ms = match opt("every") {
                Some(v) => v.parse::<u64>().map_err(|_| {
                    villa::Error::invalid(format!("--every is a number of ms, not {v:?}"))
                })?,
                None => 1000,
            };
            Ok(RunnerCommand::Top {
                name: words.first().cloned(),
                every_ms,
            })
        }
        "telemetry" => {
            want(
                1,
                "telemetry NAME [--since 1h] [--level slot] [--ids A,B] [--step MS] [--json]",
            )?;
            let since = opt("since").unwrap_or_else(|| "1h".into());
            let since_ms = parse_span(&since).ok_or_else(|| {
                villa::Error::invalid(format!(
                    "--since is a span like 90s, 15m, 1h or 2d, not {since:?}"
                ))
            })?;
            let level = one_of(
                "level",
                opt("level").unwrap_or_else(|| "runner".into()),
                &runstav::methods::runners::TELEMETRY_LEVELS,
            )?;
            let step_ms = match opt("step") {
                Some(v) => v.parse::<u64>().map_err(|_| {
                    villa::Error::invalid(format!("--step is a number of ms, not {v:?}"))
                })?,
                None => 0,
            };
            Ok(RunnerCommand::Telemetry {
                name: words[0].clone(),
                level,
                ids: opt("ids")
                    .map(|v| {
                        v.split(',')
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default(),
                since_ms,
                step_ms,
                json: json_out,
            })
        }
        "reclaim" => {
            want(1, "reclaim NAME [--dry-run]")?;
            Ok(RunnerCommand::Call {
                method: "runners/reclaim",
                params: json!({"name": words[0], "dry_run": dry_run}),
            })
        }
        "disk-why" => {
            want(2, "disk-why NAME ID")?;
            Ok(RunnerCommand::Call {
                method: "runners/disk/why",
                params: json!({"name": words[0], "id": words[1]}),
            })
        }
        "pin" => {
            want(3, "pin NAME ID on|off")?;
            let on = one_of("on|off", words[2].clone(), &["on", "off"])
                .map_err(|e| villa::Error::invalid(e.to_string()))?
                == "on";
            Ok(RunnerCommand::Call {
                method: "runners/pin",
                params: json!({"name": words[0], "id": words[1], "on": on}),
            })
        }
        "cloud" => {
            let usage = "usage: runner cloud setup aws --regions R[,R…] --sizes S[,S…] [--hub ID]\n       \
                         runner cloud setup gcp --project P [--member user:EMAIL] [--hub ID]";
            // the id the hub's runner code tags with today (runners::methods)
            let hub = opt("hub").unwrap_or_else(|| "hub".into());
            let plain = opt("hub").is_none()
                && opt("regions").is_none()
                && opt("sizes").is_none()
                && opt("project").is_none()
                && opt("member").is_none();
            if words == ["off"] && plain {
                return Ok(RunnerCommand::CloudOff { yes });
            }
            if yes {
                return Err(villa::Error::invalid("usage: runner cloud off [--yes]"));
            }
            for (word, method) in [
                ("cost", "runners/cloud/cost"),
                ("rotate-ca", "runners/cloud/rotate-ca"),
            ] {
                if words == [word] && plain {
                    return Ok(RunnerCommand::Call {
                        method,
                        params: json!({}),
                    });
                }
            }
            if words == ["setup", "gcp"] {
                let project = opt("project").ok_or_else(|| villa::Error::invalid(usage))?;
                if opt("regions").is_some() || opt("sizes").is_some() {
                    return Err(villa::Error::invalid(usage));
                }
                return Ok(RunnerCommand::CloudSetupGcp {
                    hub,
                    project,
                    member: opt("member"),
                });
            }
            if words != ["setup", "aws"] || opt("project").is_some() || opt("member").is_some() {
                return Err(villa::Error::invalid(usage));
            }
            let list = |k: &str| -> Vec<String> {
                opt(k)
                    .unwrap_or_default()
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            };
            let (regions, sizes) = (list("regions"), list("sizes"));
            if regions.is_empty() || sizes.is_empty() {
                return Err(villa::Error::invalid(usage));
            }
            Ok(RunnerCommand::CloudSetupAws {
                hub,
                regions,
                sizes,
            })
        }
        _ => unreachable!("the subcommand was checked above"),
    }
}

/// `HH:MM` (UTC) of SECS since the epoch.
fn clock(secs: f64) -> String {
    let s = secs as u64 % 86_400;
    format!("{:02}:{:02}", s / 3600, s / 60 % 60)
}

/// Words wrapped to [`WIDTH`], each line after the first indented by INDENT.
fn wrap(text: &str, indent: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = " ".repeat(indent);
    let mut empty = true;
    for w in text.split_whitespace() {
        if !empty && cur.chars().count() + 1 + w.chars().count() > WIDTH {
            lines.push(std::mem::replace(&mut cur, " ".repeat(indent)));
            empty = true;
        }
        if !empty {
            cur.push(' ');
        }
        cur.push_str(w);
        empty = false;
    }
    lines.push(cur);
    lines
}

/// The runner list as the design shows it, in plain text of at most [`WIDTH`] columns: a runner is its state dot, its
/// name, trust, profile and accept; then its size, jobs, disk and last check; a runner that is out of rotation says why
/// on a line of its own.
pub fn format_list(list: &Value) -> String {
    format_list_at(list, eykt::clock::wall_secs() as u64)
}

/// The line of a runner's LINK (`runners/list`'s `link`): its round trip, its clock's skew (signed, in seconds, with how
/// sure it is) and how long ago any frame of it came, at NOW.
fn link_line(link: &Value, now: u64) -> Option<String> {
    let ping = link["ping_ms"].as_u64()?;
    let skew = link["skew_ms"].as_i64()?;
    let within = link["skew_within_ms"].as_u64().unwrap_or(0);
    let ago = now.saturating_sub(link["heard_at"].as_u64()?);
    let ago = if ago < 120 {
        format!("{ago} s")
    } else {
        format!("{} min", ago / 60)
    };
    Some(format!(
        "  ping {ping} ms · skew {:+.2} s (±{within} ms) · heard {ago} ago",
        skew as f64 / 1000.0
    ))
}

/// The age of the runner's last `ready` at NOW (seconds), when it is older than one `ready` period (2 s): its values were
/// read then, not now. None for a fresh one, or one that did not say when it was read.
fn ready_age_line(link: &Value, now: u64) -> Option<String> {
    let at = link["ready_at_ms"].as_u64()?;
    let age_ms = now.saturating_mul(1000).saturating_sub(at);
    (age_ms > 2000).then(|| format!("  ready {} s old", age_ms / 1000))
}

/// The call the runner's `serve` has run past the hub's bound (serve frame loop design, item 5): its label, its attempt
/// and its age. None when the link shows none.
fn slow_line(link: &Value) -> Option<String> {
    let s = &link["slow"];
    let label = s["label"].as_str()?;
    let attempt = s["attempt"]
        .as_str()
        .map(|a| format!(" ({a})"))
        .unwrap_or_default();
    let age_s = s["age_ms"].as_u64()? / 1000;
    Some(format!("  serve's `{label}`{attempt} runs for {age_s} s"))
}

/// Why the runner's `serve` has no file watches (it then looks at its attempts every 100 ms, which costs CPU), in the
/// words of the health warning. None when the link shows none.
fn watch_line(link: &Value) -> Option<String> {
    let why = link["watch"].as_str()?;
    Some(format!(
        "  file watches unavailable: {why}; pump falls back to a 100 ms look"
    ))
}

/// [`format_list`] at NOW (seconds since the epoch): a runner with a link also says how long ago it was heard.
pub fn format_list_at(list: &Value, now: u64) -> String {
    let runners = list["runners"].as_array().cloned().unwrap_or_default();
    let mut out = String::new();
    if runners.is_empty() {
        out.push_str("no runners: drgnx runner add HOST --trust mine\n");
    }
    // this machine's own runner is no row of the list
    if let Some(why) = list["local_off"].as_str() {
        for l in wrap(&format!("this machine: {why}"), 0) {
            out.push_str(&l);
            out.push('\n');
        }
    }
    for r in &runners {
        let s = |k: &str| r[k].as_str().unwrap_or("").to_string();
        let n = |k: &str| r[k].as_u64().unwrap_or(0);
        let state = s("state");
        let ready = state == "ready";
        let dot = if ready { "●" } else { "○" };
        // the reserve of the machine's own role, as the role's keys say
        let (mib, threads) = if s("role") == "dedicated" {
            (
                r["dedicated_reserve_mib"].as_u64(),
                r["dedicated_reserve_threads"].as_u64(),
            )
        } else {
            (r["reserve_mib"].as_u64(), r["reserve_threads"].as_u64())
        };
        let profile = match (mib, threads) {
            (Some(n), Some(t)) => format!("{} {n}M {t}T", s("role")),
            (Some(n), None) => format!("{} {n}M", s("role")),
            (None, Some(t)) => format!("{} {t}T", s("role")),
            (None, None) => s("role"),
        };
        let head = format!(
            "{dot} {:<14} {:<9} {profile} · {}",
            s("name").chars().take(14).collect::<String>(),
            s("trust"),
            s("accept")
        );
        out.push_str(&head.chars().take(WIDTH).collect::<String>());
        out.push('\n');
        // a runner's machine facts come from its probe: none yet (0 cores) says so, never "0 cores"
        let mut line = if n("cores") == 0 && s("name") != "local" {
            format!("  not probed yet · {} running", n("jobs"))
        } else {
            format!(
                "  {} cores · {}G · {} running · {}G free",
                n("cores"),
                n("mem_mib") / 1024,
                n("jobs"),
                n("disk_free_gb")
            )
        };
        // whether a person works at the machine now (the runner's `ready`); absent until it has reported
        if let Some(p) = r["presence"].as_str() {
            line.push_str(&format!(" · {p}"));
        }
        if let Some(t) = r["checked"].as_f64() {
            line.push_str(&format!(" · {}", clock(t)));
        }
        out.push_str(&line.chars().take(WIDTH).collect::<String>());
        out.push('\n');
        if let Some(l) = link_line(&r["link"], now) {
            out.push_str(&l.chars().take(WIDTH).collect::<String>());
            out.push('\n');
        }
        if let Some(l) = ready_age_line(&r["link"], now) {
            out.push_str(&l);
            out.push('\n');
        }
        if let Some(l) = slow_line(&r["link"]) {
            out.push_str(&l.chars().take(WIDTH).collect::<String>());
            out.push('\n');
        }
        if let Some(l) = watch_line(&r["link"]) {
            for l in wrap(l.trim_start(), 2) {
                out.push_str(&l);
                out.push('\n');
            }
        }
        if !ready {
            for l in wrap(&state, 2) {
                out.push_str(&l);
                out.push('\n');
            }
        }
        for why in ["account_taken", "no_room", "low_disk"]
            .iter()
            .filter_map(|k| r[*k].as_str())
        {
            for l in wrap(why, 2) {
                out.push_str(&l);
                out.push('\n');
            }
        }
        if let Some(by) = r["paused_by"].as_str() {
            let text = format!(
                "paused by {by}: no new job (drgnx runner resume {})",
                r["name"].as_str().unwrap_or("")
            );
            for l in wrap(&text, 2) {
                out.push_str(&l);
                out.push('\n');
            }
        }
        if let Some(why) = r["stale_bundle"].as_str() {
            let text = format!(
                "old bundle: {why} (drgnx runner upgrade {})",
                r["name"].as_str().unwrap_or("")
            );
            for l in wrap(&text, 2) {
                out.push_str(&l);
                out.push('\n');
            }
        }
    }
    out
}

/// BYTES in GB (10⁹), one decimal.
fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

/// `runner net` as text of at most [`WIDTH`] columns: per runner its interfaces with kind, state and MTU, under each its
/// addresses with their class, then the notes the facts support.
pub fn format_net(v: &Value) -> String {
    let runners = v["runners"].as_array().cloned().unwrap_or_default();
    if runners.is_empty() {
        return "no runners\n".into();
    }
    let mut out = String::new();
    let mut line = |l: String| {
        out.push_str(&l.chars().take(WIDTH).collect::<String>());
        out.push('\n');
    };
    for r in &runners {
        let name = r["name"].as_str().unwrap_or("");
        if !r["probed"].as_bool().unwrap_or(false) {
            line(format!("{name} · not probed yet: no interface is known"));
            continue;
        }
        line(name.to_string());
        for i in r["interfaces"].as_array().cloned().unwrap_or_default() {
            let kind = match i["hint"].as_str() {
                Some(h) => format!("{} ({h})", i["kind"].as_str().unwrap_or("")),
                None => i["kind"].as_str().unwrap_or("").to_string(),
            };
            line(format!(
                "  {} · {kind} · {} · mtu {}",
                i["iface"].as_str().unwrap_or(""),
                if i["up"].as_bool().unwrap_or(false) {
                    "up"
                } else {
                    "down"
                },
                i["mtu"].as_u64().unwrap_or(0)
            ));
            for a in i["addrs"].as_array().cloned().unwrap_or_default() {
                line(format!(
                    "    {} {}",
                    a["addr"].as_str().unwrap_or(""),
                    a["class"].as_str().unwrap_or("")
                ));
            }
        }
        for n in r["notes"].as_array().cloned().unwrap_or_default() {
            for l in wrap(&format!("note: {}", n.as_str().unwrap_or("")), 6) {
                line(l);
            }
        }
    }
    out
}

/// `runner disk` as text of at most [`WIDTH`] columns: per runner its free space, what drgnx keeps, the owner's quota
/// and btrfs's unallocated space when there are any, the use per kind with what may go now, and every item with its
/// size and state (`active`, `idle`, `evictable`, `pinned`).
pub fn format_disk(v: &Value) -> String {
    let machines = v["machines"].as_array().cloned().unwrap_or_default();
    if machines.is_empty() {
        return "no disk reports yet: a runner reports its disk when it connects\n".into();
    }
    let mut out = String::new();
    let mut line = |l: String| {
        out.push_str(&l.chars().take(WIDTH).collect::<String>());
        out.push('\n');
    };
    for m in &machines {
        let n = |k: &str| m[k].as_u64().unwrap_or(0);
        line(format!(
            "{} · {} free of {} · ours {}",
            m["name"].as_str().unwrap_or(""),
            gb(n("free")),
            gb(n("total")),
            gb(n("ours"))
        ));
        let counted = m["counted"].as_u64();
        if let Some(c) = counted {
            line(format!(
                "  counted before compression {} · ~ is an estimate",
                gb(c)
            ));
        }
        let mut extra = Vec::new();
        if let Some(q) = m["quota"].as_u64() {
            extra.push(format!("quota {}", gb(q)));
        }
        if let Some(b) = m["btrfs_unallocated"].as_u64() {
            extra.push(format!("btrfs unallocated {}", gb(b)));
        }
        if !extra.is_empty() {
            line(format!("  {}", extra.join(" · ")));
        }
        // the policy the hub resolved for the disk (spec §5.5): the three floors and what drgnx may keep
        if let (Some(s), Some(low), Some(high)) = (
            m["stop_floor"].as_u64(),
            m["clean_below"].as_u64(),
            m["clean_to"].as_u64(),
        ) {
            line(format!(
                "  S {} · F_low {} · F_high {}",
                gb(s),
                gb(low),
                gb(high)
            ));
        }
        if let Some(t) = m["budget"].as_u64() {
            line(format!("  keeps at most {}", gb(t)));
        }
        let fs = m["fs"].as_array().cloned().unwrap_or_default();
        for f in &fs {
            for l in format_fs(f) {
                line(l);
            }
        }
        // a disk that compresses says its bytes as a whole, so each size is an estimate; else a size on btrfs is an upper
        // bound: shared extents are counted twice
        let btrfs = fs.iter().any(|f| f["btrfs"].is_object());
        let size = |b: u64| {
            if counted.is_some() {
                format!("~ {}", gb(b))
            } else if btrfs {
                format!("≤ {}", gb(b))
            } else {
                gb(b)
            }
        };
        for c in m["classes"].as_array().cloned().unwrap_or_default() {
            let n = |k: &str| c[k].as_u64().unwrap_or(0);
            line(format!(
                "  {:<15} {:>3} {:>9} {:>9} evictable",
                c["kind"].as_str().unwrap_or(""),
                n("items"),
                size(n("bytes")),
                size(n("evictable_bytes"))
            ));
            if let Some(b) = c["budget"].as_u64().filter(|b| *b > 0) {
                line(format!("    budget {}", gb(b)));
            }
        }
        for i in m["items"].as_array().cloned().unwrap_or_default() {
            let raw = i["id"].as_str().unwrap_or("");
            // the part of a build result (`part:<job>.<attempt>.<output>`) stands whole: it is what `runner pin` takes
            let id: String = if raw.starts_with("part:") {
                raw.into()
            } else {
                raw.chars().take(28).collect()
            };
            line(format!(
                "    {id:<28} {:>9} {}",
                size(i["bytes"].as_u64().unwrap_or(0)),
                i["state"].as_str().unwrap_or("")
            ));
            if let Some(reason) = i["reason"].as_str() {
                line(format!("      {reason}"));
            }
            if let Some(v) = i["value"].as_f64() {
                let mut parts = vec![if i["prior"].as_bool().unwrap_or(false) {
                    format!("value (prior) {v:.1}/GB")
                } else {
                    format!("value {v:.1}/GB")
                }];
                if let Some(c) = i["cost_s"].as_f64() {
                    parts.push(format!("cost {c:.0} s"));
                }
                if let Some(u) = i["uses"].as_f64() {
                    parts.push(format!("uses {u:.1}"));
                }
                if let Some(s) = i["style"].as_str() {
                    parts.push(format!("style {s}"));
                }
                line(format!("      {}", parts.join(" · ")));
            }
        }
    }
    out
}

/// One filesystem of `runner disk`: its line, btrfs's block, and what the adapter found with the user's command.
fn format_fs(f: &Value) -> Vec<String> {
    let n = |k: &str| f[k].as_u64();
    let flag = |k: &str| f[k].as_bool().unwrap_or(false);
    let mut out = Vec::new();
    let free = match n("quota_free") {
        Some(q) if q < n("free").unwrap_or(0) => format!("{} free (quota)", gb(q)),
        _ => format!("{} free", gb(n("free").unwrap_or(0))),
    };
    let head = format!("{free} of {}", gb(n("total").unwrap_or(0)));
    let mut bits: Vec<String> = Vec::new();
    if let (Some(free), Some(total)) = (n("inodes_free"), n("inodes_total"))
        && total > 0
        && free * 10 < total
    {
        bits.push(format!("inodes {}% free", free * 100 / total));
    }
    if flag("network") {
        bits.push("network".into());
    }
    if flag("memory") {
        bits.push("memory".into());
    }
    if flag("read_only") {
        bits.push("read-only".into());
    }
    if let Some(ms) = f["latency_ms"].as_f64() {
        bits.push(format!("{ms:.1} ms/IO"));
    }
    if let Some(c) = f["temp_c"].as_f64() {
        bits.push(format!("{c:.0}°C"));
    }
    if !flag("adapter") {
        bits.push("no adapter".into());
    }
    out.push(format!(
        "  {} {} · {head}",
        f["mount"].as_str().unwrap_or(""),
        f["fstype"].as_str().unwrap_or("")
    ));
    if !bits.is_empty() {
        out.push(format!("    {}", bits.join(" · ")));
    }
    let b = &f["btrfs"];
    if b.is_object() {
        let g = |k: &str| b[k].as_u64().unwrap_or(0);
        out.push(format!(
            "    btrfs {} unallocated ({})",
            gb(g("unallocated")),
            b["level"].as_str().unwrap_or("")
        ));
        out.push(format!(
            "    data {:.1}/{} (slack {}) · meta {:.1}/{}",
            g("data_used") as f64 / 1e9,
            gb(g("data_total")),
            gb(g("slack")),
            g("meta_used") as f64 / 1e9,
            gb(g("meta_total")),
        ));
        if let Some(count) = b["reclaim_count"].as_u64() {
            let mut l = format!(
                "    reclaim {count} times, {} B",
                b["reclaim_bytes"].as_u64().unwrap_or(0)
            );
            if let Some(s) = b["still_s"].as_u64() {
                if s >= 3600 {
                    l.push_str(&format!(", still {}h", s / 3600));
                } else {
                    l.push_str(&format!(", still {}m", s / 60));
                }
            }
            match b["dynamic_reclaim"].as_bool() {
                Some(true) => l.push_str(" · dynamic reclaim on"),
                Some(false) => l.push_str(" · dynamic reclaim off"),
                None => {}
            }
            out.push(l);
        }
    }
    for note in f["notes"].as_array().cloned().unwrap_or_default() {
        let mark = match note["level"].as_str() {
            Some("alarm") => "!",
            Some("warn") => "~",
            _ => continue,
        };
        out.push(format!(
            "    {mark} {}",
            note["text"].as_str().unwrap_or("")
        ));
        if let Some(c) = note["command"].as_str() {
            out.push(format!("      run: {c}"));
        }
    }
    out
}

/// A `reclaim`'s whole list: FIRST is the answer at offset 0; while the list holds fewer than the plan's `total`, NEXT
/// answers the page at the next offset (a dry run only: a real order is sent once). A page that adds nothing ends it (the
/// plan changed between the calls). Returns the ids and the total.
pub fn reclaim_pages(
    first: &Value,
    next: &mut dyn FnMut(u64) -> villa::Result<Value>,
) -> villa::Result<(Vec<String>, u64)> {
    let ids = |v: &Value| -> Vec<String> {
        v["ids"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    let total = first["total"].as_u64().unwrap_or(0);
    let mut all = ids(first);
    while (all.len() as u64) < total {
        let page = ids(&next(all.len() as u64)?);
        if page.is_empty() {
            break;
        }
        all.extend(page);
    }
    Ok((all, total))
}

/// What `remove` without `--yes` says.
fn remove_note(name: &str) -> String {
    format!(
        "runner remove {name}: stops our units and containers there and deletes the runner's folder.\n\
         nothing changed: run again with --yes\n"
    )
}

/// What `cloud off` without `--yes` says.
fn cloud_off_note() -> String {
    "runner cloud off: ends every cloud machine of ours and deletes our images, snapshots and security group.\n\
     nothing changed: run again with --yes\n"
        .into()
}

/// A stored history as text: a line per series (its level, id and metric, the extremes over the whole span and the
/// number of points), then the markers.
pub fn format_history(v: &Value) -> String {
    let series = v["series"].as_array().cloned().unwrap_or_default();
    let markers = v["markers"].as_array().cloned().unwrap_or_default();
    if series.is_empty() && markers.is_empty() {
        return "no samples in that span\n".into();
    }
    let mut out = String::new();
    for s in &series {
        let points = s["points"].as_array().cloned().unwrap_or_default();
        let fold = |k: &str, init: f64, f: fn(f64, f64) -> f64| {
            points.iter().filter_map(|p| p[k].as_f64()).fold(init, f)
        };
        out.push_str(
            &format!(
                "{} {} {}: min {:.2} max {:.2} last {:.2} ({} points)",
                s["level"].as_str().unwrap_or("?"),
                s["id"].as_str().unwrap_or("?"),
                s["metric"].as_str().unwrap_or("?"),
                fold("min", f64::INFINITY, f64::min),
                fold("max", f64::NEG_INFINITY, f64::max),
                points
                    .last()
                    .and_then(|p| p["last"].as_f64())
                    .unwrap_or(0.0),
                points.len(),
            )
            .chars()
            .take(WIDTH)
            .collect::<String>(),
        );
        out.push('\n');
    }
    for m in &markers {
        out.push_str(
            &format!(
                "@{} {} {} {}",
                m["at_ms"].as_u64().unwrap_or(0),
                m["id"].as_str().unwrap_or("?"),
                m["kind"].as_str().unwrap_or("?"),
                m["detail"].as_str().unwrap_or(""),
            )
            .chars()
            .take(WIDTH)
            .collect::<String>(),
        );
        out.push('\n');
    }
    // a window that passed the points or the bytes a page holds ends early: the cursor is the start of the rest
    if v["next"].is_string() {
        out.push_str(
            "the window was cut here: ask again with a shorter --since or a larger --step for the rest\n",
        );
    }
    out
}

/// The hub as `runner top` follows it, or a test's fake.
trait TopHub {
    /// See [`Client::follow_process`]; the runners' states are followed too.
    fn follow(&mut self) -> villa::Result<Option<Process>>;
    /// See [`Client::still`].
    fn still(&mut self, process: Process) -> villa::Result<()>;
    /// This connection hears runner NAME's LEVEL.
    fn hear(&mut self, name: &str, level: &str, every_ms: u64) -> villa::Result<()>;
}

impl TopHub for Client {
    fn follow(&mut self) -> villa::Result<Option<Process>> {
        let mut wait = Wait::Until(eykt::clock::real_now() + COMES_BACK);
        self.follow_process("runners/telemetry/subscribe", &["runners"], &mut wait)
    }

    fn still(&mut self, process: Process) -> villa::Result<()> {
        let mut wait = Wait::Until(eykt::clock::real_now() + CALL);
        Client::still(self, process, &mut wait, &mut |_, _| {})
    }

    fn hear(&mut self, name: &str, level: &str, every_ms: u64) -> villa::Result<()> {
        let params = json!({"runner": name, "level": level, "every_ms": every_ms});
        self.call("runners/telemetry/subscribe", params, CALL)
            .map(drop)
    }
}

/// The levels of a runner that `runner top` hears, held by a process of the jobs service.
#[derive(Default)]
struct Levels {
    process: Option<Process>,
    /// A new process of the service does not have the runner's link yet, so it tells nothing.
    owed: bool,
}

impl Levels {
    /// Hears every level of runner NAME from the service's process that runs now.
    fn watch(&mut self, hub: &mut dyn TopHub, name: &str, every_ms: u64) -> villa::Result<()> {
        self.process = hub.follow()?;
        self.hear(hub, name, every_ms)
    }

    fn hear(&mut self, hub: &mut dyn TopHub, name: &str, every_ms: u64) -> villa::Result<()> {
        ["runner", "slot", "job"]
            .into_iter()
            .try_for_each(|level| hub.hear(name, level, every_ms))
    }

    /// EVENT with DATA, a change of a store, came. After an end of the service the levels are asked of its next process, again
    /// at each change of the runners until it has the link to the runner. An error: the service is down.
    fn moved(
        &mut self,
        hub: &mut dyn TopHub,
        event: &str,
        data: &Value,
        name: &str,
        every_ms: u64,
    ) -> villa::Result<()> {
        if moves_services(event, data)
            && let Some(process) = self.process
            && let Err(e) = hub.still(process)
        {
            if e.kind() != villa::Kind::Unavailable {
                return Err(e);
            }
            self.process = hub.follow()?;
            self.owed = true;
        }
        if self.owed {
            self.owed = self.hear(hub, name, every_ms).is_err();
        }
        Ok(())
    }
}

/// `runner top`: subscribes to NAME's runner, slot and job levels and redraws [`format_top`] every EVERY_MS until
/// the user ends it (or the hub goes); the first ready runner when NAME is none.
fn top(b: &saman::Blocking, env: &Env, name: Option<String>, every_ms: u64) -> i32 {
    let hub = crate::supervise::ensure_quiet(b, env, ENSURE_TIMEOUT);
    if hub != 0 {
        return hub;
    }
    let fail = |e: villa::Error| {
        annall::err_line(&format!("drgnx runner: {e}"));
        1
    };
    let mut c = match Client::user(b, env, Duration::from_secs(5)) {
        Ok(c) => c,
        Err(e) => return fail(e),
    };
    let name = match name {
        Some(n) => n,
        None => {
            let list = match c.call_of_command("runners/list", json!({}), CALL) {
                Ok(l) => l,
                Err(e) => return fail(e),
            };
            let pick = list["runners"].as_array().and_then(|rs| {
                rs.iter()
                    .find(|r| r["state"] == "ready")
                    .and_then(|r| r["name"].as_str())
                    .map(String::from)
            });
            match pick {
                Some(n) => n,
                None => return fail(villa::Error::not_found("no runner is ready")),
            }
        }
    };
    let mut levels = Levels::default();
    if let Err(e) = levels.watch(&mut c, &name, every_ms) {
        return fail(e);
    }
    let draw_every = Duration::from_millis(every_ms.max(100));
    let mut latest = Latest::new();
    let mut seen: std::collections::BTreeMap<(String, String), u64> = Default::default();
    let mut drawn = eykt::clock::real_now();
    loop {
        match c.event(draw_every) {
            Ok(Some((event, data))) if event == "runners-telemetry" => {
                for s in data["samples"].as_array().cloned().unwrap_or_default() {
                    let key = (
                        s["level"].as_str().unwrap_or("").to_string(),
                        s["id"].as_str().unwrap_or("").to_string(),
                    );
                    let values = s["values"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| {
                                    Some((v["metric"].as_str()?.to_string(), v["value"].as_f64()?))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    seen.insert(key.clone(), s["at_ms"].as_u64().unwrap_or(0));
                    latest.insert(key, values);
                }
            }
            Ok(Some((event, data))) if is_change(&event) => {
                if let Err(e) = levels.moved(&mut c, &event, &data, &name, every_ms) {
                    return fail(e);
                }
            }
            Ok(_) => {}
            Err(e) => return fail(e),
        }
        if eykt::clock::real_now().saturating_duration_since(drawn) >= draw_every {
            drawn = eykt::clock::real_now();
            // a row nothing has said for a while is gone (the job ended)
            let newest = seen.values().copied().max().unwrap_or(0);
            let keep = (every_ms * 5).max(3000);
            latest.retain(|k, _| newest.saturating_sub(seen.get(k).copied().unwrap_or(0)) <= keep);
            annall::out_text(&format!("\x1b[2J\x1b[H{}", format_top(&name, &latest)));
        }
    }
}

/// What `runner add HOST` says of a host that the user's `known_hosts` does not know: the keys it presents (algorithm
/// and fingerprint, KEYS) and COMMAND, the add as typed, with every `--pin` that confirms them.
fn unconfirmed_text(host: &str, keys: &[(String, String)], command: &str) -> String {
    let mut s = format!(
        "The host key of {host} is not known (your known_hosts holds none for it). It presents:\n"
    );
    for (algo, fp) in keys {
        s.push_str(&format!("  {algo} {fp}\n"));
    }
    s.push_str("Check them on the host (`ssh-keygen -l -f` of its /etc/ssh/ssh_host_*_key.pub), then confirm with:\n");
    s.push_str(&format!("  {command}"));
    for (_, fp) in keys {
        s.push_str(&format!(" --pin {fp}"));
    }
    s
}

/// `runner add` of a host the user's `known_hosts` does not know: the probe shows the keys the host presents, and the
/// user's yes on a terminal (the one ask; the hub never prompts) puts their fingerprints in `params["pin"]`. Off a
/// terminal, or on a no, nothing is added: the text names the command that confirms them. None: go on with the add.
fn confirm_host_key(b: &saman::Blocking, env: &Env, params: &mut Value) -> Option<i32> {
    let host = params["host"].as_str()?.to_string();
    let probed = Client::user(b, env, Duration::from_secs(5))
        .and_then(|mut c| c.call_of_command("runners/probe-host", json!({"host": host}), ADD));
    // a probe that fails is the add's to report: it hits the same wall and says it in its own words
    let probed = probed.ok()?;
    if probed["host_key"].as_str() != Some("unconfirmed") {
        return None;
    }
    let keys: Vec<(String, String)> = probed["host_keys"]
        .as_array()?
        .iter()
        .filter_map(|k| {
            Some((
                k["algo"].as_str()?.to_string(),
                k["sha256"].as_str()?.to_string(),
            ))
        })
        .collect();
    let mut typed = format!(
        "drgnx runner add {host} --trust {}",
        params["trust"].as_str()?
    );
    for (k, flag) in [
        ("name", "--name"),
        ("role", "--role"),
        ("accept", "--accept"),
        ("root", "--root"),
        ("prefix", "--prefix"),
    ] {
        if let Some(v) = params[k].as_str() {
            typed.push_str(&format!(" {flag} {v}"));
        }
    }
    for (k, flag) in [
        ("allow_own_account", "--allow-own-account"),
        ("allow_admin", "--allow-admin"),
    ] {
        if params[k].as_bool() == Some(true) {
            typed.push_str(&format!(" {flag}"));
        }
    }
    for (k, flag) in [
        ("reserve_mib", "--reserve-mib"),
        ("reserve_threads", "--reserve-threads"),
        ("away_reserve_mib", "--away-reserve-mib"),
        ("dedicated_reserve_mib", "--dedicated-reserve-mib"),
        ("dedicated_reserve_threads", "--dedicated-reserve-threads"),
        ("io_pct", "--io-pct"),
    ] {
        if let Some(n) = params[k].as_u64() {
            typed.push_str(&format!(" {flag} {n}"));
        }
    }
    annall::err_line(&unconfirmed_text(&host, &keys, &typed));
    let terminal = std::io::IsTerminal::is_terminal(&std::io::stdin());
    let yes = spurn::terminal::confirm(false, terminal) == spurn::terminal::Confirm::Ask
        && spurn::terminal::ask(
            "Trust these host keys and add the runner?",
            &mut std::io::stdin().lock(),
            &mut annall::raw_out(),
        );
    if !yes {
        return Some(1);
    }
    params["pin"] = json!(keys.into_iter().map(|(_, fp)| fp).collect::<Vec<_>>());
    None
}

/// What `runner add` says of a runner whose pool file system neither clones nor overlays: its probe answered (it lists
/// `podman`) and lists neither `fs-clone` nor `fs-overlay`. None for any other runner, and for one not probed yet.
pub fn cold_note(runner: &Value) -> Option<String> {
    let has = |f: &str| {
        runner["features"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x.as_str() == Some(f)))
    };
    (has("podman") && !has("fs-clone") && !has("fs-overlay")).then(forseti::share::cold_text)
}

/// `runner …`: the exit code.
pub fn run(b: &saman::Blocking, env: &Env, cmd: RunnerCommand) -> i32 {
    let (method, params, within, json_out) = match cmd {
        RunnerCommand::List { json } => ("runners/list", json!({}), CALL, json),
        RunnerCommand::Disk { name, json } => {
            let params = match name {
                Some(n) => json!({"name": n}),
                None => json!({}),
            };
            ("runners/disk", params, CALL, json)
        }
        RunnerCommand::Net { name, json } => {
            let params = match name {
                Some(n) => json!({"name": n}),
                None => json!({}),
            };
            ("runners/net", params, CALL, json)
        }
        RunnerCommand::Top { name, every_ms } => return top(b, env, name, every_ms),
        RunnerCommand::Telemetry {
            name,
            level,
            ids,
            since_ms,
            step_ms,
            json,
        } => {
            let to = (eykt::clock::wall_secs() * 1000.0) as u64;
            let params = json!({
                "runner": name, "level": level, "ids": ids,
                "from": to.saturating_sub(since_ms), "to": to + 1, "step_ms": step_ms,
            });
            ("runners/telemetry/range", params, CALL, json)
        }
        RunnerCommand::Call { method, params } => (method, params, within(method), true),
        RunnerCommand::Remove { name, yes } => {
            if !yes {
                annall::out_text(&remove_note(&name));
                return 0;
            }
            (
                "runners/remove",
                json!({"name": name, "confirm": true}),
                ADD,
                true,
            )
        }
        RunnerCommand::CloudOff { yes } => {
            if !yes {
                annall::out_text(&cloud_off_note());
                return 0;
            }
            ("runners/cloud/off", json!({}), ADD, true)
        }
        RunnerCommand::CloudSetupAws {
            hub,
            regions,
            sizes,
        } => {
            annall::out_line(
                &(leidangr::runners::cloud::aws::policy_for(&hub, &regions, &sizes)).to_string(),
            );
            return 0;
        }
        RunnerCommand::CloudSetupGcp {
            hub,
            project,
            member,
        } => {
            annall::out_text(&setup_gcp_text(&hub, &project, member.as_deref()));
            return 0;
        }
    };
    let hub = crate::supervise::ensure_quiet(b, env, ENSURE_TIMEOUT);
    if hub != 0 {
        return hub;
    }
    let mut params = params;
    if method == "runners/add"
        && params.get("pin").is_none()
        && let Some(code) = confirm_host_key(b, env, &mut params)
    {
        return code;
    }
    let asked = params.clone();
    match Client::user(b, env, Duration::from_secs(5))
        .and_then(|mut c| c.call_of_command(method, params, within))
    {
        Ok(a) if method == "runners/reclaim" => reclaim_answer(b, env, &asked, &a),
        Ok(a) => {
            // the graph's chains and holders are lines of words
            let key = match method {
                "runners/why" => Some("lines"),
                "runners/uses" => Some("holders"),
                _ => None,
            };
            if let Some(key) = key {
                let rows: Vec<String> = a[key]
                    .as_array()
                    .map(|v| {
                        v.iter()
                            .filter_map(|l| l.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                annall::out_text(&format!("{}\n", rows.join("\n")));
                return 0;
            }
            // `add` and `profile` answer the runner: its lack of room is said plainly, not only in the JSON
            if let Some(why) = a["no_room"].as_str() {
                annall::err_line(&(wrap(why, 0).join("\n")).to_string());
            }
            if method == "runners/add"
                && let Some(note) = cold_note(&a)
            {
                annall::err_line(&(wrap(&note, 0).join("\n")).to_string());
            }
            if json_out
                || !matches!(
                    method,
                    "runners/list" | "runners/disk" | "runners/net" | "runners/telemetry/range"
                )
            {
                annall::out_line(&a.to_string());
            } else if method == "runners/telemetry/range" {
                annall::out_text(&format_history(&a));
            } else if method == "runners/disk" {
                annall::out_text(&format_disk(&a));
            } else if method == "runners/net" {
                annall::out_text(&format_net(&a));
            } else {
                annall::out_text(&format_list(&a));
            }
            0
        }
        Err(e) => {
            annall::err_line(&format!("drgnx runner: {e}"));
            1
        }
    }
}

/// `runner reclaim`'s answer A to the call ASKED, printed whole: a dry run's list is paged past the wire's cap
/// ([`reclaim_pages`]); a real order is sent once, so a list cut at the cap is said in words, with the plan's total.
fn reclaim_answer(b: &saman::Blocking, env: &Env, asked: &Value, a: &Value) -> i32 {
    let dry = a["dry_run"].as_bool() == Some(true);
    let (ids, total) = if dry {
        let mut next = |offset: u64| {
            let mut p = asked.clone();
            p["offset"] = json!(offset);
            Client::user(b, env, Duration::from_secs(5))
                .and_then(|mut c| c.call("runners/reclaim", p, CALL))
        };
        match reclaim_pages(a, &mut next) {
            Ok(got) => got,
            Err(e) => {
                annall::err_line(&format!("drgnx runner: {e}"));
                return 1;
            }
        }
    } else {
        let ids: Vec<String> = a["ids"]
            .as_array()
            .map(|v| {
                v.iter()
                    .filter_map(|s| s.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        (ids, a["total"].as_u64().unwrap_or(0))
    };
    if (ids.len() as u64) < total {
        annall::err_line(&format!(
            "drgnx runner: {total} item(s) {}; the first {} are listed",
            if dry {
                "in the plan"
            } else {
                "ordered removed"
            },
            ids.len()
        ));
    }
    annall::out_line(&json!({"ids": ids, "dry_run": dry, "total": total}).to_string());
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hub whose jobs service is process PIDS.0, then PIDS.1 and so on (none is left: it is down), and which has the link of
    /// the runner after UNLINKED tries.
    struct Top {
        pids: std::collections::VecDeque<u32>,
        unlinked: usize,
        heard: Vec<String>,
    }

    impl TopHub for Top {
        fn follow(&mut self) -> villa::Result<Option<Process>> {
            let pid = self.pids.front();
            pid.map(|p| Some(Process::runners(*p)))
                .ok_or_else(|| villa::Error::unavailable("down until `services restart runners`"))
        }

        fn still(&mut self, process: Process) -> villa::Result<()> {
            match self.pids.front() {
                Some(p) if process == Process::runners(*p) => Ok(()),
                _ => Err(villa::Error::unavailable("the runners service restarted")),
            }
        }

        fn hear(&mut self, _: &str, level: &str, _: u64) -> villa::Result<()> {
            if self.unlinked > 0 {
                self.unlinked -= 1;
                return Err(villa::Error::not_found("no runner desk"));
            }
            self.heard.push(level.into());
            Ok(())
        }
    }

    /// [D] `runner top` while the jobs service ends and comes back: it asks the new process for the levels, again at each
    /// change of the runners until the link to the runner is there, and never without a change. A service that is down ends it
    #[test]
    fn the_view_of_a_runner_goes_on_in_the_next_process_of_the_service() {
        let mut hub = Top {
            pids: [1, 2].into(),
            unlinked: 0,
            heard: vec![],
        };
        let mut levels = Levels::default();
        let services = json!({"store": "services"});
        let runners = json!({"store": "runners"});
        levels.watch(&mut hub, "desk", 100).unwrap();
        assert_eq!(hub.heard, ["runner", "slot", "job"]);
        let mut moved = |hub: &mut Top, data: &Value| {
            levels.moved(hub, "bus/change", data, "desk", 100)?;
            Ok::<_, villa::Error>(hub.heard.len())
        };
        assert_eq!(moved(&mut hub, &services).unwrap(), 3, "the same process");

        hub.pids.pop_front();
        hub.unlinked = 2;
        assert_eq!(moved(&mut hub, &services).unwrap(), 3, "no link yet");
        assert_eq!(moved(&mut hub, &runners).unwrap(), 3, "still none");
        assert_eq!(moved(&mut hub, &runners).unwrap(), 6);
        assert_eq!(moved(&mut hub, &runners).unwrap(), 6, "asked once");

        hub.pids.clear();
        let e = moved(&mut hub, &services).unwrap_err();
        assert!(e.message().contains("services restart runners"), "{e:?}");
    }

    fn p(args: &[&str]) -> villa::Result<RunnerCommand> {
        parse(args.iter().map(OsString::from))
    }

    /// [D] pure (the desktop, 2026-12-22: a reclaim of 573 items answered 256, cut to the wire's cap with no word) A dry
    /// reclaim lists the whole plan: the pages after the first are asked by offset until the list holds the total.
    #[test]
    fn a_dry_reclaim_pages_through_the_whole_plan() {
        let first = json!({"ids": ["a", "b"], "total": 3, "dry_run": true});
        let mut asked = vec![];
        let (ids, total) = reclaim_pages(&first, &mut |offset| {
            asked.push(offset);
            Ok(json!({"ids": ["c"], "total": 3, "dry_run": true}))
        })
        .unwrap();
        assert_eq!(ids, ["a", "b", "c"]);
        assert_eq!(total, 3);
        assert_eq!(asked, [2]);
    }

    /// [D] pure: `runner net` takes at most one runner and `--json`; its text shows each interface with its kind, state and
    /// MTU, each address with its class, and the notes; a runner not probed yet says so
    #[test]
    fn runner_net_parses_and_prints_the_interfaces_and_the_notes() {
        assert_eq!(
            p(&["net"]),
            Ok(RunnerCommand::Net {
                name: None,
                json: false
            })
        );
        assert_eq!(
            p(&["net", "box", "--json"]),
            Ok(RunnerCommand::Net {
                name: Some("box".into()),
                json: true
            })
        );
        assert!(p(&["net", "a", "b"]).is_err());
        let v = json!({"runners": [
            {"name": "box", "probed": true, "notes": ["wg0: MTU 1500 leaves no room for the tunnel header under the uplink's 1500"],
             "interfaces": [
                {"iface": "eth0", "kind": "ethernet", "up": true, "mtu": 1500,
                 "addrs": [{"addr": "192.168.1.20/24", "class": "lan"}]},
                {"iface": "tailscale0", "kind": "tun", "up": true, "mtu": 1280, "hint": "tailscale",
                 "addrs": [{"addr": "100.64.1.9/32", "class": "cgnat"}]}]},
            {"name": "new", "probed": false, "interfaces": []}]});
        let text = format_net(&v);
        for want in [
            "box\n",
            "  eth0 · ethernet · up · mtu 1500\n",
            "    192.168.1.20/24 lan\n",
            "  tailscale0 · tun (tailscale) · up · mtu 1280\n",
            "    100.64.1.9/32 cgnat\n",
            "note: wg0: MTU 1500",
            "new · not probed yet",
        ] {
            assert!(text.contains(want), "{want:?} not in\n{text}");
        }
        assert!(text.lines().all(|l| l.chars().count() <= WIDTH), "{text}");
    }

    /// Pattern D (Task 33, 39): `runner why`, `uses`, `graph`, `switch` and `profile local --heavy-until` are one call
    /// each; the laptop-only mode is a span of a minute to a day, and `0` ends it.
    #[test]
    fn the_graph_and_switch_commands_are_one_call_each() {
        assert_eq!(
            p(&["why", "j7"]),
            Ok(RunnerCommand::Call {
                method: "runners/why",
                params: json!({"job": "j7"}),
            })
        );
        assert_eq!(
            p(&["uses", "cargo-home"]),
            Ok(RunnerCommand::Call {
                method: "runners/uses",
                params: json!({"item": "cargo-home"}),
            })
        );
        assert_eq!(
            p(&[
                "graph", "--around", "job:j7", "--depth", "3", "--at", "1000"
            ]),
            Ok(RunnerCommand::Call {
                method: "runners/graph",
                params: json!({"around": "job:j7", "depth": 3, "at": 1000}),
            })
        );
        assert_eq!(
            p(&["profile", "local", "--heavy-until", "2h"]),
            Ok(RunnerCommand::Call {
                method: "runners/switch",
                params: json!({"heavy_for_min": 120}),
            })
        );
        assert_eq!(
            p(&[
                "profile",
                "local",
                "--heavy-until",
                "0",
                "--battery-ok",
                "on"
            ]),
            Ok(RunnerCommand::Call {
                method: "runners/switch",
                params: json!({"battery_ok": true, "heavy_for_min": 0}),
            })
        );
        // the per-job ceiling is the `jobs.sizing.machine.NAME.max-job-mib` key only (allocator design 5.8.7)
        let e = p(&["switch", "--max-job-mib", "12288"]);
        assert!(e.is_err(), "{e:?}");
        assert_eq!(
            p(&["switch", "--jobs", "off"]),
            Ok(RunnerCommand::Call {
                method: "runners/switch",
                params: json!({"jobs": false}),
            })
        );
        for bad in [
            &["why"][..],
            &["switch", "--jobs", "never"],
            &["profile", "local", "--heavy-until", "30s"],
            &["profile", "local", "--heavy-until", "2d"],
            &["switch", "--battery-ok", "maybe"],
            &["graph", "--depth", "x"],
        ] {
            assert!(p(bad).is_err(), "{bad:?}");
        }
    }

    fn runner(name: &str, state: &str) -> Value {
        json!({"name": name, "host": "h", "trust": "mine", "role": "dedicated", "accept": "all",
            "root": "/r", "prefix": "drgnx", "arch": "x86_64", "os": "Fedora", "cores": 16, "mem_mib": 31744,
            "disk_free_gb": 81, "podman": "5.4", "linger": true, "landlock_abi": 8, "features": [],
            "state": state, "strikes": 0, "jobs": 4, "checked": 50_520.0})
    }

    /// Pattern D (jobs panel, D6): a runner with a link says its round trip, its clock's skew and how long ago it was
    /// last heard, on a line of its own; one with none (`null`) has no such line.
    #[test]
    fn runner_list_prints_ping_skew_and_last_heard() {
        let mut heard = runner("desktop", "ready");
        heard["link"] =
            json!({"ping_ms": 24, "skew_ms": -350, "skew_within_ms": 12, "heard_at": 50_000});
        let mut never = runner("laptop", "ready");
        never["link"] = Value::Null;
        let text = format_list_at(&json!({"runners": [heard, never]}), 50_005);
        let link = text
            .lines()
            .find(|l| l.contains("ping"))
            .unwrap_or_else(|| panic!("no link line: {text}"));
        assert!(link.contains("24 ms"), "{link}");
        assert!(link.contains("-0.35 s"), "{link}");
        assert!(link.contains("heard 5 s ago"), "{link}");
        assert_eq!(text.matches("ping").count(), 1, "{text}");
        // a runner not heard for long says it in minutes
        let text = format_list_at(
            &json!({"runners": [{
            "name": "x", "trust": "mine", "role": "dedicated", "accept": "all", "state": "ready",
            "link": {"ping_ms": 2, "skew_ms": 4, "skew_within_ms": 1, "heard_at": 50_000}}]}),
            50_000 + 600,
        );
        assert!(text.contains("heard 10 min ago"), "{text}");
        assert!(text.contains("+0.00 s"), "{text}");
    }

    /// Pattern D (serve frame loop design: a `ready` may be one read old): a runner whose last `ready` is older than one
    /// `ready` period (2 s) says its age on a line of its own; a fresh one says nothing of it.
    #[test]
    fn runner_list_shows_the_age_of_an_old_ready() {
        let link = |ready_at_ms: u64| {
            json!({"ping_ms": 24, "skew_ms": 0, "skew_within_ms": 12, "heard_at": 50_004,
                   "ready_at_ms": ready_at_ms})
        };
        let mut old = runner("desktop", "ready");
        old["link"] = link(49_998_000);
        let text = format_list_at(&json!({"runners": [old]}), 50_005);
        assert!(text.contains("ready 7 s old"), "{text}");
        assert!(text.lines().all(|l| l.chars().count() <= WIDTH), "{text}");
        let mut fresh = runner("desktop", "ready");
        fresh["link"] = link(50_004_000);
        let text = format_list_at(&json!({"runners": [fresh]}), 50_005);
        assert!(!text.contains("s old"), "{text}");
    }

    /// Pattern D (serve frame loop design, item 5): a runner whose `serve` has a call stuck past the hub's bound says
    /// which, for which attempt and for how long, in at most 60 columns; a link with none says nothing of it.
    #[test]
    fn runner_list_shows_a_slow_call() {
        let mut r = runner("desktop", "ready");
        r["link"] = json!({"ping_ms": 24, "skew_ms": 0, "skew_within_ms": 12, "heard_at": 50_004,
                           "slow": {"label": "launch", "attempt": "j1.2", "age_ms": 75_400}});
        let text = format_list_at(&json!({"runners": [r]}), 50_005);
        assert!(
            text.contains("serve's `launch` (j1.2) runs for 75 s"),
            "{text}"
        );
        assert!(text.lines().all(|l| l.chars().count() <= WIDTH), "{text}");
        let text = format_list_at(&json!({"runners": [runner("desktop", "ready")]}), 50_005);
        assert!(!text.contains("runs for"), "{text}");
    }

    /// Pattern D (hub isolation, item 19): a runner whose `serve` has no file watches says so, why, and what it does
    /// instead, in at most 60 columns; a link with watches says nothing of it.
    #[test]
    fn runner_list_shows_missing_file_watches() {
        let mut r = runner("desktop", "ready");
        r["link"] = json!({"ping_ms": 24, "skew_ms": 0, "skew_within_ms": 12, "heard_at": 50_004,
                           "watch": "inotify_init1: Too many open files"});
        let text = format_list_at(&json!({"runners": [r]}), 50_005);
        assert!(text.contains("file watches unavailable"), "{text}");
        // the reason is wrapped to the list's width
        assert!(text.contains("Too many open"), "{text}");
        assert!(text.contains("100 ms look"), "{text}");
        assert!(text.lines().all(|l| l.chars().count() <= WIDTH), "{text}");
        let text = format_list_at(&json!({"runners": [runner("desktop", "ready")]}), 50_005);
        assert!(!text.contains("file watches"), "{text}");
    }

    /// Pattern D: the list is the design's columns, in at most 60 columns, a runner that is out of rotation says why.
    #[test]
    fn list_matches_the_designs_columns() {
        let text = format_list(&json!({"runners": [
            runner("desktop", "ready"),
            runner("a-long-runner-name-here", "benched: image pull failed twice (14:02, 14:20), and the next check is not due before the user takes a look"),
        ]}));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "● desktop        mine      dedicated · all");
        assert_eq!(lines[1], "  16 cores · 31G · 4 running · 81G free · 14:02");
        assert!(lines[2].starts_with("○ a-long-runner-"), "{text}");
        assert!(
            text.contains("benched: image pull failed twice (14:02, 14:20)"),
            "{text}"
        );
        for l in &lines {
            assert!(l.chars().count() <= WIDTH, "{l:?} is over {WIDTH} columns");
        }
        assert!(
            lines[3].starts_with("  16 cores"),
            "a ready runner is two lines: {text}"
        );
        assert!(lines[4].starts_with("  benched: image pull"), "{text}");
        assert!(format_list(&json!({"runners": []})).starts_with("no runners"));
    }

    /// [D] golden: on a btrfs the block shows the allocation with its level, the data slack and the reclaim counters'
    /// trend, the adapter's findings with the command for the user, and every size as an upper bound (`≤`: shared
    /// extents are counted twice).
    #[test]
    fn runner_disk_prints_the_btrfs_block() {
        let text = format_disk(&json!({"machines": [{
            "name": "desk", "free": 412_000_000_000u64, "total": 1_000_000_000_000u64, "ours": 88_200_000_000u64,
            "quota": 200_000_000_000u64,
            "fs": [{
                "mount": "/srv", "fstype": "btrfs", "free": 412_000_000_000u64, "total": 1_000_000_000_000u64,
                "effective_free": 412_000_000_000u64, "level": "alarm", "adapter": true,
                "latency_ms": 4.0, "temp_c": 47.0,
                "btrfs": {"unallocated": 12_000_000_000u64, "data_total": 300_000_000_000u64,
                          "data_used": 100_000_000_000u64, "meta_total": 10_000_000_000u64,
                          "meta_used": 5_000_000_000u64, "slack": 200_000_000_000u64, "level": "low",
                          "reclaim_count": 7, "reclaim_bytes": 4096, "dynamic_reclaim": false, "still_s": 7200},
                "notes": [{"level": "alarm", "text": "btrfs: 12.0 GB unallocated",
                           "command": "sudo btrfs balance start -dusage=50 /srv"}]
            }],
            "classes": [{"kind": "build-dir", "items": 2, "bytes": 10_500_000_000u64,
                         "evictable_bytes": 5_000_000_000u64}],
            "items": [{"id": "build:p-0", "kind": "build-dir", "owner": "p", "bytes": 5_000_000_000u64,
                       "last_used": 1, "state": "evictable"}]
        }]}));
        let want = "\
desk · 412.0 GB free of 1000.0 GB · ours 88.2 GB
  quota 200.0 GB
  /srv btrfs · 412.0 GB free of 1000.0 GB
    4.0 ms/IO · 47°C
    btrfs 12.0 GB unallocated (low)
    data 100.0/300.0 GB (slack 200.0 GB) · meta 5.0/10.0 GB
    reclaim 7 times, 4096 B, still 2h · dynamic reclaim off
    ! btrfs: 12.0 GB unallocated
      run: sudo btrfs balance start -dusage=50 /srv
  build-dir         2 ≤ 10.5 GB  ≤ 5.0 GB evictable
    build:p-0                     ≤ 5.0 GB evictable
";
        assert_eq!(text, want);
        for l in text.lines() {
            assert!(l.chars().count() <= WIDTH, "{l:?} is over {WIDTH} columns");
        }
        // a machine with no btrfs prints plain sizes
        assert!(!format_disk(&json!({"machines": [{
            "name": "x", "free": 1u64, "total": 2u64, "ours": 1u64,
            "classes": [{"kind": "slot", "items": 1, "bytes": 1_000_000_000u64, "evictable_bytes": 0}], "items": []
        }]}))
        .contains('≤'));
    }

    /// [D] golden: every filesystem the runner's folders live on, each by its mount and type, with what its adapter
    /// gave: the quota as the limit, inodes, the network, memory, a read-only flip, the latency, and "no adapter".
    #[test]
    fn runner_disk_prints_each_filesystem() {
        let text = format_disk(&json!({"machines": [{
            "name": "vm", "free": 100_000_000_000u64, "total": 900_000_000_000u64, "ours": 1_000_000_000u64,
            "fs": [
                {"mount": "/", "fstype": "ext4", "free": 100_000_000_000u64, "total": 900_000_000_000u64,
                 "effective_free": 100_000_000_000u64, "level": "warn", "adapter": true,
                 "inodes_free": 100_000u64, "inodes_total": 2_000_000u64,
                 "notes": [{"level": "warn", "text": "ext4: 3 errors since mount"}]},
                {"mount": "/data", "fstype": "xfs", "free": 1_500_000_000_000u64,
                 "total": 2_000_000_000_000u64, "effective_free": 25_000_000_000u64, "level": "ok",
                 "adapter": true, "quota_free": 25_000_000_000u64},
                {"mount": "/mnt/nas", "fstype": "nfs4", "free": 900_000_000_000u64,
                 "total": 2_000_000_000_000u64, "effective_free": 900_000_000_000u64, "level": "ok",
                 "adapter": true, "network": true, "latency_ms": 8.5},
                {"mount": "/dev/shm", "fstype": "tmpfs", "free": 1_000_000_000u64, "total": 16_000_000_000u64,
                 "effective_free": 1_000_000_000u64, "level": "ok", "adapter": true, "memory": true},
                {"mount": "/weird", "fstype": "frobfs", "free": 40_000_000_000u64,
                 "total": 100_000_000_000u64, "effective_free": 40_000_000_000u64, "level": "ok",
                 "adapter": false},
                {"mount": "/ro", "fstype": "ext4", "free": 5_000_000_000u64, "total": 10_000_000_000u64,
                 "effective_free": 5_000_000_000u64, "level": "alarm", "adapter": true, "read_only": true}
            ],
            "classes": [], "items": []
        }]}));
        let want = "\
vm · 100.0 GB free of 900.0 GB · ours 1.0 GB
  / ext4 · 100.0 GB free of 900.0 GB
    inodes 5% free
    ~ ext4: 3 errors since mount
  /data xfs · 25.0 GB free (quota) of 2000.0 GB
  /mnt/nas nfs4 · 900.0 GB free of 2000.0 GB
    network · 8.5 ms/IO
  /dev/shm tmpfs · 1.0 GB free of 16.0 GB
    memory
  /weird frobfs · 40.0 GB free of 100.0 GB
    no adapter
  /ro ext4 · 5.0 GB free of 10.0 GB
    read-only
";
        assert_eq!(text, want);
    }

    /// [D] golden (spec §5.5): `runner disk` adds the floors `S`, `F_low` and `F_high`, the total, each kind's budget and,
    /// per item, the reason of its state, its value (or `(prior)`), cost, uses and style, within the width. A runner whose
    /// hub has no policy for it shows none of them.
    #[test]
    fn runner_disk_shows_the_floors_budgets_and_item_values() {
        let text = format_disk(&json!({"machines": [{
            "name": "desk", "free": 412_000_000_000u64, "total": 1_000_000_000_000u64, "ours": 15_500_000_000u64,
            "stop_floor": 20_000_000_000u64, "clean_below": 80_000_000_000u64, "clean_to": 120_000_000_000u64,
            "budget": 500_000_000_000u64,
            "classes": [
                {"kind": "cache", "items": 2, "bytes": 10_500_000_000u64, "evictable_bytes": 5_000_000_000u64,
                 "budget": 75_000_000_000u64}
            ],
            "items": [
                {"id": "cache:a", "kind": "cache", "owner": "p", "bytes": 5_000_000_000u64, "last_used": 1,
                 "state": "evictable", "reason": "planned: past max-age", "value": 12.4, "cost_s": 3110.0,
                 "uses": 2.1, "style": "value"},
                {"id": "cache:b", "kind": "cache", "owner": "p", "bytes": 5_500_000_000u64, "last_used": 2,
                 "state": "idle", "value": 600.0, "prior": true, "uses": 1.0, "style": "lru"}
            ]
        }]}));
        for want in [
            "  S 20.0 GB · F_low 80.0 GB · F_high 120.0 GB\n",
            "  keeps at most 500.0 GB\n",
            "    budget 75.0 GB\n",
            "      planned: past max-age\n",
            "      value 12.4/GB · cost 3110 s · uses 2.1 · style value\n",
            "      value (prior) 600.0/GB · uses 1.0 · style lru\n",
        ] {
            assert!(text.contains(want), "{want:?} is not in\n{text}");
        }
        for l in text.lines() {
            assert!(l.chars().count() <= WIDTH, "{l:?} is over {WIDTH} columns");
        }
        let plain = format_disk(&json!({"machines": [{
            "name": "desk", "free": 1u64, "total": 2u64, "ours": 1u64,
            "classes": [{"kind": "cache", "items": 1, "bytes": 1u64, "evictable_bytes": 0}],
            "items": [{"id": "cache:a", "kind": "cache", "owner": "p", "bytes": 1u64, "last_used": 1, "state": "idle"}]
        }]}));
        assert!(
            !plain.contains("budget") && !plain.contains("value"),
            "{plain}"
        );
    }

    /// [D] golden: `runner disk` prints each runner's free space, what drgnx keeps, the quota and btrfs's unallocated
    /// space, the use per kind with what may go, and every item with its size and state, within the width; the
    /// arguments become `runners/disk`, `runners/reclaim` and `runners/pin`.
    #[test]
    fn runner_disk_prints_classes_sizes_and_states() {
        let text = format_disk(&json!({"machines": [{
            "name": "desk", "free": 412_000_000_000u64, "total": 1_000_000_000_000u64, "ours": 88_200_000_000u64,
            "quota": 200_000_000_000u64, "btrfs_unallocated": 3_000_000_000u64,
            "classes": [
                {"kind": "build-dir", "items": 2, "bytes": 10_500_000_000u64, "evictable_bytes": 5_000_000_000u64},
                {"kind": "slot", "items": 1, "bytes": 1_200_000_000u64, "evictable_bytes": 0}
            ],
            "items": [
                {"id": "build:p-0a1b2c3d-private", "kind": "build-dir", "owner": "p", "bytes": 5_000_000_000u64,
                 "last_used": 1, "state": "evictable"},
                {"id": "slot:p-0a1b2c3d-private-and-a-long-tail", "kind": "slot", "owner": "p",
                 "bytes": 1_200_000_000u64, "last_used": 2, "state": "active"}
            ]
        }]}));
        let want = "\
desk · 412.0 GB free of 1000.0 GB · ours 88.2 GB
  quota 200.0 GB · btrfs unallocated 3.0 GB
  build-dir         2   10.5 GB    5.0 GB evictable
  slot              1    1.2 GB    0.0 GB evictable
    build:p-0a1b2c3d-private        5.0 GB evictable
    slot:p-0a1b2c3d-private-and-    1.2 GB active
";
        assert_eq!(text, want);
        for l in text.lines() {
            assert!(l.chars().count() <= WIDTH, "{l:?} is over {WIDTH} columns");
        }
        // a disk that compresses: the real bytes first, the count beside them, and each size marked as an estimate
        let real = format_disk(&json!({"machines": [{
            "name": "desk", "free": 1u64, "total": 2u64, "ours": 46_000_000_000u64, "counted": 170_000_000_000u64,
            "classes": [{"kind": "output", "items": 1, "bytes": 5_000_000_000u64, "evictable_bytes": 0}],
            "items": []
        }]}));
        assert!(
            real.contains("ours 46.0 GB\n  counted before compression 170.0 GB"),
            "{real}"
        );
        assert!(real.contains("~ 5.0 GB"), "{real}");
        // the part of a build result is named whole, not cut at 28 columns
        let pool = format_disk(&json!({"machines": [{
            "name": "desk", "free": 1u64, "total": 2u64, "ours": 1u64, "classes": [],
            "items": [{"id": "part:x0a1b2c3d4e5f.12.node_modules", "kind": "cache", "owner": "p",
                       "bytes": 9_000_000_000u64, "last_used": 1, "state": "idle"}]
        }]}));
        assert!(
            pool.contains("    part:x0a1b2c3d4e5f.12.node_modules "),
            "{pool}"
        );
        assert!(format_disk(&json!({"machines": []})).starts_with("no disk reports"));
        assert_eq!(
            p(&["disk"]),
            Ok(RunnerCommand::Disk {
                name: None,
                json: false
            })
        );
        assert_eq!(
            p(&["disk", "desk", "--json"]),
            Ok(RunnerCommand::Disk {
                name: Some("desk".into()),
                json: true
            })
        );
        assert_eq!(
            p(&["reclaim", "desk", "--dry-run"]),
            Ok(RunnerCommand::Call {
                method: "runners/reclaim",
                params: json!({"name": "desk", "dry_run": true})
            })
        );
        assert_eq!(
            p(&["pin", "desk", "build:s1", "off"]),
            Ok(RunnerCommand::Call {
                method: "runners/pin",
                params: json!({"name": "desk", "id": "build:s1", "on": false})
            })
        );
    }

    /// Pattern D: a shared machine's set reserve is shown with its role, and a runner whose floor and reserve leave no
    /// room for jobs says so in full, wrapped to the width.
    #[test]
    fn the_list_shows_the_reserve_and_no_room() {
        let mut r = runner("mac", "ready");
        r["role"] = json!("shared");
        r["reserve_mib"] = json!(2048);
        r["no_room"] = json!("mac has no room for jobs: 5376 MiB available");
        let text = format_list(&json!({"runners": [r]}));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "● mac            mine      shared 2048M · all");
        assert_eq!(lines[2], "  mac has no room for jobs: 5376 MiB available");
    }

    /// [D] pure: a runner whose disk is under its stop floor says so in the list, though it is ready
    #[test]
    fn the_list_names_a_low_disk() {
        let mut r = runner("box", "ready");
        r["low_disk"] = json!("low disk: 15.0 GB free");
        let text = format_list(&json!({"runners": [r]}));
        assert!(
            text.lines().any(|l| l == "  low disk: 15.0 GB free"),
            "{text}"
        );
    }

    /// Pattern D: the machine line says whether a person works there, from the runner's last `ready`.
    #[test]
    fn the_list_shows_whether_a_person_works_at_the_machine() {
        let mut r = runner("mac", "ready");
        r["presence"] = json!("present");
        let text = format_list(&json!({"runners": [r]}));
        assert!(
            text.lines().nth(1).unwrap().contains(" · present"),
            "{text}"
        );
        let none = format_list(&json!({"runners": [runner("mac", "ready")]}));
        assert!(
            !none.contains("present") && !none.contains("away"),
            "{none}"
        );
    }

    // [D] pure: `runner add` says a probed Linux runner builds cold when its pool file system neither clones nor overlays,
    // and says nothing of one that does either, of a Mac (it clones) or of one not probed yet
    #[test]
    fn add_says_a_runner_with_neither_clone_nor_overlay_builds_cold() {
        let r = |f: &[&str]| json!({"name": "box", "features": f});
        let note = cold_note(&r(&["podman", "kvm"])).expect("a note");
        assert!(note.contains("build cold"), "{note}");
        assert!(cold_note(&r(&["podman", "fs-clone"])).is_none());
        assert!(cold_note(&r(&["podman", "fs-overlay"])).is_none());
        assert!(cold_note(&r(&["host-jobs", "fs-clone"])).is_none());
        assert!(cold_note(&r(&[])).is_none(), "not probed yet");
    }

    // [D] pure (runners batch 2): a runner still on an older bundle than the hub's says so and why, with the way to try
    // again; `runner upgrade NAME` is that call
    #[test]
    fn the_list_shows_a_stale_bundle_and_upgrade_is_its_call() {
        let mut r = runner("desktop", "ready");
        r["stale_bundle"] = json!("the hub's bundle was not copied: disk full");
        let text = format_list(&json!({"runners": [r]}));
        // wrapped to the width: read as one line
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains(
                "old bundle: the hub's bundle was not copied: disk full (drgnx runner upgrade desktop)"
            ),
            "{text}"
        );
        assert_eq!(
            p(&["upgrade", "desktop"]),
            Ok(RunnerCommand::Call {
                method: "runners/upgrade",
                params: json!({"name": "desktop"}),
            })
        );
    }

    // [D] pure: a runner whose account another drgnx runner has says so with the hub's words, and so does this machine's
    // own runner, which is no row: also when the list has no runner
    #[test]
    fn the_list_says_that_another_runner_has_the_account() {
        let why = "this account already has a drgnx runner (the runner in /other of hub hub, process 7, serving)";
        let mut r = runner("desktop", "unreachable");
        r["account_taken"] = json!(why);
        for (list, whose) in [
            (json!({"runners": [r]}), ""),
            (json!({"runners": [], "local_off": why}), "this machine: "),
        ] {
            let text = format_list(&list);
            let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(flat.contains(&format!("{whose}{why}")), "{text}");
        }
    }

    // [D] pure: `runner upgrade` copies the bundle and `runner check` runs the checks of an add on the host, so each may take
    // as long as an add; a call that changes a word at the hub is quick
    #[test]
    fn an_upgrade_and_a_check_may_take_as_long_as_an_add() {
        for method in ["runners/add", "runners/upgrade", "runners/check"] {
            assert_eq!(within(method), ADD, "{method}");
        }
        assert_eq!(within("runners/pause"), CALL);
    }

    // [D] pure (runner faults, item 4: the user wants to pause a runner): `runner pause NAME` and `runner resume NAME` are
    // one call each, this machine is `local` as for any runner, and the list says who paused a runner and how it resumes
    #[test]
    fn runner_pause_and_resume_are_one_call_each_and_the_list_says_who_paused() {
        for (word, method) in [("pause", "runners/pause"), ("resume", "runners/resume")] {
            for name in ["desktop", "local"] {
                assert_eq!(
                    p(&[word, name]),
                    Ok(RunnerCommand::Call {
                        method,
                        params: json!({"name": name}),
                    })
                );
            }
            assert!(p(&[word]).is_err(), "{word} needs a name");
        }
        let mut r = runner("desktop", "ready");
        r["paused_by"] = json!("user");
        let text = format_list(&json!({"runners": [r]}));
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat.contains("paused by user: no new job (drgnx runner resume desktop)"),
            "{text}"
        );
        let none = format_list(&json!({"runners": [runner("desktop", "ready")]}));
        assert!(!none.contains("paused"), "{none}");
    }

    // [D] pure
    #[test]
    fn the_arguments_become_the_hubs_calls() {
        assert_eq!(
            p(&["list", "--json"]),
            Ok(RunnerCommand::List { json: true })
        );
        assert_eq!(
            p(&[
                "add", "desk", "--trust", "mine", "--role", "shared", "--root", "/srv/r"
            ]),
            Ok(RunnerCommand::Call {
                method: "runners/add",
                params: json!({"host": "desk", "trust": "mine", "role": "shared", "root": "/srv/r"}),
            })
        );
        // a Mac in another account, or an administrator's: each allowance is its own flag
        assert_eq!(
            p(&[
                "add",
                "me@mac",
                "--trust",
                "mine",
                "--allow-own-account",
                "--allow-admin"
            ]),
            Ok(RunnerCommand::Call {
                method: "runners/add",
                params: json!({"host": "me@mac", "trust": "mine", "allow_own_account": true, "allow_admin": true}),
            })
        );
        // a shared machine's reserve for its user, at add and after; a role change is applied at once
        assert_eq!(
            p(&[
                "add",
                "mac",
                "--trust",
                "mine",
                "--role",
                "shared",
                "--reserve-mib",
                "2048"
            ]),
            Ok(RunnerCommand::Call {
                method: "runners/add",
                params: json!({"host": "mac", "trust": "mine", "role": "shared", "reserve_mib": 2048}),
            })
        );
        assert_eq!(
            p(&[
                "profile",
                "mac",
                "--role",
                "shared",
                "--reserve-mib",
                "1024"
            ]),
            Ok(RunnerCommand::Call {
                method: "runners/set",
                params: json!({"name": "mac", "role": "shared", "reserve_mib": 1024}),
            })
        );
        assert_eq!(
            p(&["profile", "mac", "--role", "dedicated"]),
            Ok(RunnerCommand::Call {
                method: "runners/set",
                params: json!({"name": "mac", "role": "dedicated"}),
            })
        );
        // the user sets a reserve on both kinds of machine
        assert_eq!(
            p(&[
                "profile",
                "mac",
                "--away-reserve-mib",
                "8192",
                "--dedicated-reserve-mib",
                "2048",
                "--dedicated-reserve-threads",
                "2"
            ]),
            Ok(RunnerCommand::Call {
                method: "runners/set",
                params: json!({"name": "mac", "away_reserve_mib": 8192,
                    "dedicated_reserve_mib": 2048, "dedicated_reserve_threads": 2}),
            })
        );
        assert!(p(&["profile", "mac", "--dedicated-reserve-mib", "lots"]).is_err());
        assert!(p(&["profile", "mac", "dedicated"]).is_err());
        assert!(p(&["add", "mac", "--trust", "mine", "--reserve-mib", "lots"]).is_err());
        // the desktop's reserve: 2048 MiB and 2 threads on a dedicated machine, written into its `jobs.sizing` by the hub
        assert_eq!(
            p(&[
                "profile",
                "desktop",
                "--role",
                "dedicated",
                "--reserve-mib",
                "2048",
                "--reserve-threads",
                "2"
            ]),
            Ok(RunnerCommand::Call {
                method: "runners/set",
                params: json!({"name": "desktop", "role": "dedicated", "reserve_mib": 2048, "reserve_threads": 2}),
            })
        );
        assert!(p(&["profile", "desktop", "--reserve-threads", "two"]).is_err());
        assert!(p(&["profile", "mac", "--role", "big"]).is_err());
        // the timing island, as the user names it (the runner checks it against its caches)
        assert_eq!(
            p(&["profile", "desk", "--island", "0-5,12-17"]),
            Ok(RunnerCommand::Call {
                method: "runners/set",
                params: json!({"name": "desk", "island": "0-5,12-17"}),
            })
        );
        // the IO gate's limit (Task 23: the desktop's is 35), at add and after
        assert_eq!(
            p(&[
                "add",
                "desktop",
                "--trust",
                "mine",
                "--role",
                "dedicated",
                "--root",
                "/srv/builder/runner",
                "--prefix",
                "bld-run",
                "--io-pct",
                "35"
            ]),
            Ok(RunnerCommand::Call {
                method: "runners/add",
                params: json!({"host": "desktop", "trust": "mine", "role": "dedicated",
                    "root": "/srv/builder/runner", "prefix": "bld-run", "io_pct": 35}),
            })
        );
        assert_eq!(
            p(&["profile", "desktop", "--io-pct", "35"]),
            Ok(RunnerCommand::Call {
                method: "runners/set",
                params: json!({"name": "desktop", "io_pct": 35}),
            })
        );
        for (word, on) in [("off", false), ("on", true)] {
            assert_eq!(
                p(&["profile", "desktop", "--battery-ok", word]),
                Ok(RunnerCommand::Call {
                    method: "runners/set",
                    params: json!({"name": "desktop", "battery_ok": on}),
                })
            );
        }
        assert!(p(&["profile", "desktop", "--battery-ok", "maybe"]).is_err());
        assert!(p(&["add", "desktop", "--trust", "mine", "--io-pct", "lots"]).is_err());
        assert!(p(&["profile", "desktop", "--io-pct", "-1"]).is_err());
        // a container feature, per runner and per project
        assert_eq!(
            p(&["feature", "desk", "render", "on", "--project", "drgnx"]),
            Ok(RunnerCommand::Call {
                method: "runners/feature",
                params: json!({"name": "desk", "project": "drgnx", "feature": "render", "on": true}),
            })
        );
        assert_eq!(
            p(&["feature", "desk", "build-net", "on", "--project", "drgnx"]),
            Ok(RunnerCommand::Call {
                method: "runners/feature",
                params: json!({"name": "desk", "project": "drgnx", "feature": "build-net", "on": true}),
            })
        );
        // the nested-containers design: the user's grant of one project's nested containers on one runner
        assert_eq!(
            p(&[
                "feature",
                "desk",
                "nested-containers",
                "on",
                "--project",
                "drgnx"
            ]),
            Ok(RunnerCommand::Call {
                method: "runners/feature",
                params: json!({"name": "desk", "project": "drgnx", "feature": "nested-containers", "on": true}),
            })
        );
        assert!(
            p(&["feature", "desk", "render", "on"]).is_err(),
            "a project is needed"
        );
        assert!(p(&["feature", "desk", "gpu", "on", "--project", "x"]).is_err());
        assert!(p(&["feature", "desk", "kvm", "maybe", "--project", "x"]).is_err());
        assert_eq!(
            p(&["trust", "desk", "shared"]),
            Ok(RunnerCommand::Call {
                method: "runners/set",
                params: json!({"name": "desk", "trust": "shared"}),
            })
        );
        assert_eq!(
            p(&["remove", "desk"]),
            Ok(RunnerCommand::Remove {
                name: "desk".into(),
                yes: false
            })
        );
        // the key audit: every row, or one key's, or one job's
        assert_eq!(
            p(&["audit"]),
            Ok(RunnerCommand::Call {
                method: "runners/audit",
                params: json!({}),
            })
        );
        assert_eq!(
            p(&["audit", "--key", "CRATES_IO_TOKEN", "--job", "x1"]),
            Ok(RunnerCommand::Call {
                method: "runners/audit",
                params: json!({"key": "CRATES_IO_TOKEN", "job": "x1"}),
            })
        );
        for bad in [
            &[][..],
            &["frobnicate"],
            &["add", "desk"],
            &["add", "desk", "--trust", "friends"],
            &["add", "desk", "--trust", "mine", "--accept", "some"],
            &["trust", "desk", "friends"],
            &["check"],
            &["list", "extra"],
            &["remove", "desk", "--json"],
            &["audit", "x1"],
            &["audit", "--since", "1d"],
            &["disk", "a", "b"],
            &["reclaim"],
            &["reclaim", "desk", "--yes"],
            &["pin", "desk", "build:s1", "maybe"],
            &["pin", "desk", "build:s1"],
        ] {
            assert!(p(bad).is_err(), "{bad:?} should not parse");
        }
        assert!(remove_note("desk").contains("run again with --yes"));
        assert_eq!(
            p(&[
                "cloud",
                "setup",
                "aws",
                "--regions",
                "eu-west-1,us-east-1",
                "--sizes",
                "m7g.large"
            ]),
            Ok(RunnerCommand::CloudSetupAws {
                hub: "hub".into(),
                regions: vec!["eu-west-1".into(), "us-east-1".into()],
                sizes: vec!["m7g.large".into()],
            })
        );
        assert_eq!(
            p(&["cloud", "cost"]),
            Ok(RunnerCommand::Call {
                method: "runners/cloud/cost",
                params: json!({})
            })
        );
        assert_eq!(
            p(&["cloud", "rotate-ca"]),
            Ok(RunnerCommand::Call {
                method: "runners/cloud/rotate-ca",
                params: json!({})
            })
        );
        assert_eq!(
            p(&["cloud", "off"]),
            Ok(RunnerCommand::CloudOff { yes: false })
        );
        assert_eq!(
            p(&["cloud", "off", "--yes"]),
            Ok(RunnerCommand::CloudOff { yes: true })
        );
        assert!(p(&["cloud", "cost", "--yes"]).is_err());
        assert!(cloud_off_note().contains("run again with --yes"));
        assert!(p(&["cloud", "setup", "aws", "--sizes", "m7g.large"]).is_err());
        assert!(p(&["cloud", "setup", "gcp", "--regions", "r", "--sizes", "s"]).is_err());
        assert_eq!(
            p(&["cloud", "setup", "gcp", "--project", "p1"]),
            Ok(RunnerCommand::CloudSetupGcp {
                hub: "hub".into(),
                project: "p1".into(),
                member: None,
            })
        );
        assert_eq!(
            p(&[
                "cloud",
                "setup",
                "gcp",
                "--project",
                "p1",
                "--member",
                "user:me@example.org"
            ]),
            Ok(RunnerCommand::CloudSetupGcp {
                hub: "hub".into(),
                project: "p1".into(),
                member: Some("user:me@example.org".into()),
            })
        );
        let out = setup_gcp_text("hub", "p1", None);
        assert!(out.contains("\"includedPermissions\""), "{out}");
        assert!(
            out.contains("gcloud iam roles create drgnxRunner --project=p1"),
            "{out}"
        );
        assert!(
            out.contains(&leidangr::runners::cloud::gcp::condition("p1")),
            "{out}"
        );
    }

    /// [D] pure: spans read as a number and a unit, a bare number is seconds, and nonsense is none.
    #[test]
    fn spans_read_as_a_number_and_a_unit() {
        assert_eq!(parse_span("90s"), Some(90_000));
        assert_eq!(parse_span("15m"), Some(900_000));
        assert_eq!(parse_span("1h"), Some(3_600_000));
        assert_eq!(parse_span("2d"), Some(172_800_000));
        assert_eq!(parse_span("30"), Some(30_000));
        assert_eq!(parse_span(""), None);
        assert_eq!(parse_span("h"), None);
        assert_eq!(parse_span("5x"), None);
        assert_eq!(parse_span("-5m"), None);
    }

    /// [D] pure: `top` and `telemetry` parse, with their defaults and options, and refuse what they can't take.
    #[test]
    fn top_and_telemetry_parse() {
        assert_eq!(
            p(&["top"]),
            Ok(RunnerCommand::Top {
                name: None,
                every_ms: 1000
            })
        );
        assert_eq!(
            p(&["top", "desk", "--every", "5"]),
            Ok(RunnerCommand::Top {
                name: Some("desk".into()),
                every_ms: 5
            })
        );
        assert!(p(&["top", "a", "b"]).is_err());
        assert!(p(&["top", "--every", "fast"]).is_err());
        assert_eq!(
            p(&["telemetry", "desk"]),
            Ok(RunnerCommand::Telemetry {
                name: "desk".into(),
                level: "runner".into(),
                ids: vec![],
                since_ms: 3_600_000,
                step_ms: 0,
                json: false,
            })
        );
        assert_eq!(
            p(&[
                "telemetry",
                "desk",
                "--since",
                "15m",
                "--level",
                "slot",
                "--ids",
                "s1-0,s2-0",
                "--step",
                "1000",
                "--json"
            ]),
            Ok(RunnerCommand::Telemetry {
                name: "desk".into(),
                level: "slot".into(),
                ids: vec!["s1-0".into(), "s2-0".into()],
                since_ms: 900_000,
                step_ms: 1000,
                json: true,
            })
        );
        assert!(p(&["telemetry"]).is_err());
        assert!(p(&["telemetry", "desk", "--level", "disk"]).is_err());
        assert!(p(&["telemetry", "desk", "--since", "soon"]).is_err());
    }

    /// [D] pure: the live view: the machine line, then a row per slot and per job, each within 60 columns.
    #[test]
    fn top_shows_the_machine_slots_and_jobs() {
        let mut latest = std::collections::BTreeMap::new();
        let mut put = |level: &str, id: &str, vals: &[(&str, f64)]| {
            latest.insert(
                (level.to_string(), id.to_string()),
                vals.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            );
        };
        put(
            "runner",
            "runner",
            &[
                ("cpu", 1.04),
                ("mem_avail_mib", 7812.4),
                ("psi_cpu", 1.5),
                ("psi_mem", 0.0),
                ("psi_io", 12.0),
                ("free_for_jobs_mib", 1234.0),
            ],
        );
        put("slot", "s1-0", &[("cpu", 0.3), ("mem_mib", 256.0)]);
        put(
            "job",
            "a3f",
            &[("cpu", 1.0), ("mem_mib", 1024.4), ("io_mibs", 2.51)],
        );
        let text = format_top("r1", &latest);
        let want = "\
r1  cpu 1.0  avail 7812M  psi 1.5/0.0/12.0  for jobs 1234M
level id               cpu  mem MiB io MiB/s
slot  s1-0             0.3      256      0.0
job   a3f              1.0     1024      2.5
";
        assert_eq!(text, want);
        for l in text.lines() {
            assert!(l.chars().count() <= WIDTH, "{l:?}");
        }
        assert!(format_top("r1", &Default::default()).contains("no samples yet"));
    }

    // [D] networking design 9.2: the user confirms a host key by its fingerprint, `--pin`, once per key
    #[test]
    fn runner_add_takes_the_confirmed_fingerprints_as_pins() {
        assert_eq!(
            p(&[
                "add",
                "desk",
                "--trust",
                "mine",
                "--pin",
                "SHA256:aaa",
                "--pin",
                "SHA256:bbb"
            ]),
            Ok(RunnerCommand::Call {
                method: "runners/add",
                params: json!({"host": "desk", "trust": "mine", "pin": ["SHA256:aaa", "SHA256:bbb"]}),
            })
        );
        assert!(p(&["check", "desk", "--pin", "SHA256:aaa"]).is_err());
    }

    // [D] pure: the text of an unknown host key says what the host presents and the command that confirms it
    #[test]
    fn an_unconfirmed_host_key_is_shown_with_its_fingerprints_and_the_command_that_confirms_it() {
        let keys = [
            ("ssh-ed25519".to_string(), "SHA256:aaa".to_string()),
            ("ssh-rsa".to_string(), "SHA256:bbb".to_string()),
        ];
        let text = unconfirmed_text("desk", &keys, "drgnx runner add desk --trust mine");
        assert!(
            text.contains("desk") && text.contains("not known"),
            "{text}"
        );
        assert!(text.contains("ssh-ed25519 SHA256:aaa"), "{text}");
        assert!(text.contains("ssh-rsa SHA256:bbb"), "{text}");
        assert!(
            text.contains("drgnx runner add desk --trust mine --pin SHA256:aaa --pin SHA256:bbb"),
            "{text}"
        );
        for l in text.lines() {
            assert!(l.chars().count() <= WIDTH + 40, "{l:?}");
        }
    }
}
