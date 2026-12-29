//! What the CLI says of a runner whose file system neither clones files nor mounts an overlay.
//!
//! test-pattern: [D] pure: a runner's features as its probe gives them, and the texts made from them.

use super::*;

// [D] pure: `runner add` says a probed Linux runner builds cold when its pool file system neither clones nor overlays,
// and says nothing of one that does either, of a Mac (it clones) or of one not probed yet
#[test]
fn add_says_a_runner_with_neither_clone_nor_overlay_builds_cold() {
    let r = |f: &[&str]| json!({"name": "box", "features": f});
    let note = cold_note(&r(&["podman", "kvm"])).expect("a note");
    assert!(note.contains("build cold"), "{note}");
    assert!(cold_note(&r(&["podman", "fs-clone"])).is_none());
    assert!(cold_note(&r(&["podman", "fs-overlay"])).is_none());
    assert!(cold_note(&r(&["host-jobs", "fs-clone"])).is_none());
    assert!(cold_note(&r(&[])).is_none(), "not probed yet");
    // the list names the way of a job's tree only where it is a full copy
    let list = |f: &[&str]| format_list(&json!({"runners": [r(f)]}));
    let text = list(&["podman"]);
    assert!(text.contains("each job copies the whole tree"), "{text}");
    let text = list(&["podman", "fs-clone"]);
    assert!(!text.contains("copies"), "{text}");
}
