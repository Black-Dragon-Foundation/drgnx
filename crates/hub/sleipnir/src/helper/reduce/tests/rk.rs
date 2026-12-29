//! The reducer's rows (docs/plans/drgnx/2026-12-17-recorded-keys-phase1.md, Task 10). Events are made by hand: no process
//! is traced here.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use super::super::*;
use forseti::recorded::{Loss, LossReason, Outcome, Read, ReadKind, TraceTables, Verdict};
use njosn::{Call, CallKind, Event, MountClass, MountTable, Resolved, SockAddr, TaskId};

const O_WRITE: u64 = 0o1 | 0o100;

fn task(tid: u32) -> TaskId {
    TaskId {
        tid,
        tgid: tid,
        start: 1,
    }
}

fn tables() -> Tables {
    let mut t = Tables {
        mounts: MountTable::new(vec![
            ("/work".into(), MountClass::Tree),
            ("/work/.git".into(), MountClass::GitDir),
            ("/outputs/target".into(), MountClass::Output),
            ("/tmp".into(), MountClass::Scratch),
            ("/usr".into(), MountClass::Artifact),
            ("/cache".into(), MountClass::Artifact),
            ("/proc".into(), MountClass::Kernel),
        ]),
        ..Tables::default()
    };
    t.trace = TraceTables {
        compile_from_argv: "-C metadata=([0-9a-f]+)".into(),
        build_script_from_exe: "/build/[^/]+-([0-9a-f]{16})/build-script-".into(),
        ..TraceTables::default()
    };
    for (exe, unit) in [
        ("/outputs/target/debug/deps/a-111", "a"),
        ("/outputs/target/debug/deps/b-222", "b"),
        ("/cache/extract/t1/test-bin", "t1"),
    ] {
        t.exec_units.insert(PathBuf::from(exe), unit.to_string());
        // every unit has an edge row (its own compile unit at least): a unit with none is a loss (R7)
        t.edges.insert(unit.to_string(), vec![]);
    }
    t
}

fn with_seq(mut e: Event, n: u64) -> Event {
    if let Event::Call(c) = &mut e {
        c.seq = n;
    }
    e
}

fn born(t: u32, parent: Option<u32>) -> Event {
    Event::Born {
        task: task(t),
        parent: parent.map(task),
    }
}

fn exec(t: u32, exe: &str, argv: &[&str]) -> Event {
    Event::Exec {
        task: task(t),
        exe: exe.into(),
        argv: argv.iter().map(OsString::from).collect(),
    }
}

fn step(path: impl Into<PathBuf>, exists: bool, dir: bool) -> Resolved {
    Resolved {
        path: path.into(),
        link: false,
        exists,
        dir,
    }
}

fn call(t: u32, kind: CallKind, name: &str, flags: u64, resolved: Vec<Resolved>) -> Event {
    Event::Call(Call {
        seq: 0,
        task: task(t),
        kind,
        nr: nr_of(name),
        path: resolved.last().map(|r| r.path.clone()),
        base: None,
        flags,
        resolved,
        addr: None,
    })
}

fn nr_of(name: &str) -> u32 {
    (match name {
        "openat" => libc::SYS_openat,
        "newfstatat" => libc::SYS_newfstatat,
        "getdents64" => libc::SYS_getdents64,
        "execve" => libc::SYS_execve,
        "symlinkat" => libc::SYS_symlinkat,
        "renameat2" => libc::SYS_renameat2,
        "mount" => libc::SYS_mount,
        "connect" => libc::SYS_connect,
        "bind" => libc::SYS_bind,
        "unlinkat" => libc::SYS_unlinkat,
        "utimensat" => libc::SYS_utimensat,
        "mkdirat" => libc::SYS_mkdirat,
        other => panic!("no number for {other}"),
    }) as u32
}

fn read_file(t: u32, p: &str) -> Event {
    call(t, CallKind::Open, "openat", 0, vec![step(p, true, false)])
}

fn write_file(t: u32, p: &str) -> Event {
    call(
        t,
        CallKind::Open,
        "openat",
        O_WRITE,
        vec![step(p, true, false)],
    )
}

fn reads(
    units: &BTreeMap<String, forseti::recorded::UnitReads>,
    u: &str,
) -> Vec<(String, ReadKind)> {
    units[u]
        .reads
        .iter()
        .map(|r| (r.path.clone(), r.kind))
        .collect()
}

fn reasons(l: &[Loss]) -> Vec<LossReason> {
    l.iter().map(|l| l.reason).collect()
}

