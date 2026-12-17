//! Runner-host tests: they run inside a fake runner (`test/runners/`), as the user `runner` with its user manager,
//! never on a developer's machine:
//!
//! ```text
//! cargo test -p sleipnir --no-default-features --features linux --test runner_host --no-run
//! fleet.sh host <the test binary> [FILTER]      # --ignored, in every runner
//! ```
//!
//! Each names its pattern. A child the test starts is this binary again, running one of the `child_*` entries with
//! its orders in the environment; outside a test that starts it, a child entry does nothing.
#![cfg(target_os = "linux")]

use sleipnir::linux::reserve::{self, Reservation, Reservations};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::Duration;

mod support;

/// Starts this test binary as child ENTRY with ENV.
fn child(b: &saman::Blocking, entry: &str, env: &[(&str, &str)]) -> Child {
    let extra: Vec<(&str, &std::ffi::OsStr)> = env
        .iter()
        .map(|(k, v)| (*k, std::ffi::OsStr::new(*v)))
        .collect();
    let spec = support::spec(
        std::env::current_exe().unwrap(),
        &["--ignored", "--exact", entry, "--test-threads=1", "--quiet"],
        &extra,
    );
    support::start(
        b,
        &spec,
        false,
        draugr::Redirect::Inherit,
        draugr::Redirect::Inherit,
    )
}

fn exists(b: &saman::Blocking, p: &Path) -> Option<()> {
    eitri::fs::present(b, p).then_some(())
}

fn boot_id(b: &saman::Blocking) -> String {
    eitri::read_string(
        b,
        std::path::Path::new("/proc/sys/kernel/random/boot_id"),
        eitri::SMALL_FILE,
    )
    .unwrap()
    .trim()
    .to_string()
}

fn now_s() -> u64 {
    skuld::host_now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A child of `two_admissions_in_one_second_cannot_both_fit`: under the admission lock it announces
/// `<name>.inside`, waits for `<name>.go`, counts the others against the budget and either writes its own reservation
/// (`<name>.admitted`) or not (`<name>.refused`); then it parks, alive, until `<name>.exit`.
#[test]
#[ignore = "runner-host"]
fn child_admits() {
    saman::entry(|b| {
        let Ok(dir) = std::env::var("SLEIPNIR_ADMIT_DIR") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let name = std::env::var("SLEIPNIR_ADMIT_NAME").unwrap();
        let (budget, need): (u64, u64) = (3000, 2000);
        let rs = Reservations::at(&dir.join("run"));
        let me = std::process::id();
        let start = reserve::start_time(b, me).unwrap();
        let mark = |what: &str| {
            eitri::replace_file(
                b,
                std::path::Path::new(&dir.join(format!("{name}.{what}"))),
                b"",
            )
            .unwrap()
        };
        rs.with_admit_lock(b, || {
            mark("inside");
            skuld::wait_until("the test's go", 60, || {
                exists(b, &dir.join(format!("{name}.go")))
            });
            let others = rs.read_others(b, &name);
            let used = forseti::count_others(
                &others,
                &boot_id(b),
                &|pid, t| reserve::alive(b, pid, t),
                &name,
                now_s(),
            );
            if used + need <= budget {
                rs.put(
                    b,
                    &Reservation {
                        scheduler: name.clone(),
                        pid: me,
                        boot_id: boot_id(b),
                        start_time: start,
                        job: "j1".into(),
                        reserve_mib: need,
                        current_mib: 0,
                        expires: now_s() + 3600,
                    },
                )
                .unwrap();
                mark("admitted");
            } else {
                mark("refused");
            }
        })
        .unwrap();
        skuld::wait_until("the test's exit", 120, || {
            exists(b, &dir.join(format!("{name}.exit")))
        });
    })
    .unwrap();
}

/// [C] Two schedulers admit against one budget that fits one job: the second can't even look while the first holds
/// the lock (a window shows it never gets inside), and once the first has written its reservation the second sees it
/// and refuses. The sum admitted stays within the budget.
#[test]
#[ignore = "runner-host"]
fn two_admissions_in_one_second_cannot_both_fit() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_str().unwrap().to_string();
        let f = |n: &str| d.path().join(n);
        let mut a = child(
            b2,
            "child_admits",
            &[
                ("SLEIPNIR_ADMIT_DIR", &dir),
                ("SLEIPNIR_ADMIT_NAME", "sched-a"),
            ],
        );
        skuld::wait_until("a inside the lock", 60, || exists(b2, &f("sched-a.inside")));
        let mut b = child(
            b2,
            "child_admits",
            &[
                ("SLEIPNIR_ADMIT_DIR", &dir),
                ("SLEIPNIR_ADMIT_NAME", "sched-b"),
            ],
        );
        skuld::window(
            Duration::from_millis(500),
            "b gets inside while a holds the lock",
        );
        assert!(
            !eitri::fs::present(b2, f("sched-b.inside")),
            "b was inside the lock while a held it"
        );
        eitri::replace_file(b2, std::path::Path::new(&f("sched-a.go")), b"").unwrap();
        skuld::wait_until("a decided", 60, || {
            exists(b2, &f("sched-a.admitted")).or(exists(b2, &f("sched-a.refused")))
        });
        skuld::wait_until("b inside the lock", 60, || exists(b2, &f("sched-b.inside")));
        eitri::replace_file(b2, std::path::Path::new(&f("sched-b.go")), b"").unwrap();
        skuld::wait_until("b decided", 60, || {
            exists(b2, &f("sched-b.admitted")).or(exists(b2, &f("sched-b.refused")))
        });
        let admitted: Vec<&str> = ["sched-a", "sched-b"]
            .into_iter()
            .filter(|n| eitri::fs::present(b2, f(&format!("{n}.admitted"))))
            .collect();
        assert_eq!(
            admitted,
            ["sched-a"],
            "one admission fits the budget, and it is the first"
        );
        assert!(eitri::fs::present(b2, f("sched-b.refused")));
        let held: u64 = Reservations::at(&f("run"))
            .read_others(b2, "nobody")
            .iter()
            .map(|r| r.reserve_mib)
            .sum();
        assert!(held <= 3000, "{held} MiB admitted against 3000");
        for n in ["sched-a", "sched-b"] {
            eitri::replace_file(b2, std::path::Path::new(&f(&format!("{n}.exit"))), b"").unwrap();
        }
        assert!(a.wait().unwrap().success() && b.wait().unwrap().success());
    })
    .unwrap();
}

/// [C] A reservation counts while its process lives and stops counting once it is gone; a reused pid (another start
/// time) never counts.
#[test]
#[ignore = "runner-host"]
fn a_dead_pids_reservation_is_ignored() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let rs = Reservations::at(d.path());
        // a real process that parks on its stdin
        let mut p = support::start(
            b,
            &support::spec("cat", &[] as &[&str], &[]),
            true,
            draugr::Redirect::Inherit,
            draugr::Redirect::Inherit,
        );
        let pid = p.id();
        let start = reserve::start_time(b, pid).unwrap();
        let r = |start_time: u64, job: &str| Reservation {
            scheduler: "jobq".into(),
            pid,
            boot_id: boot_id(b),
            start_time,
            job: job.into(),
            reserve_mib: 1024,
            current_mib: 2048,
            expires: now_s() + 3600,
        };
        rs.put(b, &r(start, "live")).unwrap();
        rs.put(b, &r(start + 1, "reused")).unwrap();
        let count = || {
            forseti::count_others(
                &rs.read_others(b, "me"),
                &boot_id(b),
                &|p, t| reserve::alive(b, p, t),
                "me",
                now_s(),
            )
        };
        assert_eq!(
            count(),
            2048,
            "the live one at max(reserve, current); the reused pid not at all"
        );
        drop(p.stdin.take());
        assert!(p.wait().unwrap().success());
        assert!(!reserve::alive(b, pid, start));
        assert_eq!(count(), 0);
    })
    .unwrap();
}

// ---- the executor: the slice tree, units, job-exec ----

use sleipnir::linux::jobexec::JobExec;
use sleipnir::linux::parse::Parser;
use sleipnir::linux::podman::{
    self, Caps, ContainerImage, ContainerReq, OutputMount, RunnerArgs, RunnerMounts,
};
use sleipnir::linux::probe::Probe;
use sleipnir::linux::result::ResultJson;
use sleipnir::linux::{slices, unit};

/// The fake runner's base image, preloaded in its store.
const BASE: &str = "registry.fedoraproject.org/fedora:45";
/// The slice root and the container prefix of these tests: never a real runner's.
const ROOT: &str = "sltest";
const PREFIX: &str = "sltest-run";

