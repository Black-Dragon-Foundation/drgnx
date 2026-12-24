//! Every value the hub sends to a connection passes the one cutter of lists (`runstav::cap`): an answer through
//! `ratatoskr::front::answer_line` (which calls `kall::cut_result`) and an event through `kall::event_line` (which
//! calls `kall::cut_event`). A third place that serializes the envelope (`wire::Answer` or `wire::Event`) would send a
//! list the cutter never saw (Batch 14b).

use std::path::{Path, PathBuf};

/// The hub crates whose code writes to a connection.
const CRATES: [&str; 5] = ["kvedja", "mimir", "ratatoskr", "holl", "kall"];

fn sources(dir: &Path, out: &mut Vec<PathBuf>, b: &saman::Blocking) {
    for e in eitri::fs::read_dir(b, dir).unwrap().flatten() {
        let path = e.path();
        if eitri::fs::is_dir(b, &path) {
            sources(&path, out, b);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

/// Whether LINE serializes the envelope of an answer or an event (`serde_json::to_string(&Answer {`, `… &Event {`,
/// also with the module path).
fn writes_an_envelope(line: &str) -> bool {
    let l: String = line.split_whitespace().collect();
    ["Answer{", "Event{"].iter().any(|t| {
        [
            "to_string(&",
            "to_string(&wire::",
            "to_string(&runstav::wire::",
            "to_string(&crate::wire::",
        ]
        .iter()
        .any(|p| l.contains(&format!("{p}{t}")))
    })
}

#[test]
fn only_the_two_senders_write_an_answer_or_an_event() {
    saman::entry(|b| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/hub");
        let mut files = Vec::new();
        for c in CRATES {
            sources(&root.join(c).join("src"), &mut files, b);
        }
        assert!(files.len() > 20, "the scan found {} files", files.len());
        let mut sites = Vec::new();
        for f in files {
            let text = eitri::fs::read_to_string(b, &f).unwrap();
            for (i, line) in text.lines().enumerate() {
                if writes_an_envelope(line) {
                    let rel = f.strip_prefix(&root).unwrap_or(&f).display().to_string();
                    sites.push(format!("{rel}:{}", i + 1));
                }
            }
        }
        // the two senders: front.rs (`answer_line`) and kall's lib.rs (`event_line`), each once
        // sorted: the walk lists a folder in the file system's order, which is not the same on every disk
        let mut files: Vec<&str> = sites.iter().map(|s| s.split(':').next().unwrap_or("")).collect();
        files.sort_unstable();
        assert_eq!(
            files,
            ["kall/src/lib.rs", "ratatoskr/src/front.rs"],
            "a place other than `answer_line` and `event_line` serializes an answer or an event; send the value \
             through them so that `runstav::cap` cuts its lists: {sites:?}"
        );
    })
    .unwrap();
}

#[test]
fn the_scan_finds_a_sender() {
    assert!(writes_an_envelope(
        "let a = serde_json::to_string(&Answer {"
    ));
    assert!(writes_an_envelope(
        "    serde_json::to_string(&wire::Event {"
    ));
    assert!(writes_an_envelope(
        "serde_json::to_string(&Event{ event: x }),"
    ));
    assert!(!writes_an_envelope("serde_json::to_string(&ErrorAnswer {"));
    assert!(!writes_an_envelope("let a = Answer { id };"));
}
