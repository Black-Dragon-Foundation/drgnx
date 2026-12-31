use super::*;
use runstav::methods::shelf::ShelfRow;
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

const PARSER: &str = "0123456789012345678901234567890123456789";
const LIBRARY: &[u8] = b"not really a library";

/// The download of a release with the text of `made-up`, and the signed list that names it with a ready parser for
/// PLATFORM; the older install's lock and library are on this computer. HASH: the list's, or the text's own.
fn download(b: &saman::Blocking, root: &Path, platform: &str, hash: Option<&str>) -> Arc<Shelf> {
    let release = root.join("release");
    let text = skald::builtin::download_texts(&release).join("made-up");
    eitri::fs::create_dir_all(b, &text).unwrap();
    let write = |name: &str, what: &str| eitri::fs::write(b, text.join(name), what).unwrap();
    write(
        "extension.toml",
        "schema = 1\nid = \"made-up\"\nname = \"Made up\"\nversion = \"1\"\nlicense = \"MIT\"\n\
         maintainers = [\"test\"]\n[parts]\nlanguage = \"pack.toml\"\n",
    );
    write(
        "pack.toml",
        &format!(
            "schema = 1\nsummary = \"made up\"\n[[grammars]]\nname = \"made-up\"\n\
             repo = \"https://example.org/grammar\"\ncommit = \"{PARSER}\"\n"
        ),
    );
    let hash = hash.map_or_else(|| skald::job::tree_hash(b, &text).unwrap(), str::to_owned);
    let list = format!(
        "schema = 1\nnumber = 1\ndate = \"2026-12-31\"\n[[extension]]\nid = \"made-up\"\nversion = \"1\"\n\
         address = \"https://example.org/made-up\"\nhash = \"{hash}\"\nendings = [\"mu\"]\nkinds = [\"later\", \"definitions\"]\n\
         [[extension.ready.{platform}]]\ngrammar = \"made-up\"\ncommit = \"x\"\nsha256 = \"0\"\n"
    );
    eitri::fs::write(b, release.join(store::LIST), &list).unwrap();
    let signature = testkey::sign(list.as_bytes());
    eitri::fs::write(b, release.join(store::SIGNATURE), signature).unwrap();
    let (data, config) = (root.join("data"), root.join("config"));
    let lib = skald::registry::lib_path(&data.join("grammars"), "made-up", PARSER);
    eitri::fs::create_dir_all(b, lib.parent().unwrap()).unwrap();
    eitri::fs::write(b, &lib, LIBRARY).unwrap();
    eitri::fs::create_dir_all(b, &config).unwrap();
    let old = format!(
        "schema = 1\n[[grammars]]\nname = \"made-up\"\ncommit = \"{PARSER}\"\nlib_sha256 = \"{}\"\n",
        skald::job::sha256(LIBRARY)
    );
    eitri::fs::write(b, config.join("drgnx.lock.toml"), old).unwrap();
    let shelf = Shelf::new(&[testkey::key()], Some(release), Box::new(|_| {}));
    let folders = [
        ("DRGNX_DATA_DIR", data.to_str().unwrap()),
        ("DRGNX_CONFIG_DIR", config.to_str().unwrap()),
    ];
    shelf.open(b, Env::new(&folders, 1));
    shelf
}

fn only(rows: Rows) -> ShelfRow {
    assert_eq!(rows.rows.len(), 1);
    rows.rows.into_iter().next().unwrap()
}

#[test]
fn a_removed_language_comes_back_with_no_network() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let shelf = download(b, root.path(), store::platform().unwrap(), None);
        let row = only(shelf.shelf(b).unwrap());
        assert_eq!(row.state, ShelfState::Installed);
        // an installed one says what its own files give
        assert_eq!(row.kinds, ["colours"]);
        let row = only(shelf.remove(b, "made-up").unwrap());
        // one that is not installed says what the list names, as far as it is known here
        assert_eq!(row.kinds, ["definitions"]);
        assert_eq!(
            (row.state, row.listed.as_deref(), row.needs_compiler),
            (ShelfState::Absent, Some("1"), false)
        );
        // the address of the list answers nobody: all comes from this computer
        let mut started = shelf.start(b, &["made-up".to_owned()], None).unwrap();
        let (row, op) = started.remove(0);
        shelf.place(b, &row, op, None).unwrap();
        // the parser that an older install built stays, though the list names other bytes: nothing builds it again
        let record = shelf.record(b).unwrap();
        let parsers = &record.get("made-up").unwrap().parsers;
        assert_eq!(parsers.len(), 1);
        assert_eq!(parsers[0].lib_sha256, skald::job::sha256(LIBRARY));
    })
    .unwrap();
}

#[test]
fn with_no_parser_for_this_computer_nothing_is_fetched() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let shelf = download(b, root.path(), "other-platform", None);
        // its parser is on this computer: it can come back
        assert!(!only(shelf.remove(b, "made-up").unwrap()).needs_compiler);
        let data = root.path().join("data");
        let lib = skald::registry::lib_path(&data.join("grammars"), "made-up", PARSER);
        eitri::fs::remove_file(b, lib).unwrap();
        assert!(only(shelf.shelf(b).unwrap()).needs_compiler);
        let files = ["a.mu".to_owned()];
        assert!(shelf.missing(b, &files).unwrap().languages.is_empty());
        let ids = ["made-up".to_owned()];
        assert!(shelf.start(b, &ids, None).unwrap().is_empty());
        let row = only(shelf.shelf(b).unwrap());
        assert_eq!(
            (row.state, row.reason.as_deref()),
            (ShelfState::Failed, Some(NOT_HERE))
        );
    })
    .unwrap();
}

#[test]
fn the_list_of_a_release_offers_no_update_to_its_own_text() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let shelf = download(b, root.path(), store::platform().unwrap(), Some("0"));
        let row = only(shelf.shelf(b).unwrap());
        assert_eq!((row.state, row.update), (ShelfState::Installed, None));
    })
    .unwrap();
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
