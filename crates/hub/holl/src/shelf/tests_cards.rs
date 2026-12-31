use super::*;
use runstav::methods::shelf::{ShelfAdd, ShelfInspect, ShelfState, ShelfUpdate};
use runstav::types::AbsPath;
use skald::signature::testkey;
use std::sync::Mutex;

const COMMIT: &str = "0123456789012345678901234567890123456789";
const FAR: &str = "https://example.org/far";

/// The extension ID with VERSION in the copy COPY, whose server runs COMMAND.
fn write(b: &saman::Blocking, copy: &Path, id: &str, version: &str, command: &str) -> String {
    write_in(b, &copy.join(id), id, version, command)
}

/// [`write`] in the folder AT: a repository of the list is named as the address of its row ends.
fn write_in(b: &saman::Blocking, at: &Path, id: &str, version: &str, command: &str) -> String {
    eitri::fs::create_dir_all(b, at).unwrap();
    let extension = format!(
        "schema = 1\nid = \"{id}\"\nname = \"{id}\"\nversion = \"{version}\"\nlicense = \"MIT\"\n[parts]\n\
         language = \"pack.toml\"\n"
    );
    eitri::fs::write(b, at.join("extension.toml"), extension).unwrap();
    let pack = format!(
        "schema = 1\nsummary = \"s\"\n[files]\nextensions = [\"m1\", \"{id}x\"]\n[[servers]]\n\
         id = \"serve\"\nlanguages = [\"{id}\"]\ncommand = {command}\nfind = {{ path = \"serve\" }}\n"
    );
    eitri::fs::write(b, at.join("pack.toml"), pack).unwrap();
    skald::job::tree_hash(b, at).unwrap()
}

/// The signed list NUMBER of COPY: `own` at VERSION with HASH, and MORE as lines of its row.
fn list(b: &saman::Blocking, copy: &Path, number: u64, version: &str, hash: &str, more: &str) {
    let text = format!(
        "schema = 1\nnumber = {number}\ndate = \"2026-12-31\"\n[[extension]]\nid = \"own\"\n\
         version = \"{version}\"\naddress = \"https://example.org/drgnx-ext-own\"\ncommit = \"{COMMIT}\"\n\
         hash = \"{hash}\"\nsize = 1\nendings = [\"m1\"]\n{more}"
    );
    eitri::fs::create_dir_all(b, copy).unwrap();
    eitri::fs::write(b, copy.join(store::LIST), &text).unwrap();
    eitri::fs::write(
        b,
        copy.join(store::SIGNATURE),
        testkey::sign(text.as_bytes()),
    )
    .unwrap();
}

fn open(b: &saman::Blocking, root: &Path) -> (Arc<Shelf>, AbsPath, PathBuf) {
    let shelf = Shelf::new(&[testkey::key()], None, Box::new(|_| {}));
    let (data, config) = (root.join("data"), root.join("config"));
    let folders = [
        ("DRGNX_DATA_DIR", data.to_str().unwrap()),
        ("DRGNX_CONFIG_DIR", config.to_str().unwrap()),
    ];
    shelf.open(b, Env::new(&folders, 1));
    let copy = root.join("copy");
    let at = AbsPath::new(copy.to_str().unwrap()).unwrap();
    (shelf, at, copy)
}

fn inspect(folder: &AbsPath, id: Option<&str>, address: Option<&str>) -> ShelfInspect {
    ShelfInspect {
        id: id.map(str::to_owned),
        address: address.map(str::to_owned),
        commit: address.map(|_| COMMIT.to_owned()),
        folder: Some(folder.clone()),
    }
}

/// A language that came with the download and that the user changed stays, and its row says that a newer one exists.
#[test]
fn a_changed_language_of_the_download_says_that_a_newer_one_exists() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let release = root.path().join("release");
        let texts = release.join(skald::adopt::TEXTS);
        for id in ["own", "two"] {
            write(b, &texts, id, "1", "[\"serve\"]");
        }
        let (data, config) = (root.path().join("data"), root.path().join("config"));
        let folders = [
            ("DRGNX_DATA_DIR", data.to_str().unwrap()),
            ("DRGNX_CONFIG_DIR", config.to_str().unwrap()),
        ];
        let start = || {
            let shelf = Shelf::new(&[testkey::key()], Some(release.clone()), Box::new(|_| {}));
            shelf.open(b, Env::new(&folders, 1));
            shelf
        };
        let newer = |shelf: &Shelf| -> Vec<(String, bool)> {
            let rows = shelf.shelf(b).unwrap().rows;
            rows.into_iter().map(|r| (r.id, r.newer)).collect()
        };
        let said = |two: bool| vec![("own".to_owned(), false), ("two".to_owned(), two)];
        let first = start();
        assert_eq!(newer(&first), said(false));
        let held = first.record(b).unwrap().get("two").unwrap().hash.clone();
        let own = store::folder(&data, "two", &held).join("pack.toml");
        eitri::fs::write(b, &own, "# the user's").unwrap();
        for id in ["own", "two"] {
            write(b, &texts, id, "2", "[\"serve\"]");
        }
        // the broken text of one stops no other, in whatever order the folders are listed
        skald::adopt::compare(b, &data, &config, &release).unwrap();
        assert_eq!(newer(&start()), said(true));
    })
    .unwrap();
}

