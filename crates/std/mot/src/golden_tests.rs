//! The golden test of the move from Lisp data to TOML: each built-in theme and the token table read the same from the
//! old `.eld` file and the new `.toml` file. test-pattern: pure (D): compiled-in texts, no file read.

use super::sexp::{self, Item};
use super::table::{TokenRow, parse_tokens};
use super::{Theme, Token};

const PAIRS: [(&str, &str, &str); 3] = [
    (
        "dark",
        include_str!("../themes/dark.eld"),
        include_str!("../themes/dark.toml"),
    ),
    (
        "light",
        include_str!("../themes/light.eld"),
        include_str!("../themes/light.toml"),
    ),
    (
        "high-contrast",
        include_str!("../themes/high-contrast.eld"),
        include_str!("../themes/high-contrast.toml"),
    ),
];

#[test]
fn builtin_themes_read_the_same_from_toml() {
    for (name, eld, toml) in PAIRS {
        let old = Theme::parse_eld(eld).expect("the Lisp theme reads");
        assert_eq!(Some(old), Theme::parse(toml).ok(), "{name}");
    }
}

#[test]
fn the_token_rows_of_tokens_toml_are_those_of_tokens_eld() {
    let forms = sexp::parse(include_str!("../themes/tokens.eld")).expect("tokens.eld reads");
    let Some(Item::List(items)) = forms.first() else {
        panic!("tokens.eld holds no form");
    };
    let old: Vec<TokenRow> = items
        .iter()
        .filter_map(|i| match i {
            Item::List(e) => match e.as_slice() {
                [Item::Atom(name), Item::Atom(kind), Item::Str(doc)] => Some(TokenRow {
                    name: name.clone(),
                    kind: kind.clone(),
                    doc: doc.clone(),
                }),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(old.len(), Token::ALL.len());
    let new = parse_tokens(include_str!("../themes/tokens.toml")).unwrap_or_default();
    assert_eq!(new, old);
}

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
