use super::*;
use runstav::methods::shelf::ShelfRow;
use skald::signature::testkey;

/// A language that only a newer list has, the one that Refresh keeps: installed, kept after a restart and after
/// another install or remove, and read as one of ours.
#[test]
fn a_language_of_a_newer_list_is_ours_after_a_restart() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let at = root.path();
        newer(b, at);
        install(b, &reopened(b, at), at);
        let shelf = reopened(b, at);
        shelf.remove(b, "made-up").unwrap();
        install(b, &shelf, at);
        let read = skald::builtin::read_set_signed(
            b,
            &at.join("data"),
            &at.join("config"),
            Some(&at.join("release")),
            &[testkey::key()],
        );
        assert!(read.get("made-up").is_some());
        assert!(read.runs_here("made-up"));
    })
    .unwrap();
}

/// Under AT a release whose list has not `made-up`, and the newer list that Refresh keeps, which has it, with its text.
fn newer(b: &saman::Blocking, at: &Path) {
    nine(b, &at.join("release"));
    // the folder is named as the address of its row ends
    let text = at.join("folder").join("drgnx-ext-made-up");
    eitri::fs::create_dir_all(b, &text).unwrap();
    let write = |name: &str, what: &str| eitri::fs::write(b, text.join(name), what).unwrap();
    write(
        "extension.toml",
        "schema = 1\nid = \"made-up\"\nname = \"Made up\"\nversion = \"1\"\nlicense = \"MIT\"\n\
             [parts]\nlanguage = \"pack.toml\"\n",
    );
    write(
        "pack.toml",
        "schema = 1\nsummary = \"made up\"\n[files]\nextensions = [\"mu\"]\n",
    );
    let hash = skald::job::tree_hash(b, &text).unwrap();
    let list = format!(
        "schema = 1\nnumber = 2\ndate = \"2026-12-31\"\n[[extension]]\nid = \"made-up\"\nversion = \"1\"\n\
             address = \"https://example.org/drgnx-ext-made-up\"\ncommit = \"{PARSER}\"\nhash = \"{hash}\"\nsize = 1\n\
             endings = [\"mu\"]\n"
    );
    // what Refresh keeps in the data folder
    let taken = at.join("data").join("extensions").join(store::TAKEN);
    eitri::fs::create_dir_all(b, &taken).unwrap();
    eitri::fs::write(b, taken.join(store::LIST), &list).unwrap();
    let signature = testkey::sign(list.as_bytes());
    eitri::fs::write(b, taken.join(store::SIGNATURE), signature).unwrap();
}

/// A removal of an extension whose agent program has a folder with something in it asks for the yes: without it the
/// hub refuses and changes nothing.
#[test]
fn a_removal_of_an_agent_with_a_folder_needs_the_yes() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let at = root.path();
        newer(b, at);
        install(b, &reopened(b, at), at);
        let shelf = reopened(b, at);
        shelf.may_remove(b, "made-up", false).unwrap();
        let home = at.join("data").join(las::AGENT_HOMES).join("made-up");
        eitri::fs::create_dir_all(b, &home).unwrap();
        shelf.may_remove(b, "made-up", false).unwrap();
        eitri::fs::write(b, home.join("login"), "x").unwrap();
        let refused = shelf.may_remove(b, "made-up", false).unwrap_err();
        assert!(refused.message.contains("its sign-in"), "{refused:?}");
        assert!(eitri::fs::present(b, home.join("login")));
        shelf.may_remove(b, "made-up", true).unwrap();
        shelf.remove(b, "made-up").unwrap();
        assert!(!eitri::fs::present(b, &home));
    })
    .unwrap();
}

