//! The wrapper's parts that need no namespace: the probe through a fake of the syscall seam, the table and the program
//! check. The rows with real processes are `tests/view.rs`.

use super::*;
use forseti::unitkey::UnitView;
use std::cell::RefCell;
use sys::Real;

/// A fake of the namespace calls: it records them, and `unshare` gives the error it was made with.
struct FakeNs {
    unshare_error: Option<io::ErrorKind>,
    calls: RefCell<Vec<String>>,
}

impl FakeNs {
    fn new(unshare_error: Option<io::ErrorKind>) -> FakeNs {
        FakeNs {
            unshare_error,
            calls: RefCell::new(vec![]),
        }
    }
}

impl Ns for FakeNs {
    fn unshare(&self, flags: i32) -> io::Result<()> {
        self.calls.borrow_mut().push(format!("unshare {flags:#x}"));
        match self.unshare_error {
            Some(kind) => Err(io::Error::from(kind)),
            None => Ok(()),
        }
    }

    fn write_file(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.calls.borrow_mut().push(format!(
            "write {} {}",
            path.display(),
            String::from_utf8_lossy(bytes).trim_end()
        ));
        Ok(())
    }

    fn ids(&self) -> (u32, u32) {
        (1000, 1001)
    }
}

// [D] pure: a host whose `unshare` is refused (a container with no user namespaces) says it makes no view (review LOW 12)
#[test]
fn the_view_probe_reports_false_when_unshare_is_refused() {
    let refused = FakeNs::new(Some(io::ErrorKind::PermissionDenied));
    assert!(!probe(&refused));
    assert_eq!(
        refused.calls.borrow().len(),
        1,
        "no map is written in a namespace that was not made"
    );
    assert!(probe(&FakeNs::new(None)));
}

// [D] pure: `setgroups` is denied before the gid map is written (the kernel refuses the map of an unprivileged
// process otherwise), and the maps are the identity maps of the caller's ids
#[test]
fn setgroups_is_denied_before_the_identity_maps_are_written() {
    let ns = FakeNs::new(None);
    unshare_user_mount(&ns).unwrap();
    assert_eq!(
        *ns.calls.borrow(),
        [
            "unshare 0x10020000",
            "write /proc/self/setgroups deny",
            "write /proc/self/uid_map 1000 1000 1",
            "write /proc/self/gid_map 1001 1001 1",
        ]
    );
}

fn entry(sha256: &str) -> ExeEntry {
    ExeEntry {
        sha256: sha256.into(),
        view: UnitView {
            unit: "a".into(),
            tree: vec!["crates/a".into()],
            git: false,
            outputs: vec![],
            exes: vec![],
        },
    }
}

// [D] a table file is named by the sha256 of its executable's path; a read gives the entry back, and an executable with
// no file is none (the wrapper then refuses it), not an error
#[test]
fn a_table_entry_reads_back_and_a_missing_one_is_none() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let exe = Path::new("/outputs/target/debug/a-1");
        let want = entry(&"ab".repeat(32));
        eitri::replace_file(
            b,
            &dir.path().join(entry_name(exe)),
            &serde_json::to_vec(&want).unwrap(),
        )
        .unwrap();
        assert_eq!(read_entry(&Real, dir.path(), exe).unwrap(), Some(want));
        assert!(
            read_entry(&Real, dir.path(), Path::new("/outputs/target/debug/b-2"))
                .unwrap()
                .is_none()
        );
        assert_ne!(
            entry_name(exe),
            entry_name(Path::new("/outputs/target/debug/b-2"))
        );
        assert_eq!(entry_name(exe).len(), 64);
    })
    .unwrap();
}

// [D] the program check is the file's sha256: the same bytes pass, one more byte does not
#[test]
fn the_program_check_says_whether_the_sha256_is_the_tables() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prog");
        eitri::replace_file(b, &path, b"abc").unwrap();
        // sha256("abc")
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let file = eitri::open_read(b, &path).unwrap();
        assert!(check_program(&file, abc).unwrap());
        eitri::replace_file(b, &path, b"abcd").unwrap();
        let file = eitri::open_read(b, &path).unwrap();
        assert!(!check_program(&file, abc).unwrap());
    })
    .unwrap();
}

