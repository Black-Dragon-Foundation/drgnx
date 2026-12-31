use super::*;
use skald::signature::testkey;

/// A signed list in AT with nine made-up languages, each with its own ending; no repository of them is there.
fn nine(b: &saman::Blocking, at: &Path) {
    let mut list = "schema = 1\nnumber = 1\ndate = \"2026-12-31\"\n".to_owned();
    for n in 1..=9 {
        list.push_str(&format!(
            "[[extension]]\nid = \"made-up-{n}\"\nversion = \"1\"\naddress = \"https://example.org/made-up-{n}\"\n\
             hash = \"0\"\nsize = {n}\nendings = [\"m{n}\"]\n"
        ));
    }
    eitri::fs::create_dir_all(b, at).unwrap();
    eitri::fs::write(b, at.join(store::LIST), &list).unwrap();
    eitri::fs::write(b, at.join(store::SIGNATURE), testkey::sign(list.as_bytes())).unwrap();
}

fn shelf(b: &saman::Blocking, root: &Path) -> Arc<Shelf> {
    nine(b, &root.join("release"));
    let shelf = Shelf::new(
        &[testkey::key()],
        Some(root.join("release")),
        Box::new(|_| {}),
    );
    let (data, config) = (root.join("data"), root.join("config"));
    let folders = [
        ("DRGNX_DATA_DIR", data.to_str().unwrap()),
        ("DRGNX_CONFIG_DIR", config.to_str().unwrap()),
    ];
    shelf.open(b, Env::new(&folders, 1));
    shelf
}

#[test]
fn one_question_for_nine_languages() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let shelf = shelf(b, root.path());
        let files: Vec<String> = (1..=9)
            .flat_map(|n| [format!("src/a.m{n}"), format!("b.m{n}")])
            .chain(["README".to_owned(), ".m1".to_owned()])
            .collect();
        let asked = shelf.missing(b, &files).unwrap().languages;
        assert_eq!(asked.len(), 9);
        assert!(asked.iter().all(|l| l.files == 2));
    })
    .unwrap();
}

#[test]
fn nothing_is_fetched_before_the_yes() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let shelf = shelf(b, root.path());
        let dirs = shelf.dirs().unwrap();
        shelf.missing(b, &["a.m1".to_owned()]).unwrap();
        let rows = shelf.shelf(b).unwrap().rows;
        assert!(rows.iter().all(|r| r.state == ShelfState::Absent));
        // the reads made no folder of a fetch, of a list or of an extension
        assert!(!eitri::fs::present(b, dirs.data.join("extensions")));
        assert!(!eitri::fs::present(b, dirs.config.join(store::FILE)));
    })
    .unwrap();
}

#[test]
fn one_install_that_fails_stops_no_other_and_says_why() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let shelf = shelf(b, root.path());
        let ids = ["made-up-1".to_owned(), "made-up-2".to_owned()];
        let mut started = shelf.start(b, &ids, None).unwrap();
        assert_eq!(started.len(), 2);
        // a second yes starts nothing that is at work
        assert!(shelf.start(b, &ids, None).unwrap().is_empty());
        let (row, op) = started.remove(0);
        let why = shelf
            .place(b, &row, op, Some(root.path().join("no-copy")))
            .unwrap_err();
        assert!(why.contains("made-up-1"), "{why}");
        let stopped = shelf.stop(b).unwrap();
        assert!(stopped.rows.iter().all(|r| r.state != ShelfState::Working));
    })
    .unwrap();
}