/// A signed list in AT with nine made-up languages, each with its own ending; no repository of them is there.
fn nine(b: &saman::Blocking, at: &Path) {
    let mut list = "schema = 1\nnumber = 1\ndate = \"2026-12-31\"\n".to_owned();
    for n in 1..=9 {
        list.push_str(&format!(
            "[[extension]]\nid = \"made-up-{n}\"\nversion = \"1\"\naddress = \"https://example.org/drgnx-ext-made-up-{n}\"\n\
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
            "schema = 1\nsummary = \"made up\"\n[files]\nextensions = [\"mu\"]\n[[grammars]]\nname = \"made-up\"\n\
             repo = \"https://example.org/grammar\"\ncommit = \"{PARSER}\"\n"
        ),
    );
    let hash = hash.map_or_else(|| skald::job::tree_hash(b, &text).unwrap(), str::to_owned);
    let list = format!(
        "schema = 1\nnumber = 1\ndate = \"2026-12-31\"\n[[extension]]\nid = \"made-up\"\nversion = \"1\"\n\
         address = \"https://example.org/drgnx-ext-made-up\"\nhash = \"{hash}\"\nendings = [\"mu\"]\nkinds = [\"later\", \"definitions\"]\n\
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

/// The rust grammar that the test run built: its commit and the bytes of its library.
fn built_rust(b: &saman::Blocking) -> (String, Vec<u8>) {
    let var = |name: &str| PathBuf::from(stig::var_os(name).expect("the grammars of the tests"));
    let lock = eitri::fs::read(b, var("DRGNX_PACK_LOCK")).unwrap();
    let lock = skald::lock::read(&lock).unwrap();
    let rust = lock.grammars.iter().find(|g| g.name == "rust").unwrap();
    let lib = skald::registry::lib_path(&var("DRGNX_PACK_GRAMMARS"), "rust", &rust.commit);
    (rust.commit.clone(), eitri::fs::read(b, lib).unwrap())
}

/// A release with the text of `made-up`, whose parser is the built rust grammar, and the signed list with that parser
/// ready; `ROOT/folder` answers for the repository. Nothing is on this computer.
fn offered(b: &saman::Blocking, root: &Path) -> Arc<Shelf> {
    let commit = built_rust(b).0;
    offered_at(b, root, &commit)
}

/// [`offered`] with the text and the parser at COMMIT.
fn offered_at(b: &saman::Blocking, root: &Path, commit: &str) -> Arc<Shelf> {
    let library = built_rust(b).1;
    let sha256 = skald::job::sha256(&library);
    let ready = root.join("folder").join("ready");
    eitri::fs::create_dir_all(b, &ready).unwrap();
    eitri::fs::write(b, ready.join(&sha256), &library).unwrap();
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
            "schema = 1\nsummary = \"made up\"\n[[grammars]]\nname = \"rust\"\n\
             repo = \"https://example.org/grammar\"\ncommit = \"{commit}\"\n"
        ),
    );
    let hash = skald::job::tree_hash(b, &text).unwrap();
    let platform = store::platform().unwrap();
    let list = format!(
        "schema = 1\nnumber = 1\ndate = \"2026-12-31\"\n[[extension]]\nid = \"made-up\"\nversion = \"1\"\n\
         address = \"https://example.org/drgnx-ext-made-up\"\nhash = \"{hash}\"\nendings = [\"mu\"]\n\
         [[extension.ready.{platform}]]\ngrammar = \"rust\"\ncommit = \"x\"\nsha256 = \"{sha256}\"\n"
    );
    eitri::fs::write(b, release.join(store::LIST), &list).unwrap();
    let signature = testkey::sign(list.as_bytes());
    eitri::fs::write(b, release.join(store::SIGNATURE), signature).unwrap();
    reopened(b, root)
}

/// The shelf of a hub that starts over ROOT.
fn reopened(b: &saman::Blocking, root: &Path) -> Arc<Shelf> {
    let release = Some(root.join("release"));
    let shelf = Shelf::new(&[testkey::key()], release, Box::new(|_| {}));
    let (data, config) = (root.join("data"), root.join("config"));
    let folders = [
        ("DRGNX_DATA_DIR", data.to_str().unwrap()),
        ("DRGNX_CONFIG_DIR", config.to_str().unwrap()),
    ];
    shelf.open(b, Env::new(&folders, 1));
    shelf
}

/// What the editor and the hub load for the rust grammar over ROOT: the hash of its library.
fn loaded(b: &saman::Blocking, root: &Path) -> Option<String> {
    let lock = root.join("config").join(skald::lock::FILE);
    let grammars = root.join("data").join("grammars");
    let keys = [testkey::key()];
    let set = skald::registry::Grammars::load_signed(b, &lock, &grammars, &keys).unwrap();
    set.get("rust").ok().map(|g| g.sha256().to_owned())
}

/// The yes to `made-up`, from the folder that answers for its repository.
fn install(b: &saman::Blocking, shelf: &Shelf, root: &Path) {
    let mut started = shelf.start(b, &["made-up".to_owned()], None).unwrap();
    let (row, op) = started.remove(0);
    shelf.place(b, &row, op, Some(root.join("folder"))).unwrap();
}

fn offers(b: &saman::Blocking, shelf: &Shelf) -> usize {
    let files = ["a.mu".to_owned()];
    shelf.missing(b, &files).unwrap().languages.len()
}

/// Catches: a parser that an install put in place and that nothing loads, at once or after a restart.
#[test]
fn an_installed_language_gets_its_parser_with_no_restart_and_keeps_it() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let shelf = offered(b, root.path());
        assert_eq!(loaded(b, root.path()), None);
        install(b, &shelf, root.path());
        let sha256 = skald::job::sha256(&built_rust(b).1);
        assert_eq!(loaded(b, root.path()), Some(sha256.clone()));
        let shelf = reopened(b, root.path());
        assert_eq!(loaded(b, root.path()), Some(sha256));
        assert!(!only(shelf.shelf(b).unwrap()).parser_missing);
    })
    .unwrap();
}