// [D] pure (a file): a view that cannot be made leaves one record for its unit, and the first failure of the unit stays
#[test]
fn a_failed_view_leaves_one_record_for_its_unit() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let fail = |unit: &str, step: &str| ViewFailure {
            unit: unit.into(),
            step: step.into(),
            error: "EPERM".into(),
        };
        record_failure(&Real, dir.path(), &fail("a", "mount"));
        record_failure(&Real, dir.path(), &fail("a", "seal"));
        record_failure(&Real, dir.path(), &fail("b", "mount"));
        let mut names: Vec<String> = eitri::fs::read_dir(b, dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let mut want = vec![failure_name("a"), failure_name("b")];
        want.sort();
        assert_eq!(names, want, "one file for each unit");
        let text = eitri::read_string(b, &dir.path().join(failure_name("a")), 4096).unwrap();
        let got: ViewFailure = serde_json::from_str(&text).unwrap();
        assert_eq!(got, fail("a", "mount"), "the first failure stays");
    })
    .unwrap();
}

// [D] pure (a file): a program that was hashed once is trusted while its device, inode, size, mtime and ctime are the
// recorded ones; a difference in any one of them, in the sha256 or in the program is no trust (it is hashed again)
#[test]
fn a_hashed_program_is_trusted_until_its_stat_or_its_sha256_differs() {
    saman::entry(|_| {
        let dir = tempfile::tempdir().unwrap();
        let exe = Path::new("/outputs/target/debug/a-1");
        let sha = "ab".repeat(32);
        let stat = FileStat {
            dev: 1,
            ino: 2,
            size: 3,
            mtime_s: 4,
            mtime_ns: 5,
            ctime_s: 6,
            ctime_ns: 7,
        };
        assert!(
            !trusted(&Real, dir.path(), exe, &sha, &stat),
            "no record, no trust"
        );
        record_seen(&Real, dir.path(), exe, &sha, &stat);
        assert!(trusted(&Real, dir.path(), exe, &sha, &stat));
        let other = |f: fn(&mut FileStat)| {
            let mut s = stat;
            f(&mut s);
            s
        };
        let changed = [
            other(|s| s.dev += 1),
            other(|s| s.ino += 1),
            other(|s| s.size += 1),
            other(|s| s.mtime_s += 1),
            other(|s| s.mtime_ns += 1),
            other(|s| s.ctime_s += 1),
            other(|s| s.ctime_ns += 1),
        ];
        for s in changed {
            assert!(
                !trusted(&Real, dir.path(), exe, &sha, &s),
                "a difference of the stat is no trust: {s:?}"
            );
        }
        assert!(
            !trusted(&Real, dir.path(), exe, &"cd".repeat(32), &stat),
            "another sha256 in the table is no trust"
        );
        assert!(
            !trusted(
                &Real,
                dir.path(),
                Path::new("/outputs/target/debug/b-2"),
                &sha,
                &stat
            ),
            "the record is of one program"
        );
    })
    .unwrap();
}

// [D] pure (a file; the manager's call on A′, 2026-12-22): a program hashed again to the same sha256 with a new stat
// (a copy that kept its bytes: a new inode, a new ctime) replaces its record at once, so the next enter trusts the new
// stat and does not hash it on every enter after it
#[test]
fn a_rehash_to_the_same_sha256_replaces_the_record() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let exe = Path::new("/outputs/target/debug/a-1");
        let sha = "ab".repeat(32);
        let first = FileStat {
            dev: 1,
            ino: 2,
            size: 3,
            mtime_s: 4,
            mtime_ns: 5,
            ctime_s: 6,
            ctime_ns: 7,
        };
        let copied = FileStat {
            ino: 9,
            ctime_s: 8,
            ..first
        };
        record_seen(&Real, dir.path(), exe, &sha, &first);
        record_seen(&Real, dir.path(), exe, &sha, &copied);
        assert!(
            trusted(&Real, dir.path(), exe, &sha, &copied),
            "the new stat is trusted"
        );
        assert!(
            !trusted(&Real, dir.path(), exe, &sha, &first),
            "the old record is gone"
        );
        let n = eitri::fs::read_dir(b, dir.path()).unwrap().count();
        assert_eq!(n, 1, "one record, no temporary file left");
    })
    .unwrap();
}

// [D] a folder of records that is not there holds none and says nothing: a runner that mounts no folder hashes each time
#[test]
fn a_missing_folder_of_records_is_no_trust_and_no_error() {
    let stat = FileStat {
        dev: 1,
        ino: 2,
        size: 3,
        mtime_s: 4,
        mtime_ns: 5,
        ctime_s: 6,
        ctime_ns: 7,
    };
    let gone = Path::new("/nonexistent-drgnx-seen");
    let exe = Path::new("/outputs/target/debug/a-1");
    record_seen(&Real, gone, exe, &"ab".repeat(32), &stat);
    assert!(!trusted(&Real, gone, exe, &"ab".repeat(32), &stat));
}
