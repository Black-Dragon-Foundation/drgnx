//! What sja keeps after the row path moved out (the Living Document UI's Task 7): the model, its windowing and resync
//! (`model`, `apply`, `wire`, `queue`, `guard`, `pick`, `names`, `class`). The rows, their ABI, the view's UI state, the
//! typed decode, the minimap's copy of the hub's layers and the bar fit (now `mynd::layout::bar`) are gone.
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
    for kept in [
        "apply", "class", "guard", "model", "names", "pick", "queue", "wire",
    ] {
        assert!(modules.contains(&kept), "sja lost `{kept}`: {modules:?}");
    }
    for gone in ["abi", "bar", "minimap", "rows", "typed", "view"] {
        assert!(!modules.contains(&gone), "sja still has `{gone}`");
    }
}
