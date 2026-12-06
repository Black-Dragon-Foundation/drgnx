//! The idle watch and an update's swap of `current`: the hub runs `versions/<id>/bin/ratatoskr`, a file no swap changes,
//! so the watch takes the install's stable path, whose target the swap moves.

use ratatoskr::idle::{ExeWatch, watch_path, watch_target};
use ratatoskr::update::swap::{Layout, swap};

fn version(layout: &Layout, id: &str) {
    std::fs::create_dir_all(layout.version(id).join("bin")).unwrap();
    eitri::fs::write(
        layout.version(id).join("bin/ratatoskr"),
        format!("hub {id}"),
    )
    .unwrap();
}

#[test]
fn a_swap_of_current_is_seen_by_the_watch() {
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(&d.path().join("data"));
    version(&layout, "v1");
    version(&layout, "v2");
    swap(&layout, "v1").unwrap();
    // what the hub resolves its executable to at start
    let exe = std::fs::canonicalize(layout.stable()).unwrap();
    assert!(
        exe.ends_with("versions/v1/bin/ratatoskr"),
        "{}",
        exe.display()
    );
    let path = watch_path(&exe, &layout.stable());
    assert_eq!(path, layout.stable(), "the stable path is watched");
    let watch = ExeWatch::new(&path).unwrap();
    assert!(!watch.changed());
    swap(&layout, "v2").unwrap();
    assert!(
        watch.changed(),
        "the swap moved what the stable path leads to"
    );
    // the resolved path alone would have missed it: that file is the old version's and did not change
    let alone = ExeWatch::new(&exe).unwrap();
    assert!(!alone.changed());
}

#[test]
fn the_watch_target_is_the_stable_path_of_the_data_folder() {
    let d = tempfile::tempdir().unwrap();
    let data = d.path().join("data");
    let layout = Layout::new(&data);
    version(&layout, "v1");
    swap(&layout, "v1").unwrap();
    // what the running hub knows: its resolved executable and its data folder
    let exe = std::fs::canonicalize(layout.stable()).unwrap();
    assert_eq!(watch_target(&exe, &data), layout.stable());
    let dev = d.path().join("target/debug/ratatoskr");
    assert_eq!(watch_target(&dev, &data), dev);
}

#[test]
fn a_binary_outside_the_install_is_watched_at_its_own_path() {
    let d = tempfile::tempdir().unwrap();
    let layout = Layout::new(&d.path().join("data"));
    version(&layout, "v1");
    swap(&layout, "v1").unwrap();
    let dev = d.path().join("target/debug/ratatoskr");
    std::fs::create_dir_all(dev.parent().unwrap()).unwrap();
    eitri::fs::write(&dev, "dev").unwrap();
    assert_eq!(watch_path(&dev, &layout.stable()), dev);
    // and a data folder with no install at all
    let none = Layout::new(&d.path().join("none"));
    assert_eq!(watch_path(&dev, &none.stable()), dev);
}
