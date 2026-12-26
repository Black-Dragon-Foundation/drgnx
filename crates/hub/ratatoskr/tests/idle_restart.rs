//! The idle watch and an update's swap of `current`: the hub runs `versions/<id>/bin/ratatoskr`, a file no swap changes,
//! so the watch takes the install's stable path, whose target the swap moves.

use holl::idle::{ExeWatch, watch_path, watch_target};
use holl::update::swap::{Layout, swap};

fn version(b: &saman::Blocking, layout: &Layout, id: &str) {
    eitri::fs::create_dir_all(b, layout.version(id).join("bin")).unwrap();
    eitri::fs::write(b, layout.version(id).join("bin/drgnx"), format!("hub {id}")).unwrap();
    let version = layout.version(id);
    let manifest = holl::update::manifest::Manifest::compute(b, &version, id).unwrap();
    manifest.write(b, &version).unwrap();
}

#[test]
fn a_swap_of_current_is_seen_by_the_watch() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(&d.path().join("data"));
        version(b, &layout, "v1");
        version(b, &layout, "v2");
        swap(b, &layout, "v1").unwrap();
        // what the hub resolves its executable to at start
        let exe = eitri::fs::canonicalize(b, layout.stable()).unwrap();
        assert!(exe.ends_with("versions/v1/bin/drgnx"), "{}", exe.display());
        let path = watch_path(b, &exe, &layout.stable());
        assert_eq!(path, layout.stable(), "the stable path is watched");
        let watch = ExeWatch::new(b, &path).unwrap();
        assert!(!watch.changed(b));
        swap(b, &layout, "v2").unwrap();
        assert!(
            watch.changed(b),
            "the swap moved what the stable path leads to"
        );
        // the resolved path alone would have missed it: that file is the old version's and did not change
        let alone = ExeWatch::new(b, &exe).unwrap();
        assert!(!alone.changed(b));
    })
    .unwrap();
}

#[test]
fn the_watch_target_is_the_stable_path_of_the_data_folder() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let layout = Layout::new(&data);
        version(b, &layout, "v1");
        swap(b, &layout, "v1").unwrap();
        // what the running hub knows: its resolved executable and its data folder
        let exe = eitri::fs::canonicalize(b, layout.stable()).unwrap();
        assert_eq!(watch_target(b, &exe, &data), layout.stable());
        let dev = d.path().join("target/debug/ratatoskr");
        assert_eq!(watch_target(b, &dev, &data), dev);
    })
    .unwrap();
}

#[test]
fn a_binary_outside_the_install_is_watched_at_its_own_path() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(&d.path().join("data"));
        version(b, &layout, "v1");
        swap(b, &layout, "v1").unwrap();
        let dev = d.path().join("target/debug/ratatoskr");
        eitri::fs::create_dir_all(b, dev.parent().unwrap()).unwrap();
        eitri::fs::write(b, &dev, "dev").unwrap();
        assert_eq!(watch_path(b, &dev, &layout.stable()), dev);
        // and a data folder with no install at all
        let none = Layout::new(&d.path().join("none"));
        assert_eq!(watch_path(b, &dev, &none.stable()), dev);
    })
    .unwrap();
}
