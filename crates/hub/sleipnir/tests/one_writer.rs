//! test-pattern: source scan (D). The pool, `src/serve/pool.rs`, is the one place that names a cgroup property: every other
//! file of the crate and of the host layer below it (`jord`) reads them at most (`probe.rs`, `progress.rs` and the bench
//! read), and no other writes one.

use std::path::Path;

/// The names of the properties the pool owns: the cgroup files and the systemd properties that set them.
const PROPERTIES: [&str; 12] = [
    "memory.max",
    "memory.high",
    "memory.low",
    "cpu.weight",
    "io.weight",
    "cgroup.freeze",
    "cgroup.kill",
    "memory.reclaim",
    "MemoryMax",
    "MemoryHigh",
    "CPUWeight",
    "IOWeight",
];

/// Files that only read a property (or print one) and are not a write: the probe's reads, the progress guard's reads and
/// the bench's report.
const READERS: [&str; 4] = [
    "jord/src/linux/probe.rs",
    "jord/src/linux/progress.rs",
    "sleipnir/src/linux/bench.rs",
    "sleipnir/src/platform/linux/modes.rs",
];

/// The crates the scan reads, with the least number of files each has (a scan of nothing proves nothing).
const CRATES: [(&str, usize); 2] = [("sleipnir", 50), ("jord", 25)];

/// The Rust files under DIR, with their path below ROOT.
fn sources(b: &saman::Blocking, root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    for e in eitri::fs::read_dir(b, dir).unwrap().flatten() {
        let path = e.path();
        if eitri::fs::is_dir(b, &path) {
            sources(b, root, &path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            let text = eitri::read_string(b, &path, eitri::SMALL_FILE).unwrap();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            out.push((rel, text));
        }
    }
}

/// Whether the file at REL is test code (a unit-test module file), where a fixture may name a property.
fn is_test_file(rel: &str) -> bool {
    rel.contains("tests") || rel.ends_with("_tests.rs") || rel.contains("platform/fake")
}

/// [D] (spec 5.4) No file of the two crates' `src` but `serve/pool.rs` names a cgroup property in code: a line that is
/// not a comment, in a file that is not a reader or a test file.
#[test]
fn only_the_pool_writes_cgroup_properties() {
    saman::entry(|b| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut files = vec![];
        for (name, least) in CRATES {
            let before = files.len();
            sources(b, root, &root.join(name).join("src"), &mut files);
            let read = files.len() - before;
            assert!(read > least, "the scan reads {name}: {read}");
        }
        for reader in READERS {
            assert!(
                files.iter().any(|(rel, _)| rel == reader),
                "no file {reader}"
            );
        }
        let mut found = vec![];
        for (rel, text) in &files {
            if rel == "sleipnir/src/serve/pool.rs"
                || READERS.contains(&rel.as_str())
                || is_test_file(rel)
            {
                continue;
            }
            for (n, line) in text.lines().enumerate() {
                let code = line.trim_start();
                if code.starts_with("//") {
                    continue;
                }
                for p in PROPERTIES {
                    if code.contains(&format!("\"{p}")) || code.contains(&format!("{p}=")) {
                        found.push(format!("{rel}:{}: {p}", n + 1));
                    }
                }
            }
        }
        assert!(found.is_empty(), "outside the pool:\n{}", found.join("\n"));
    })
    .unwrap();
}

/// [D] The pool's own file names every property it writes, so the scan reads the right file.
#[test]
fn the_pool_names_the_properties() {
    saman::entry(|b| {
        let pool = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/serve/pool.rs");
        let text = eitri::read_string(b, &pool, eitri::SMALL_FILE).unwrap();
        for p in [
            "MemoryMax",
            "MemoryHigh",
            "MemoryLow",
            "CPUWeight",
            "IOWeight",
        ] {
            assert!(text.contains(&format!("\"{p}\"")), "{p}");
        }
    })
    .unwrap();
}
