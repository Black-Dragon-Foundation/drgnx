//! `FetchKeep` on the wire between the hub and a runner: the hub's download list (`list`) is an optional field, so a spec
//! from before it (no `list`) still reads, and a spec with none does not send the key.

use forseti::FetchKeep;

/// [D] pure: a fetch with no list reads as one and is written with no `list` key; a list round-trips.
#[test]
fn the_download_list_is_an_optional_field() {
    let old: FetchKeep =
        serde_json::from_str(r#"{"pins":["Cargo.lock"],"tree":[],"config":[]}"#).unwrap();
    assert_eq!(old.list, None);
    let none = serde_json::to_string(&old).unwrap();
    assert!(!none.contains("list"), "{none}");
    let with = FetchKeep {
        pins: vec!["Cargo.lock".into()],
        list: Some("https://dl.example/a.crate abc crates/a.crate\n".into()),
        ..FetchKeep::default()
    };
    let back: FetchKeep = serde_json::from_str(&serde_json::to_string(&with).unwrap()).unwrap();
    assert_eq!(back, with);
}
