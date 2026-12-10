//! `styles::tests`: the writing styles (`ai.writing-style`) and the setting that names one.
//! test-pattern: pure (D): the styles' files are in a temporary folder, and the setting's rows run on the test profile's
//! folders (one test in each process).

use super::*;
use serde_json::json;

fn folder(b: &saman::Blocking, files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        eitri::fs::write(b, dir.path().join(name), text).unwrap();
    }
    dir
}

fn file(name: &str, text: &str) -> String {
    format!("---\nname: {name}\ndescription: a test style\n---\n\n{text}\n")
}

// [D] pure: the style the hub ships has its name and description, tells the agent to write prose only (code,
// commands, identifiers and quoted text stay) in its first lines (W2), and fits what every provider takes
#[test]
fn the_shipped_ste100_style_is_prose_only_and_small() {
    saman::entry(|b| {
        let empty = folder(b, &[]);
        let s = styles::resolve_in(b, empty.path(), "ste100").unwrap();
        assert_eq!(s.name, "ste100");
        assert!(s.description.contains("ASD-STE100"), "{}", s.description);
        let head: String = s.text.lines().take(6).collect::<Vec<_>>().join("\n");
        assert!(head.contains("only prose"), "{head}");
        assert!(head.contains("Code, code comments, commands"), "{head}");
        assert!(s.text.len() < 4096, "{}", s.text.len());
        assert!(!s.text.contains("{{"));
    })
    .unwrap();
}

// [D] pure: an unknown style is refused, and the refusal names the styles that exist, the user's too
#[test]
fn an_unknown_style_is_refused_with_the_names_that_exist() {
    saman::entry(|b| {
        let dir = folder(b, &[("mine.md", &file("mine", "Write short."))]);
        let why = styles::resolve_in(b, dir.path(), "nope").unwrap_err();
        let why = why.message();
        assert!(why.contains("\"nope\""), "{why}");
        assert!(why.contains("mine, ste100"), "{why}");
        assert_eq!(styles::names_in(dir.path()), ["mine", "ste100"]);
    })
    .unwrap();
}

// [D] pure: the names of the styles are the shipped ones and the user's `.md` files with a valid name, sorted, each once
#[test]
fn the_names_are_the_shipped_and_the_users_each_once() {
    saman::entry(|b| {
        let dir = folder(
            b,
            &[
                ("zeta.md", &file("zeta", "z")),
                ("ste100.md", &file("ste100", "own")),
                ("Bad Name.md", "x"),
                ("notes.txt", "x"),
            ],
        );
        assert_eq!(styles::names_in(dir.path()), ["ste100", "zeta"]);
        assert_eq!(styles::names_in(&dir.path().join("none")), ["ste100"]);
    })
    .unwrap();
}

// [D] pure: a user's file with the name of a shipped style replaces it
#[test]
fn a_users_file_replaces_the_shipped_style_of_its_name() {
    saman::entry(|b| {
        let dir = folder(b, &[("ste100.md", &file("ste100", "My own words."))]);
        let s = styles::resolve_in(b, dir.path(), "ste100").unwrap();
        assert_eq!(s.text, "My own words.");
    })
    .unwrap();
}

// [D] pure: a style's text is at most 16 KiB (Antigravity cuts a rule file at 24,000 bytes), and 16 KiB itself is allowed
#[test]
fn a_style_over_16_kib_is_refused() {
    let at = "a".repeat(styles::MAX_BYTES);
    assert!(styles::parse("big", &file("big", &at)).is_ok());
    let over = "a".repeat(styles::MAX_BYTES + 1);
    let why = styles::parse("big", &file("big", &over)).unwrap_err();
    let why = why.message();
    assert!(why.contains("16 KiB"), "{why}");
}

// [D] pure: a text with `{{` is refused (DeepSeek Harness reads it as a variable and stops its boot on an unknown one)
#[test]
fn a_style_with_double_braces_is_refused() {
    let why = styles::parse("mine", &file("mine", "Say {{name}} first.")).unwrap_err();
    let why = why.message();
    assert!(why.contains("{{"), "{why}");
    assert!(styles::parse("mine", &file("mine", "A single { brace and } another.")).is_ok());
}