/// `far` VERSION in COPY with a grammar of its own, `far`.
fn write_parser(b: &saman::Blocking, copy: &Path, version: &str) -> String {
    write(b, copy, "far", version, "[\"serve\"]");
    let at = copy.join("far");
    let pack = format!(
        "schema = 1\nsummary = \"s\"\n[files]\nextensions = [\"m1\", \"farx\"]\n[[grammars]]\nname = \"far\"\n\
         repo = \"https://example.org/their-far\"\ncommit = \"{COMMIT}\"\ntree_sha256 = \"{}\"\n\
         [hrafn]\nlang = \"far\"\nchunks = \"queries/chunks.scm\"\n",
        "0".repeat(64)
    );
    eitri::fs::write(b, at.join("pack.toml"), pack).unwrap();
    eitri::fs::create_dir_all(b, at.join("queries")).unwrap();
    for file in ["chunks.scm", "highlights.scm"] {
        eitri::fs::write(b, at.join("queries").join(file), "(identifier) @container").unwrap();
    }
    skald::job::tree_hash(b, &at).unwrap()
}

/// A stand-in for the jobs in the sandbox: a file for each unit, or the error that SAYS gives.
fn compiles(shelf: &Shelf, says: Arc<Mutex<Option<skald::job::JobError>>>) {
    let made: super::foreign::Compile = Arc::new(move |b, _, staging, _, units, _| {
        if let Some(e) = saman::lock(&says).take() {
            return Err(e);
        }
        eitri::fs::create_dir_all(b, staging).unwrap();
        Ok(units
            .iter()
            .map(|u| {
                let lib = staging.join(&u.name);
                eitri::fs::write(b, &lib, b"a library").unwrap();
                skald::job::Staged {
                    name: u.name.clone(),
                    commit: u.commit.clone(),
                    tree_sha256: u.tree_sha256.clone(),
                    lib,
                    lib_sha256: skald::job::sha256(b"a library"),
                    abi: 15,
                }
            })
            .collect())
    });
    assert!(shelf.compile.set(made).is_ok());
}

/// The builds that wait, run here.
fn build(b: &saman::Blocking, shelf: &Shelf) {
    shelf.run_waiting(b);
}

/// An update that fails, or that the hub's stop ended, leaves the parser of the version before in the search worker;
/// so does a second update after a failed one.
#[test]
fn an_update_without_its_parser_keeps_the_one_before() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (shelf, folder, copy) = open(b, root.path());
        let one = write_parser(b, &copy, "1");
        let says: Arc<Mutex<Option<skald::job::JobError>>> = Arc::default();
        compiles(&shelf, Arc::clone(&says));
        shelf.add(b, add_far(&folder, &one)).unwrap();
        build(b, &shelf);
        let data = root.path().join("data");
        let env = Env::new(
            &[
                ("DRGNX_DATA_DIR", data.to_str().unwrap()),
                (
                    "DRGNX_CONFIG_DIR",
                    root.path().join("config").to_str().unwrap(),
                ),
            ],
            1,
        );
        let first = skald::foreign::folder(&data, "far", &one).join("far/parser.so");
        let serves = || {
            let fetched = crate::parse_worker::fetched(b, &env);
            fetched.into_iter().map(|f| f.spec.lib).collect::<Vec<_>>()
        };
        let update = |version: &str| {
            let hash = write_parser(b, &copy, version);
            let update = ShelfUpdate {
                id: "far".to_owned(),
                hash: Some(hash),
                folder: Some(folder.clone()),
            };
            shelf.may_update(b, &update).unwrap();
        };
        // two updates whose builds fail
        for version in ["2", "3"] {
            *saman::lock(&says) = Some(skald::job::JobError::Build("rust: cc failed".into()));
            update(version);
            build(b, &shelf);
            assert_eq!(serves(), std::slice::from_ref(&first), "{version}");
        }
        // the hub stops before the build of the next one ends: a new hub on the same folders
        update("4");
        let (again, ..) = open(b, root.path());
        assert_eq!(serves(), std::slice::from_ref(&first));
        let rows = again.shelf(b).unwrap().rows;
        let row = rows.iter().find(|r| r.id == "far").unwrap();
        assert_eq!(row.state, ShelfState::Unbuilt);
        assert_eq!(row.reason.as_deref(), Some("Its parser is not built yet."));
    })
    .unwrap();
}

