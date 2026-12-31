use super::*;
use runstav::methods::shelf::{ShelfAdd, ShelfInspect, ShelfUpdate};
use runstav::types::AbsPath;
use skald::signature::testkey;

const COMMIT: &str = "0123456789012345678901234567890123456789";
const FAR: &str = "https://example.org/far";

/// The extension ID with VERSION in the copy COPY, whose server runs COMMAND.
fn write(b: &saman::Blocking, copy: &Path, id: &str, version: &str, command: &str) -> String {
    let at = copy.join(id);
    eitri::fs::create_dir_all(b, &at).unwrap();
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
    skald::job::tree_hash(b, &at).unwrap()
}

/// The signed list NUMBER of COPY: `own` at VERSION with HASH, and MORE as lines of its row.
fn list(b: &saman::Blocking, copy: &Path, number: u64, version: &str, hash: &str, more: &str) {
    let text = format!(
        "schema = 1\nnumber = {number}\ndate = \"2026-12-31\"\n[[extension]]\nid = \"own\"\n\
         version = \"{version}\"\naddress = \"https://example.org/own\"\ncommit = \"{COMMIT}\"\n\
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

#[test]
fn an_update_that_reaches_more_waits_for_its_hash_and_a_withdrawn_version_does_not_come_back() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (shelf, folder, copy) = open(b, root.path());
        let one = write(b, &copy, "own", "1", "[\"serve\"]");
        list(b, &copy, 1, "1", &one, "");
        let (row, op) = shelf
            .start(b, &["own".to_owned()], Some(copy.as_path()))
            .unwrap()
            .remove(0);
        shelf.place(b, &row, op, Some(copy.clone())).unwrap();
        saman::lock(&shelf.held).working.clear();

        let two = write(b, &copy, "own", "2", "[\"serve\", \"--run\"]");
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