/// Runs PROGRAM ARGS and answers its stdout; panics with its output when it fails.
fn run(b: &saman::Blocking, program: &str, args: &[&str]) -> String {
    let out = sleipnir::tool::limited(b, Path::new(program), args, &[], TOOL_LIMIT).expect("spawn");
    assert!(
        out.status.success(),
        "{program} {args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The base image's reference pinned by digest, as the allow-list holds images.
fn base_ref(b: &saman::Blocking) -> String {
    let d = run(
        b,
        "podman",
        &["image", "inspect", BASE, "--format", "{{.Digest}}"],
    );
    format!("registry.fedoraproject.org/fedora@{d}")
}

fn caps(b: &saman::Blocking, memory: &str) -> Caps {
    Caps {
        images: vec![ContainerImage {
            name: "base".into(),
            image: base_ref(b),
        }],
        memory: memory.into(),
        cpus: 1,
        pids: 100,
        proxy: None,
        net_hosts: vec![],
        pins: vec![],
    }
}

/// `podman run …` for job ID in its slice, with CMD in the base image, through the shared argv builder.
fn podman_run(
    b: &saman::Blocking,
    id: &str,
    source: &Path,
    target: &Path,
    memory: &str,
    cmd: &[&str],
) -> Vec<String> {
    podman_run_tmp(b, id, source, target, memory, cmd, None)
}

/// [`podman_run`] with `/tmp` a host folder TMP (`tmp = "disk"`) instead of the memory tmpfs.
fn podman_run_tmp(
    b: &saman::Blocking,
    id: &str,
    source: &Path,
    target: &Path,
    memory: &str,
    cmd: &[&str],
    tmp: Option<&Path>,
) -> Vec<String> {
    let req = ContainerReq {
        features: vec![],
        image: "base".into(),
        argv: cmd.iter().map(|s| s.to_string()).collect(),
        worktree: source.to_path_buf(),
        subdir: PathBuf::new(),
        job: id.into(),
        net: false,
        keys: None,
        runner: Some(RunnerMounts {
            writes_tree: false,
            overlay: None,
            outputs: vec![OutputMount {
                layer: None,
                host: target.to_path_buf(),
                inside: "/outputs/scratch".into(),
            }],
            caches: vec![],
            git_ro: None,
            jobserver: None,
            trace: None,
            uses: vec![],
            out: None,
            env: vec![],
        }),
    };
    let mut ra = RunnerArgs::runner(PREFIX, "hubtest", &slices::job_slice(ROOT, id).unwrap());
    ra.tmp = tmp.map(Path::to_path_buf);
    let mut a = vec!["podman".to_string()];
    a.extend(
        podman::argv(&req, &caps(b, memory), &ra)
            .unwrap()
            .into_iter()
            .map(|s| s.into_string().unwrap()),
    );
    a
}

/// [`podman_run`] with the source under the attempt's own writable layer LAYER.
fn podman_run_layer(
    b: &saman::Blocking,
    id: &str,
    source: &Path,
    target: &Path,
    cmd: &[&str],
    layer: &sleipnir::linux::overlay::Overlay,
) -> Vec<String> {
    let req = ContainerReq {
        features: vec![],
        image: "base".into(),
        argv: cmd.iter().map(|s| s.to_string()).collect(),
        worktree: source.to_path_buf(),
        subdir: PathBuf::new(),
        job: id.into(),
        net: false,
        keys: None,
        runner: Some(RunnerMounts {
            writes_tree: false,
            overlay: Some(layer.clone()),
            outputs: vec![OutputMount {
                layer: None,
                host: target.to_path_buf(),
                inside: "/outputs/scratch".into(),
            }],
            caches: vec![],
            git_ro: None,
            jobserver: None,
            trace: None,
            uses: vec![],
            out: None,
            env: vec![],
        }),
    };
    let ra = RunnerArgs::runner(PREFIX, "hubtest", &slices::job_slice(ROOT, id).unwrap());
    let mut a = vec!["podman".to_string()];
    a.extend(
        podman::argv(&req, &caps(b, "256M"), &ra)
            .unwrap()
            .into_iter()
            .map(|s| s.into_string().unwrap()),
    );
    a
}

fn probe(b: &saman::Blocking) -> Probe {
    Probe::system(
        b,
        "runner",
        "sltest",
        ROOT,
        Path::new("/tmp"),
        forseti::Profile::Dedicated,
    )
    .unwrap()
}

/// A job's folder, its source and target, under the runner's /tmp.
struct JobDir {
    _d: tempfile::TempDir,
    dir: PathBuf,
    source: PathBuf,
    target: PathBuf,
}

fn job_dir(b: &saman::Blocking) -> JobDir {
    let d = tempfile::Builder::new()
        .prefix("sltest")
        .tempdir_in("/tmp")
        .unwrap();
    let (dir, source, target) = (
        d.path().join("job"),
        d.path().join("src"),
        d.path().join("target"),
    );
    for p in [&dir, &source, &target] {
        eitri::fs::create_dir_all(b, p).unwrap();
    }
    JobDir {
        dir,
        source,
        target,
        _d: d,
    }
}

/// The pid of our container NAME once podman says it runs.
fn running_pid(b: &saman::Blocking, name: &str) -> u32 {
    skuld::wait_until(&format!("{name} running"), 120, || {
        let out = podman(b, &["inspect", "-f", "{{.State.Pid}}", name])?;
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|p| *p > 0)
    })
}

fn proc_file(b: &saman::Blocking, pid: u32, f: &str) -> String {
    eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{pid}/{f}")),
        eitri::SMALL_FILE,
    )
    .unwrap_or_default()
}

fn cgroup_of(b: &saman::Blocking, pid: u32) -> String {
    proc_file(b, pid, "cgroup")
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .unwrap_or("")
        .to_string()
}

fn status_field(b: &saman::Blocking, pid: u32, key: &str) -> String {
    proc_file(b, pid, "status")
        .lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
        .unwrap_or("")
        .trim()
        .to_string()
}

fn main_pid(b: &saman::Blocking, unit: &str) -> u32 {
    run(
        b,
        "systemctl",
        &["--user", "show", "-p", "MainPID", "--value", unit],
    )
    .parse()
    .unwrap_or(0)
}

/// After a job slice was stopped: its container NAME stopped with it (conmon went too, so podman's `--rm` never ran
/// and the exited container is the runner's cleanup to remove); the test removes it.
fn stopped_with_its_slice(b: &saman::Blocking, name: &str) {
    skuld::wait_until(&format!("{name} stopped with its slice"), 120, || {
        let out = podman(b, &["inspect", "-f", "{{.State.Running}}", name])?;
        let running = String::from_utf8_lossy(&out.stdout).trim() == "true";
        (!running).then_some(())
    });
    // the container may already be gone: the wait below says so
    drop(podman(b, &["rm", "-f", "-t", "0", name]));
    skuld::wait_until(&format!("{name} removed"), 120, || gone(b, name));
}

/// How long one tool call of these rows may take.
const TOOL_LIMIT: Duration = Duration::from_secs(120);

/// `podman ARGS`, its output (none when it could not run).
fn podman(b: &saman::Blocking, args: &[&str]) -> Option<sleipnir::tool::Output> {
    sleipnir::tool::limited(b, Path::new("podman"), args, &[], TOOL_LIMIT).ok()
}

fn gone(b: &saman::Blocking, name: &str) -> Option<()> {
    let out = podman(b, &["container", "exists", name])?;
    (!out.status.success()).then_some(())
}

fn unit_req(name: &str, id: &str, log: &Path, argv: Vec<String>) -> unit::UnitReq {
    unit::UnitReq {
        unit: name.into(),
        id: id.into(),
        attempt: 1,
        slice: slices::job_slice(ROOT, id).unwrap(),
        runtime_max_s: 600,
        log: log.to_path_buf(),
        env: vec![],
        argv,
        binds_to: None,
    }
}

/// The sleipnir binary in the runner (`fleet.sh put` puts it in /fleet/share).
fn sleipnir_bin() -> String {
    std::env::var("SLEIPNIR_TEST_BIN")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_sleipnir").to_string())
}

fn spec(id: &str, j: &JobDir, argv: Vec<String>) -> JobExec {
    JobExec {
        id: id.into(),
        attempt: 1,
        machine: "runner".into(),
        slice: slices::job_slice(ROOT, id).unwrap(),
        argv,
        env: vec![],
        cwd: None,
        log: j.dir.join(format!("{id}.1.log")),
        state_logs: vec![],
        overlay: None,
        report: None,
        keyed: false,
        no_trace: None,
        parser: Parser::Exit,
        expect: forseti::Expect::default(),
        grant: forseti::Grant {
            cores: 1,
            mem_cap_mib: 256,
            reserve_mib: 128,
        },
        timeout_s: 300,
        stall_s: None,
        silent_s: None,
        cpu_s: None,
        unit_from_argv: None,
        helper: None,
        cache_stats: None,
    }
}

