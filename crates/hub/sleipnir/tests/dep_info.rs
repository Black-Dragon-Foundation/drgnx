//! What rustc's dep-info lists (recorded keys): a file that `include_str!` reads is in the `.d` file. The recorder's
//! compile units read their reads from these files, so this proves rustc, not our code.

#![cfg(feature = "sync")]

use std::path::Path;

// [D] pure (a temp crate, the image's rustc)
#[test]
fn rustc_dep_info_lists_an_include_str_file() {
    saman::entry(|b| {
        let t = tempfile::tempdir().unwrap();
        let t = t.path();
        eitri::replace_file(b, &t.join("data.txt"), b"hello\n").unwrap();
        eitri::replace_file(
            b,
            &t.join("lib.rs"),
            b"pub static D: &str = include_str!(\"data.txt\");\n",
        )
        .unwrap();
        // a tool's environment holds only PATH, HOME and the like: the image's rustup keeps its toolchains under
        // RUSTUP_HOME (the image sets it), so a rustc that finds no home has no default toolchain
        let rustup: Vec<(String, String)> = ["RUSTUP_HOME", "RUSTUP_TOOLCHAIN"]
            .iter()
            .filter_map(|k| stig::var(k).map(|v| (k.to_string(), v)))
            .collect();
        let rustup: Vec<(&str, &str)> = rustup
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut spec = sleipnir::tool::spec(b, Path::new("rustc"), &[] as &[&str], &rustup);
        spec.args.extend(
            [
                "--crate-type=lib",
                "--edition=2024",
                "--emit=dep-info",
                "--out-dir",
                ".",
                "lib.rs",
            ]
            .map(std::ffi::OsString::from),
        );
        spec.cwd = Some(t.to_path_buf());
        let out = draugr::run(b, spec, std::time::Duration::from_secs(120)).unwrap();
        assert!(out.status.success(), "{}", out.stderr_text());
        let d = eitri::read_string(b, &t.join("lib.d"), 1 << 20).unwrap();
        assert!(
            d.contains("data.txt"),
            "the dep-info does not list data.txt: {d}"
        );
    })
    .unwrap();
}