/// A task of unit `a` (pid 10) and one of unit `b` (pid 20), started by the stage's own task 1.
fn two_units() -> Vec<Event> {
    vec![
        born(1, None),
        exec(1, "/usr/bin/cargo", &["cargo", "nextest"]),
        born(10, Some(1)),
        exec(10, "/outputs/target/debug/deps/a-111", &["a"]),
        born(20, Some(1)),
        exec(20, "/outputs/target/debug/deps/b-222", &["b"]),
    ]
}

/// R7: a unit with no row in `unit-edges` has no known compile closure: its sources are not in its key, so it is
/// incomplete (not an empty closure). A unit that has a row is not.
#[test]
fn a_unit_with_no_edge_row_is_a_loss() {
    let mut t = tables();
    t.edges.remove("a");
    let mut ev = two_units();
    ev.push(read_file(10, "/work/src/x.rs"));
    let r = reduce(ev.into_iter(), &t);
    assert_eq!(
        reasons(&r.units["a"].losses),
        vec![LossReason::UnauditedCompile]
    );
    assert!(r.units["b"].losses.is_empty());
}

/// R9: two answering threads send in their own order. The call that a task made first has the lower number: the
/// reducer reads the calls in that order, so a unit's read of what another unit wrote is found whatever the order in the
/// file.
#[test]
fn calls_out_of_send_order_are_reduced_in_number_order() {
    let mut ev = two_units();
    // the read (2) was sent before the write (1) that it follows
    ev.push(with_seq(read_file(20, "/tmp/shared"), 2));
    ev.push(with_seq(write_file(10, "/tmp/shared"), 1));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(reasons(&r.units["b"].losses), vec![LossReason::CrossUnit]);
    // the same two calls in number order give the same recording
    let mut ev = two_units();
    ev.push(with_seq(write_file(10, "/tmp/shared"), 1));
    ev.push(with_seq(read_file(20, "/tmp/shared"), 2));
    let again = reduce(ev.into_iter(), &tables());
    assert_eq!(
        reasons(&again.units["b"].losses),
        vec![LossReason::CrossUnit]
    );
}

/// L3: a unit that runs a program that the build step made from another package's code reads that code through it: the
/// unit's key must hold those sources. A program of the unit's own closure is its own code.
#[test]
fn a_unit_that_runs_another_packages_binary_keys_its_sources() {
    let mut t = tables();
    t.edges.insert("a".into(), vec!["1111111111111111".into()]);
    t.output_hashes.insert(
        PathBuf::from("/outputs/target/debug/own-tool"),
        "1111111111111111".into(),
    );
    t.output_hashes.insert(
        PathBuf::from("/outputs/target/debug/other-tool"),
        "2222222222222222".into(),
    );
    let mut ev = two_units();
    ev.push(born(11, Some(10)));
    ev.push(exec(11, "/outputs/target/debug/own-tool", &["own-tool"]));
    let r = reduce(ev.into_iter(), &t);
    assert!(r.units["a"].losses.is_empty());
    let mut ev = two_units();
    ev.push(born(11, Some(10)));
    ev.push(exec(
        11,
        "/outputs/target/debug/other-tool",
        &["other-tool"],
    ));
    let r = reduce(ev.into_iter(), &t);
    assert_eq!(reasons(&r.units["a"].losses), vec![LossReason::CrossUnit]);
    assert!(r.units["b"].losses.is_empty());
}

/// R17: what a unit makes in `/tmp` and another unit reads is data between units: the reader is incomplete, the writer
/// is not.
#[test]
fn r17_unit_b_reading_unit_as_tmp_file_is_incomplete() {
    let mut ev = two_units();
    ev.push(write_file(10, "/tmp/x"));
    ev.push(read_file(20, "/tmp/x"));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(reasons(&r.units["b"].losses), vec![LossReason::CrossUnit]);
    assert!(r.units["a"].losses.is_empty());
    assert_eq!(r.outcome, Outcome::Complete);
}

/// R18: a read under `.git` is a loss of its unit, and no read.
#[test]
fn r18_a_read_of_work_git_head_gives_git_dir() {
    let mut ev = two_units();
    ev.push(read_file(10, "/work/.git/HEAD"));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(reasons(&r.units["a"].losses), vec![LossReason::GitDir]);
    assert!(r.units["a"].reads.is_empty());
}