/// Starts SPEC as its unit running `sleipnir job-exec`.
/// A file's modification time.
fn mtime(b: &saman::Blocking, p: &Path) -> std::time::SystemTime {
    eitri::fs::metadata(b, p).unwrap().modified().unwrap()
}

fn start_job(b: &saman::Blocking, name: &str, s: &JobExec, j: &JobDir) {
    s.write(b, &j.dir).unwrap();
    unit::start(
        b,
        &unit_req(
            name,
            &s.id,
            &s.log,
            vec![
                sleipnir_bin(),
                "job-exec".into(),
                j.dir.display().to_string(),
            ],
        ),
    )
    .unwrap();
}

fn result_of(b: &saman::Blocking, j: &JobDir) -> ResultJson {
    skuld::wait_until("result.json", 300, || ResultJson::read(b, &j.dir).ok())
}

/// [C] The slice tree takes the container (jobq spike 1's readings, on the runner's own tree): a container started
/// by a unit in the job's slice lands under `<root>-work-<id>.slice`; `AllowedCPUs` on the work slice reaches it,
/// through systemd or the direct write; `MemoryMax` on the root bounds it; it runs at OOM score 1000, while the podman
/// client and conmon stay in the unit at 900.
#[test]
#[ignore = "runner-host"]
fn slice_tree_takes_the_container() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Workstation).unwrap();
        let p = probe(b);
        let root_dir = p.slice_dir(&format!("{ROOT}.slice"));
        assert_eq!(
            eitri::read_string(
                b,
                std::path::Path::new(&root_dir.join("cpu.weight")),
                eitri::SMALL_FILE
            )
            .unwrap()
            .trim(),
            "20"
        );
        slices::set(b, &format!("{ROOT}.slice"), &[("MemoryMax", "1G".into())]).unwrap();
        let log = j.dir.join("s1.log");
        unit::start(
            b,
            &unit_req(
                "sltest-s1-1",
                "s1",
                &log,
                podman_run(b, "s1", &j.source, &j.target, "256M", &["sleep", "600"]),
            ),
        )
        .unwrap();
        let pid = running_pid(b, "sltest-run-s1");
        // 1. under the job slice
        let cg = cgroup_of(b, pid);
        assert!(
            cg.contains("/sltest.slice/sltest-work.slice/sltest-work-s1.slice/"),
            "{cg}"
        );
        // 3. the root's cap
        assert_eq!(
            eitri::read_string(
                b,
                std::path::Path::new(&root_dir.join("memory.max")),
                eitri::SMALL_FILE
            )
            .unwrap()
            .trim(),
            "1073741824"
        );
        // 4. OOM scores: the container 1000; the podman client and conmon in the unit, at 900
        assert_eq!(proc_file(b, pid, "oom_score_adj").trim(), "1000");
        let conmon: u32 = run(
            b,
            "podman",
            &["inspect", "-f", "{{.State.ConmonPid}}", "sltest-run-s1"],
        )
        .parse()
        .unwrap();
        let client = main_pid(b, "sltest-s1-1.service");
        for (who, q) in [("conmon", conmon), ("the podman client", client)] {
            assert!(
                cgroup_of(b, q).ends_with("/sltest-work-s1.slice/sltest-s1-1.service"),
                "{who}: {}",
                cgroup_of(b, q)
            );
            assert_eq!(proc_file(b, q, "oom_score_adj").trim(), "900", "{who}");
        }
        // 2. the cpuset, as the probe found systemd, and the direct write (the fallback) on its own
        // (a CPU the runner itself may use: a confined machine's online list is wider than its cpuset)
        let cpu = p.cpus_usable(b).unwrap()[0].to_string();
        let by_systemd = p.cpuset_by_systemd(b).unwrap();
        slices::set_cpus(
            b,
            &p.manager,
            &format!("{ROOT}-work.slice"),
            &cpu,
            by_systemd,
        )
        .unwrap();
        assert_eq!(
            status_field(b, pid, "Cpus_allowed_list"),
            cpu,
            "systemd writes cpusets: {by_systemd}"
        );
        slices::set_cpus(b, &p.manager, &format!("{ROOT}-work.slice"), "", by_systemd).unwrap();
        slices::direct_cpus(b, &p.manager, &format!("{ROOT}-work.slice"), &cpu).unwrap();
        assert_eq!(
            status_field(b, pid, "Cpus_allowed_list"),
            cpu,
            "the direct write"
        );
        slices::direct_cpus(b, &p.manager, &format!("{ROOT}-work.slice"), "").unwrap();
        slices::set_cpus(b, &p.manager, &format!("{ROOT}-work.slice"), "", true).unwrap();
        slices::stop(b, &slices::job_slice(ROOT, "s1").unwrap()).unwrap();
        stopped_with_its_slice(b, "sltest-run-s1");
        slices::set(
            b,
            &format!("{ROOT}.slice"),
            &[("MemoryMax", "infinity".into())],
        )
        .unwrap();
    })
    .unwrap();
}

/// [C] The island on a real delegated cpuset (design §5.6): a work job running in its slice moves off the island at
/// once, a timing job's slice is on it, and both come back to every CPU when it is off. Needs two usable CPUs.
#[test]
#[ignore = "runner-host"]
fn the_island_moves_running_work_and_back() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let p = probe(b);
        let cpus = p.cpus_usable(b).unwrap();
        assert!(cpus.len() >= 2, "two usable CPUs: {cpus:?}");
        let (island, rest) = (slices::cpu_list(&cpus[..1]), slices::cpu_list(&cpus[1..]));
        let all = slices::cpu_list(&cpus);
        let by_systemd = p.cpuset_by_systemd(b).unwrap();
        let said = std::sync::atomic::AtomicBool::new(false);
        unit::start(
            b,
            &unit_req(
                "sltest-i1-1",
                "i1",
                &j.dir.join("i1.log"),
                vec!["sleep".into(), "600".into()],
            ),
        )
        .unwrap();
        let pid = main_pid(b, "sltest-i1-1.service");
        assert_eq!(status_field(b, pid, "Cpus_allowed_list"), all);
        let part = slices::island_on(
            b,
            &p.manager,
            ROOT,
            Some((&island, &rest)),
            by_systemd,
            &said,
        )
        .unwrap();
        assert!(part.is_some(), "the timing slice's partition");
        assert_eq!(
            status_field(b, pid, "Cpus_allowed_list"),
            rest,
            "work moved off the island"
        );
        let timing = p.slice_dir(&slices::timing_slice(ROOT, &island).unwrap());
        assert_eq!(
            eitri::read_string(
                b,
                std::path::Path::new(&timing.join("cpuset.cpus.effective")),
                eitri::SMALL_FILE
            )
            .unwrap()
            .trim(),
            island
        );
        slices::island_on(b, &p.manager, ROOT, None, by_systemd, &said).unwrap();
        assert_eq!(status_field(b, pid, "Cpus_allowed_list"), all, "and back");
        slices::stop(b, &slices::job_slice(ROOT, "i1").unwrap()).unwrap();
    })
    .unwrap();
}

