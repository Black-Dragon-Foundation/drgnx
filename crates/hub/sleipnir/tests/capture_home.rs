//! The user's global excludes reach the overlay through the real lookup: `capture()` finds `~/.gitconfig` by `HOME`,
//! although git itself runs with no global config. The test sets `HOME`, so it runs alone in its own binary.

#![cfg(feature = "sync")]

mod capture {
    use std::fs;
    use std::path::Path;

    use sleipnir::sync::capture::capture;

    fn user_git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
        let mut spec = sleipnir::tool::spec(
            Path::new("git"),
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

    // [D] pure (a temp HOME and repo, real git)
    #[test]
    fn a_globally_ignored_file_never_enters_the_overlay() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let t = t.path();
            let repo = t.join("repo");
            eitri::fs::create_dir(b, &repo).unwrap();
            user_git(b, &repo, &["init", "-q"]);
            eitri::replace_file(b, std::path::Path::new(&repo.join("a")), "a\n".as_bytes())
                .unwrap();
            user_git(b, &repo, &["add", "-A"]);
            user_git(b, &repo, &["commit", "-qm", "one"]);
            eitri::replace_file(
                b,
                std::path::Path::new(&repo.join("key.secret")),
                "hush\n".as_bytes(),
            )
            .unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&repo.join("kept")),
                "kept\n".as_bytes(),
            )
            .unwrap();

            let home = t.join("home");
            eitri::fs::create_dir(b, &home).unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&home.join("global-ignore")),
                "*.secret\n".as_bytes(),
            )
            .unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&home.join(".gitconfig")),
                "[core]\n\texcludesFile = ~/global-ignore\n".as_bytes(),
            )
            .unwrap();
            // SAFETY: this binary's only test, before any thread of ours runs
            unsafe {
                std::env::set_var(stig::HOME_VAR, &home);
                std::env::remove_var("GIT_CONFIG_GLOBAL");
                std::env::remove_var(stig::Xdg::Config.var());
            }

            let i = capture(b, &repo, &[]).unwrap();
            let paths: Vec<&[u8]> = i.manifest.iter().map(|e| e.path()).collect();
            assert_eq!(
                paths,
                vec![&b"kept"[..]],
                "key.secret is ignored by the user's ~/.gitconfig"
            );
        })
        .unwrap();
    }
}