/// Design 5.4: a probe root (the preset's `probe-roots`: the places rustup, rustc and cargo look in, up to `/`) holds no
/// input. The stat of an absent path there is no escape; a read of a file that EXISTS there is one.
#[test]
fn a_probe_of_an_absent_path_is_no_escape_but_a_file_that_exists_is() {
    let mut t = tables();
    t.mounts = MountTable::new(vec![
        ("/work".into(), MountClass::Tree),
        ("/rust-toolchain".into(), MountClass::Probe),
    ]);
    let mut ev = two_units();
    ev.push(call(
        10,
        CallKind::Stat,
        "newfstatat",
        0,
        vec![step("/rust-toolchain", false, false)],
    ));
    let r = reduce(ev.clone().into_iter(), &t);
    assert!(r.units["a"].losses.is_empty(), "{:?}", r.units["a"].losses);
    ev.push(read_file(10, "/rust-toolchain"));
    let r = reduce(ev.into_iter(), &t);
    assert_eq!(reasons(&r.units["a"].losses), vec![LossReason::Escape]);
}

/// A stat or an open of `/` as a directory step (every path walk starts there) is no input and no escape; a listing of
/// `/` reads its names, and stays an escape.
#[test]
fn the_root_folder_is_a_step_not_an_input_but_its_listing_is_an_escape() {
    let mut ev = two_units();
    ev.push(call(
        10,
        CallKind::Stat,
        "newfstatat",
        0,
        vec![step("/", true, true)],
    ));
    ev.push(call(
        10,
        CallKind::Open,
        "openat",
        0,
        vec![step("/", true, true)],
    ));
    let r = reduce(ev.clone().into_iter(), &tables());
    assert!(r.units["a"].losses.is_empty(), "{:?}", r.units["a"].losses);
    ev.push(call(
        10,
        CallKind::List,
        "getdents64",
        0,
        vec![step("/", true, true)],
    ));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(reasons(&r.units["a"].losses), vec![LossReason::Escape]);
}

/// R19: a file of the borrowed target folder that the job did not make is stale; one it made is no input.
#[test]
fn r19_a_stale_file_in_a_borrowed_target_tmp_gives_stale_output() {
    let mut ev = two_units();
    ev.push(read_file(10, "/outputs/target/tmp/stale"));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(reasons(&r.units["a"].losses), vec![LossReason::StaleOutput]);
    assert!(r.units["a"].reads.is_empty());
}

#[test]
fn a_job_made_file_in_target_is_not_an_input() {
    let mut ev = two_units();
    ev.push(write_file(1, "/outputs/target/debug/made.o"));
    ev.push(read_file(10, "/outputs/target/debug/made.o"));
    let r = reduce(ev.into_iter(), &tables());
    assert!(r.units["a"].losses.is_empty(), "{:?}", r.units["a"].losses);
    assert!(r.units["a"].reads.is_empty());
    // a path that the stage names is an input, whatever its age
    let mut t = tables();
    t.outputs_named.insert("/outputs/target/named".into());
    let mut ev = two_units();
    ev.push(read_file(10, "/outputs/target/named"));
    let r = reduce(ev.into_iter(), &t);
    assert!(r.units["a"].losses.is_empty());
}

/// R20: a build script that reads a file that its compile unit does not list is untrusted; one that reads only listed
/// files is trusted; a compile unit that did not run is not run.
#[test]
fn r20_a_build_script_that_reads_an_unlisted_file_is_untrusted() {
    let mut t = tables();
    for (h, lines) in [
        ("aaaaaaaaaaaaaaaa", vec!["build.rs", "Cargo.toml"]),
        ("bbbbbbbbbbbbbbbb", vec!["build.rs"]),
        ("cccccccccccccccc", vec!["x.rs"]),
    ] {
        t.compile_units.insert(
            h.into(),
            CompileSpec {
                lines: lines.into_iter().map(String::from).collect(),
            },
        );
    }
    let ev = vec![
        born(1, None),
        exec(1, "/usr/bin/cargo", &["cargo", "build"]),
        born(2, Some(1)),
        exec(
            2,
            "/outputs/target/debug/build/p-aaaaaaaaaaaaaaaa/build-script-build",
            &["build-script-build"],
        ),
        read_file(2, "/work/build.rs"),
        read_file(2, "/work/Cargo.toml"),
        born(3, Some(1)),
        exec(
            3,
            "/outputs/target/debug/build/q-bbbbbbbbbbbbbbbb/build-script-build",
            &["build-script-build"],
        ),
        read_file(3, "/work/build.rs"),
        read_file(3, "/work/secret.txt"),
    ];
    let r = reduce(ev.into_iter(), &t);
    let v = |h: &str| r.compile[h].verdict.clone();
    assert_eq!(v("aaaaaaaaaaaaaaaa"), Verdict::Trusted);
    assert_eq!(
        v("bbbbbbbbbbbbbbbb"),
        Verdict::Untrusted {
            path: "secret.txt".into()
        }
    );
    assert_eq!(v("cccccccccccccccc"), Verdict::NotRun);
}

