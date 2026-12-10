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
        assert_eq!(styles::names_in(b, dir.path()), ["mine", "ste100"]);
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
        assert_eq!(styles::names_in(b, dir.path()), ["ste100", "zeta"]);
        assert_eq!(styles::names_in(b, &dir.path().join("none")), ["ste100"]);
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

// [D] pure: `ai.writing-style` is none by default and decodes any name (decoding reads no folder); the check of the
// name refuses one that no style has, with the names that exist; the value reads back as it was set
#[test]
fn the_setting_decodes_any_name_and_the_check_refuses_an_unknown_one() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        stig::init_for_test(root.path());
        let mut v = defaults().values.clone();
        assert_eq!(v.ai_writing_style, "");
        assert_eq!(overrides::to_json("ai.writing-style", &v), Some(json!("")));
        overrides::from_json("ai.writing-style", &json!("ste100"), &mut v).unwrap();
        assert_eq!(v.ai_writing_style, "ste100");
        assert_eq!(
            overrides::to_json("ai.writing-style", &v),
            Some(json!("ste100"))
        );
        overrides::from_json("ai.writing-style", &json!("nope"), &mut v).unwrap();
        assert_eq!(v.ai_writing_style, "nope");
        let why = check_style(b, "nope").unwrap_err();
        assert!(why.message().contains("ste100"), "{why:?}");
        assert!(check_style(b, "ste100").is_ok());
        assert!(check_style(b, "").is_ok());
        overrides::from_json("ai.writing-style", &json!(""), &mut v).unwrap();
        assert_eq!(v.ai_writing_style, "");
        assert!(overrides::from_json("ai.writing-style", &json!(3), &mut v).is_err());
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
        eitri::fs::create_dir_all(b, &dir).unwrap();
        eitri::fs::write(b, dir.join("mine.md"), file("mine", "Be brief.")).unwrap();
        let mut v = defaults().values.clone();
        overrides::from_json("ai.writing-style", &json!("mine"), &mut v).unwrap();
        assert_eq!(
            styles::of_setting(b, "mine").unwrap().map(|s| s.text),
            Some("Be brief.".to_string())
        );
        assert_eq!(styles::of_setting(b, "").unwrap(), None);
        stig::reset_for_test();
    })
    .unwrap();
}

// [D] pure: a settings file that names no style has a problem of that file at the line of the setting, with the names
// that exist; a file that names a style has none
#[test]
fn a_file_that_names_no_style_has_a_problem_at_its_line() {
    use std::os::unix::fs::PermissionsExt;
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        stig::init_for_test(root.path());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(load::FILE);
        let put = |text: &str| {
            eitri::fs::write(b, &file, text).unwrap();
            eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        put("# mine\nai.writing-style = \"nope\"\n");
        let l = Settings::load(b, dir.path(), &Kv::default());
        let style: Vec<_> = l
            .problems
            .iter()
            .filter(|p| p.setting == Some(STYLE_KEY))
            .collect();
        assert_eq!(style.len(), 1, "{:?}", l.problems);
        assert_eq!(style[0].line, Some(2), "{:?}", style[0]);
        assert!(style[0].text.contains(load::FILE), "{}", style[0].text);
        assert!(style[0].text.contains("ste100"), "{}", style[0].text);
        put("ai.writing-style = \"ste100\"\n");
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert_eq!(l.problems, [], "a style that exists is no problem");
        assert_eq!(l.values.ai_writing_style, "ste100");
        stig::reset_for_test();
    })
    .unwrap();
}

// [D] pure: `settings/set` refuses a style name that names no style, and takes one that exists
#[test]
fn a_set_refuses_a_name_that_no_style_has() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        stig::init_for_test(root.path());
        let dir = tempfile::tempdir().unwrap();
        let db_dir = tempfile::tempdir().unwrap();
        let (_store, db) = vitni::runtime_db::open(b, db_dir.path()).unwrap();
        let s = Settings::new();
        s.open(dir.path().to_path_buf(), db);
        let e = s
            .set_level(b, STYLE_KEY, json!("nope"), "user", None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("ste100"), "{e}");
        s.set_level(b, STYLE_KEY, json!("ste100"), "user", None)
            .unwrap();
        stig::reset_for_test();
    })
    .unwrap();
}

// [D] pure: `config/settings` refuses a style name that names no style, with its path, and keeps nothing
#[test]
fn an_override_refuses_a_name_that_no_style_has() {
    let root = tempfile::tempdir().unwrap();
    stig::init_for_test(root.path());
    saman::block_on_current(async move {
        let owners = saman::tree::Tree::strict("hattr-test", saman::tree::Mode::Together);
        let s = std::sync::Arc::new(Settings::new());
        s.start_turns(&owners);
        let set = |v: serde_json::Value| overrides::Override {
            name: STYLE_KEY.into(),
            value: v,
            source: "user".into(),
        };
        let e = s
            .set_overrides(None, vec![set(json!("nope"))])
            .await
            .err()
            .unwrap();
        assert_eq!(e.path.as_deref(), Some("overrides[0].value"));
        assert!(e.message.contains("ste100"), "{e:?}");
        assert!(s.global_overrides().is_empty(), "nothing was kept");
        s.set_overrides(None, vec![set(json!("ste100"))])
            .await
            .unwrap();
    });
    stig::reset_for_test();
}

// [D] pure: a project may set the style (its own file and an override), and a repository may too: it chooses among
// styles that exist and adds no text
#[test]
fn a_project_may_choose_its_style() {
    assert!(overrides::PER_PROJECT.contains(&"ai.writing-style"));
    assert!(trust::trust_keys().all(|(k, _)| k != "ai.writing-style"));
    assert!(RUNTIME_NAMES.contains(&"ai.writing-style"));
}