fn add_far(folder: &AbsPath, hash: &str) -> ShelfAdd {
    ShelfAdd {
        address: FAR.to_owned(),
        commit: COMMIT.to_owned(),
        hash: hash.to_owned(),
        endings: Vec::new(),
        folder: Some(folder.clone()),
    }
}

/// A stranger's library never comes where the editor opens one, and he cannot give a grammar the name of ours.
#[test]
fn a_foreign_parser_has_its_own_folder() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (shelf, folder, copy) = open(b, root.path());
        let own = write(b, &copy, "own", "1", "[\"serve\"]");
        list(b, &copy, 1, "1", &own, "");
        let hash = write_parser(b, &copy, "1");
        let pack = copy.join("far").join("pack.toml");
        let text = eitri::fs::read_to_string(b, &pack).unwrap();
        let ours = text.replace("name = \"far\"", "name = \"rust\"");
        eitri::fs::write(b, &pack, ours).unwrap();
        let refused = shelf.inspect(b, inspect(&folder, None, Some(FAR)));
        assert!(refused.is_err() || refused.is_ok_and(|c| c.refused.is_some()));
        eitri::fs::write(b, &pack, text).unwrap();
        let says = Arc::default();
        compiles(&shelf, Arc::clone(&says));
        shelf.add(b, add_far(&folder, &hash)).unwrap();
        build(b, &shelf);
        let data = root.path().join("data");
        assert!(!eitri::fs::exists(b, data.join("grammars")).unwrap());
        assert!(
            shelf
                .record(b)
                .unwrap()
                .get("far")
                .unwrap()
                .parsers
                .is_empty()
        );
        let at = skald::foreign::folder(&data, "far", &hash).join("far");
        assert!(eitri::fs::is_file(b, at.join("parser.so")));
        assert!(eitri::fs::is_file(b, at.join("built.toml")));
        let row = shelf
            .shelf(b)
            .unwrap()
            .rows
            .into_iter()
            .find(|r| r.id == "far");
        let row = row.unwrap();
        assert_eq!(row.state, ShelfState::Installed);
        assert!(!row.parser_missing);
        assert_eq!(
            row.note.as_deref(),
            Some("Colours and definitions come from a closed process.")
        );
        // the search worker reads it from there, so that definitions work
        let env = Env::new(
            &[
                ("DRGNX_DATA_DIR", data.to_str().unwrap()),
                (
                    "DRGNX_CONFIG_DIR",
                    root.path().join("config").to_str().unwrap(),
                ),
            ],
            1,
        );
        // a colour process that does not start is said on the row, until one starts
        let note = |hash: &str, started: bool| {
            shelf.colour_started("far", hash, started);
            let rows = shelf.shelf(b).unwrap().rows;
            rows.into_iter()
                .find(|r| r.id == "far")
                .unwrap()
                .note
                .unwrap()
        };
        let no_start = "No colours: its closed process does not start.";
        assert_eq!(note(&hash, false), no_start);
        assert_ne!(note(&hash, true), no_start);
        assert_ne!(note("another version", false), no_start);
        let fetched = crate::parse_worker::fetched(b, &env);
        assert_eq!(fetched.len(), 1);
        assert_eq!(fetched[0].spec.lib, at.join("parser.so"));
        shelf.remove(b, "far").unwrap();
        assert!(!eitri::fs::exists(b, data.join("foreign-parsers").join("far")).unwrap());
    })
    .unwrap();
}

