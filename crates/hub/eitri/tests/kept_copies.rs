//! The copies that a safe write kept (`eitri::safe`): the user finds those that have a text, and deletes one.
//! test-pattern: pure (D) over real files in a temporary folder.

#[test]
fn a_kept_copy_is_found_by_its_text_and_only_a_copy_of_the_file_goes() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        eitri::fs::write(b, &file, "now").unwrap();
        assert!(eitri::safe::kept_with(&file, "word").unwrap().is_empty());
        let mut kept = Vec::new();
        for text in ["the word", "another one"] {
            let at = eitri::safe::kept_place(&file, text.as_bytes()).unwrap();
            eitri::fs::write(b, &at, text).unwrap();
            kept.push(at);
        }
        assert_eq!(
            eitri::safe::kept_with(&file, "word").unwrap(),
            [kept[0].clone()]
        );
        // neither the file nor a copy of another file goes
        let other = dir.path().join("b.txt");
        eitri::fs::write(b, &other, "now").unwrap();
        for (of, at) in [(&file, &file), (&other, &kept[0])] {
            assert!(eitri::safe::remove_kept(b, of, at).is_err());
        }
        eitri::safe::remove_kept(b, &file, &kept[0]).unwrap();
        assert!(eitri::safe::kept_with(&file, "word").unwrap().is_empty());
        assert!(eitri::fs::present(b, &kept[1]) && eitri::fs::present(b, &file));
    })
    .unwrap();
}
