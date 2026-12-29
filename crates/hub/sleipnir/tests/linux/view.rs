//! `drgnx-view` with real processes (`docs/develop/sleipnir.md`, "The view"; the design's 6.2 to 6.6): the wrapper
//! starts a copy of `sh` as the test program and the script it runs says what the view shows. The container's mount
//! points are folders of a temporary directory (`mounts.json` names them), so a row needs a kernel that lets an
//! unprivileged process make a user and a mount namespace, as the nextest stage's container does; one that refuses
//! fails these rows (no skip).
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};

use jord::viewtable::{ExeEntry, MOUNTS_FILE, MountClasses, entry_name};
use sha2::{Digest, Sha256};

use crate::support;

const VIEW: &str = env!("CARGO_BIN_EXE_drgnx-view");

/// The folders of one row: the container's mount points, the table and the test program.
struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fx {
    fn work(&self) -> PathBuf {
        self.root.join("work")
    }
    fn outs(&self) -> PathBuf {
        self.root.join("outs")
    }
    fn table(&self) -> PathBuf {
        self.root.join("table")
    }
    /// The folder of the wrapper's seen records (the runner mounts one for each attempt).
    fn seen(&self) -> PathBuf {
        self.root.join("seen")
    }
    fn exe(&self) -> PathBuf {
        self.outs().join("target/debug/t1")
    }
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The classes of the folders of FX: no scratch folders (a row names its own).
fn classes(fx: &Fx) -> MountClasses {
    MountClasses {
        tree: fx.work().display().to_string(),
        out_root: fx.outs().display().to_string(),
        git: vec![
            fx.work().join(".git").display().to_string(),
            fx.root.join("gitobjects").display().to_string(),
        ],
        hidden: vec![
            fx.root.join("cache").display().to_string(),
            fx.root.join("jobserver").display().to_string(),
        ],
        scratch: vec![],
        skip_args: vec!["--list".into()],
    }
}

fn put(b: &saman::Blocking, path: &Path, bytes: &[u8]) {
    eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
    eitri::replace_file(b, path, bytes).unwrap();
}

fn write_table(b: &saman::Blocking, fx: &Fx, classes: &MountClasses, ent: &ExeEntry) {
    put(
        b,
        &fx.table().join(MOUNTS_FILE),
        &serde_json::to_vec(classes).unwrap(),
    );
    put(
        b,
        &fx.table().join(entry_name(&fx.exe())),
        &serde_json::to_vec(ent).unwrap(),
    );
}

/// A tree, an output folder, git folders and caches; the test program (a copy of `sh`) listed for the unit `u`, whose
/// view is its folder, `stage.toml`, one `OUT_DIR` and the program.
fn fixture(b: &saman::Blocking) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
    let fx = Fx { _dir: dir, root };
    put(b, &fx.work().join("crates/u/src/lib.rs"), b"u-source");
    put(b, &fx.work().join("crates/other/secret.txt"), b"secret");
    put(b, &fx.work().join("stage.toml"), b"stage");
    put(b, &fx.work().join(".git/HEAD"), b"ref");
    put(b, &fx.root.join("gitobjects/obj"), b"obj");
    put(b, &fx.root.join("cache/c.txt"), b"cache");
    put(b, &fx.root.join("jobserver/j"), b"job");
    put(b, &fx.outs().join("target/debug/other-prog"), b"other");
    put(
        b,
        &fx.outs().join("target/debug/build/u/out/gen.rs"),
        b"gen",
    );
    let sh = eitri::fs::canonicalize(b, "/bin/sh").unwrap();
    let program = eitri::read_file(b, &sh, eitri::SMALL_FILE * 16).unwrap();
    eitri::fs::create_dir_all(b, fx.exe().parent().unwrap()).unwrap();
    eitri::replace_file_mode(b, &fx.exe(), &program, 0o755).unwrap();
    let ent = ExeEntry {
        sha256: hex(&program),
        view: forseti::unitkey::UnitView {
            unit: "u".into(),
            tree: vec!["crates/u".into(), "stage.toml".into()],
            git: false,
            outputs: vec!["target/debug/build/u/out".into()],
            exes: vec![("target/debug/t1".into(), hex(&program))],
        },
    };
    write_table(b, &fx, &classes(&fx), &ent);
    eitri::fs::create_dir_all(b, fx.seen()).unwrap();
    fx
}