/// R21: cargo reads `.config/nextest.toml`, which no compile unit lists: it is in the stage-wide set, so an edit of it
/// misses for every unit.
#[test]
fn an_edit_of_nextest_toml_misses_for_every_unit() {
    let mut ev = two_units();
    ev.push(read_file(1, "/work/.config/nextest.toml"));
    let r = reduce(ev.into_iter(), &tables());
    assert!(
        r.stage_wide.contains(&Read {
            path: ".config/nextest.toml".into(),
            kind: ReadKind::Content
        }),
        "{:?}",
        r.stage_wide
    );
}

/// F1 (audit 2026-12-18): a build tool's read is never dropped because some compile unit's lines list the file. A read of
/// a file that a unit lists, by cargo or by the stage's script, is a stage input: an edit of it misses for every unit.
#[test]
fn a_build_tool_read_of_a_file_that_a_compile_lists_stays_stage_wide() {
    let mut t = tables();
    t.compile_units.insert(
        "aaaaaaaaaaaaaaaa".into(),
        CompileSpec {
            lines: vec!["src/lib.rs".into(), "test/jobs/nextest.sh".into()],
        },
    );
    let ev = vec![
        born(1, None),
        exec(1, "/usr/bin/cargo", &["cargo", "build"]),
        call(
            1,
            CallKind::Stat,
            "newfstatat",
            0,
            vec![step("/work/src/lib.rs", true, false)],
        ),
        read_file(1, "/work/test/jobs/nextest.sh"),
        call(
            1,
            CallKind::Stat,
            "newfstatat",
            0,
            vec![step("/work/src/other.rs", true, false)],
        ),
    ];
    let r = reduce(ev.into_iter(), &t);
    let mut got: Vec<_> = r.stage_wide.iter().map(|r| r.path.as_str()).collect();
    got.sort();
    assert_eq!(
        got,
        vec!["src/lib.rs", "src/other.rs", "test/jobs/nextest.sh"]
    );
}

/// B2: the run step executes copies of the test binaries in the archive's extract folder; the table names the build
/// step's paths. The file name (it holds the unit's hash) maps the copy to its unit, if exactly one entry has it.
#[test]
fn the_run_step_binary_maps_to_its_unit() {
    let ev = vec![
        born(1, None),
        exec(1, "/usr/bin/cargo", &["cargo"]),
        born(5, Some(1)),
        exec(
            5,
            "/outputs/target/drgnx-trace/x/target/debug/deps/a-111",
            &["a-111"],
        ),
        read_file(5, "/work/data.txt"),
    ];
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(
        reads(&r.units, "a"),
        vec![("data.txt".to_string(), ReadKind::Content)]
    );
    assert!(r.stage_wide.is_empty(), "{:?}", r.stage_wide);
    // two entries with one file name: the name does not say which, so no unit is named
    let mut t = tables();
    t.exec_units
        .insert("/elsewhere/deps/a-111".into(), "other".into());
    let ev = vec![
        born(1, None),
        exec(
            1,
            "/outputs/target/drgnx-trace/x/target/debug/deps/a-111",
            &["a-111"],
        ),
        read_file(1, "/work/data.txt"),
    ];
    let r = reduce(ev.into_iter(), &t);
    assert!(r.units.is_empty(), "{:?}", r.units.keys());
    assert_eq!(r.stage_wide.len(), 1);
}

/// B4: cargo (no unit) reads the fingerprints and artifacts of a borrowed target that it did not make: no loss. A task of
/// a unit that reads an old file of the target that the stage does not name still gets `StaleOutput`; one that the stage
/// names (an artifact of the build step's messages, fresh or built) does not.
#[test]
fn a_fresh_unit_of_a_borrowed_target_is_not_stale() {
    let mut t = tables();
    t.outputs_named
        .insert("/outputs/target/debug/deps/libfoo-0123456789abcdef.rlib".into());
    let mut ev = two_units();
    ev.push(read_file(
        1,
        "/outputs/target/debug/.fingerprint/foo/lib-foo",
    ));
    ev.push(read_file(
        10,
        "/outputs/target/debug/deps/libfoo-0123456789abcdef.rlib",
    ));
    let r = reduce(ev.into_iter(), &t);
    assert_eq!(r.outcome, Outcome::Complete);
    assert!(r.units["a"].losses.is_empty(), "{:?}", r.units["a"].losses);
}

