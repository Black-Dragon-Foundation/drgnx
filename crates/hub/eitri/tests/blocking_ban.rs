//! The blocking-IO lint (docs/develop/standards/files.md, sockets.md, concurrency.md): the generated `clippy.toml` of every
//! crate bans each `std` call that blocks its thread, except in the crates that own the call (they hold its token form).
//! test-pattern: D (reads the generated files of this workspace; the list below is the lint's contract, not the table).

use std::fs;
use std::path::{Path, PathBuf};

/// Each banned path and the crates (their folder names) that own it and so may call it.
const BANNED: &[(&str, &[&str])] = &[
    ("std::fs::read", &["eitri", "hlaup"]),
    ("std::fs::read_dir", &["eitri", "hlaup"]),
    ("std::fs::read_link", &["eitri", "hlaup"]),
    ("std::fs::metadata", &["eitri", "hlaup"]),
    ("std::fs::symlink_metadata", &["eitri", "hlaup"]),
    ("std::fs::exists", &["eitri", "hlaup"]),
    ("std::fs::canonicalize", &["eitri", "hlaup"]),
    ("std::fs::copy", &["eitri", "hlaup"]),
    ("std::fs::hard_link", &["eitri", "hlaup"]),
    ("std::os::unix::fs::symlink", &["eitri", "hlaup"]),
    ("std::fs::set_permissions", &["eitri", "hlaup"]),
    ("std::fs::create_dir", &["eitri", "hlaup"]),
    ("std::fs::create_dir_all", &["eitri", "hlaup"]),
    ("std::fs::remove_file", &["eitri", "hlaup"]),
    ("std::fs::remove_dir", &["eitri", "hlaup"]),
    ("std::fs::remove_dir_all", &["eitri", "hlaup"]),
    ("std::fs::File::open", &["eitri", "hlaup"]),
    (
        "std::os::unix::net::UnixListener::bind",
        &["stofn", "eitri", "draugr"],
    ),
    (
        "std::os::unix::net::UnixStream::connect",
        &["stofn", "eitri", "draugr"],
    ),
    (
        "std::net::TcpStream::connect",
        &["stofn", "eitri", "draugr"],
    ),
    (
        "std::net::TcpStream::connect_timeout",
        &["stofn", "eitri", "draugr"],
    ),
    ("std::thread::JoinHandle::join", &["saman", "stund"]),
    ("std::sync::mpsc::Receiver::recv", &["saman", "stund"]),
    (
        "std::sync::mpsc::Receiver::recv_timeout",
        &["saman", "stund"],
    ),
];

/// The workspace's root: this crate is `crates/hub/eitri`.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .to_path_buf()
}

/// Every generated `clippy.toml` of the workspace: the folder's name and the text. The root's is the folder named by
/// `""`, and has no owner.
fn configs() -> Vec<(String, String)> {
    let root = root();
    let mut out = vec![(
        String::new(),
        fs::read_to_string(root.join("clippy.toml")).unwrap(),
    )];
    let mut folders = vec![root.join("app"), root.join("xtask")];
    for group in fs::read_dir(root.join("crates")).unwrap().flatten() {
        if group.path().is_dir() {
            folders.extend(
                fs::read_dir(group.path())
                    .unwrap()
                    .flatten()
                    .map(|e| e.path()),
            );
        }
    }
    for dir in folders {
        if let Ok(text) = fs::read_to_string(dir.join("clippy.toml")) {
            out.push((
                dir.file_name().unwrap().to_string_lossy().into_owned(),
                text,
            ));
        }
    }
    out
}

#[test]
fn every_crate_bans_each_blocking_call_but_the_crates_that_own_it() {
    let all = configs();
    assert!(
        all.len() > 80,
        "the generated files were not found: {}",
        all.len()
    );
    let mut wrong = Vec::new();
    for (folder, text) in &all {
        for (path, owners) in BANNED {
            let line = format!("{{ path = \"{path}\", reason = ");
            let banned = text.contains(&line);
            let owns = owners.contains(&folder.as_str());
            if banned == owns {
                wrong.push(format!(
                    "{}: `{path}` is {} there",
                    if folder.is_empty() {
                        "the root"
                    } else {
                        folder
                    },
                    if banned { "banned" } else { "not banned" }
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
