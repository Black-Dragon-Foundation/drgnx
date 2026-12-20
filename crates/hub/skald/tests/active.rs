//! `packs/active.toml` as the hub reads it (language packs Task 6b-1): each pack's manifest and its built grammar
//! folders.

use skald::registry::{ActivePack, active_from};
use std::path::PathBuf;

#[test]
fn active_packs_read_from_toml() {
    let text = br#"# drgnx active language packs
schema = 1

[[packs]]
name = "rust"
manifest = "/p/rust/pack.toml"
grammars = [{ lang = "rust", dir = "/d/grammars/rust/abc" }]

[[packs]]
name = "mylang"
manifest = "/data/packs/mylang/pack.toml"
grammars = [
  { lang = "mylang", dir = "/d/grammars/mylang/def" },
  { lang = "mylang-inline", dir = "/d/grammars/mi/123" },
]

[[packs]]
name = "nogrammar"
manifest = "/p/x/pack.toml"
"#;
    let got = active_from(text).unwrap();
    assert_eq!(
        got,
        vec![
            ActivePack {
                name: "rust".into(),
                manifest: PathBuf::from("/p/rust/pack.toml"),
                grammars: vec![("rust".into(), PathBuf::from("/d/grammars/rust/abc"))],
            },
            ActivePack {
                name: "mylang".into(),
                manifest: PathBuf::from("/data/packs/mylang/pack.toml"),
                grammars: vec![
                    ("mylang".into(), PathBuf::from("/d/grammars/mylang/def")),
                    ("mylang-inline".into(), PathBuf::from("/d/grammars/mi/123")),
                ],
            },
            ActivePack {
                name: "nogrammar".into(),
                manifest: PathBuf::from("/p/x/pack.toml"),
                grammars: vec![],
            },
        ]
    );
    assert_eq!(active_from(b"schema = 1\n").unwrap(), vec![]);
    // a pack with no manifest, another schema, and Lisp are refused
    assert!(active_from(b"schema = 1\n[[packs]]\nname = \"broken\"\n").is_err());
    assert!(active_from(b"schema = 2\n").is_err());
    assert!(active_from(b"(:version 1 :packs nil)").is_err());
}
