//! The TOML readers' refusals: the token table and a theme. test-pattern: pure (D): texts in the test, no file read.

use super::Theme;
use super::table::parse_tokens;

#[test]
fn a_token_table_with_a_name_twice_or_a_bad_kind_is_refused() {
    let one = "schema = 1\n[[token]]\nname = \"gap\"\nkind = \"colour\"\ndoc = \"d\"\n";
    for (text, why) in [
        (format!("{one}{}", &one[11..]), "twice"),
        (one.replace("colour", "shade"), "colour or metric"),
        (one.replace("schema = 1", "schema = 2"), "schema"),
    ] {
        let said = parse_tokens(&text)
            .map(|_| String::new())
            .unwrap_or_else(|e| format!("{} {}", e.message(), e.detail().unwrap_or("")));
        assert!(said.contains(why), "{text}: {said}");
    }
}

#[test]
fn a_theme_with_a_token_twice_is_refused_with_its_line() {
    let text = "schema = 1\nname = \"x\"\n[tokens]\ngap = \"#000000\"\ngap = \"#111111\"\n";
    let said = Theme::parse(text)
        .map(|_| String::new())
        .unwrap_or_else(|e| format!("{} {}", e.message(), e.detail().unwrap_or("")));
    assert!(
        said.contains("duplicate") && said.contains("line 5"),
        "{said}"
    );
}