/// F2/R1: a file that a task opens for reading and writing is a content read when it existed, a creating open an
/// existence read; the write does not hide it.
#[test]
fn a_read_write_open_of_a_tracked_file_is_a_content_read() {
    const O_RDWR: u64 = 2;
    let mut ev = two_units();
    ev.truncate(4);
    ev.push(call(
        10,
        CallKind::Open,
        "openat",
        O_RDWR,
        vec![step("/work/db.sqlite", true, false)],
    ));
    // a creating open of a file that is not there: its absence is an input
    ev.push(call(
        10,
        CallKind::Open,
        "openat",
        O_WRITE,
        vec![step("/work/new.txt", false, false)],
    ));
    let r = reduce(ev.into_iter(), &tables());
    let mut got = reads(&r.units, "a");
    got.sort();
    assert_eq!(
        got,
        vec![
            ("db.sqlite".to_string(), ReadKind::Content),
            ("new.txt".to_string(), ReadKind::Stat),
        ]
    );
}

/// F2: a `utimensat` (or chmod, truncate) of a tracked file, then a read of it: the file keeps its entry.
#[test]
fn a_touch_then_read_keeps_the_file_entry() {
    let mut ev = two_units();
    ev.truncate(4);
    ev.push(call(
        10,
        CallKind::Change,
        "utimensat",
        0,
        vec![step("/work/f", true, false)],
    ));
    ev.push(read_file(10, "/work/f"));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(
        reads(&r.units, "a"),
        vec![("f".to_string(), ReadKind::Stat)]
    );
}

/// F2: a change call is an existence read of its path: `mkdir` of a folder that exists, then a listing of it.
#[test]
fn a_change_call_is_an_existence_read() {
    let mut ev = two_units();
    ev.truncate(4);
    ev.push(call(
        10,
        CallKind::Change,
        "mkdirat",
        0,
        vec![step("/work/d", true, true)],
    ));
    ev.push(call(
        10,
        CallKind::List,
        "getdents64",
        0,
        vec![step("/work/d", true, true)],
    ));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(
        reads(&r.units, "a"),
        vec![("d".to_string(), ReadKind::Exists)]
    );
}

/// F2: a path that the stage (no unit) wrote and a unit reads is data between units, not a dropped read.
#[test]
fn a_stage_written_path_read_by_a_unit_is_a_cross_unit_loss() {
    let mut ev = two_units();
    ev.push(write_file(1, "/work/generated.txt"));
    ev.push(read_file(10, "/work/generated.txt"));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(reasons(&r.units["a"].losses), vec![LossReason::CrossUnit]);
    // a build output (the target folder) that the stage made is no such data: the unit's own binaries are there
    let mut ev = two_units();
    ev.push(write_file(1, "/outputs/target/debug/helper"));
    ev.push(read_file(10, "/outputs/target/debug/helper"));
    let r = reduce(ev.into_iter(), &tables());
    assert!(r.units["a"].losses.is_empty());
}

/// F3: an sccache client has a rustc's argv but runs no compile on a hit: it is not a run; the rustc that its server
/// starts is.
#[test]
fn an_sccache_client_is_not_an_audited_compile() {
    let mut t = tables();
    t.trace.compile_exe = "(^|/)rustc$".into();
    t.compile_units.insert(
        "aaaaaaaaaaaaaaaa".into(),
        CompileSpec {
            lines: vec!["src/lib.rs".into()],
        },
    );
    let argv = [
        "rustc",
        "--crate-name",
        "x",
        "-C",
        "extra-filename=-aaaaaaaaaaaaaaaa",
    ];
    t.trace.compile_from_argv = "extra-filename=-([0-9a-f]{16})".into();
    let ev = vec![
        born(1, None),
        exec(1, "/usr/bin/sccache", &argv),
        read_file(1, "/work/src/lib.rs"),
    ];
    let r = reduce(ev.into_iter(), &t);
    assert_eq!(r.compile["aaaaaaaaaaaaaaaa"].verdict, Verdict::NotRun);
    let ev = vec![
        born(1, None),
        exec(1, "/usr/local/bin/rustc", &argv),
        read_file(1, "/work/src/lib.rs"),
    ];
    let r = reduce(ev.into_iter(), &t);
    assert_eq!(r.compile["aaaaaaaaaaaaaaaa"].verdict, Verdict::Trusted);
}

/// Review focus 1: a program of the archive's extract folder maps to its unit.
#[test]
fn an_exe_in_the_extract_folder_maps_to_its_unit() {
    let ev = vec![
        born(1, None),
        exec(1, "/usr/bin/cargo", &["cargo"]),
        born(5, Some(1)),
        exec(5, "/cache/extract/t1/test-bin", &["test-bin"]),
        read_file(5, "/work/data.txt"),
    ];
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(
        reads(&r.units, "t1"),
        vec![("data.txt".to_string(), ReadKind::Content)]
    );
    assert!(r.stage_wide.is_empty());
}