/// The wrapper on the fixture's program with ARGS, in the folder CWD (relative to the tree).
fn run_in(b: &saman::Blocking, fx: &Fx, cwd: &str, args: &[&str]) -> draugr::Output {
    let mut spec = support::spec(
        VIEW,
        &[&[fx.exe().to_str().unwrap()], args].concat(),
        &[
            ("DRGNX_VIEW_TABLE", fx.table().as_os_str()),
            ("DRGNX_VIEW_SEEN", fx.seen().as_os_str()),
        ],
    );
    spec.cwd = Some(fx.work().join(cwd));
    support::run(b, spec)
}

/// The wrapper running the shell script SCRIPT in the unit's folder.
fn script(b: &saman::Blocking, fx: &Fx, script: &str) -> draugr::Output {
    run_in(b, fx, "crates/u", &["-c", script])
}

fn paths(fx: &Fx) -> String {
    format!(
        "W={} O={} R={}",
        fx.work().display(),
        fx.outs().display(),
        fx.root.display()
    )
}

#[test]
fn the_host_probe_runs_the_binary_and_hashes_it() {
    saman::entry(|b| {
        let dir = Path::new(VIEW).parent().unwrap();
        let (view, digest) = sleipnir::view::host_probe(b, dir);
        assert!(view, "this host's container can make a view");
        let bytes = eitri::read_file(b, Path::new(VIEW), 256 << 20).unwrap();
        assert_eq!(digest, hex(&bytes), "the digest is the wrapper's sha256");
    })
    .unwrap();
}

#[test]
fn a_folder_without_the_wrapper_has_no_view_and_no_digest() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            sleipnir::view::host_probe(b, dir.path()),
            (false, String::new())
        );
    })
    .unwrap();
}

#[test]
fn a_read_outside_the_view_gets_enoent() {
    saman::entry(|b| {
        let fx = fixture(b);
        let out = script(
            b,
            &fx,
            &format!(
                "{} ; cat $W/crates/u/src/lib.rs; echo; cat $W/crates/other/secret.txt",
                paths(&fx)
            ),
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("u-source"),
            "{}",
            out.stderr_text()
        );
        assert_ne!(
            out.status.code(),
            Some(0),
            "the read of the other unit's file ends the script"
        );
        assert!(
            out.stderr_text().contains("No such file or directory"),
            "{}",
            out.stderr_text()
        );
        assert!(!String::from_utf8_lossy(&out.stdout).contains("secret"));
    })
    .unwrap();
}

#[test]
fn an_unlisted_output_file_gets_enoent() {
    saman::entry(|b| {
        let fx = fixture(b);
        let out = script(
            b,
            &fx,
            &format!(
                "{} ; cat $O/target/debug/build/u/out/gen.rs; echo; cat $O/target/debug/other-prog",
                paths(&fx)
            ),
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("gen"),
            "{}",
            out.stderr_text()
        );
        assert_ne!(out.status.code(), Some(0));
        assert!(
            out.stderr_text().contains("No such file or directory"),
            "{}",
            out.stderr_text()
        );
        assert!(!String::from_utf8_lossy(&out.stdout).contains("other"));
    })
    .unwrap();
}

