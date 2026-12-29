//! What `runner disk` says of sizes that a runner did not read yet, and of results that no build can start from.
//!
//! test-pattern: [D] pure: the hub's answer as JSON.

use super::*;

// [D] (review of the flat folder, 2026-12-28) A size that is not read is said in words: the number that the register has is too
// low until then, and so are the sum of its kind and the one of the machine.
#[test]
fn a_size_that_is_not_read_is_said_in_words() {
    let text = format_disk(&json!({"machines": [{
        "name": "desk", "free": 412_000_000_000u64, "total": 1_000_000_000_000u64, "ours": 77_000_000_000u64,
        "counted": 99_000_000_000u64, "measuring": 1,
        "classes": [
            {"kind": "output", "items": 2, "bytes": 77_000_000_000u64, "evictable_bytes": 66_000_000_000u64, "measuring": 1},
            {"kind": "slot", "items": 1, "bytes": 1_000_000_000u64, "evictable_bytes": 0}],
        "items": [
            {"id": "part:b1.1.target", "bytes": 55_000_000_000u64, "state": "idle", "measuring": true},
            {"id": "slot:s1", "bytes": 1_000_000_000u64, "state": "idle"}]
    }]}));
    for low in ["77.0", "99.0", "66.0", "55.0"] {
        assert!(!text.contains(low), "{low} is too low: {text}");
    }
    let is_measured = |head: &str| {
        let line = text.lines().find(|l| l.contains(head));
        line.is_some_and(|l| l.contains("is measured"))
    };
    for head in ["ours", "output", "part:b1.1.target"] {
        assert!(is_measured(head), "{head}: {text}");
    }
    for head in ["slot  ", "slot:s1"] {
        assert!(!is_measured(head), "{head}: {text}");
    }
    for l in text.lines() {
        assert!(l.chars().count() <= WIDTH, "{l:?} is over {WIDTH} columns");
    }
}

// [D] (the same review: only a line in the log said that a join failed)
#[test]
fn a_result_that_no_build_can_start_from_is_said() {
    let why =
        "b2/target: its 8 parts did not become one folder, so a build starts from an older result";
    let text = format_disk(&json!({"machines": [{
        "name": "desk", "free": 1u64, "total": 2u64, "ours": 1u64, "stuck": [why], "classes": [], "items": []
    }]}));
    let words: Vec<&str> = text.split_whitespace().collect();
    assert!(words.join(" ").contains(why), "{text}");
    assert!(text.lines().all(|l| l.chars().count() <= WIDTH), "{text}");
}
