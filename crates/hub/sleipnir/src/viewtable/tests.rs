use super::*;
use crate::proto::ProgramDigest;
use forseti::unitkey::ProgramKind;

fn classes() -> MountClasses {
    MountClasses {
        tree: "/work".into(),
        out_root: "/work/target".into(),
        git: vec!["/work/.git".into()],
        hidden: vec!["/cache".into()],
        scratch: vec!["/tmp".into()],
        skip_args: vec!["--list".into()],
    }
}

fn view(unit: &str) -> UnitView {
    UnitView {
        unit: unit.into(),
        tree: vec![format!("crates/{unit}")],
        git: false,
        outputs: vec![format!("debug/deps/{unit}-1")],
        exes: vec![(format!("debug/deps/{unit}-1"), "aa".repeat(32))],
    }
}

fn program(unit: &str, kind: ProgramKind, path: &str, sha: &str) -> ProgramDigest {
    ProgramDigest {
        unit: unit.into(),
        kind,
        path: path.into(),
        sha256: sha.into(),
    }
}

fn read_entry(b: &saman::Blocking, dir: &Path, exe: &str) -> Option<ExeEntry> {
    let bytes = eitri::fs::read(b, dir.join(entry_name(Path::new(exe)))).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// [D] The files hold exactly the plan's views: a test executable of a unit has its file, with the program's sha256 and
/// the unit's view as the plan had it; a non-test program, a unit with no view and a view with no program make none.
#[test]
fn the_table_holds_exactly_the_plans_views() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (a, c) = (view("a"), view("c"));
        let programs = [
            program("a", ProgramKind::Test, "debug/deps/a-1", &"11".repeat(32)),
            program("a", ProgramKind::Bin, "debug/a", &"22".repeat(32)),
            program("b", ProgramKind::Test, "debug/deps/b-1", &"33".repeat(32)),
        ];
        write_table(b, d.path(), &classes(), &[a.clone(), c], &programs).unwrap();
        let entry =
            read_entry(b, d.path(), "/work/target/debug/deps/a-1").expect("a's test has a file");
        assert_eq!(entry.sha256, "11".repeat(32));
        assert_eq!(entry.view, a, "the view is the plan's, unchanged");
        assert!(
            read_entry(b, d.path(), "/work/target/debug/a").is_none(),
            "a bin has no file"
        );
        assert!(
            read_entry(b, d.path(), "/work/target/debug/deps/b-1").is_none(),
            "a unit the plan has no view for has no file"
        );
        let files: Vec<String> = eitri::fs::read_dir(b, d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files.len(), 2, "mounts.json and one entry: {files:?}");
        let mounts: MountClasses =
            serde_json::from_slice(&eitri::fs::read(b, d.path().join(MOUNTS_FILE)).unwrap())
                .unwrap();
        assert_eq!(mounts, classes());
    })
    .unwrap();
}

/// [D] A table that is written again over an older one holds the new plan only: no file of the old plan stays.
#[test]
fn a_second_table_drops_the_old_entries() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let first = [program(
            "a",
            ProgramKind::Test,
            "debug/deps/a-1",
            &"11".repeat(32),
        )];
        write_table(b, d.path(), &classes(), &[view("a")], &first).unwrap();
        let second = [program(
            "c",
            ProgramKind::Test,
            "debug/deps/c-1",
            &"44".repeat(32),
        )];
        write_table(b, d.path(), &classes(), &[view("c")], &second).unwrap();
        assert!(read_entry(b, d.path(), "/work/target/debug/deps/a-1").is_none());
        assert!(read_entry(b, d.path(), "/work/target/debug/deps/c-1").is_some());
    })
    .unwrap();
}
