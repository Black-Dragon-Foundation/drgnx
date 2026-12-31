//! The example of the guide for authors (etc/extensions-list/AUTHORS.md) is an extension that drgnx takes.

use skald::check::{Claims, Source};
use std::path::Path;

/// Catches: a guide whose example the check of a fetched extension refuses, or whose printed files are not the
/// files of the example. The parser is not fetched or built here: no download of the tests has it.
#[test]
fn the_example_of_the_guide_is_an_extension_that_is_taken() {
    saman::entry(|b| {
        let list = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../etc/extensions-list");
        let example = list.join("example");
        let report = skald::check_dir(b, &example, Source::Fetched, &Claims::default());
        let said: Vec<&str> = report.problems.iter().map(|p| p.message.as_str()).collect();
        assert!(said.is_empty(), "{said:?}");
        skald::card::shown(&report.manifest.expect("a manifest")).unwrap();
        let guide = eitri::fs::read_to_string(b, list.join("AUTHORS.md")).unwrap();
        // the three files of step 1, and the notice of the adapted query
        for file in [
            "extension.toml",
            "pack.toml",
            "queries/highlights.scm",
            "queries/LICENSE-queries",
        ] {
            let text = eitri::fs::read_to_string(b, example.join(file)).unwrap();
            assert!(
                guide.contains(&format!("\n{}\n```", text.trim_end())),
                "the guide does not print {file} as it is"
            );
        }
    })
    .unwrap();
}
