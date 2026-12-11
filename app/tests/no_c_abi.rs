//! The UI crates the editor draws with are Rust libraries, not a C library for another host: no symbol is exported
//! from `glitnir`, `skel` or `smidja`. `skel`'s macOS backend (`src/macos/`) calls AppKit through `extern "C"`
//! imports, which export nothing, so it is not read.

use std::path::{Path, PathBuf};

fn rust_files(b: &saman::Blocking, dir: &Path, skip: Option<&Path>, out: &mut Vec<PathBuf>) {
    for e in eitri::fs::read_dir(b, dir).unwrap() {
        let p = e.unwrap().path();
        if Some(p.as_path()) == skip {
            continue;
        }
        if eitri::fs::is_dir(b, &p) {
            rust_files(b, &p, skip, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// The lines of FILE that export a C symbol: a `no_mangle` attribute or a `pub extern "C" fn` (comments not read).
fn exports(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//"))
        .filter(|l| {
            l.contains("no_mangle")
                || l.contains("pub extern \"C\" fn")
                || l.contains("pub unsafe extern \"C\" fn")
        })
        .map(str::to_string)
        .collect()
}

#[test]
fn no_exported_c_entry_is_left() {
    saman::entry(|b| {
        let ws = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let ui = ws.join("crates/ui");
        let mut files = Vec::new();
        rust_files(b, &ui.join("glitnir/src"), None, &mut files);
        let macos = ui.join("skel/src/macos");
        rust_files(b, &ui.join("skel/src"), Some(&macos), &mut files);
        rust_files(b, &ui.join("smidja/src"), None, &mut files);
        assert!(files.len() > 50, "read only {} files", files.len());
        let mut found = Vec::new();
        for f in &files {
            let text = eitri::read_string(b, f, 1 << 24).unwrap();
            for l in exports(&text) {
                found.push(format!(
                    "{}: {l}",
                    f.strip_prefix(&ws).unwrap_or(f).display()
                ));
            }
        }
        assert!(found.is_empty(), "C entries left:\n{}", found.join("\n"));
    })
    .unwrap();
}

#[test]
fn the_reader_sees_an_export() {
    let src = "/// doc no_mangle\n#[unsafe(no_mangle)]\npub extern \"C\" fn f() {}\n// pub extern \"C\" fn g\n";
    assert_eq!(exports(src).len(), 2);
}