#[test]
fn caches_git_and_runner_mounts_are_hidden() {
    saman::entry(|b| {
        let fx = fixture(b);
        let out = script(
            b,
            &fx,
            &format!(
                "{} ; [ -z \"$(ls -A $R/cache)\" ] && [ -z \"$(ls -A $R/jobserver)\" ] && \
                 [ -z \"$(ls -A $R/gitobjects)\" ] && [ ! -e $W/.git ] && echo hidden",
                paths(&fx)
            ),
        );
        assert_eq!(out.status.code(), Some(0), "{}", out.stderr_text());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hidden");
    })
    .unwrap();
}

#[test]
fn dotdot_from_the_cwd_stays_in_the_view() {
    saman::entry(|b| {
        let fx = fixture(b);
        let out = run_in(b, &fx, "crates/u", &["-c", "pwd; ls -A ..; ls -A ../.."]);
        assert_eq!(out.status.code(), Some(0), "{}", out.stderr_text());
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], fx.work().join("crates/u").to_str().unwrap());
        assert_eq!(
            &lines[1..],
            ["u", "crates", "stage.toml"],
            "only the view is above the cwd: {text}"
        );
    })
    .unwrap();
}

#[test]
fn an_inherited_folder_fd_does_not_reach_the_test() {
    saman::entry(|b| {
        let fx = fixture(b);
        // a descriptor of the full tree's folder, open when the wrapper starts (a folder: `eitri::open_read` is for files)
        let folder = rustix::fs::open(
            fx.work(),
            rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        let mut spec = support::spec(
            VIEW,
            &[
                fx.exe().to_str().unwrap(),
                "-c",
                "[ ! -e /proc/self/fd/9 ] && echo closed",
            ],
            &[("DRGNX_VIEW_TABLE", fx.table().as_os_str())],
        );
        spec.cwd = Some(fx.work().join("crates/u"));
        spec.pass_fds = vec![draugr::PassFd {
            fd: std::sync::Arc::new(folder),
            target: 9,
        }];
        let out = support::run(b, spec);
        assert_eq!(out.status.code(), Some(0), "{}", out.stderr_text());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "closed");
    })
    .unwrap();
}

#[test]
fn a_changed_program_is_refused() {
    saman::entry(|b| {
        let fx = fixture(b);
        let mut bytes = eitri::read_file(b, &fx.exe(), eitri::SMALL_FILE * 16).unwrap();
        bytes.extend_from_slice(b"\0changed");
        eitri::replace_file_mode(b, &fx.exe(), &bytes, 0o755).unwrap();
        let out = script(b, &fx, "echo ran");
        assert_eq!(out.status.code(), Some(1), "{}", out.stderr_text());
        assert!(
            out.stderr_text()
                .contains("is not the program that was hashed"),
            "{}",
            out.stderr_text()
        );
        assert!(out.stdout.is_empty(), "the program does not run");
    })
    .unwrap();
}

#[test]
fn a_write_under_work_gets_erofs() {
    saman::entry(|b| {
        let fx = fixture(b);
        let out = script(
            b,
            &fx,
            &format!("{} ; echo x > $W/crates/u/new.txt", paths(&fx)),
        );
        assert_ne!(out.status.code(), Some(0));
        assert!(
            out.stderr_text().contains("Read-only file system"),
            "{}",
            out.stderr_text()
        );
    })
    .unwrap();
}

#[test]
fn each_process_has_its_own_tmp_and_dev_shm() {
    saman::entry(|b| {
        let fx = fixture(b);
        let mut c = classes(&fx);
        c.scratch = vec!["/dev/shm".into()];
        let ent: ExeEntry = serde_json::from_slice(
            &eitri::read_file(
                b,
                &fx.table().join(entry_name(&fx.exe())),
                eitri::SMALL_FILE,
            )
            .unwrap(),
        )
        .unwrap();
        write_table(b, &fx, &c, &ent);
        let first = script(
            b,
            &fx,
            "echo mine > /dev/shm/drgnx-view-probe && cat /dev/shm/drgnx-view-probe",
        );
        assert_eq!(first.status.code(), Some(0), "{}", first.stderr_text());
        let second = script(b, &fx, "[ ! -e /dev/shm/drgnx-view-probe ] && echo clean");
        assert_eq!(second.status.code(), Some(0), "{}", second.stderr_text());
        assert_eq!(String::from_utf8_lossy(&second.stdout).trim(), "clean");
    })
    .unwrap();
}