/// Catches: a language with no parser on this computer that shows as complete, or is never offered.
#[test]
fn on_an_empty_computer_a_language_without_its_parser_is_said_and_offered() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let shelf = offered(b, root.path());
        let row = only(shelf.shelf(b).unwrap());
        assert_eq!(
            (row.state, row.parser_missing),
            (ShelfState::Installed, true)
        );
        assert_eq!(offers(b, &shelf), 1);
        install(b, &shelf, root.path());
        assert!(!only(shelf.shelf(b).unwrap()).parser_missing);
        assert_eq!(offers(b, &shelf), 0);
    })
    .unwrap();
}

/// Catches: a language whose parser pin moved since the older install: its old parser loaded, or nothing said.
#[test]
fn a_moved_pin_of_an_older_install_is_said_and_can_be_installed() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (data, config) = (root.path().join("data"), root.path().join("config"));
        // the lock and the library that an older drgnx left, at another pin
        let old = "1".repeat(40);
        let lib = skald::registry::lib_path(&data.join("grammars"), "rust", &old);
        eitri::fs::create_dir_all(b, lib.parent().unwrap()).unwrap();
        eitri::fs::write(b, &lib, built_rust(b).1).unwrap();
        eitri::fs::create_dir_all(b, &config).unwrap();
        let lock = format!(
            "schema = 1\n[[grammars]]\nname = \"rust\"\ncommit = \"{old}\"\nlib_sha256 = \"{}\"\n",
            skald::job::sha256(&built_rust(b).1)
        );
        eitri::fs::write(b, config.join(skald::lock::FILE), lock).unwrap();
        let shelf = offered(b, root.path());
        assert_eq!(loaded(b, root.path()), None);
        assert!(only(shelf.shelf(b).unwrap()).parser_missing);
        assert_eq!(offers(b, &shelf), 1);
        install(b, &shelf, root.path());
        assert!(loaded(b, root.path()).is_some());
    })
    .unwrap();
}

/// Catches: a parser at a pin that a later signed list brought and that nothing loads, or a library that the list does
/// not name that is loaded.
#[test]
fn a_new_pin_of_a_signed_list_loads_and_other_bytes_do_not() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let pin = "2".repeat(40);
        let shelf = offered_at(b, root.path(), &pin);
        let library = built_rust(b).1;
        let ready = root.path().join("folder").join("ready");
        let served = ready.join(skald::job::sha256(&library));
        eitri::fs::write(b, &served, b"other bytes").unwrap();
        let mut started = shelf.start(b, &["made-up".to_owned()], None).unwrap();
        let (row, op) = started.remove(0);
        let folder = Some(root.path().join("folder"));
        assert!(shelf.place(b, &row, op, folder).is_err());
        assert_eq!(loaded(b, root.path()), None);
        eitri::fs::write(b, &served, &library).unwrap();
        shelf.stop(b).unwrap();
        install(b, &shelf, root.path());
        assert_eq!(loaded(b, root.path()), Some(skald::job::sha256(&library)));
        let grammars = root.path().join("data").join("grammars");
        let lib = skald::registry::lib_path(&grammars, "rust", &pin);
        eitri::fs::write(b, lib, b"other bytes").unwrap();
        assert_eq!(loaded(b, root.path()), None);
    })
    .unwrap();
}

fn announced(id: &str) -> String {
    format!(
        "[[other]]\nid = \"{id}\"\nname = \"{id}\"\nsummary = \"Words.\"\n\
         address = \"https://example.org/{id}\"\n"
    )
}