/// Review focus 5: a tool that a test starts reads for the test's unit.
#[test]
fn a_tool_that_a_test_execs_reads_for_the_test_unit() {
    let mut ev = two_units();
    ev.push(born(11, Some(10)));
    ev.push(exec(11, "/usr/bin/git", &["git", "status"]));
    ev.push(read_file(11, "/work/f"));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(
        reads(&r.units, "a"),
        vec![("f".to_string(), ReadKind::Content)]
    );
}

/// Review focus 2: a path that is not UTF-8 cannot be a manifest entry: its unit is incomplete.
#[test]
fn a_path_that_is_not_utf8_makes_the_unit_incomplete() {
    let mut ev = two_units();
    let bad = PathBuf::from(OsString::from_vec(b"/work/caf\xe9".to_vec()));
    ev.push(call(
        10,
        CallKind::Open,
        "openat",
        0,
        vec![step(bad, true, false)],
    ));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(reasons(&r.units["a"].losses), vec![LossReason::UnreadPath]);
}

/// The size of the recording is bounded by the distinct paths, not by the number of reads.
#[test]
fn a_million_equal_reads_give_one_read() {
    let mut ev = two_units();
    ev.truncate(4);
    let many = std::iter::repeat_with(|| read_file(10, "/work/same.txt")).take(1_000_000);
    let r = reduce(ev.into_iter().chain(many), &tables());
    assert_eq!(r.units["a"].reads.len(), 1);
}

/// Q1: a stat of a directory is `Exists`, a listing is `List`, an open of a file is `Content`, a stat of a file is
/// `Stat`.
#[test]
fn a_stat_of_a_directory_is_exists_and_a_getdents_is_list() {
    let mut ev = two_units();
    ev.truncate(4);
    ev.push(call(
        10,
        CallKind::Stat,
        "newfstatat",
        0,
        vec![step("/work/d", true, true)],
    ));
    ev.push(call(
        10,
        CallKind::List,
        "getdents64",
        0,
        vec![step("/work/l", true, true)],
    ));
    ev.push(call(
        10,
        CallKind::Stat,
        "newfstatat",
        0,
        vec![step("/work/f", true, false)],
    ));
    ev.push(read_file(10, "/work/g"));
    let r = reduce(ev.into_iter(), &tables());
    let mut got = reads(&r.units, "a");
    got.sort();
    assert_eq!(
        got,
        vec![
            ("d".to_string(), ReadKind::Exists),
            ("f".to_string(), ReadKind::Stat),
            ("g".to_string(), ReadKind::Content),
            ("l".to_string(), ReadKind::List),
        ]
    );
}

/// A new symlink under the tree, a rename of a directory of it, and a mount make the stage incomplete.
#[test]
fn a_changed_tree_makes_the_stage_incomplete() {
    for ev in [
        call(
            1,
            CallKind::Change,
            "symlinkat",
            1,
            vec![step("/work/ln", false, false)],
        ),
        call(
            1,
            CallKind::Change,
            "renameat2",
            0,
            vec![step("/work/dir", true, true)],
        ),
        call(1, CallKind::Change, "mount", 0, vec![]),
    ] {
        let r = reduce(vec![born(1, None), ev].into_iter(), &tables());
        match r.outcome {
            Outcome::Incomplete(l) => assert_eq!(reasons(&l), vec![LossReason::TreeChanged]),
            o => panic!("{o:?}"),
        }
    }
}

/// A path under no mount is an escape; a connect outside the loopback is a network loss.
#[test]
fn an_unknown_mount_is_an_escape_and_a_remote_connect_is_network() {
    let mut ev = two_units();
    ev.push(read_file(10, "/nowhere/f"));
    let mut conn = call(10, CallKind::Socket, "connect", 0, vec![]);
    if let Event::Call(c) = &mut conn {
        c.addr = Some(SockAddr::Inet("93.184.216.34:443".parse().unwrap()));
    }
    ev.push(conn);
    let r = reduce(ev.into_iter(), &tables());
    let mut got = reasons(&r.units["a"].losses);
    got.sort();
    assert_eq!(got, vec![LossReason::Escape, LossReason::Network]);
}

/// (2026-12-20) The run step runs the test programs from the target folder, at the paths of the build step's table: the
/// path alone names the unit (no extract folder, no file-name search), and a second program with the same file name in
/// another folder does not change that.
#[test]
fn a_test_program_run_from_the_target_folder_maps_to_its_unit() {
    let mut t = tables();
    t.exec_units
        .insert("/elsewhere/deps/a-111".into(), "other".into());
    let ev = vec![
        born(1, None),
        exec(1, "/usr/bin/cargo", &["cargo"]),
        born(5, Some(1)),
        exec(5, "/outputs/target/debug/deps/a-111", &["a-111"]),
        read_file(5, "/work/data.txt"),
    ];
    let r = reduce(ev.into_iter(), &t);
    assert_eq!(
        reads(&r.units, "a"),
        vec![("data.txt".to_string(), ReadKind::Content)]
    );
    assert!(r.stage_wide.is_empty(), "{:?}", r.stage_wide);
}

