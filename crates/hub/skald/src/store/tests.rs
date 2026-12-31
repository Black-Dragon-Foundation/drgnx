use super::*;
use crate::signature::testkey;

/// A folder of repositories with one extension `made-up` and its ready parser, and the list that names them.
fn repositories(b: &saman::Blocking, at: &Path, number: u64) -> Row {
    let repo = at.join("drgnx-ext-made-up");
    eitri::fs::create_dir_all(b, &repo).unwrap();
    eitri::fs::write(
        b,
        repo.join("extension.toml"),
        "schema = 1\nid = \"made-up\"\nname = \"Made up\"\nversion = \"1\"\nlicense = \"MIT\"\n\
         maintainers = [\"test\"]\n[parts]\nlanguage = \"pack.toml\"\n",
    )
    .unwrap();
    eitri::fs::write(
        b,
        repo.join("pack.toml"),
        "schema = 1\nsummary = \"a made-up language\"\n[[grammars]]\nname = \"made-up\"\n\
         repo = \"https://example.org/grammar\"\ncommit = \"0123456789012345678901234567890123456789\"\n",
    )
    .unwrap();
    let library = b"not really a library";
    let sha256 = job::sha256(library);
    eitri::fs::create_dir_all(b, at.join("ready")).unwrap();
    eitri::fs::write(b, at.join("ready").join(&sha256), library).unwrap();
    let hash = job::tree_hash(b, &repo).unwrap();
    let platform = platform().unwrap();
    let list = format!(
        "schema = 1\nnumber = {number}\ndate = \"2026-12-31\"\n[[extension]]\nid = \"made-up\"\nversion = \"1\"\n\
         address = \"https://example.org/drgnx-ext-made-up\"\nhash = \"{hash}\"\n[[extension.ready.{platform}]]\n\
         grammar = \"made-up\"\ncommit = \"x\"\nsha256 = \"{sha256}\"\n"
    );
    eitri::fs::write(b, at.join(LIST), &list).unwrap();
    eitri::fs::write(b, at.join(SIGNATURE), testkey::sign(list.as_bytes())).unwrap();
    list::read(list.as_bytes()).unwrap().rows.remove(0)
}

#[test]
fn a_signed_list_is_taken_from_a_folder_and_a_changed_one_is_not() {
    let tmp = tempfile::tempdir().unwrap();
    saman::entry(|b| {
        repositories(b, tmp.path(), 7);
        let keys = [testkey::key()];
        let taken = open_list(b, tmp.path(), &keys, Seen::default()).unwrap();
        assert_eq!((taken.list.number, taken.seen.number), (7, 7));
        // a release has no test key
        assert_eq!(
            open_list(b, tmp.path(), signature::RELEASE_KEYS, Seen::default()),
            Err(Untaken::Signature(signature::Refused::Key))
        );
        let mut text = eitri::fs::read_to_string(b, tmp.path().join(LIST)).unwrap();
        text.push_str("# one more line\n");
        eitri::fs::write(b, tmp.path().join(LIST), text).unwrap();
        assert_eq!(
            open_list(b, tmp.path(), &keys, Seen::default()),
            Err(Untaken::Signature(signature::Refused::Signature))
        );
    })
    .unwrap();
}

/// Catches: a signed list whose row, or ready library, names a repository that is not ours, which would count as one
/// of our extensions.
#[test]
fn a_signed_row_at_a_repository_that_is_not_ours_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let row = |rest: &str| {
        format!(
            "schema = 1\nnumber = 1\ndate = \"2026-12-31\"\n[[extension]]\nid = \"made-up\"\n{rest}"
        )
    };
    let ours = "address = \"https://example.org/drgnx-ext-made-up\"\n";
    let ready = "[[extension.ready.linux-x64]]\ngrammar = \"g\"\ncommit = \"x\"\nsha256 = \"y\"\n";
    saman::entry(|b| {
        let open = |list: &str| {
            eitri::fs::write(b, tmp.path().join(LIST), list).unwrap();
            let signature = testkey::sign(list.as_bytes());
            eitri::fs::write(b, tmp.path().join(SIGNATURE), signature).unwrap();
            open_list(b, tmp.path(), &[testkey::key()], Seen::default()).map(|_| ())
        };
        assert_eq!(open(&row(ours)), Ok(()));
        for rest in [
            "address = \"https://example.org/someone/theirs\"\n".to_owned(),
            format!("{ours}{ready}address = \"https://example.org/someone/theirs\"\n"),
        ] {
            let refused = open(&row(&rest)).unwrap_err().to_string();
            assert!(
                refused.contains("\"made-up\" names a repository that is not ours"),
                "{refused}"
            );
        }
    })
    .unwrap();
}

