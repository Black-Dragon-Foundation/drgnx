//! `draugr::places`: the probes run and answer, and a trusted program is found only in the system's bin folders.
//!
//! test-pattern: process (P): each probe is a real `sh` that runs to its exit; the folders are temp folders.

use std::path::PathBuf;

use draugr::places;
use stig::places::{Place, Probe};

#[test]
fn a_probe_answers_its_stdout_and_none_on_failure() {
    saman::entry(|b| {
        let ok = Probe {
            place: Place::ManDir,
            program: "sh",
            args: &["-c", "echo /a/man:/b/man"],
        };
        assert_eq!(
            places::run_probe(b, &ok).as_deref(),
            Some("/a/man:/b/man\n")
        );
        let fails = Probe {
            args: &["-c", "exit 3"],
            ..ok
        };
        assert_eq!(places::run_probe(b, &fails), None);
        let missing = Probe {
            program: "no-such-program-for-a-probe",
            ..ok
        };
        assert_eq!(places::run_probe(b, &missing), None);
    })
    .unwrap();
}

#[test]
fn trusted_program_refuses_a_user_writable_file() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let git = dir.path().join("git");
        eitri::replace_file_mode(b, &git, b"#!/bin/sh\n", 0o777).unwrap();
        let e = places::trusted_program_in(b, &[dir.path().to_path_buf()], "git").unwrap_err();
        assert_eq!(e.kind(), villa::Kind::NotFound, "{e}");
        assert!(
            e.message().contains(&dir.path().display().to_string()),
            "names the folders it read: {e}"
        );
    })
    .unwrap();
}

#[test]
fn trusted_program_refuses_path_only() {
    saman::entry(|b| {
        // a `git` that a user could plant first in `PATH` is never looked up: a name is searched in the given folders only
        let planted = tempfile::tempdir().unwrap();
        eitri::replace_file_mode(b, &planted.path().join("git"), b"#!/bin/sh\n", 0o755).unwrap();
        let other = tempfile::tempdir().unwrap();
        let e = places::trusted_program_in(b, &[other.path().to_path_buf()], "git").unwrap_err();
        assert_eq!(e.kind(), villa::Kind::NotFound);
        let none = places::trusted_program_in(b, &[], "git").unwrap_err();
        assert_eq!(none.kind(), villa::Kind::NotFound);
        let unknown = places::trusted_program(b, "no-such-program-for-a-probe").unwrap_err();
        assert_eq!(unknown.kind(), villa::Kind::NotFound);
        // a name with a folder in it is not a name
        let sneaky =
            places::trusted_program_in(b, &[PathBuf::from(planted.path())], "../git").unwrap_err();
        assert_eq!(sneaky.kind(), villa::Kind::Invalid);
    })
    .unwrap();
}

#[test]
fn a_system_program_is_found_in_a_system_bin_folder() {
    saman::entry(|b| {
        let sh = places::trusted_program(b, "sh").unwrap();
        assert!(sh.is_absolute(), "{sh:?}");
        assert!(eitri::fs::is_file(b, &sh), "{sh:?}");
        assert_eq!(sh.file_name().unwrap(), "sh");
    })
    .unwrap();
}