const WHO: &str = "id -u; id -g; grep -E '^Cap(Inh|Prm|Eff|Bnd|Amb)' /proc/self/status";

#[test]
fn uid_gid_and_capabilities_are_unchanged() {
    saman::entry(|b| {
        let fx = fixture(b);
        let plain = support::run(b, support::spec(fx.exe(), &["-c", WHO], &[]));
        assert_eq!(plain.status.code(), Some(0));
        let viewed = script(b, &fx, WHO);
        assert_eq!(viewed.status.code(), Some(0), "{}", viewed.stderr_text());
        assert_eq!(
            String::from_utf8_lossy(&viewed.stdout),
            String::from_utf8_lossy(&plain.stdout),
            "the ids and the capability sets of the test are the caller's"
        );
    })
    .unwrap();
}

#[test]
fn setgroups_is_denied_and_the_gid_map_is_written() {
    saman::entry(|b| {
        let fx = fixture(b);
        let out = script(
            b,
            &fx,
            "cat /proc/self/setgroups; cat /proc/self/gid_map; cat /proc/self/uid_map; id -g",
        );
        assert_eq!(out.status.code(), Some(0), "{}", out.stderr_text());
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let words: Vec<&str> = text.split_whitespace().collect();
        let gid = words.last().unwrap();
        assert_eq!(words[0], "deny", "{text}");
        assert_eq!(
            words[1..4],
            [*gid, *gid, "1"],
            "the gid map is the identity map: {text}"
        );
    })
    .unwrap();
}

#[test]
fn the_mounts_equal_the_table() {
    saman::entry(|b| {
        let fx = fixture(b);
        let out = script(b, &fx, "cat /proc/self/mountinfo");
        assert_eq!(out.status.code(), Some(0), "{}", out.stderr_text());
        let prefix = fx.root.display().to_string();
        let mut got: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.split(' ').nth(4))
            .filter(|p| p.starts_with(&prefix))
            .map(|p| p[prefix.len()..].to_string())
            .collect();
        got.sort();
        let mut want: Vec<String> = [
            "/cache",
            "/gitobjects",
            "/jobserver",
            "/outs",
            "/outs/target/debug/build/u/out",
            "/outs/target/debug/t1",
            "/work",
            "/work/crates/u",
            "/work/stage.toml",
        ]
        .map(String::from)
        .to_vec();
        want.sort();
        assert_eq!(got, want);
    })
    .unwrap();
}