/// The list that comes with the download (etc/extensions-list), when the tree has it: signed by one of our two keys,
/// and each row of ours names the files that packs/ has.
#[test]
fn the_list_in_the_tree_is_ours_and_names_the_files_of_the_tree() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    saman::entry(|b| {
        let at = root.join("etc/extensions-list");
        if !eitri::fs::is_file(b, at.join(LIST)) {
            return;
        }
        let taken = open_list(b, &at, signature::RELEASE_KEYS, Seen::default()).unwrap();
        for row in taken.list.rows.iter().filter(|r| r.withdrawn.is_none()) {
            let folder = root.join("packs").join(&row.id);
            if eitri::fs::is_dir(b, &folder) {
                assert_eq!(row.hash, job::tree_hash(b, &folder).unwrap(), "{}", row.id);
            }
        }
    })
    .unwrap();
}

#[test]
fn an_install_puts_the_named_files_in_place_and_nothing_else() {
    let tmp = tempfile::tempdir().unwrap();
    let (from, data) = (tmp.path().join("from"), tmp.path().join("data"));
    saman::entry(|b| {
        let row = repositories(b, &from, 1);
        let source = Folder(from.clone());
        let staging = data.join("extensions/.staging/op-1");
        let placed = place(b, &data, &row, &source, &staging).unwrap();
        assert!(placed.unbuilt.is_empty());
        let at = folder(&data, "made-up", &row.hash);
        assert!(eitri::fs::is_file(b, at.join("pack.toml")));
        let parser = &placed.entry.parsers[0];
        let lib = registry::lib_path(&data.join("grammars"), &parser.name, &parser.commit);
        assert!(eitri::fs::is_file(b, &lib));
        assert!(!eitri::fs::present(b, &staging));

        // a file of the repository changed after the list was signed: nothing new is in place
        eitri::fs::write(b, from.join("drgnx-ext-made-up/more"), "x").unwrap();
        let other = tmp.path().join("other");
        assert!(place(b, &other, &row, &source, &other.join("staging")).is_err());
        assert!(!eitri::fs::present(b, folder(&other, "made-up", &row.hash)));
    })
    .unwrap();
}

#[test]
fn the_record_keeps_what_is_installed_and_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let (from, data, config) = (
        tmp.path().join("from"),
        tmp.path().join("data"),
        tmp.path().join("config"),
    );
    saman::entry(|b| {
        let row = repositories(b, &from, 1);
        let mut store = read(b, &config).unwrap();
        let placed = place(b, &data, &row, &Folder(from.clone()), &data.join("staging")).unwrap();
        store.seen = Seen {
            number: 1,
            first_ended: false,
        };
        store.put(placed.entry);
        write(b, &config, &store).unwrap();
        assert_eq!(read(b, &config).unwrap(), store);
        let seen: Vec<String> = installed(b, &data, &store)
            .into_iter()
            .map(|i| i.manifest.pack)
            .collect();
        assert_eq!(seen, ["made-up"]);
        store.remove("made-up");
        clear(b, &data, &store);
        write(b, &config, &store).unwrap();
        assert_eq!(read(b, &config).unwrap().removed, ["made-up"]);
        assert!(!eitri::fs::present(b, data.join("extensions/made-up")));
    })
    .unwrap();
}
