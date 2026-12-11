//! Nothing a job planted runs when sync touches its slot: every git command sleipnir's sync runs is hardened. A fake
//! `git` first on `PATH` records each command's arguments and `GIT_*` environment, then runs the real git. The test
//! process carries hostile `GIT_*` variables (a config that would start an fsmonitor program, another git dir) that
//! must never reach git.
//!
//! This file holds one test: it sets the process environment, so it runs alone in its own binary.

#![cfg(feature = "sync")]

mod git {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use sleipnir::sync::capture::{self, Entry};
    use sleipnir::sync::slot::{self, Blobs, Overlay, SlotFamily};

    struct DirBlobs(PathBuf);

    impl Blobs for DirBlobs {
        fn path(&self, sha256: &[u8; 32]) -> PathBuf {
            self.0.join(
                sha256
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
            )
        }
    }

    fn real_git(b: &saman::Blocking, dir: &Path, git: &Path, args: &[&str]) {
        let mut spec = sleipnir::tool::spec(
            b,
            git,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "init.defaultBranch=main",
            ],
            &[
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ],
        );
        spec.args.extend(args.iter().map(std::ffi::OsString::from));
        spec.cwd = Some(dir.to_path_buf());
        let out = draugr::run(b, spec, std::time::Duration::from_secs(120)).unwrap();
        assert!(out.status.success(), "{args:?}: {}", out.stderr_text());
    }

    fn script(b: &saman::Blocking, at: &Path, body: &str) {
        hlaup::write(b, at, body).unwrap();
    }

    // [D] pure (real git behind a recording fake; no clock, no other process waited on)
    #[test]
    fn every_command_is_hardened() {
        saman::entry(|b2| {
            let t = tempfile::tempdir().unwrap();
            let t = t.path();
            let path = std::env::var_os("PATH").unwrap();
            let git = std::env::split_paths(&path)
                .map(|d| d.join("git"))
                .find(|g| eitri::fs::is_file(b2, g))
                .expect("git on PATH");

            // the user's repository, made with the real git before anything hostile is set
            let repo = t.join("repo");
            eitri::fs::create_dir(b2, &repo).unwrap();
            real_git(b2, &repo, &git, &["init", "-q"]);
            eitri::replace_file(b2, std::path::Path::new(&repo.join("a")), "a\n".as_bytes())
                .unwrap();
            eitri::replace_file(
                b2,
                std::path::Path::new(&repo.join(".gitignore")),
                "cache/\n".as_bytes(),
            )
            .unwrap();
            real_git(b2, &repo, &git, &["add", "-A"]);
            real_git(b2, &repo, &git, &["commit", "-qm", "one"]);
            eitri::replace_file(
                b2,
                std::path::Path::new(&repo.join("a")),
                "a in the overlay\n".as_bytes(),
            )
            .unwrap();
            eitri::fs::create_dir(b2, repo.join("cache")).unwrap();
            eitri::replace_file(
                b2,
                std::path::Path::new(&repo.join("cache/x")),
                "x\n".as_bytes(),
            )
            .unwrap();
            let global = t.join("home/.gitconfig");
            eitri::fs::create_dir_all(b2, global.parent().unwrap()).unwrap();
            eitri::replace_file(
                b2,
                std::path::Path::new(&global),
                "[core]\n\texcludesFile = /dev/null\n".as_bytes(),
            )
            .unwrap();

            let bin = t.join("bin");
            eitri::fs::create_dir(b2, &bin).unwrap();
            let log = t.join("git.log");
            // the hardened git runs with a closed environment, so the wrapper carries its two paths itself
            script(
                b2,
                &bin.join("git"),
                &format!(
                    "#!/bin/sh\n{{ echo CALL; for a in \"$@\"; do printf 'ARG %s\\n' \"$a\"; done; \
                 env | grep '^GIT_' | sed 's/^/ENV /'; }} >> '{}'\n\
                 exec '{}' \"$@\"\n",
                    log.display(),
                    git.display()
                ),
            );
            let marker = t.join("marker");
            let monitor = t.join("monitor.sh");
            script(
                b2,
                &monitor,
                &format!("#!/bin/sh\necho ran >> '{}'\n", marker.display()),
            );
            let mut search = vec![bin.clone()];
            search.extend(std::env::split_paths(&path));
            // SAFETY: this binary's only test, before any thread of ours runs
            unsafe {
                std::env::set_var("PATH", std::env::join_paths(search).unwrap());
                std::env::set_var(stig::HOME_VAR, t.join("home"));
                std::env::set_var("GIT_DIR", t.join("not-ours"));
                std::env::set_var("GIT_WORK_TREE", t.join("not-ours"));
                std::env::set_var("GIT_CONFIG_COUNT", "1");
                std::env::set_var("GIT_CONFIG_KEY_0", "core.fsmonitor");
                std::env::set_var("GIT_CONFIG_VALUE_0", &monitor);
                std::env::set_var(
                    "GIT_CONFIG_PARAMETERS",
                    format!("'core.fsmonitor'='{}'", monitor.display()),
                );
            }

            let i = capture::capture(b2, &repo, &[PathBuf::from("cache")]).unwrap();
            let blobs = t.join("blobs");
            eitri::fs::create_dir(b2, &blobs).unwrap();
            for e in i.manifest.iter().chain(&i.extras) {
                if let Entry::File { path, sha256, .. } = e {
                    let b = DirBlobs(blobs.clone()).path(sha256);
                    eitri::fs::copy(b2, repo.join(OsStr::from_bytes(path)), b).unwrap();
                }
            }
            let key = SlotFamily {
                project: "p".into(),
                trust: forseti::JobTrust::Private,
                toolchain: "t".into(),
                cone: String::new(),
                role: forseti::Role::Author,
            };
            let p = slot::paths(&t.join("runner"), &key, 0);
            let store = DirBlobs(blobs);
            slot::update(
                b2,
                &p,
                &repo.join(".git"),
                &i.commit,
                &Overlay::of(&i, &store),
            )
            .unwrap();
            slot::update(
                b2,
                &p,
                &repo.join(".git"),
                &i.commit,
                &Overlay::of(&i, &store),
            )
            .unwrap();
            assert_eq!(
                eitri::fs::read(b2, p.slot.join("a")).unwrap(),
                b"a in the overlay\n"
            );
            assert_eq!(eitri::fs::read(b2, p.slot.join("cache/x")).unwrap(), b"x\n");

            let text =
                eitri::read_string(b2, std::path::Path::new(&log), eitri::SMALL_FILE).unwrap();
            let calls: Vec<&str> = text.split("CALL\n").filter(|c| !c.is_empty()).collect();
            assert!(
                calls.len() >= 10,
                "capture and two updates ran {} git commands",
                calls.len()
            );
            for call in &calls {
                let args: Vec<&str> = call
                    .lines()
                    .filter_map(|l| l.strip_prefix("ARG "))
                    .collect();
                let env: Vec<&str> = call
                    .lines()
                    .filter_map(|l| l.strip_prefix("ENV "))
                    .collect();
                assert_eq!(
                    args[..6],
                    [
                        "-c",
                        "core.hooksPath=/dev/null",
                        "-c",
                        "core.fsmonitor=false",
                        "-c",
                        "transfer.fsckObjects=true"
                    ],
                    "{call}"
                );
                assert!(env.contains(&"GIT_CONFIG_NOSYSTEM=1"), "{call}");
                assert!(env.contains(&"GIT_CONFIG_GLOBAL=/dev/null"), "{call}");
                let dir = env
                    .iter()
                    .find_map(|e| e.strip_prefix("GIT_DIR="))
                    .expect("GIT_DIR is always set");
                assert!(!dir.contains("not-ours"), "{call}");
                for name in env.iter().map(|e| e.split('=').next().unwrap()) {
                    assert!(
                        [
                            "GIT_DIR",
                            "GIT_CONFIG_NOSYSTEM",
                            "GIT_CONFIG_GLOBAL",
                            "GIT_TERMINAL_PROMPT",
                            "GIT_INDEX_FILE"
                        ]
                        .contains(&name),
                        "{name} reached git: {call}"
                    );
                }
                if args
                    .iter()
                    .any(|a| ["read-tree", "update-index", "diff", "ls-files"].contains(a))
                {
                    assert!(args.iter().any(|a| a.starts_with("--work-tree=")), "{call}");
                }
            }
            assert!(
                !eitri::fs::present(b2, &marker),
                "an inherited config started a program"
            );
        })
        .unwrap();
    }
}