#[test]
fn a_list_run_has_no_view_but_a_checked_program() {
    saman::entry(|b| {
        let fx = fixture(b);
        let out = run_in(
            b,
            &fx,
            "crates/u",
            &[
                "-c",
                &format!("cat {}/crates/other/secret.txt", fx.work().display()),
                "--list",
            ],
        );
        assert_eq!(out.status.code(), Some(0), "{}", out.stderr_text());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "secret",
            "a listing has the full tree"
        );
        let mut bytes = eitri::read_file(b, &fx.exe(), eitri::SMALL_FILE * 16).unwrap();
        bytes.push(b'\n');
        eitri::replace_file_mode(b, &fx.exe(), &bytes, 0o755).unwrap();
        let out = run_in(b, &fx, "crates/u", &["-c", "echo ran", "--list"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(
            out.stderr_text()
                .contains("is not the program that was hashed"),
            "{}",
            out.stderr_text()
        );
    })
    .unwrap();
}

#[test]
fn an_unlisted_executable_is_refused() {
    saman::entry(|b| {
        let fx = fixture(b);
        let copy = fx.outs().join("target/debug/t2");
        let program = eitri::read_file(b, &fx.exe(), eitri::SMALL_FILE * 16).unwrap();
        eitri::replace_file_mode(b, &copy, &program, 0o755).unwrap();
        let mut spec = support::spec(
            VIEW,
            &[copy.to_str().unwrap(), "-c", "echo ran"],
            &[("DRGNX_VIEW_TABLE", fx.table().as_os_str())],
        );
        spec.cwd = Some(fx.work().join("crates/u"));
        let out = support::run(b, spec);
        assert_eq!(out.status.code(), Some(1), "{}", out.stderr_text());
        assert!(
            out.stderr_text().contains("is no listed unit executable"),
            "{}",
            out.stderr_text()
        );
        assert!(out.stdout.is_empty());
    })
    .unwrap();
}

#[test]
fn the_view_line_is_on_stderr_before_the_exec() {
    saman::entry(|b| {
        let fx = fixture(b);
        let out = script(b, &fx, "echo ran");
        assert_eq!(out.status.code(), Some(0), "{}", out.stderr_text());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ran");
        assert!(
            out.stderr_text().contains(
                "drgnx view: unit u sees only: crates/u stage.toml target/debug/build/u/out target/debug/t1 \
                 (a read elsewhere gets ENOENT; add the path to the unit's view-extra)"
            ),
            "{}",
            out.stderr_text()
        );
    })
    .unwrap();
}

#[test]
fn a_failed_mount_names_the_step() {
    saman::entry(|b| {
        let fx = fixture(b);
        let mut c = classes(&fx);
        // a tree that is a file: no entry of it can be cloned
        c.tree = fx.work().join("stage.toml").display().to_string();
        let ent: ExeEntry = serde_json::from_slice(
            &eitri::read_file(
                b,
                &fx.table().join(entry_name(&fx.exe())),
                eitri::SMALL_FILE,
            )
            .unwrap(),
        )
        .unwrap();
        write_table(b, &fx, &c, &ent);
        let out = script(b, &fx, "echo ran");
        assert_eq!(out.status.code(), Some(1), "{}", out.stderr_text());
        assert!(
            out.stderr_text()
                .contains("drgnx view: cannot make the view of u: "),
            "{}",
            out.stderr_text()
        );
        assert!(out.stdout.is_empty(), "the program does not run");
    })
    .unwrap();
}

#[test]
fn bwrap_runs_inside_the_view() {
    saman::entry(|b| {
        let fx = fixture(b);
        let out = script(
            b,
            &fx,
            "bwrap --unshare-user --ro-bind / / --dev-bind /dev /dev --proc /proc echo nested",
        );
        assert_eq!(out.status.code(), Some(0), "{}", out.stderr_text());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "nested");
    })
    .unwrap();
}

/// The variable that makes this test binary act as the test program under the wrapper (the row below runs itself).
const G5_CHILD: &str = "DRGNX_VIEW_G5_CHILD";

