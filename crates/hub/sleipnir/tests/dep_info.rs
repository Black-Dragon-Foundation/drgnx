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
        let mut spec = sleipnir::tool::spec(b, Path::new("rustc"), &[] as &[&str], &[]);
        spec.args.extend(
            [
                "--crate-type=lib",
                "--edition=2024",
                "--emit=dep-info",
                "--out-dir",
                "out",
                "lib.rs",
            ]
            .map(std::ffi::OsString::from),
        );
        spec.cwd = Some(t.to_path_buf());
        let out = draugr::run(b, spec, std::time::Duration::from_secs(120)).unwrap();
        assert!(out.status.success(), "{}", out.stderr_text());
        let d = eitri::read_string(b, &t.join("out/lib.d"), 1 << 20).unwrap();
        assert!(
            d.contains("data.txt"),
            "the dep-info does not list data.txt: {d}"
        );
    })
    .unwrap();
}