/// Catches: an announced extension that counts as one of our list (a row, an update, an install by its id, a
/// missing language), or that shows two times after it was added.
#[test]
fn an_announced_extension_is_not_in_our_list_and_shows_one_time() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let shelf = shelf(b, root.path());
        let release = root.path().join("release");
        let mut list = eitri::fs::read_to_string(b, release.join(store::LIST)).unwrap();
        list.push_str(&announced("their"));
        list.push_str(&announced("seen"));
        eitri::fs::write(b, release.join(store::LIST), &list).unwrap();
        let signature = testkey::sign(list.as_bytes());
        eitri::fs::write(b, release.join(store::SIGNATURE), signature).unwrap();
        // the second one was added by its address, under the id of its own file
        let mut record = shelf.record(b).unwrap();
        record.put(store::Entry {
            id: "elsewhere".to_owned(),
            version: "1".to_owned(),
            hash: "0".to_owned(),
            address: "https://example.org/seen.git".to_owned(),
            commit: PARSER.to_owned(),
            parsers: Vec::new(),
            endings: Vec::new(),
            previous: None,
        });
        store::write(b, &shelf.dirs().unwrap().config, &record).unwrap();

        let said = shelf.shelf(b).unwrap();
        let ids: Vec<&str> = said.other.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, ["their"]);
        assert_eq!(said.rows.len(), 10);
        let added = said.rows.iter().find(|r| r.id == "elsewhere").unwrap();
        assert_eq!((added.ours, added.update.as_deref()), (false, None));
        assert!(said.rows.iter().all(|r| r.id != "their" && r.id != "seen"));
        assert!(shelf.start(b, &["their".to_owned()], None).is_err());
        let files = ["a.m1".to_owned()];
        assert_eq!(shelf.missing(b, &files).unwrap().languages.len(), 1);
    })
    .unwrap();
}

/// Catches: the list that Refresh took deleted at the next start with no record of it, more than the list's two
/// files kept, or a list that is gone with no word of it.
#[test]
fn the_newer_list_stays_and_one_that_is_gone_is_said() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let shelf = shelf(b, root.path());
        let later = root.path().join("later");
        nine(b, &later);
        let list = eitri::fs::read_to_string(b, later.join(store::LIST)).unwrap();
        let list = list.replace("number = 1\n", "number = 2\n");
        eitri::fs::write(b, later.join(store::LIST), &list).unwrap();
        let signature = testkey::sign(list.as_bytes());
        eitri::fs::write(b, later.join(store::SIGNATURE), signature).unwrap();
        eitri::fs::write(b, later.join("README.md"), "words").unwrap();
        shelf.take(b, &later).unwrap();
        let kept = shelf.dirs().unwrap().taken();
        assert!(!eitri::fs::present(b, kept.join("README.md")));
        // a start clears the folders that the record does not name, as an install and a remove do
        let shelf = reopened(b, root.path());
        assert_eq!(shelf.shelf(b).unwrap().list.map(|l| l.number), Some(2));

        eitri::fs::remove_dir_all(b, &kept).unwrap();
        let said = shelf.shelf(b).unwrap();
        assert_eq!((said.list, said.gone), (None, true));
        shelf.take(b, &later).unwrap();
        let said = shelf.shelf(b).unwrap();
        assert_eq!((said.list.map(|l| l.number), said.gone), (Some(2), false));
    })
    .unwrap();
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
        assert_eq!(row.endings, ["mu"]);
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

/// Stop and a remove end the download of what they take from the list of work, and of nothing else.
#[test]
fn stop_and_remove_end_the_download_that_runs() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let shelf = shelf(b, root.path());
        let ids = ["made-up-1".to_owned(), "made-up-2".to_owned()];
        shelf.start(b, &ids, None).unwrap();
        let held = saman::lock(&shelf.held);
        let of: Vec<_> = ids.iter().map(|id| held.working[id].stop.clone()).collect();
        drop(held);
        assert!(!of.iter().any(draugr::run::Stop::is_stopped));
        // not installed, so the remove is refused, and still nothing goes on for it
        assert!(shelf.remove(b, "made-up-1").is_err());
        assert!(of[0].is_stopped() && !of[1].is_stopped());
        shelf.stop(b).unwrap();
        assert!(of[1].is_stopped());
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