/// [D] (design G5) The recorder's seccomp listener installs inside the view: a process that the wrapper started makes
/// the njosn filter (`NEW_LISTENER` after `no_new_privs`) and gets its listener fd, as the shim does for a traced job.
/// This binary is the test program: run by the row, it is the wrapper's child, and its own pass is the proof.
#[test]
fn a_seccomp_listener_installs_inside_the_view() {
    if stig::var_os(G5_CHILD).is_some() {
        let o = njosn::InstallOptions {
            calls: njosn::CallSet::Reads,
            wait_killable: false,
            restart_before_recv: false,
        };
        let fd = njosn::install(&o);
        assert!(fd.is_ok(), "no listener inside the view: {fd:?}");
        return;
    }
    saman::entry(|b| {
        let fx = fixture(b);
        // the program is this test binary: the table names it by the path and the digest the wrapper checks
        let me = eitri::fs::canonicalize(b, std::env::current_exe().unwrap()).unwrap();
        let program = eitri::read_file(b, &me, 1 << 31).unwrap();
        eitri::replace_file_mode(b, &fx.exe(), &program, 0o755).unwrap();
        let ent = ExeEntry {
            sha256: hex(&program),
            view: forseti::unitkey::UnitView {
                unit: "u".into(),
                tree: vec!["crates/u".into()],
                git: false,
                outputs: vec![],
                exes: vec![("target/debug/t1".into(), hex(&program))],
            },
        };
        write_table(b, &fx, &classes(&fx), &ent);
        let mut spec = support::spec(
            VIEW,
            &[
                fx.exe().to_str().unwrap(),
                "--exact",
                "a_seccomp_listener_installs_inside_the_view",
                "--test-threads=1",
            ],
            &[
                ("DRGNX_VIEW_TABLE", fx.table().as_os_str()),
                (G5_CHILD, std::ffi::OsStr::new("1")),
            ],
        );
        spec.cwd = Some(fx.work().join("crates/u"));
        let out = support::run(b, spec);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            out.stderr_text()
        );
    })
    .unwrap();
}

/// The cost of the wrapper (the design's 6.7): the time from the start of `drgnx-view` to the end of a program that
/// does nothing, over many enters, and the rate of the program's sha256. A row fails over a generous bound only; the
/// numbers are in its message when it does, and the manager's run reads them from a failing bound of 0.
mod bench {
    use super::*;

    const ENTERS: usize = 1000;
    /// The share of a stage the wrapper may use (design 6.7): over it the manager decides before batch 5.
    const SHARE_BUDGET_PCT: f64 = 3.0;
    /// About 11 200 test processes pass through the wrapper in one nextest stage, on 16 cores.
    const PROCESSES: f64 = 11_200.0;
    const CORES: f64 = 16.0;
    /// A full nextest stage of drgnx, in seconds (a recorded run: about 20 minutes).
    const STAGE_S: f64 = 1200.0;
    /// The largest test program of drgnx, in MiB (the recorded list: 896 MB).
    const LARGEST_MIB: f64 = 855.0;
    /// The sum of the sizes of the programs of a stage, in MiB: an upper bound (the recorded list gives only the largest).
    /// Each program is hashed once for each attempt (the wrapper's seen records), but every core may hash it before the
    /// first record lands, so the bound takes the hash `CORES` times.
    const PROGRAMS_MIB: f64 = 20_000.0;

    fn percentile(sorted: &[f64], p: f64) -> f64 {
        sorted[((sorted.len() as f64 - 1.0) * p).round() as usize]
    }

    #[test]
    #[ignore = "timing: the wrapper's share of a stage, against the 3 % budget"]
    fn enter_cost() {
        saman::entry(|b| {
            let fx = fixture(b);
            let mut times = Vec::with_capacity(ENTERS);
            for _ in 0..ENTERS {
                let t = stund::Instant::now();
                let out = script(b, &fx, "true");
                times.push(t.elapsed().as_secs_f64());
                assert_eq!(out.status.code(), Some(0), "{}", out.stderr_text());
            }
            times.sort_by(f64::total_cmp);
            let (p50, p99) = (percentile(&times, 0.50), percentile(&times, 0.99));
            // the sha256 rate of the program: the one large cost, by the program's size
            let size = eitri::read_file(b, &fx.exe(), eitri::SMALL_FILE * 16).unwrap().len() as f64 / 1_048_576.0;
            let big = fx.root.join("big.bin");
            put(b, &big, &vec![7u8; 128 << 20]);
            let file = eitri::open_read(b, &big).unwrap();
            let t = stund::Instant::now();
            assert!(!sleipnir::view::check_program(&file, &"0".repeat(64)).unwrap());
            let mib_per_s = 128.0 / t.elapsed().as_secs_f64().max(1e-9);
            let hash_s = LARGEST_MIB / mib_per_s;
            // a process that enters pays the enter; the hashes are made once for each attempt (times the cores)
            let hashes_s = PROGRAMS_MIB / mib_per_s * CORES;
            let share = 100.0 * (p50 * PROCESSES + hashes_s) / CORES / STAGE_S;
            let numbers = format!(
                "view enter_cost: enters={ENTERS} program={size:.1}MiB p50={:.1}ms p99={:.1}ms hash_rate={mib_per_s:.0}MiB/s \
                 largest_hash={:.0}ms share_of_stage={share:.2}%",
                p50 * 1e3,
                p99 * 1e3,
                hash_s * 1e3
            );
            assert!(share <= SHARE_BUDGET_PCT, "over the budget of {SHARE_BUDGET_PCT}%: {numbers}");
            assert!(p99 < 5.0, "an enter took over 5 s: {numbers}");
        })
        .unwrap();
    }
}