/// [C] The cap's step against a job that holds memory it can't give back (tmpfs, no swap), as jobq spike 3 measured
/// it: `MemoryHigh` drops at once, `MemoryMax` comes down a step at a time, and the step that crosses the job's use
/// ends in a kernel OOM (`oom_kill` grows: the verdict is `oom`), while the slice's pressure stays below oomd's 80 %.
#[test]
#[ignore = "runner-host"]
fn throttle_stays_below_oomd() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let p = probe(b);
        let root = format!("{ROOT}.slice");
        let js = slices::job_slice(ROOT, "s3").unwrap();
        let (mut high, mut max) = (2048u64, 2048u64);
        slices::set(
            b,
            &root,
            &[
                ("MemoryHigh", format!("{high}M")),
                ("MemoryMax", format!("{max}M")),
            ],
        )
        .unwrap();
        let fill = "head -c 768M /dev/zero > /tmp/fill && exec sleep 600";
        let log = j.dir.join("s3.log");
        unit::start(
            b,
            &unit_req(
                "sltest-s3-1",
                "s3",
                &log,
                podman_run(b, "s3", &j.source, &j.target, "1G", &["sh", "-c", fill]),
            ),
        )
        .unwrap();
        running_pid(b, "sltest-run-s3");
        let before = skuld::wait_until("the job holds 768 MiB", 120, || {
            p.cgroup(b, &js).ok().filter(|s| s.current >= 768 << 20)
        });
        assert_eq!(before.oom_kill, 0);
        // the cap toward 128 MiB, one tick at a time, until the kernel steps in
        let target = 128;
        let mut steps = 0;
        while p.cgroup(b, &js).map(|s| s.oom_kill).unwrap_or(0) == 0 && steps < 8 {
            let w = forseti::safety::cap_step(high, max, target, 1024);
            assert!(w.max <= max && w.high == target, "{w:?}");
            slices::set(b, &root, &[("MemoryHigh", format!("{}M", w.high))]).unwrap();
            slices::set(b, &root, &[("MemoryMax", format!("{}M", w.max))]).unwrap();
            (high, max) = (w.high, w.max);
            steps += 1;
            if max < 768 {
                break;
            }
        }
        let after = skuld::wait_until("the kernel's OOM in the job slice", 60, || {
            p.cgroup(b, &js).ok().filter(|s| s.oom_kill > 0)
        });
        let full = p
            .cgroup(b, &root.replace(".slice", "-work.slice"))
            .ok()
            .and_then(|s| s.memory_pressure.full)
            .map(|f| f.avg10)
            .unwrap_or(0.0);
        assert!(
            full < 80.0,
            "the work slice's full pressure {full} reached oomd's limit"
        );
        assert_eq!(
            forseti::classify::classify(&forseti::classify::ExitEvidence {
                oom_kill_grew: after.oom_kill > 0,
                exit_code: Some(137),
                ..Default::default()
            }),
            forseti::Verdict::Oom
        );
        assert_eq!(
            steps, 2,
            "1 GiB steps from 2048 MiB: 1024, then 640 (target + 512), which crosses 768"
        );
        // the cap off first: under it the tmpfs the job still holds keeps the root slice at its limit, and podman's own
        // cleanup in it can't run
        slices::set(
            b,
            &root,
            &[
                ("MemoryHigh", "infinity".into()),
                ("MemoryMax", "infinity".into()),
            ],
        )
        .unwrap();
        slices::stop(b, &js).unwrap();
        // after the kernel's OOM under the root's cap podman kept reporting the container as running for minutes, so it
        // is removed by force here rather than waited on
        drop(podman(b, &["rm", "-f", "-t", "0", "sltest-run-s3"]));
        skuld::wait_until("sltest-run-s3 removed", 120, || gone(b, "sltest-run-s3"));
    })
    .unwrap();
}

/// [C] A job's unit runs job-exec in its own slice; job-exec runs the podman client inside its service, and the
/// container lands beside it in the same slice; when the job ends, `result.json` says so.
#[test]
#[ignore = "runner-host"]
fn a_job_runs_in_its_own_slice_with_its_containers() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let wait = "until [ -e /work/go ]; do sleep 0.1; done; echo the job ran";
        let s = spec(
            "j1",
            &j,
            podman_run(b, "j1", &j.source, &j.target, "256M", &["sh", "-c", wait]),
        );
        start_job(b, "sltest-j1-1", &s, &j);
        let pid = running_pid(b, "sltest-run-j1");
        let exec_pid = main_pid(b, "sltest-j1-1.service");
        assert!(
            cgroup_of(b, exec_pid).ends_with("/sltest-work-j1.slice/sltest-j1-1.service"),
            "{}",
            cgroup_of(b, exec_pid)
        );
        assert_eq!(proc_file(b, exec_pid, "comm").trim(), "sleipnir");
        assert_eq!(proc_file(b, exec_pid, "oom_score_adj").trim(), "900");
        let conmon: u32 = run(
            b,
            "podman",
            &["inspect", "-f", "{{.State.ConmonPid}}", "sltest-run-j1"],
        )
        .parse()
        .unwrap();
        assert!(
            cgroup_of(b, conmon).ends_with("/sltest-j1-1.service"),
            "conmon: {}",
            cgroup_of(b, conmon)
        );
        assert!(
            cgroup_of(b, pid).contains("/sltest-work-j1.slice/libpod-"),
            "{}",
            cgroup_of(b, pid)
        );
        assert_eq!(proc_file(b, pid, "oom_score_adj").trim(), "1000");
        eitri::replace_file(b, std::path::Path::new(&j.source.join("go")), b"").unwrap();
        let r = result_of(b, &j);
        assert_eq!(r.verdict, forseti::Verdict::Pass, "{r:?}");
        assert!(
            eitri::read_string(b, std::path::Path::new(&s.log), eitri::SMALL_FILE)
                .unwrap()
                .contains("the job ran")
        );
        assert!(r.wall_s > 0.0 && r.machine == "runner");
        skuld::wait_until("the container gone", 120, || gone(b, "sltest-run-j1"));
    })
    .unwrap();
}

/// [C] A container that runs out of its memory is the job's `oom`, never a crash, and the rest of the job's slice
/// goes with it.
#[test]
#[ignore = "runner-host"]
fn oom_in_a_job_is_oom() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let s = spec(
            "o1",
            &j,
            podman_run(
                b,
                "o1",
                &j.source,
                &j.target,
                "128M",
                &["sh", "-c", "head -c 512M /dev/zero > /tmp/fill"],
            ),
        );
        start_job(b, "sltest-o1-1", &s, &j);
        let r = result_of(b, &j);
        assert_eq!(r.verdict, forseti::Verdict::Oom, "{r:?}");
        skuld::wait_until("the job's unit stopped", 120, || {
            (!unit::active(b, "sltest-o1-1.service")).then_some(())
        });
        stopped_with_its_slice(b, "sltest-run-o1");
    })
    .unwrap();
}

/// [C] (Task 32) `tmp = "disk"`: a job writes 512 MiB to `/tmp` under a 128 MiB cap and passes, because the folder is on
/// the runner's disk and not a tmpfs counted against the cap; the file is in the host folder afterwards.
#[test]
#[ignore = "runner-host"]
fn fleet_a_tmp_disk_job_writes_past_its_memory_cap() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        // on the runner's disk: the runner's `/tmp` is a tmpfs, whose pages the writing job would be charged for
        let disk = tempfile::Builder::new()
            .prefix("sltest-disk")
            .tempdir_in("/var/tmp")
            .unwrap();
        let tmp = disk.path().join("tmp");
        eitri::fs::create_dir_all(b, &tmp).unwrap();
        let s = spec(
            "t1",
            &j,
            podman_run_tmp(
                b,
                "t1",
                &j.source,
                &j.target,
                "128M",
                &[
                    "sh",
                    "-c",
                    "head -c 512M /dev/zero > /tmp/fill && echo wrote",
                ],
                Some(&tmp),
            ),
        );
        start_job(b, "sltest-t1-1", &s, &j);
        let r = result_of(b, &j);
        assert_eq!(r.verdict, forseti::Verdict::Pass, "{r:?}");
        assert_eq!(
            eitri::fs::metadata(b, tmp.join("fill")).unwrap().len(),
            512 << 20
        );
        skuld::wait_until("the container gone", 120, || gone(b, "sltest-run-t1"));
    })
    .unwrap();
}

/// [C] (step 9: the read-only slot refused cargo's Cargo.lock, pnpm's per-package node_modules, a junit report at the
/// top and cmake's `-B build-lint`) a stage writes all over its tree in its own layer: every write lands in the layer's
/// upper folder, the source is untouched, and the next stage, on a fresh layer, sees none of it.
#[test]
#[ignore = "runner-host"]
fn fleet_a_stage_writes_its_tree_in_its_own_layer() {
    saman::entry(|b| {
    let j = job_dir(b);
    slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
    eitri::fs::create_dir_all(b, j.source.join("packages/app")).unwrap();
    eitri::replace_file(b,
        std::path::Path::new(&j.source.join("packages/app/package.json")),
        "{}\n".as_bytes(),
    )
    .unwrap();
    let writes = "echo lock > Cargo.lock && mkdir -p packages/app/node_modules/@f && ln -s ../../../util \
                  packages/app/node_modules/@f/util && echo '<testsuites/>' > junit.xml && mkdir build-lint && \
                  echo ok > build-lint/CMakeCache.txt && echo wrote";
    let first = sleipnir::linux::overlay::make(b, &j.dir, "tree").unwrap();
    let s = spec(
        "w1",
        &j,
        podman_run_layer(b, "w1", &j.source, &j.target, &["sh", "-c", writes], &first),
    );
    start_job(b, "sltest-w1-1", &s, &j);
    let r = result_of(b, &j);
    assert_eq!(r.verdict, forseti::Verdict::Pass, "{r:?}");
    for f in [
        "Cargo.lock",
        "junit.xml",
        "build-lint/CMakeCache.txt",
        "packages/app/node_modules/@f/util",
    ] {
        assert!(
            eitri::fs::symlink_metadata(b, first.upper.join(f)).is_ok(),
            "{f} is in the layer"
        );
        assert!(
            eitri::fs::symlink_metadata(b, j.source.join(f)).is_err(),
            "{f} never reaches the source"
        );
    }
    skuld::wait_until("the container gone", 120, || gone(b, "sltest-run-w1"));
    // the next stage: its own fresh layer over the same source
    let k = JobDir {
        dir: j.dir.with_file_name("job2"),
        source: j.source.clone(),
        target: j.target.clone(),
        _d: tempfile::tempdir().unwrap(),
    };
    eitri::fs::create_dir_all(b, &k.dir).unwrap();
    let second = sleipnir::linux::overlay::make(b, &k.dir, "tree").unwrap();
    let s = spec(
        "w2",
        &k,
        podman_run_layer(b,
            "w2",
            &k.source,
            &k.target,
            &[
                "sh",
                "-c",
                "test ! -e Cargo.lock && test ! -e junit.xml && test ! -d build-lint",
            ],
            &second,
        ),
    );
    start_job(b, "sltest-w2-1", &s, &k);
    let r = result_of(b, &k);
    assert_eq!(
        r.verdict,
        forseti::Verdict::Pass,
        "the next stage saw the first's writes: {r:?}"
    );
    skuld::wait_until("the container gone", 120, || gone(b, "sltest-run-w2"));
    sleipnir::linux::overlay::remove(b, &first);
    sleipnir::linux::overlay::remove(b, &second);
    assert!(
        !eitri::fs::present(b, &first.upper) && !eitri::fs::present(b, &second.upper),
        "the layers go"
    );
}).unwrap();
}

