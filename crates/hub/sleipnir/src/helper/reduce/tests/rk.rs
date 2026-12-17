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
    }
    t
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

/// A stat that a build tool makes of a file that a compile unit lists is covered by that unit's key: it leaves the
/// stage-wide set. A stat of a file that no unit lists stays.
#[test]
fn a_fingerprint_stat_listed_by_a_dep_file_leaves_the_stage_wide_set() {
    let mut t = tables();
    t.compile_units.insert(
        "aaaaaaaaaaaaaaaa".into(),
        CompileSpec {
            lines: vec!["src/lib.rs".into()],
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
        call(
            1,
            CallKind::Stat,
            "newfstatat",
            0,
            vec![step("/work/src/other.rs", true, false)],
        ),
    ];
    let r = reduce(ev.into_iter(), &t);
    assert_eq!(
        r.stage_wide,
        vec![Read {
            path: "src/other.rs".into(),
            kind: ReadKind::Stat
        }]
    );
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