/// [D] The hash is made once for each attempt: the first enter of a program leaves one record in the folder of records,
/// and a program that is written in place and has its old mtime put back (`touch -d`) is hashed again, because its
/// ctime is a new one, and it is refused with the failure record of its unit.
#[test]
fn a_program_is_hashed_once_and_one_with_its_old_mtime_back_is_hashed_again() {
    use std::os::unix::fs::MetadataExt;
    saman::entry(|b| {
        let fx = fixture(b);
        let seen = fx.root.join("seen");
        let fails = fx.root.join("fails");
        eitri::fs::create_dir_all(b, &seen).unwrap();
        eitri::fs::create_dir_all(b, &fails).unwrap();
        let enter = |b: &saman::Blocking| {
            let mut spec = support::spec(
                VIEW,
                &[fx.exe().to_str().unwrap(), "-c", "true"],
                &[
                    ("DRGNX_VIEW_TABLE", fx.table().as_os_str()),
                    ("DRGNX_VIEW_SEEN", seen.as_os_str()),
                    ("DRGNX_VIEW_FAILURES", fails.as_os_str()),
                ],
            );
            spec.cwd = Some(fx.work().join("crates/u"));
            support::run(b, spec)
        };
        let count = |b: &saman::Blocking, dir: &Path| eitri::fs::read_dir(b, dir).unwrap().count();
        let out = enter(b);
        assert_eq!(out.status.code(), Some(0), "{}", out.stderr_text());
        assert_eq!(count(b, &seen), 1, "the first enter leaves one record");
        assert_eq!(enter(b).status.code(), Some(0), "the second enter runs");
        assert_eq!(count(b, &seen), 1, "the second enter leaves no other");
        // write one byte in place (the size and the inode stay), then put the old mtime back
        let old = eitri::fs::metadata(b, fx.exe()).unwrap();
        let at = format!("@{}.{:09}", old.mtime(), old.mtime_nsec());
        let exe = fx.exe();
        let sh = |b: &saman::Blocking, script: &str| {
            let out = support::run(
                b,
                support::spec("/bin/sh", &["-c", script], &[("P", exe.as_os_str())]),
            );
            assert_eq!(out.status.code(), Some(0), "{}", out.stderr_text());
        };
        sh(
            b,
            "printf X | dd of=\"$P\" bs=1 seek=100 conv=notrunc 2>/dev/null",
        );
        sh(b, &format!("touch -d {at} \"$P\""));
        let now = eitri::fs::metadata(b, fx.exe()).unwrap();
        assert_eq!(
            (old.mtime(), old.mtime_nsec(), old.size(), old.ino()),
            (now.mtime(), now.mtime_nsec(), now.size(), now.ino()),
            "only the ctime shows the write"
        );
        let out = enter(b);
        assert_eq!(out.status.code(), Some(1), "{}", out.stderr_text());
        assert!(
            out.stderr_text()
                .contains("is not the program that was hashed"),
            "{}",
            out.stderr_text()
        );
        assert_eq!(count(b, &fails), 1, "the unit has a failure record");
    })
    .unwrap();
}