/// No compiler says its words and is no error; a build that fails can be tried again; a stop leaves no half parser;
/// and an update keeps the old parser until the new one is there.
#[test]
fn a_foreign_parser_that_is_not_built_says_why_and_leaves_no_half() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (shelf, folder, copy) = open(b, root.path());
        let hash = write_parser(b, &copy, "1");
        let says: Arc<Mutex<Option<skald::job::JobError>>> = Arc::default();
        compiles(&shelf, Arc::clone(&says));
        let data = root.path().join("data");
        let built = |hash: &str| !skald::foreign::built(b, &data, "far", hash).is_empty();
        let row = || {
            let rows = shelf.shelf(b).unwrap().rows;
            rows.into_iter().find(|r| r.id == "far").unwrap()
        };
        let compiler = skald::job::JobError::Build("rust: no C compiler in /usr/bin".into());
        *saman::lock(&says) = Some(compiler);
        shelf.add(b, add_far(&folder, &hash)).unwrap();
        build(b, &shelf);
        assert_eq!(row().state, ShelfState::Installed);
        assert_eq!(
            row().note.as_deref(),
            Some("Needs a C compiler on this computer.")
        );
        *saman::lock(&says) = Some(skald::job::JobError::Build("rust: cc failed".into()));
        shelf.start_foreign("far");
        build(b, &shelf);
        assert_eq!(row().state, ShelfState::Failed);
        assert_eq!(row().reason.as_deref(), Some("Its parser did not compile."));
        assert!(!built(&hash));
        shelf.start_foreign("far");
        shelf.stop(b).unwrap();
        build(b, &shelf);
        assert!(!built(&hash));
        // a stopped build failed at nothing
        assert_eq!(row().state, ShelfState::Unbuilt);
        shelf.start_foreign("far");
        build(b, &shelf);
        assert!(built(&hash));

        let two = write_parser(b, &copy, "2");
        let card = shelf
            .inspect(b, inspect(&folder, Some("far"), None))
            .unwrap();
        assert_eq!(card.hash, two);
        let update = ShelfUpdate {
            id: "far".to_owned(),
            hash: Some(two.clone()),
            folder: Some(folder.clone()),
        };
        assert!(shelf.may_update(b, &update).unwrap().is_empty());
        assert!(built(&hash) && !built(&two));
        build(b, &shelf);
        assert!(built(&two));
    })
    .unwrap();
}

#[test]
fn an_address_is_added_only_for_the_hash_of_its_card_and_takes_no_ending_of_ours() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (shelf, folder, copy) = open(b, root.path());
        let own = write(b, &copy, "own", "1", "[\"serve\"]");
        list(b, &copy, 1, "1", &own, "");
        write(b, &copy, "far", "1", "[\"serve\"]");
        let card = shelf.inspect(b, inspect(&folder, None, Some(FAR))).unwrap();
        assert_eq!(card.refused, None);
        assert!(!card.ours);
        assert_eq!(card.taken, ["m1"]);
        assert!(
            card.reach
                .iter()
                .any(|l| l.kind == "program" && l.value == "serve")
        );
        // the files of the card are what the yes is for
        let add = |hash: &str| ShelfAdd {
            address: FAR.to_owned(),
            commit: COMMIT.to_owned(),
            hash: hash.to_owned(),
            endings: Vec::new(),
            folder: Some(folder.clone()),
        };
        assert!(shelf.add(b, add("0")).is_err());
        shelf.add(b, add(&card.hash)).unwrap();
        let record = shelf.record(b).unwrap();
        assert!(record.get("far").unwrap().endings.is_empty());
        // an address with letters that look like others, and one that is not https, are not read
        for bad in ["https://ex\u{430}mple.org/far", "file:///tmp/far"] {
            assert!(shelf.inspect(b, inspect(&folder, None, Some(bad))).is_err());
        }
    })
    .unwrap();
}

struct Never;

impl hrafn::chunk::worker::Launch for Never {
    fn start(
        &self,
        _b: &saman::Blocking,
        _: &hrafn::chunk::worker::WorkerSpec,
    ) -> Result<hrafn::chunk::worker::Started, String> {
        Err("no worker in this test".to_owned())
    }
}