/// [C] (Task 32) A job at its memory cap, with the kernel reclaiming to keep it there (`memory.events` `max` climbing)
/// and almost no CPU, for five minutes ends as `infra: thrash` with a stuck report, not as a stall or a timeout: it
/// holds 64 MiB and writes 8 MiB of page cache a second into a 128 MiB cap, on 1 % of a core. The row takes six minutes.
#[test]
#[ignore = "runner-host"]
fn fleet_a_thrashing_job_ends_as_infra_thrash() {
    saman::entry(|b| {
    let j = job_dir(b);
    slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
    let slice = slices::job_slice(ROOT, "k1").unwrap();
    slices::set(b, &slice, &slices::job_props(128, 64)).unwrap();
    // the cache file is on the runner's disk (its `/tmp` is a tmpfs, whose pages cannot be reclaimed): the job rewrites
    // a 512 MiB file 16 MiB at a time, so its page cache climbs to the 128 MiB cap and the kernel reclaims to keep it
    // there; two seconds between writes keep the forks, and so the CPU, well under 2 % of a core
    let disk = tempfile::Builder::new()
        .prefix("sltest-cache")
        .tempdir_in("/var/tmp")
        .unwrap();
    let script = format!(
        "dd if=/dev/zero bs=64M count=1 2>/dev/null | {{ i=0; while :; do \
         dd if=/dev/zero of={}/cache bs=1M count=16 seek=$((i % 32 * 16)) conv=notrunc 2>/dev/null; \
         i=$((i + 1)); sleep 2; done; }}",
        disk.path().display()
    );
    let mut s = guarded("k1", &j, &script);
    // the stall, silence and wall limits sit past the thrash window: this job prints nothing and uses almost no CPU, so
    // a 20 s stall limit would end it as a stall long before five minutes, and the spec's 300 s wall as a timeout
    s.stall_s = Some(900);
    s.silent_s = Some(1800);
    s.timeout_s = 900;
    start_job(b, "sltest-k1-1", &s, &j);
    let r = skuld::wait_until("result.json (thrash)", 480, || {
        ResultJson::read(b, &j.dir).ok()
    });
    assert_eq!(r.verdict, forseti::Verdict::Infra("thrash".into()), "{r:?}");
    assert_eq!(r.infra.as_deref(), Some("infra: thrash"));
    let report = eitri::read_string(b,
        std::path::Path::new(&j.dir.join("stuck.txt")),
        eitri::SMALL_FILE,
    )
    .unwrap();
    assert!(report.contains("== memory.events"), "{report}");
    let log = eitri::read_string(b, std::path::Path::new(&s.log), eitri::SMALL_FILE).unwrap();
    assert!(
        log.lines()
            .last()
            .is_some_and(|l| l.starts_with("=== stopped as thrash (")),
        "{log}"
    );
    skuld::wait_until("the job's unit stopped", 120, || {
        (!unit::active(b, "sltest-k1-1.service")).then_some(())
    });
}).unwrap();
}

/// [C] (Task 32) A crashing child dumps no core and the job ends at once: the container's core limit is 1 byte (a piped
/// `core_pattern` honours 1, not 0), so the crash is not a long dump that reads as a hang. The job is red or crashed,
/// within a minute, and leaves no core file in its outputs.
#[test]
#[ignore = "runner-host"]
fn fleet_a_crashing_child_dumps_no_core_and_ends_at_once() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let s = spec(
            "c1",
            &j,
            podman_run(
                b,
                "c1",
                &j.source,
                &j.target,
                "256M",
                &["sh", "-c", "cd /outputs/scratch && kill -SEGV $$"],
            ),
        );
        start_job(b, "sltest-c1-1", &s, &j);
        let r = result_of(b, &j);
        assert!(
            matches!(r.verdict, forseti::Verdict::Crash | forseti::Verdict::Red),
            "{r:?}"
        );
        assert!(r.wall_s < 60.0, "{r:?}");
        let cores: Vec<_> = eitri::fs::read_dir(b, &j.target)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("core"))
            .collect();
        assert!(cores.is_empty(), "{cores:?}");
        skuld::wait_until("the container gone", 120, || gone(b, "sltest-run-c1"));
    })
    .unwrap();
}

/// [C] (Task 32) The container's PID 1 reaps: an orphaned grandchild that ends after its parent is gone is not left a
/// zombie.
#[test]
#[ignore = "runner-host"]
fn pid_1_reaps_an_orphan() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let script = "sh -c 'sleep 1 &'; sleep 3; \
         grep -l '^State:.Z' /proc/[0-9]*/status 2>/dev/null | wc -l > /outputs/scratch/zombies";
        let s = spec(
            "p1",
            &j,
            podman_run(b, "p1", &j.source, &j.target, "256M", &["sh", "-c", script]),
        );
        start_job(b, "sltest-p1-1", &s, &j);
        let r = result_of(b, &j);
        assert_eq!(r.verdict, forseti::Verdict::Pass, "{r:?}");
        let zombies = eitri::read_string(
            b,
            std::path::Path::new(&j.target.join("zombies")),
            eitri::SMALL_FILE,
        )
        .unwrap();
        assert_eq!(zombies.trim(), "0", "an orphan was left a zombie");
        skuld::wait_until("the container gone", 120, || gone(b, "sltest-run-p1"));
    })
    .unwrap();
}

/// [C] (Task 32) A `host` stage runs its command with no container, in the job's own unit and slice, under the guard:
/// it passes when it ends, its environment and folder are its own, and a silent one stops at stall as `infra: stuck`.
#[test]
#[ignore = "runner-host"]
fn fleet_a_host_stage_runs_under_the_guard_without_a_container() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let mut s = guarded("h1", &j, "echo $HOST_STAGE_VAR; pwd; echo done > marker");
        s.env = vec![("HOST_STAGE_VAR".into(), "from-the-stage".into())];
        s.cwd = Some(j.source.clone());
        start_job(b, "sltest-h1-1", &s, &j);
        let r = result_of(b, &j);
        assert_eq!(r.verdict, forseti::Verdict::Pass, "{r:?}");
        let log = eitri::read_string(b, std::path::Path::new(&s.log), eitri::SMALL_FILE).unwrap();
        assert!(log.contains("from-the-stage"), "{log}");
        assert!(log.contains(&j.source.display().to_string()), "{log}");
        assert!(eitri::fs::present(b, j.source.join("marker")));
        assert!(
            podman(b, &["container", "exists", "sltest-run-h1"])
                .is_some_and(|o| !o.status.success())
        );

        let j2 = job_dir(b);
        let mut s2 = guarded("h2", &j2, "sleep 600");
        s2.cwd = Some(j2.source.clone());
        start_job(b, "sltest-h2-1", &s2, &j2);
        stopped_as_stuck(b, "sltest-h2-1", &s2, &j2, "stall");
    })
    .unwrap();
}

