//! The files of a runner bundle: one list, one version. The hub copies the bundle to a remote runner
//! (`registry::copy_bundle`) and installs it for its own runner (`here::install`); both take their files from here.
//! The other side of the list is `xtask/runner-bundle.sh` (its `for b in ...` line); a test keeps the two equal.

use sha2::{Digest, Sha256};

/// The files of the bundle of ARCH, in the order that the version hashes them: a Linux bundle holds the runner, the key
/// tool, the recorder (`drgnx-njosn`), the view wrapper (`drgnx-view`) and the relay sidecar (`drgnx-px-<arch>-linux-musl`); a Mac bundle is `sleipnir`
/// alone (a Mac takes no keyed jobs and no containers).
pub(super) fn files(arch: &str, mac: bool) -> Vec<String> {
    if mac {
        return vec!["sleipnir".into()];
    }
    vec![
        "sleipnir".into(),
        "drgnx-key".into(),
        "drgnx-njosn".into(),
        "drgnx-view".into(),
        format!("drgnx-px-{arch}-linux-musl"),
    ]
}

/// The version a bundle is copied under (`<root>/bin/<version>/`): the first 16 hex of one sha256 over each file's name and
/// content, in list order. A change of any file is another version, so it is another folder.
pub(super) fn version(files: &[(&str, &[u8])]) -> String {
    let mut h = Sha256::new();
    for (name, bytes) in files {
        h.update(name.as_bytes());
        h.update([0]);
        h.update(Sha256::digest(bytes));
    }
    let d = h.finalize();
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// The other files of a test's hub bundle (`registry`'s `hub_bundle`) and what they hold.
#[cfg(test)]
pub(super) const FILLER: [(&str, &[u8]); 4] = [
    ("drgnx-key", b"key"),
    ("drgnx-njosn", b"njosn"),
    ("drgnx-view", b"view"),
    ("drgnx-px-x86_64-linux-musl", b"px"),
];

/// The version of a test's hub bundle with the `sleipnir` SLEIPNIR: [`version`] of its files.
#[cfg(test)]
pub(super) fn test_version(sleipnir: &[u8]) -> String {
    let mut files = vec![("sleipnir", sleipnir)];
    files.extend(FILLER);
    version(&files)
}

/// The files of a bundle that the hub holds, each with its content, in list order.
pub(super) type Loaded = Vec<(String, Vec<u8>)>;

/// The version of LOADED.
pub(super) fn version_of(loaded: &Loaded) -> String {
    let named: Vec<(&str, &[u8])> = loaded
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    version(&named)
}

/// The files of the list that DIR holds, read; SLEIPNIR (read by the caller, who refuses a bundle without it) is the first.
/// A file of the list that cannot be read is an error that names the file and the folder: a bundle is whole or it is
/// not copied.
pub(super) async fn load(
    dir: &std::path::Path,
    arch: &str,
    mac: bool,
    sleipnir: Vec<u8>,
) -> Result<Loaded, String> {
    let mut out = vec![("sleipnir".to_string(), sleipnir)];
    for name in files(arch, mac).into_iter().skip(1) {
        match tokio::fs::read(dir.join(&name)).await {
            Ok(bytes) => out.push((name, bytes)),
            Err(e) => return Err(unreadable(dir, &name, &e)),
        }
    }
    Ok(out)
}

/// [`load`] on a blocking thread (the local runner's install).
pub(super) fn load_blocking(
    b: &saman::Blocking,
    dir: &std::path::Path,
    arch: &str,
    sleipnir: Vec<u8>,
) -> Result<Loaded, String> {
    let mut out = vec![("sleipnir".to_string(), sleipnir)];
    for name in files(arch, false).into_iter().skip(1) {
        match eitri::fs::read(b, dir.join(&name)) {
            Ok(bytes) => out.push((name, bytes)),
            Err(e) => return Err(unreadable(dir, &name, &e)),
        }
    }
    Ok(out)
}

/// What a message says to do about a missing bundle of ARCH (none: any): the command is the project's, so the text names
/// no path of it.
pub(super) fn build_hint(arch: Option<&str>) -> String {
    match arch {
        Some(arch) => format!("build the runner bundle for {arch}, then `ratatoskr update`"),
        None => "build the runner bundle again, then `ratatoskr update`".into(),
    }
}

/// Why the bundle in DIR is not copied: its file NAME of the list cannot be read.
fn unreadable(dir: &std::path::Path, name: &str, e: &dyn std::fmt::Display) -> String {
    format!(
        "the runner bundle in {} lacks `{name}` ({e}): {}",
        dir.display(),
        build_hint(None)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] (audit A8): a bundle folder that lacks a file of the list is an error that names the file and the folder, for
    // each file, in the blocking load and the async one; a whole folder loads every file in list order
    #[test]
    fn a_bundle_folder_that_lacks_a_listed_file_is_an_error_naming_the_file_and_the_folder() {
        saman::entry(|b| {
            let arch = "x86_64";
            for missing in [
                "drgnx-key",
                "drgnx-njosn",
                "drgnx-view",
                "drgnx-px-x86_64-linux-musl",
            ] {
                let dir = tempfile::tempdir().unwrap();
                for name in files(arch, false).iter().skip(1) {
                    if name != missing {
                        eitri::replace_file(b, &dir.path().join(name), b"x").unwrap();
                    }
                }
                let want = |e: &str| {
                    assert!(e.contains(missing), "{e}");
                    assert!(e.contains(&dir.path().display().to_string()), "{e}");
                };
                want(&load_blocking(b, dir.path(), arch, b"s".to_vec()).unwrap_err());
                let at = dir.path().to_path_buf();
                let e = saman::block_on_current(async move {
                    load(&at, arch, false, b"s".to_vec()).await.unwrap_err()
                });
                want(&e);
                // the file is there: the load is whole
                eitri::replace_file(b, &dir.path().join(missing), b"x").unwrap();
                let whole = load_blocking(b, dir.path(), arch, b"s".to_vec()).unwrap();
                let names: Vec<&str> = whole.iter().map(|(n, _)| n.as_str()).collect();
                assert_eq!(names, files(arch, false));
            }
        })
        .unwrap();
    }

    // [D] pure: a Linux bundle holds the view wrapper after the recorder, and a Mac bundle does not
    #[test]
    fn a_linux_bundle_holds_the_view_wrapper_and_a_mac_bundle_does_not() {
        let linux = files("aarch64", false);
        let at = |n: &str| linux.iter().position(|f| f == n);
        assert!(at("drgnx-view") > at("drgnx-njosn"), "{linux:?}");
        assert!(at("drgnx-view").is_some(), "{linux:?}");
        assert!(!files("aarch64", true).contains(&"drgnx-view".to_string()));
    }

    // [D] pure: the bundle script's list (`for b in sleipnir drgnx-key drgnx-njosn drgnx-view drgnx-px; do`, with `drgnx-px` named
    // `drgnx-px-<arch>-linux-musl` on disk) and the hub's list name the same files in the same order; a Mac bundle is
    // `sleipnir` alone
    #[test]
    fn the_hubs_bundle_list_is_the_bundle_scripts_list() {
        let script = include_str!("../../../../../xtask/runner-bundle.sh");
        let line = script
            .lines()
            .find(|l| l.trim_start().starts_with("for b in "))
            .expect("the bundle script has a `for b in` line");
        let words = line
            .trim_start()
            .trim_start_matches("for b in ")
            .trim_end_matches("; do")
            .split_whitespace()
            .map(|w| {
                if w == "drgnx-px" {
                    "drgnx-px-x86_64-linux-musl".to_string()
                } else {
                    w.to_string()
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(files("x86_64", false), words);
        assert_eq!(files("x86_64", true), ["sleipnir"]);
    }

    // [D] pure: a message about a missing bundle names the step (build the bundle, then `ratatoskr update`) and no path of
    // a project's repository: the runner holds no project's layout
    #[test]
    fn a_missing_bundle_message_names_no_repository_path() {
        let texts = [
            build_hint(Some("x86_64")),
            build_hint(None),
            unreadable(std::path::Path::new("/b"), "sleipnir", &"gone"),
        ];
        for t in texts {
            assert!(t.contains("`ratatoskr update`"), "{t}");
            assert!(!t.contains("xtask/") && !t.contains(".sh"), "{t}");
        }
        assert!(build_hint(Some("aarch64")).contains("aarch64"));
    }

    // [D] pure: a bundle that differs only in one file other than `sleipnir` is another version, and the order of the list
    // is part of it
    #[test]
    fn a_bundle_that_differs_only_in_drgnx_njosn_has_another_version() {
        let a = version(&[
            ("sleipnir", b"s"),
            ("drgnx-key", b"k"),
            ("drgnx-njosn", b"a"),
        ]);
        let b = version(&[
            ("sleipnir", b"s"),
            ("drgnx-key", b"k"),
            ("drgnx-njosn", b"b"),
        ]);
        let c = version(&[
            ("sleipnir", b"s"),
            ("drgnx-key", b"K"),
            ("drgnx-njosn", b"a"),
        ]);
        assert_ne!(a, b, "drgnx-njosn");
        assert_ne!(a, c, "drgnx-key");
        assert_eq!(a.len(), 16);
        assert_eq!(
            a,
            version(&[
                ("sleipnir", b"s"),
                ("drgnx-key", b"k"),
                ("drgnx-njosn", b"a")
            ])
        );
    }
}