// [D] pure: a style file has a front matter that names the style, and a text
#[test]
fn a_style_file_needs_its_front_matter_and_text() {
    assert!(styles::parse("mine", "Just text.\n").is_err());
    assert!(styles::parse("mine", "---\nname: mine\nno end\n").is_err());
    let other = styles::parse("mine", &file("other", "x")).unwrap_err();
    assert!(other.message().contains("another style"), "{other:?}");
    let empty = styles::parse("mine", "---\nname: mine\n---\n\n  \n").unwrap_err();
    assert!(empty.message().contains("empty"), "{empty:?}");
    let ok = styles::parse("mine", "---\nname: mine\n---\nText.\n").unwrap();
    assert_eq!((ok.description.as_str(), ok.text.as_str()), ("", "Text."));
}

// [D] pure: a name is lower case letters, digits and -, 40 characters at most, and never starts with -
#[test]
fn a_style_name_is_a_plain_word() {
    for good in ["ste100", "plain-english", "a"] {
        assert!(styles::valid_name(good), "{good}");
    }
    let long = "a".repeat(41);
    for bad in ["", "Ste100", "-x", "a b", "a/b", "../x", long.as_str()] {
        assert!(!styles::valid_name(bad), "{bad}");
    }
}

// [D] pure: `ai.writing-style` is none by default, takes the name of a style that exists, and refuses another name with
// the names that exist; the value reads back as it was set
#[test]
fn the_setting_takes_a_name_that_exists() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        stig::init_for_test(root.path());
        let mut v = defaults(b).values.clone();
        assert_eq!(v.ai_writing_style, "");
        assert_eq!(overrides::to_json("ai.writing-style", &v), Some(json!("")));
        overrides::from_json(b, "ai.writing-style", &json!("ste100"), &mut v).unwrap();
        assert_eq!(v.ai_writing_style, "ste100");
        assert_eq!(
            overrides::to_json("ai.writing-style", &v),
            Some(json!("ste100"))
        );
        let before = v.clone();
        let why = overrides::from_json(b, "ai.writing-style", &json!("nope"), &mut v).unwrap_err();
        assert!(why.message.contains("ste100"), "{why:?}");
        assert_eq!(v, before, "a refused value changes nothing");
        overrides::from_json(b, "ai.writing-style", &json!(""), &mut v).unwrap();
        assert_eq!(v.ai_writing_style, "");
        assert!(overrides::from_json(b, "ai.writing-style", &json!(3), &mut v).is_err());
        stig::reset_for_test();
    })
    .unwrap();
}

// [D] pure: the setting accepts a style the user added as a file in the config folder's `styles` folder
#[test]
fn the_setting_takes_a_style_the_user_added() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        stig::init_for_test(root.path());
        let dir = styles::user_dir();
        std::fs::create_dir_all(&dir).unwrap();
        eitri::fs::write(b, dir.join("mine.md"), file("mine", "Be brief.")).unwrap();
        let mut v = defaults(b).values.clone();
        overrides::from_json(b, "ai.writing-style", &json!("mine"), &mut v).unwrap();
        assert_eq!(
            styles::of_setting(b, "mine").unwrap().map(|s| s.text),
            Some("Be brief.".to_string())
        );
        assert_eq!(styles::of_setting(b, "").unwrap(), None);
        stig::reset_for_test();
    })
    .unwrap();
}

// [D] pure: a project may set the style (its own file and an override), and a repository may too: it chooses among
// styles that exist and adds no text
#[test]
fn a_project_may_choose_its_style() {
    assert!(overrides::PER_PROJECT.contains(&"ai.writing-style"));
    assert!(trust::trust_keys().all(|(k, _)| k != "ai.writing-style"));
    assert!(RUNTIME_NAMES.contains(&"ai.writing-style"));
}