/// [C] A hub's own container job (laptop-shaped: the hub's `systemd-run --user --scope --slice=drgnx-job-<id>.slice`
/// and the shared argv with the hub's local placement, `--cgroup-parent=drgnx-job-<id>.slice`) lands in its job's
/// slice, beside the scope, so the slice's files are the job's whole use.
#[test]
#[ignore = "runner-host"]
fn a_container_job_lands_in_its_slice() {
    saman::entry(|b| {
        let j = job_dir(b);
        let slice = "drgnx-job-h1.slice";
        let req = ContainerReq {
            features: vec![],
            image: "base".into(),
            argv: vec!["sleep".into(), "600".into()],
            worktree: j.source.clone(),
            subdir: PathBuf::new(),
            job: "h1".into(),
            net: false,
            keys: None,
            runner: None,
        };
        let mut ra = RunnerArgs::local("0a1b2c3d");
        ra.cgroup_parent = Some(slice.into());
        let argv: Vec<String> = podman::argv(&req, &caps(b, "256M"), &ra)
            .unwrap()
            .into_iter()
            .map(|s| s.into_string().unwrap())
            .collect();
        let mut args: Vec<String> = [
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            &format!("--slice={slice}"),
            "--unit=drgnx-job-h1",
            "podman",
        ]
        .map(String::from)
        .into();
        args.extend(argv);
        let mut scope = support::start(
            b,
            &support::spec("systemd-run", &args, &[]),
            false,
            draugr::Redirect::Inherit,
            draugr::Redirect::Inherit,
        );
        let pid = running_pid(b, "drgnx-job-h1");
        let cg = cgroup_of(b, pid);
        assert!(cg.contains(&format!("/{slice}/libpod-")), "{cg}");
        let client = scope.id();
        assert!(
            cgroup_of(b, client).ends_with(&format!("/{slice}/drgnx-job-h1.scope")),
            "{}",
            cgroup_of(b, client)
        );
        slices::stop(b, slice).unwrap();
        // the scope ends with its slice; its status is not what this row checks
        drop(scope.wait());
        stopped_with_its_slice(b, "drgnx-job-h1");
    })
    .unwrap();
}

/// The guard's job SCRIPT with the host rows' short limits (stall 20 s, silent 40 s: test settings, read every 5 s).
fn guarded(id: &str, j: &JobDir, script: &str) -> JobExec {
    let mut s = spec(id, j, vec!["sh".into(), "-c".into(), script.into()]);
    s.stall_s = Some(20);
    s.silent_s = Some(40);
    s
}

/// A stopped job's verdict, `stuck.txt` and log line, for RULE; its unit and slice are gone.
fn stopped_as_stuck(b: &saman::Blocking, name: &str, s: &JobExec, j: &JobDir, rule: &str) {
    let r = result_of(b, j);
    assert_eq!(
        r.verdict,
        forseti::Verdict::Infra(format!("stuck ({rule})")),
        "{r:?}"
    );
    assert_eq!(
        r.infra.as_deref(),
        Some(format!("infra: stuck ({rule})").as_str())
    );
    let report = eitri::read_string(
        b,
        std::path::Path::new(&j.dir.join("stuck.txt")),
        eitri::SMALL_FILE,
    )
    .unwrap();
    assert!(
        report.starts_with(&format!("stuck ({rule}): no progress for ")),
        "{report}"
    );
    for section in [
        "== processes",
        "== containers",
        "== log (last 60 lines)",
        "== memory.events",
    ] {
        assert!(report.contains(section), "{section}: {report}");
    }
    let log = eitri::read_string(b, std::path::Path::new(&s.log), eitri::SMALL_FILE).unwrap();
    assert!(
        log.lines().last().is_some_and(|l| l
            .starts_with(&format!("=== stopped as stuck ({rule}, "))
            && l.ends_with(" min): not a test result")),
        "{log}"
    );
    skuld::wait_until("the job's unit stopped", 120, || {
        (!unit::active(b, &format!("{name}.service"))).then_some(())
    });
}

/// [C] A busy loop that prints nothing is never stalled (it uses a core) but stops at silent, as `infra: stuck`.
#[test]
#[ignore = "runner-host"]
fn progress_silent_but_busy_stops_at_silent() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let s = guarded("g1", &j, "while :; do :; done");
        // the time is read off the files (the job dir before the start, the report when written), not off a clock
        let t0 = mtime(b, &j.dir);
        start_job(b, "sltest-g1-1", &s, &j);
        stopped_as_stuck(b, "sltest-g1-1", &s, &j, "silent");
        let took = mtime(b, &j.dir.join("stuck.txt"))
            .duration_since(t0)
            .unwrap();
        assert!(took.as_secs() >= 40, "{took:?}");
    })
    .unwrap();
}

/// [C] `sleep 600`: no output, no CPU, no IO stops at stall, as `infra: stuck`.
#[test]
#[ignore = "runner-host"]
fn progress_idle_sleep_stops_at_stall() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let s = guarded("g2", &j, "sleep 600");
        let t0 = mtime(b, &j.dir);
        start_job(b, "sltest-g2-1", &s, &j);
        stopped_as_stuck(b, "sltest-g2-1", &s, &j, "stall");
        let took = mtime(b, &j.dir.join("stuck.txt"))
            .duration_since(t0)
            .unwrap()
            .as_secs();
        assert!((20..40).contains(&took), "{took}");
    })
    .unwrap();
}

/// [C] A job that prints every 5 s for 90 s, longer than both limits, is never stopped; its command sees its
/// deadline in `DRGNX_JOB_DEADLINE` (epoch seconds: its start plus its time box).
#[test]
#[ignore = "runner-host"]
fn progress_slow_but_printing_is_not_stopped() {
    saman::entry(|b| {
    let j = job_dir(b);
    slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
    let s = guarded(
        "g3",
        &j,
        "echo deadline=$DRGNX_JOB_DEADLINE; i=0; while [ $i -lt 18 ]; do echo .; sleep 5; i=$((i+1)); done",
    );
    let start = mtime(b, &j.dir)
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    start_job(b, "sltest-g3-1", &s, &j);
    let r = result_of(b, &j);
    assert_eq!(r.verdict, forseti::Verdict::Pass, "{r:?}");
    assert!(!eitri::fs::present(b, j.dir.join("stuck.txt")));
    let log = eitri::read_string(b, std::path::Path::new(&s.log), eitri::SMALL_FILE).unwrap();
    let deadline: u64 = log
        .lines()
        .find_map(|l| l.strip_prefix("deadline="))
        .and_then(|d| d.parse().ok())
        .unwrap_or_else(|| panic!("no deadline: {log}"));
    assert!(
        (start + 300..=start + 310).contains(&deadline),
        "{deadline} vs start {start}"
    );
}).unwrap();
}

/// [C] A keyed job refuses to start unless its service can't swap: started without `MemorySwapMax=0` it is
/// `infra: setup` and its command never runs; through `unit::start` (which sets it) it runs.
#[test]
#[ignore = "runner-host"]
fn a_keyed_job_refuses_without_swap_max_0() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let ran = j.dir.join("ran");
        let mut s = spec("k1", &j, vec!["touch".into(), ran.display().to_string()]);
        s.keyed = true;
        s.write(b, &j.dir).unwrap();
        let dir = j.dir.display().to_string();
        let bin = sleipnir_bin();
        run(
            b,
            "systemd-run",
            &[
                "--user",
                "--quiet",
                "--collect",
                "--unit=sltest-k1-0.service",
                &format!("--slice={}", s.slice),
                &bin,
                "job-exec",
                &dir,
            ],
        );
        let r = result_of(b, &j);
        assert_eq!(r.verdict, forseti::Verdict::Infra("setup".into()), "{r:?}");
        assert!(
            !eitri::fs::present(b, &ran),
            "the keyed command ran where it could swap"
        );
        eitri::fs::remove_file(b, j.dir.join("result.json")).unwrap();
        start_job(b, "sltest-k1-1", &s, &j);
        let r = result_of(b, &j);
        assert_eq!(r.verdict, forseti::Verdict::Pass, "{r:?}");
        assert!(eitri::fs::present(b, &ran));
    })
    .unwrap();
}

/// A child of `a_job_survives_its_starter`: starts the job, announces `started`, and parks until it is killed.
#[test]
#[ignore = "runner-host"]
fn child_starts_a_job() {
    saman::entry(|b| {
        let Ok(dir) = std::env::var("SLEIPNIR_STARTER_DIR") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let s = JobExec::read(b, &dir).unwrap();
        unit::start(
            b,
            &unit_req(
                "sltest-v1-1",
                "v1",
                &s.log,
                vec![sleipnir_bin(), "job-exec".into(), dir.display().to_string()],
            ),
        )
        .unwrap();
        eitri::replace_file(b, std::path::Path::new(&dir.join("started")), b"").unwrap();
        skuld::wait_until("the test kills the starter", 600, || None::<()>);
    })
    .unwrap();
}

