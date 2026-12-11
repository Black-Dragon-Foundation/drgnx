//! What sja keeps after the Emacs row path and its C ABI went (the Living Document UI's Task 7): the hub-fed model, its
//! names and its wire patch (`model`, `names`, `wire`), which `tafl::wire` reads. The rows, the C ABI, the view's
//! instance state, the queue, the guard, the classes, the pick, the typed decode, the minimap's copy of the hub's layers
//! and the bar fit (now `mynd::layout::bar`) are gone.
//! test-pattern: read the crate root's module list.

const ROOT: &str = include_str!("../src/lib.rs");

#[test]
fn sja_keeps_windowing_and_resync() {
    let modules: Vec<&str> = ROOT
        .lines()
        .filter_map(|l| {
            l.trim()
                .trim_start_matches("pub ")
                .strip_prefix("mod ")
                .map(|m| m.trim_end_matches(';'))
        })
        .collect();
    assert_eq!(modules, ["model", "names", "wire"]);
    let l = sja::model::List {
        ids: vec!["a".into(), "b".into()],
        total: Some(10),
        from: 4,
    };
    assert!(l.windowed(), "a window of a longer list is windowed");
}