/// A language from an address is read with its name and its server, at once and after a restart; its parser is not
/// run, and its page says so.
#[test]
fn a_language_of_an_address_works_without_colours_and_says_why() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (shelf, folder, copy) = open(b, root.path());
        let own = write(b, &copy, "own", "1", "[\"serve\"]");
        list(b, &copy, 1, "1", &own, "");
        write(b, &copy, "far", "1", "[\"serve\"]");
        let pack = copy.join("far").join("pack.toml");
        let mut text = eitri::fs::read_to_string(b, &pack).unwrap();
        text.push_str(&format!(
            "[[grammars]]\nname = \"far\"\nrepo = \"https://example.org/g\"\ncommit = \"{COMMIT}\"\ntree_sha256 = \"{}\"\n",
            "0".repeat(64)
        ));
        text.push_str(
            "[[adapters]]\nid = \"dbg\"\nname = \"Far debugger\"\ntypes = [\"far\"]\n\
             find = { path = \"dbg\" }\nstart = { stdio = [\"dbg\"] }\n",
        );
        eitri::fs::write(b, &pack, text).unwrap();
        let card = shelf.inspect(b, inspect(&folder, None, Some(FAR))).unwrap();
        let yes = ShelfAdd {
            address: FAR.to_owned(),
            commit: COMMIT.to_owned(),
            hash: card.hash.clone(),
            endings: Vec::new(),
            folder: Some(folder.clone()),
        };
        shelf.add(b, yes).unwrap();
        // the hub reads the set after the yes, and a hub that starts reads the same
        let (data, config) = (root.path().join("data"), root.path().join("config"));
        // the programs give their release folder; this one has no download
        let release = root.path().join("release");
        for _ in 0..2 {
            let read = skald::builtin::read_set(b, &data, &config, Some(&release));
            let far = read.get("far").expect("the language is there");
            assert!(far.servers.iter().any(|s| s.id == "serve"));
            assert!(far.adapters.iter().any(|a| a.id == "dbg"));
            assert!(!read.runs_here("far"));
            let kinds = Arc::new(hrafn::chunk::Kinds::new(Arc::new(read)));
            let grammars = skald::registry::Grammars::default();
            let set = hrafn::chunk::ParserSet::build_of(kinds, grammars, Vec::new(), Arc::new(Never));
            // its origin is no fault: the page says the state of its parser, not a red line
            assert_eq!(set.query_fault(b, "far"), None);
        }
    })
    .unwrap();
}

#[test]
fn an_update_that_reaches_more_waits_for_its_hash_and_a_withdrawn_version_does_not_come_back() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (shelf, folder, copy) = open(b, root.path());
        let repository = copy.join("drgnx-ext-own");
        let one = write_in(b, &repository, "own", "1", "[\"serve\"]");
        list(b, &copy, 1, "1", &one, "");
        let (row, op) = shelf
            .start(b, &["own".to_owned()], Some(copy.as_path()))
            .unwrap()
            .remove(0);
        shelf.place(b, &row, op, Some(copy.clone())).unwrap();
        saman::lock(&shelf.held).working.clear();

        let two = write_in(b, &repository, "own", "2", "[\"serve\", \"--run\"]");
        list(b, &copy, 2, "2", &two, "");
        let update = |hash: Option<&str>| ShelfUpdate {
            id: "own".to_owned(),
            hash: hash.map(str::to_owned),
            folder: Some(folder.clone()),
        };
        let why = shelf.may_update(b, &update(None)).unwrap_err().message;
        assert!(why.contains("asks for more"), "{why}");
        assert!(shelf.may_update(b, &update(Some("0"))).is_err());
        let card = shelf
            .inspect(b, inspect(&folder, Some("own"), None))
            .unwrap();
        assert_eq!(card.added.len(), 1, "{:?}", card.added);
        let row = shelf.shelf(b).unwrap().rows.remove(0);
        assert_eq!(row.asks_more, Some(true));
        let (row, op) = shelf
            .may_update(b, &update(Some(&card.hash)))
            .unwrap()
            .remove(0);
        shelf.place(b, &row, op, Some(copy.clone())).unwrap();
        saman::lock(&shelf.held).working.clear();

        let page = shelf.page(b, "own").unwrap();
        let versions: Vec<_> = page.versions.iter().map(|v| v.version.as_str()).collect();
        assert_eq!(versions, ["2", "1"]);
        shelf.back(b, "own").unwrap();
        assert_eq!(shelf.record(b).unwrap().get("own").unwrap().version, "1");
        shelf.back(b, "own").unwrap();
        // the list withdraws version 1: it is not gone back to
        list(b, &copy, 3, "1", &one, "withdrawn = \"it breaks files\"\n");
        shelf.take(b, &copy).unwrap();
        list(b, &copy, 4, "2", &two, "");
        shelf.take(b, &copy).unwrap();
        let why = shelf.back(b, "own").unwrap_err().message;
        assert!(why.contains("it breaks files"), "{why}");
    })
    .unwrap();
}