/// [C] A job outlives whoever started it: the starter is killed while the job waits, and the job still finishes and
/// writes its result.
#[test]
#[ignore = "runner-host"]
fn a_job_survives_its_starter() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let go = j.dir.join("go");
        let wait = format!(
            "until [ -e {} ]; do sleep 0.1; done; echo finished",
            go.display()
        );
        let s = spec("v1", &j, vec!["sh".into(), "-c".into(), wait]);
        s.write(b, &j.dir).unwrap();
        let mut starter = child(
            b,
            "child_starts_a_job",
            &[("SLEIPNIR_STARTER_DIR", j.dir.to_str().unwrap())],
        );
        skuld::wait_until("the job started", 60, || exists(b, &j.dir.join("started")));
        starter.kill().unwrap();
        starter.wait().unwrap();
        assert!(
            unit::active(b, "sltest-v1-1.service"),
            "the job died with its starter"
        );
        eitri::replace_file(b, std::path::Path::new(&go), b"").unwrap();
        let r = result_of(b, &j);
        assert_eq!(r.verdict, forseti::Verdict::Pass, "{r:?}");
        assert!(
            eitri::read_string(b, std::path::Path::new(&s.log), eitri::SMALL_FILE)
                .unwrap()
                .contains("finished")
        );
    })
    .unwrap();
}

// ---- the fake runner itself (moved from test/runners/s1): it passes the contract's checks ----

/// [D] podman there reports cgroup v2, the systemd manager and the `memory pids cpu` controllers, so the caps hold.
#[test]
#[ignore = "runner-host"]
fn check_limits_passes_inside_a_fake_runner() {
    saman::entry(|b| {
        let env: Vec<(std::ffi::OsString, std::ffi::OsString)> = [
            "PATH",
            stig::HOME_VAR,
            stig::SYSTEM_RUNTIME_VAR,
            "DBUS_SESSION_BUS_ADDRESS",
        ]
        .iter()
        .filter_map(|k| Some((k.into(), std::env::var_os(k)?)))
        .collect();
        podman::check_limits(b, Path::new("podman"), &env, Duration::from_secs(60)).unwrap();
        let facts = sleipnir::linux::probe::contract(b, &probe(b), Path::new("podman")).unwrap();
        assert!(
            facts.linger
                && facts
                    .podman_version
                    .split('.')
                    .next()
                    .unwrap()
                    .parse::<u32>()
                    .unwrap()
                    >= 5,
            "{facts:?}"
        );
    })
    .unwrap();
}

/// [D] A container started in a unit with `--cgroup-parent` lands in the unit's slice (without it podman puts it
/// under `user.slice`). The caller waits on the unit (`--wait`), not on time.
#[test]
#[ignore = "runner-host"]
fn a_capped_container_runs_in_a_transient_slice() {
    saman::entry(|b| {
    let script = format!(
        "podman run -d --name s1-cap --cgroup-parent=s1-work-x.slice --memory=256m --memory-swap=256m {BASE} sleep 120 >/dev/null \
         && podman inspect -f '{{{{.State.CgroupPath}}}}' s1-cap; podman rm -f -t 0 s1-cap >/dev/null"
    );
    let path = run(b,
        "systemd-run",
        &[
            "--user",
            "--pipe",
            "--wait",
            "--collect",
            "--slice=s1-work-x.slice",
            "sh",
            "-c",
            &script,
        ],
    );
    assert!(
        path.contains("/s1-work-x.slice/"),
        "the container's cgroup is outside the slice: {path}"
    );
}).unwrap();
}

/// [D]
#[test]
#[ignore = "runner-host"]
fn the_container_gets_its_caps() {
    saman::entry(|b| {
        let out = run(
            b,
            "podman",
            &[
                "run",
                "--rm",
                "--memory=256m",
                "--memory-swap=256m",
                "--pids-limit=100",
                BASE,
                "sh",
                "-c",
                "cat /sys/fs/cgroup/memory.max /sys/fs/cgroup/pids.max",
            ],
        );
        assert_eq!(
            out.split_whitespace().collect::<Vec<_>>(),
            ["268435456", "100"]
        );
    })
    .unwrap();
}

/// [D] (artifact placement spec §6.2, review finding 3): an image goes to another machine as `podman save --format
/// oci-archive` and comes back with `podman load`; its id is the same after, whatever format it was built in (OCI or
/// Docker), so a copy of an image artifact is verified by its id.
#[test]
#[ignore = "runner-host"]
fn oci_and_docker_format_images_keep_their_id_through_save_and_load() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        eitri::replace_file(
            b,
            &d.path().join("Containerfile"),
            format!("FROM {BASE}\nRUN echo placed > /placed\n").as_bytes(),
        )
        .unwrap();
        let ctx = d.path().to_str().unwrap();
        for format in ["oci", "docker"] {
            let tag = format!("localhost/s1-save-{format}");
            run(
                b,
                "podman",
                &["build", "-q", "--format", format, "-t", &tag, ctx],
            );
            let id = run(b, "podman", &["image", "inspect", "-f", "{{.Id}}", &tag]);
            let archive = d.path().join(format!("{format}.tar"));
            let at = archive.to_str().unwrap();
            run(
                b,
                "podman",
                &["save", "--format", "oci-archive", "-o", at, &tag],
            );
            run(b, "podman", &["rmi", "-f", &tag]);
            let loaded = run(b, "podman", &["load", "-q", "-i", at]);
            let again = run(b, "podman", &["image", "inspect", "-f", "{{.Id}}", &id]);
            run(b, "podman", &["rmi", "-f", &id]);
            assert_eq!(again, id, "{format}: {loaded}");
        }
    })
    .unwrap();
}

/// [D] The runner user lingers, so its manager outlives any login (the ssh half is `fleet.sh check-linger`).
#[test]
#[ignore = "runner-host"]
fn linger_keeps_a_unit_after_the_session_ends() {
    saman::entry(|b| {
        assert_eq!(
            run(b, "loginctl", &["show-user", "runner", "-P", "Linger"]),
            "yes"
        );
    })
    .unwrap();
}

// ---- the bench (the runner's modes: the default features) ----

/// [C] The bench's workload runs in its capped container and reports its own readings: inside it `memory.max` is
/// 512 MiB and `cpu.max` one core; the run ends within the bench's 2-minute bound (past it the bench fails, so a
/// result is the proof), with a speed, the machine's cores and memory, and leaves no container behind.
#[cfg(feature = "runner")]
#[test]
#[ignore = "runner-host"]
fn bench_runs_capped_and_under_2_minutes() {
    saman::entry(|b| {
        let d = tempfile::tempdir_in(std::env::var(stig::HOME_VAR).unwrap()).unwrap();
        let (result, t) = sleipnir::bench::run(b, d.path(), &base_ref(b)).unwrap();
        assert_eq!(
            (t.memory_max.as_str(), t.cpu_max.as_str()),
            ("536870912", "100000 100000"),
            "{t:?}"
        );
        assert!(t.cpu_s > 0.0 && t.io_s > 0.0, "{t:?}");
        assert!(
            result.speed > 0.0 && result.cores >= 1 && result.mem_mib > 0,
            "{result:?}"
        );
        assert_eq!(
            run(
                b,
                "podman",
                &[
                    "ps",
                    "-a",
                    "--filter",
                    "name=^drgnx-bench-",
                    "--format",
                    "{{.Names}}"
                ]
            ),
            "",
            "the bench's container is left"
        );
    })
    .unwrap();
}

// ---- live resizing ----

use sleipnir::linux::resize;

