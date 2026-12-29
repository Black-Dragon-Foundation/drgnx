//! The walk of a nested lock's path packages over crates that reach each other by many routes.
//!
//! test-pattern: D (manifests and a lock in a temp folder).

use std::path::Path;

use super::{Manifests, Member, check_with};

/// The layers of the lattice: each crate of a layer depends on both crates of the next one, so the last layer is
/// reached by 2^(LAYERS - 1) routes.
const LAYERS: usize = 8;

fn put(b: &saman::Blocking, path: &Path, text: &str) {
    eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
    eitri::fs::write(b, path, text).unwrap();
}

/// A root workspace with a lattice of crates, and the separate workspace `sep` on its first layer. The lock of `sep`
/// is current but for `b7`, in the last layer, which gained `serde`.
fn lattice(b: &saman::Blocking, ws: &Path) -> Member {
    put(b, &ws.join("Cargo.toml"), "[workspace]\n");
    let manifest = |name: &str, deps: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n[dependencies]\n{deps}")
    };
    let both = |layer: usize| {
        format!(
            "a{layer} = {{ path = \"../a{layer}\" }}\nb{layer} = {{ path = \"../b{layer}\" }}\n"
        )
    };
    let mut lock = String::from("version = 4\n\n");
    let mut locked = |name: &str, deps: &[String]| {
        let deps: String = deps.iter().map(|d| format!(" \"{d}\",\n")).collect();
        lock.push_str(&format!(
            "[[package]]\nname = \"{name}\"\nversion = \"0.1.0\"\ndependencies = [\n{deps}]\n\n"
        ));
    };
    for layer in 0..LAYERS {
        let next = layer + 1;
        for side in ["a", "b"] {
            let name = format!("{side}{layer}");
            let (mut text, deps) = match next < LAYERS {
                true => (both(next), vec![format!("a{next}"), format!("b{next}")]),
                false => (String::new(), Vec::new()),
            };
            if name == format!("b{}", LAYERS - 1) {
                text.push_str("serde = \"1\"\n");
            }
            put(
                b,
                &ws.join("crates").join(&name).join("Cargo.toml"),
                &manifest(&name, &text),
            );
            locked(&name, &deps);
        }
    }
    let sep = ws.join("crates/sep");
    put(
        b,
        &sep.join("Cargo.toml"),
        &format!("{}\n[workspace]\n", manifest("sep", &both(0))),
    );
    locked("sep", &["a0".to_owned(), "b0".to_owned()]);
    put(b, &sep.join("Cargo.lock"), &lock);
    Member {
        name: "sep".to_owned(),
        dir: sep,
        ..Member::default()
    }
}

#[test]
fn a_crate_reached_by_many_routes_is_read_and_reported_once() {
    saman::entry(|b| {
        let ws = tempfile::tempdir().unwrap();
        let sep = lattice(b, ws.path());
        let mut manifests = Manifests::default();
        let found: Vec<String> = check_with(b, ws.path(), &[sep], &mut manifests)
            .into_iter()
            .map(|f| f.message)
            .collect();
        assert_eq!(
            found,
            ["`b7` lists no `serde` in Cargo.lock, which its Cargo.toml names: update the lock with cargo"]
        );
        // `sep`, the two crates of each layer, `crates/` (which has no manifest) and the root
        assert_eq!(manifests.0.len(), 2 * LAYERS + 3);
    })
    .unwrap();
}
