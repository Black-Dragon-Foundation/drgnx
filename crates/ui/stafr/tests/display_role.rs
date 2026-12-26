//! The page-title role of the look (the page `h1`: 20 px, weight 650, a 28 px line) and its setting keys.
//! test-pattern: the shipped default font settings, read as a plain value.

use stafr::{FontSettings, Role};

#[test]
fn the_display_role_is_the_looks_page_title() {
    let f = FontSettings::default();
    let d = f.get(Role::Display);
    assert_eq!((d.size.0, d.weight, d.line_height.0), (20.0, 650, 28.0));
    assert_eq!(Role::Display.name(), "display");
    // the other roles keep their places: the first eight are as before
    assert_eq!(f.get(Role::Heading).size.0, 15.0);
    assert_eq!(f.get(Role::Title).size.0, 13.0);
    assert!(Role::ALL.contains(&Role::Display));
}