/// A loss that njosn sent for task T: a path it could not resolve (REASON `UnreadPath` or `PidInvisible`).
fn unresolved(t: u32, reason: LossReason, path: &str) -> Event {
    Event::Loss {
        task: Some(task(t)),
        loss: Loss {
            reason,
            path: Some(path.into()),
        },
    }
}

/// Design 15.3 (1): a path that did not resolve, under a mount whose key holds it (the image, an artifact, `/proc`, the
/// job's scratch, the build tool's outputs), is no loss: neither of the stage nor of a unit.
#[test]
fn covered_paths_that_did_not_resolve_are_no_losses() {
    let mut ev = two_units();
    for (reason, path) in [
        (
            LossReason::UnreadPath,
            "/usr/lib/x/../glibc-hwcaps/libm.so.6",
        ),
        (LossReason::PidInvisible, "/proc/self/status"),
        (LossReason::UnreadPath, "/tmp/.tmpA/f"),
        (LossReason::PidInvisible, "/cache/vendor/Cargo.toml"),
        (LossReason::UnreadPath, "/outputs/target/debug/build/x"),
    ] {
        ev.push(unresolved(1, reason, path));
    }
    ev.push(unresolved(10, LossReason::UnreadPath, "/tmp/.tmpB/g"));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(r.outcome, Outcome::Complete);
    assert!(r.units["a"].losses.is_empty(), "{:?}", r.units["a"].losses);
}

/// Design 15.3 (1): a tree path that did not resolve is a read of its owner, with each folder on the way, the one that a
/// `..` took off included (a link of the tree there is a file of the listing, so a change of it is a miss).
#[test]
fn an_unresolved_tree_path_is_a_read_with_its_folders() {
    let mut ev = two_units();
    ev.push(unresolved(
        10,
        LossReason::UnreadPath,
        "/work/src/sub/../lib.rs",
    ));
    ev.push(unresolved(1, LossReason::PidInvisible, "/work/.gitconfig"));
    let r = reduce(ev.into_iter(), &tables());
    assert!(r.units["a"].losses.is_empty(), "{:?}", r.units["a"].losses);
    assert_eq!(
        reads(&r.units, "a"),
        vec![
            ("src".to_string(), ReadKind::Stat),
            ("src/lib.rs".to_string(), ReadKind::Content),
            ("src/sub".to_string(), ReadKind::Stat)
        ]
    );
    assert_eq!(r.outcome, Outcome::Complete);
    assert!(r.stage_wide.contains(&Read {
        path: ".gitconfig".into(),
        kind: ReadKind::Content
    }));
}

/// Design 15.3 (1): a path that did not resolve and goes through a link that the job made is a loss: the link's target
/// is not known.
#[test]
fn an_unresolved_path_behind_a_link_the_job_made_stays_a_loss() {
    let mut ev = two_units();
    ev.push(call(
        10,
        CallKind::Change,
        "symlinkat",
        1,
        vec![step("/tmp/l", false, false)],
    ));
    ev.push(unresolved(10, LossReason::UnreadPath, "/tmp/l/f"));
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(reasons(&r.units["a"].losses), vec![LossReason::UnreadPath]);
}

/// Design 15.3 (1): a path through a kernel link to a task's folder or descriptor (njosn does not follow those) stays a
/// loss, also under `/proc` and `/dev` and also when a `..` comes after the link.
#[test]
fn an_unresolved_path_through_a_task_link_stays_a_loss() {
    for p in [
        "/proc/self/fd/4",
        "/proc/12/cwd/x",
        "/proc/self/task/12/root/../etc/f",
        "/dev/fd/3",
        "/dev/stdin",
    ] {
        let mut ev = two_units();
        ev.push(unresolved(10, LossReason::UnreadPath, p));
        let r = reduce(ev.into_iter(), &tables());
        assert_eq!(
            reasons(&r.units["a"].losses),
            vec![LossReason::UnreadPath],
            "{p}"
        );
    }
}

