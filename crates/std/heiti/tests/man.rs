//! The man pages: golden text per page, and `groff` renders each one with no warning.
//!
//! test-pattern: pure (D) for the golden text; process (P) for groff, which runs to its exit in a temp folder.

mod common;

#[test]
fn man_pages_match_golden() {
    saman::entry(|b| {
        let pages = heiti::pages(&common::table());
        let names: Vec<&str> = pages.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["prog.1", "prog-config.1", "prog-jobs.1"],
            "one page for the program and one for each group (a word with subcommands)"
        );
        for (name, text) in &pages {
            common::golden(b, &format!("man/{name}"), text);
        }
    })
    .unwrap();
}

#[test]
fn man_renders_without_warnings() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("man1");
        let written = heiti::man(b, &common::table(), &out).unwrap();
        assert_eq!(written.len(), 3, "{written:?}");
        for page in &written {
            assert!(eitri::fs::is_file(b, page), "{page:?}");
            let (stdout, stderr) = common::run(
                b,
                "groff",
                &["-man", "-Tutf8", "-ww", "-z", &page.display().to_string()],
                dir.path(),
            );
            assert_eq!(stderr, "", "groff warns about {page:?}");
            assert_eq!(stdout, "", "-z prints no page");
        }
    })
    .unwrap();
}

#[test]
fn man_text_hides_a_secret_and_hidden_commands() {
    let pages = heiti::pages(&common::table());
    let all: String = pages.iter().map(|(_, t)| t.as_str()).collect();
    assert!(
        all.contains("\\-\\-token"),
        "the secret option is listed: {all}"
    );
    assert!(all.contains("VALUE"), "as VALUE only");
    assert!(!all.contains("inner"), "a hidden command is not in a page");
}