/// [C] A grow reaches the container. The job fills 56 MiB of its 64 MiB cap (tmpfs, no swap) and announces it in its
/// log; past 85 % with room, it grows to its maximum, and the container's cgroup, its systemd scope and podman all
/// say 128 MiB, still with no swap. A shrink below what it uses is refused, by the rule and again by `apply` on the
/// live reading, and the cap stays; a shrink to above its use comes down in both places.
#[test]
#[ignore = "runner-host"]
fn grow_reaches_the_container() {
    saman::entry(|b| {
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let log = j.dir.join("g1.log");
        unit::start(
            b,
            &unit_req(
                "sltest-g1-1",
                "g1",
                &log,
                podman_run(
                    b,
                    "g1",
                    &j.source,
                    &j.target,
                    "64M",
                    &[
                        "sh",
                        "-c",
                        "head -c 56m /dev/zero > /tmp/fill && echo filled && exec sleep 600",
                    ],
                ),
            ),
        )
        .unwrap();
        let name = "sltest-run-g1";
        running_pid(b, name);
        skuld::wait_until("the container's fill", 120, || {
            eitri::read_string(b, std::path::Path::new(&log), eitri::SMALL_FILE)
                .ok()
                .filter(|l| l.contains("filled"))
                .map(|_| ())
        });
        let cg = resize::container_cgroup(b, name).unwrap();
        let job = resize::Sized {
            job: forseti::JobId("g1".into()),
            container: name.into(),
            machine: "runner".into(),
            cap_mib: 64,
            current_mib: resize::current_mib(b, &cg).unwrap(),
            max_mib: 128,
        };
        assert!(job.current_mib >= 56, "{job:?}");
        let budget = forseti::Budget {
            mem_mib: 4096,
            cpu: 1.0,
        };
        let r = resize::grow(&job, &budget, None).expect("past 85 % with room");
        assert_eq!(r.to_mib, 128);
        resize::apply(b, &r).unwrap();
        let scope = resize::scope_of(&cg).expect("the container's scope");
        let bytes = |mib: u64| (mib * 1024 * 1024).to_string();
        let read = |f: &str| {
            eitri::read_string(b, std::path::Path::new(&cg.join(f)), eitri::SMALL_FILE)
                .unwrap()
                .trim()
                .to_string()
        };
        let shown = |unit: &str| {
            run(
                b,
                "systemctl",
                &["--user", "show", "-p", "MemoryMax", "--value", unit],
            )
        };
        let inspected = || {
            run(
                b,
                "podman",
                &["inspect", "-f", "{{.HostConfig.Memory}}", name],
            )
        };
        assert_eq!(
            (read("memory.max"), shown(&scope), inspected()),
            (bytes(128), bytes(128), bytes(128)),
            "the cgroup, the scope {scope}, podman"
        );
        assert_eq!(read("memory.swap.max"), "0");
        let grown = resize::Sized {
            cap_mib: 128,
            current_mib: resize::current_mib(b, &cg).unwrap(),
            ..job.clone()
        };
        assert!(resize::shrink(&grown, 32).is_err());
        let forced = resize::Resize {
            job: grown.job.clone(),
            container: name.into(),
            from_mib: 128,
            to_mib: 32,
        };
        assert!(
            resize::apply(b, &forced).is_err(),
            "a shrink below use forced"
        );
        assert_eq!(read("memory.max"), bytes(128));
        let back = resize::shrink(&grown, 64).unwrap();
        resize::apply(b, &back).unwrap();
        assert_eq!((read("memory.max"), shown(&scope)), (bytes(64), bytes(64)));
        slices::stop(b, &slices::job_slice(ROOT, "g1").unwrap()).unwrap();
        stopped_with_its_slice(b, name);
    })
    .unwrap();
}

/// [D] A `sandbox` job on a runner that allows it runs with the namespaces' masks off: podman masks `/proc/timer_list`
/// (a character device, `/dev/null`) in every container, and `--security-opt=unmask=ALL` — the feature's argument —
/// leaves the real file, which is what lets bwrap mount a fresh `/proc` inside the job. Without the feature the mask
/// stays, and a job that names it on a runner that does not allow it is refused before podman runs.
#[test]
#[ignore = "runner-host"]
fn sandbox_unmasks_proc_under_the_runners_argv() {
    saman::entry(|b| {
        use sleipnir::linux::podman::Feature;
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        let kind = |id: &str, features: Vec<Feature>, allowed: Vec<Feature>| {
            let req = ContainerReq {
                features,
                image: "base".into(),
                argv: ["stat", "-c", "%F", "/proc/timer_list"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
                worktree: j.source.clone(),
                subdir: PathBuf::new(),
                job: id.into(),
                net: false,
                keys: None,
                runner: Some(RunnerMounts {
                    writes_tree: false,
                    overlay: None,
                    outputs: vec![OutputMount {
                        layer: None,
                        host: j.target.clone(),
                        inside: "/outputs/scratch".into(),
                    }],
                    caches: vec![],
                    git_ro: None,
                    jobserver: None,
                    trace: None,
                    uses: vec![],
                    out: None,
                    env: vec![],
                }),
            };
            let mut ra =
                RunnerArgs::runner(PREFIX, "hubtest", &slices::job_slice(ROOT, id).unwrap());
            ra.allowed = allowed;
            podman::argv(&req, &caps(b, "256M"), &ra)
        };
        let go = |a: Vec<std::ffi::OsString>| {
            let a: Vec<String> = a.into_iter().map(|s| s.into_string().unwrap()).collect();
            run(
                b,
                "podman",
                &a.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        };
        let masked = go(kind("m1", vec![], vec![]).unwrap());
        assert_eq!(masked, "character special file");
        let open = go(kind("m2", vec![Feature::Sandbox], vec![Feature::Sandbox]).unwrap());
        assert_ne!(open, masked, "unmask=ALL leaves the real /proc/timer_list");
        assert!(kind("m3", vec![Feature::Sandbox], vec![]).is_err());
    })
    .unwrap();
}

/// A `git = "ro"` job's container finds the pinned commit's object where its git dir's alternates name it: the mirror's
/// objects folder is mounted read-only there, since the mirror's host path is not in the container (the proof run of
/// 2026-12-12: `git log` said "unable to normalize alternate object path"). The base image has no git, so the row looks
/// for the loose object file itself.
#[test]
#[ignore = "runner-host"]
fn fleet_a_git_ro_job_finds_the_pin_through_the_mounted_objects() {
    saman::entry(|b| {
        use sleipnir::gitro::{GIT_OBJECTS_INSIDE, GitRo};
        let j = job_dir(b);
        slices::ensure_tree(b, ROOT, forseti::Profile::Dedicated).unwrap();
        // a repository with one commit, whose objects folder stands for the mirror's
        let repo = j.dir.join("mirror");
        eitri::fs::create_dir_all(b, &repo).unwrap();
        let at = repo.to_str().unwrap();
        run(b, "git", &["-C", at, "init", "-q"]);
        run(
            b,
            "git",
            &[
                "-C",
                at,
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "pin",
            ],
        );
        let pin = run(b, "git", &["-C", at, "rev-parse", "HEAD"]);
        // a job (ID) whose git dir is as `slot::git_ro` makes it, HEAD at the pin and the alternates saying ALT: the
        // answer of its container, which looks for the pin's object file where the alternates say
        let look = |id: &str, alt: &str| -> String {
            let dir = j.dir.join(format!("git-{id}"));
            eitri::fs::create_dir_all(b, dir.join("objects/info")).unwrap();
            let head = format!("{pin}\n");
            let alt = format!("{alt}\n");
            eitri::fs::write(b, dir.join("HEAD"), head.as_bytes()).unwrap();
            eitri::fs::write(b, dir.join("objects/info/alternates"), alt.as_bytes()).unwrap();
            let script = "a=$(cat /work/.git/objects/info/alternates); h=$(cat /work/.git/HEAD); \
                          f=\"$a/${h%${h#??}}/${h#??}\"; \
                          if test -f \"$f\"; then echo \"found $f\"; else echo \"absent $f\"; fi";
            let req = ContainerReq {
                features: vec![],
                image: "base".into(),
                argv: ["sh", "-c", script].iter().map(|s| s.to_string()).collect(),
                worktree: j.source.clone(),
                subdir: PathBuf::new(),
                job: id.into(),
                net: false,
                keys: None,
                runner: Some(RunnerMounts {
                    // a private copy: the `.git` mountpoint is made in a source the job may write
                    writes_tree: true,
                    overlay: None,
                    outputs: vec![OutputMount {
                        layer: None,
                        host: j.target.clone(),
                        inside: "/outputs/scratch".into(),
                    }],
                    caches: vec![],
                    git_ro: Some(GitRo {
                        dir,
                        objects: repo.join(".git/objects"),
                    }),
                    jobserver: None,
                    trace: None,
                    uses: vec![],
                    out: None,
                    env: vec![],
                }),
            };
            let ra = RunnerArgs::runner(PREFIX, "hubtest", &slices::job_slice(ROOT, id).unwrap());
            let a: Vec<String> = podman::argv(&req, &caps(b, "256M"), &ra)
                .unwrap()
                .into_iter()
                .map(|s| s.into_string().unwrap())
                .collect();
            run(
                b,
                "podman",
                &a.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        };
        let found = look("g1", GIT_OBJECTS_INSIDE);
        assert!(
            found.starts_with(&format!("found {GIT_OBJECTS_INSIDE}/")),
            "the pin's object is not at the alternates' path: {found}"
        );
        // the old shape: the alternates name the mirror's host path, which the container does not have
        let host = repo.join(".git/objects");
        let old = look("g2", host.to_str().unwrap());
        assert!(
            old.starts_with("absent "),
            "the host path is in the container, so the row proves nothing: {old}"
        );
    })
    .unwrap();
}