/// Design 15.3 (1): a relative path that did not resolve has no place: a loss of its owner, and of the whole stage when
/// its task has no unit.
#[test]
fn a_relative_path_that_did_not_resolve_stays_a_loss() {
    let mut ev = two_units();
    ev.push(unresolved(10, LossReason::UnreadPath, "a/b"));
    let r = reduce(ev.clone().into_iter(), &tables());
    assert_eq!(reasons(&r.units["a"].losses), vec![LossReason::UnreadPath]);
    ev.push(unresolved(1, LossReason::UnreadPath, "a/b"));
    let r = reduce(ev.into_iter(), &tables());
    assert!(
        matches!(r.outcome, Outcome::Incomplete(_)),
        "{:?}",
        r.outcome
    );
}

/// Design 15.3 (1): a git object read by its name holds what its name says; the rest of `.git` (a ref, a listing, an
/// object that is not there) is still a loss.
#[test]
fn a_git_object_read_by_its_name_is_covered_and_the_rest_of_git_is_not() {
    let hex38 = "0123456789abcdef0123456789abcdef012345";
    let mut ev = two_units();
    ev.push(read_file(10, &format!("/work/.git/objects/ab/{hex38}")));
    ev.push(read_file(
        10,
        &format!("/work/.git/objects/pack/pack-ab{hex38}.idx"),
    ));
    ev.push(read_file(10, "/work/.git/HEAD"));
    ev.push(call(
        10,
        CallKind::Open,
        "openat",
        0,
        vec![step(format!("/work/.git/objects/cd/{hex38}"), false, false)],
    ));
    let r = reduce(ev.into_iter(), &tables());
    let paths: Vec<Option<String>> = r.units["a"].losses.iter().map(|l| l.path.clone()).collect();
    assert_eq!(
        reasons(&r.units["a"].losses),
        vec![LossReason::GitDir, LossReason::GitDir]
    );
    assert!(paths.contains(&Some("/work/.git/HEAD".into())), "{paths:?}");
}

/// A call of a thread TID of the process TGID.
fn thread_read(tid: u32, tgid: u32, p: &str) -> Event {
    let mut e = read_file(tid, p);
    if let Event::Call(c) = &mut e {
        c.task = TaskId {
            tid,
            tgid,
            start: 1,
        };
    }
    e
}

/// Design 15.3 (2): a task belongs to the unit of its process tree, whatever the order of the events in the file: a
/// thread that the file shows before its process's program is known is of that program's unit.
#[test]
fn a_thread_seen_before_its_process_exec_belongs_to_the_process_unit() {
    let ev = vec![
        born(1, None),
        exec(1, "/usr/bin/cargo", &["cargo"]),
        born(10, Some(1)),
        Event::Born {
            task: TaskId {
                tid: 11,
                tgid: 10,
                start: 1,
            },
            parent: Some(task(10)),
        },
        thread_read(11, 10, "/work/t.rs"),
        exec(10, "/outputs/target/debug/deps/a-111", &["a"]),
    ];
    let r = reduce(ev.into_iter(), &tables());
    assert_eq!(
        reads(&r.units, "a"),
        vec![("t.rs".to_string(), ReadKind::Content)]
    );
    assert!(r.stage_wide.is_empty(), "{:?}", r.stage_wide);
}

/// Design 15.3 (2): an owner that is not certain gives a miss, never a hit. A task with no known parent, and the tree of a
/// process that ran the programs of two units, give their reads to the whole stage (every unit's key holds them, so a
/// change of one misses every unit); a loss of a task that is not known stops the whole stage.
#[test]
fn an_owner_that_is_not_certain_gives_a_miss_never_a_hit() {
    let mut ev = two_units();
    ev.push(born(30, None));
    ev.push(read_file(30, "/work/shared.txt"));
    ev.push(born(40, Some(1)));
    ev.push(exec(40, "/outputs/target/debug/deps/a-111", &["a"]));
    ev.push(exec(40, "/outputs/target/debug/deps/b-222", &["b"]));
    ev.push(born(41, Some(40)));
    ev.push(read_file(41, "/work/c.txt"));
    let r = reduce(ev.clone().into_iter(), &tables());
    for p in ["shared.txt", "c.txt"] {
        assert!(
            r.stage_wide.contains(&Read {
                path: p.into(),
                kind: ReadKind::Content
            }),
            "{p} in {:?}",
            r.stage_wide
        );
        for u in ["a", "b"] {
            assert!(
                !reads(&r.units, u).iter().any(|(q, _)| q == p),
                "{p} given to {u}"
            );
        }
    }
    ev.push(Event::Loss {
        task: None,
        loss: Loss {
            reason: LossReason::PidInvisible,
            path: None,
        },
    });
    let r = reduce(ev.into_iter(), &tables());
    assert!(
        matches!(r.outcome, Outcome::Incomplete(_)),
        "{:?}",
        r.outcome
    );
}
