use hrafn::{Class, Config, CoverageError, GitCli, Lang, Listed, coverage, list};
use std::collections::HashMap;
use std::path::Path;

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    crate::gitfx::git(b, dir, args);
}

/// A repository in a temp dir, built from a manifest of (path, content); everything is added to the index. The temp dir
/// is under the real path of the system's: `list` refuses a root with a link in its path, as the hub never gives it one
/// (it canonicalizes the root first), and macOS's temp dir is under /var, a link to /private/var.
fn repo(b: &saman::Blocking, manifest: &[(&str, &str)]) -> tempfile::TempDir {
    let dir =
        tempfile::tempdir_in(eitri::fs::canonicalize(b, std::env::temp_dir()).unwrap()).unwrap();
    git(b, dir.path(), &["init", "-q"]);
    for (p, c) in manifest {
        let f = dir.path().join(p);
        eitri::fs::create_dir_all(b, f.parent().unwrap()).unwrap();
        eitri::replace_file(b, &f, c.as_bytes()).unwrap();
    }
    git(b, dir.path(), &["add", "-A"]);
    dir
}

fn all(_: &saman::Blocking, _: &str) -> bool {
    true
}

fn paths(l: &[Listed]) -> Vec<&str> {
    l.iter().map(|x| x.path.as_str()).collect()
}

/// The paths listed with their content parsed, or (PARSED false) listed unparsed, for the exact modes.
fn parsed_paths(l: &[Listed], parsed: bool) -> Vec<&str> {
    l.iter()
        .filter(|x| x.parsed == parsed)
        .map(|x| x.path.as_str())
        .collect()
}

fn run(b: &saman::Blocking, dir: &Path, cfg: &Config) -> std::io::Result<Vec<Listed>> {
    list(b, dir, &GitCli, cfg, &all)
}

/// What a search says it did not read: rule-left files, and for a chosen folder or name the dot and gitignored ones.
/// A file on the deny list or with a secret-looking name changes nothing in it.
#[test]
fn left_out_says_nothing_of_a_private_file() {
    use hrafn::files::{LeftOut, Looked, PathGlobs, left_out};
    saman::block_on_current(async {
        crate::on_class(|b| {
            let deny = |_: &saman::Blocking, p: &str| p != "private.lock" && p != "sub/.private";
            let ask = |dir: &Path, path: Option<&str>, named: &[&str], nothing: bool| {
                let globs: Vec<String> = path.iter().map(|p| (*p).to_owned()).collect();
                let paths = PathGlobs::new(&globs, &[]);
                let named: Vec<String> = named.iter().map(|n| (*n).to_owned()).collect();
                let asked = Looked {
                    paths: &paths,
                    named: &named,
                    nothing,
                    include_ignored: false,
                    ignored_dir: &|b, n| hrafn::is_ignored_dir(b, dir, Path::new(n)),
                };
                left_out(b, dir, &GitCli, &Config::default(), &deny, &asked).unwrap()
            };
            let none = LeftOut::default();
            let rules = LeftOut {
                rules: true,
                ignored: false,
            };
            let ignored = LeftOut {
                rules: false,
                ignored: true,
            };
            let private = repo(
                b,
                &[
                    ("a.rs", "fn a() {}\n"),
                    (".gitignore", "build/\n"),
                    ("private.lock", "x\n"),
                    ("sub/.env", "x\n"),
                    ("sub/.private", "x\n"),
                    ("sub/a.rs", "fn a() {}\n"),
                ],
            );
            let d = private.path();
            assert_eq!(ask(d, None, &[], true), none);
            assert_eq!(ask(d, Some("sub/"), &[], true), none);
            for name in ["private.lock", "sub/.env", "sub/.private", "gone.lock"] {
                assert_eq!(ask(d, Some(name), &[name], true), none, "{name}");
            }
            eitri::replace_file(b, &d.join("Cargo.lock"), b"x\n").unwrap();
            eitri::fs::create_dir_all(b, d.join("build")).unwrap();
            eitri::replace_file(b, &d.join("build/out.txt"), b"x\n").unwrap();
            assert_eq!(ask(d, None, &[], true), rules);
            // a hit: only what the caller names is looked at
            assert_eq!(ask(d, None, &[], false), none);
            assert_eq!(ask(d, Some("Cargo.lock"), &["Cargo.lock"], false), rules);
            assert_eq!(ask(d, Some("sub/"), &[], true), none);
            assert_eq!(
                ask(d, Some("build/out.txt"), &["build/out.txt"], true),
                ignored
            );
            assert_eq!(ask(d, Some("build"), &["build"], true), ignored);
            assert_eq!(ask(d, Some(".gitignore"), &[".gitignore"], true), ignored);
        })
        .await;
    });
}

/// Task 36 Wave B. The globs a query narrows its files with: include, exclude, comma lists, the depth rules.
#[test]
fn path_globs_include_exclude_and_comma_lists() {
    use hrafn::files::PathGlobs;
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let none = PathGlobs::new(&[], &[]);
    assert!(none.is_empty() && none.allows("any/file.rs"));
    // a glob without a slash matches at any depth
    let rs = PathGlobs::new(&s(&["*.rs"]), &[]);
    assert!(!rs.is_empty());
    assert!(rs.allows("a.rs") && rs.allows("src/deep/b.rs"));
    assert!(!rs.allows("src/b.el"));
    // a trailing slash is everything below; include and exclude together
    let both = PathGlobs::new(&s(&["src/"]), &s(&["src/gen/", "*.md"]));
    assert!(both.allows("src/a.rs"));
    assert!(!both.allows("src/gen/b.rs"), "excluded below src/gen/");
    assert!(!both.allows("src/notes.md"), "excluded by *.md");
    assert!(!both.allows("tests/a.rs"), "not under an include");
    // one string holds several globs
    let list = PathGlobs::new(&s(&["core/*.el, tests/"]), &[]);
    assert!(list.allows("core/hub.el") && list.allows("tests/x/y.rs"));
    assert!(!list.allows("core/sub/hub.el"), "* stays in one component");
    // braces are alternatives, with `**` and without, and their commas separate no globs
    let two = PathGlobs::new(&s(&["{crates,docs}/**"]), &[]);
    assert!(two.allows("crates/a.rs") && two.allows("docs/x/b.md"));
    assert!(!two.allows("test/a.rs"));
    let three = PathGlobs::new(&s(&["{crates,test,docs}/**"]), &[]);
    assert!(three.allows("crates/a.rs") && three.allows("test/a.rs") && three.allows("docs/b.md"));
    let names = PathGlobs::new(
        &s(&["docs/{develop,guide,nothing}.md, {app/**,crates/ui/**}"]),
        &[],
    );
    assert!(names.allows("docs/develop.md") && names.allows("docs/guide.md"));
    assert!(names.allows("app/src/a.rs") && names.allows("crates/ui/b.rs"));
    assert!(!names.allows("docs/other.md") && !names.allows("crates/hub/c.rs"));
    assert_eq!(
        hrafn::files::globs_of("a/{b,c{d,e}}/{f}, g"),
        ["a/b/{f}", "a/cd/{f}", "a/ce/{f}", "g"]
    );
    // only an exclude: everything else stays
    let ex = PathGlobs::new(&[], &s(&["tests/"]));
    assert!(ex.allows("src/a.rs") && !ex.allows("tests/a.rs"));
}

#[test]
fn lists_el_and_shebang_script() {
    saman::entry(|b| {
        let d = repo(
            b,
            &[
                ("core/a.el", "(defun a ())\n"),
                ("bin/tool", "#!/usr/bin/env bash\necho hi\n"),
                ("LICENSE", "text\n"),
                ("src/lib.rs", "fn f() {}\n"),
                (".hidden/x.el", "x\n"),
                (".env", "K=v\n"),
                ("keys/server.pem", "k\n"),
                ("app/secrets.txt", "s\n"),
                ("blob.bin", "a\0b"),
            ],
        );
        let l = run(b, d.path(), &Config::default()).unwrap();
        // (LICENSE is a licence text: ignored by the built-in rules)
        // (`app/secrets.txt` is notes: a name with the word "secret" hides nothing, only the content or a key's name does)
        assert_eq!(
            parsed_paths(&l, true),
            ["app/secrets.txt", "bin/tool", "core/a.el", "src/lib.rs"]
        );
        // dot paths, the names of secret files and binary files: listed by their blob alone, for the exact modes
        assert_eq!(
            parsed_paths(&l, false),
            [".env", ".hidden/x.el", "blob.bin", "keys/server.pem"]
        );
        assert!(
            l.iter()
                .all(|x| x.parsed || (!x.embed && x.digest.is_none()))
        );
        let by = |p: &str| l.iter().find(|x| x.path == p).unwrap();
        assert_eq!(by("bin/tool").lang, Lang::parse("shell"));
        assert_eq!(by("core/a.el").lang, Lang::parse("elisp"));
        assert_eq!(by("src/lib.rs").lang, Lang::RUST);
        assert_eq!(by("core/a.el").blob.len(), 40);
    })
    .unwrap();
}

/// B1, decision 2. The tool dot folders (`.drgnx`, `.githooks`, `.cargo`) are listed and parsed, at any depth; every other
/// dot path stays listed unparsed.
#[test]
fn the_tool_dot_folders_are_parsed_and_other_dot_paths_are_not() {
    saman::entry(|b| {
        let d = repo(
            b,
            &[
                ("a.rs", "fn a() {}\n"),
                (".drgnx/search.toml", "ignore = [\"zzz.rs\"]\n"),
                (".githooks/pre-commit", "#!/bin/sh\necho hi\n"),
                (".cargo/config.toml", "[build]\njobs = 2\n"),
                ("crates/x/.cargo/config.toml", "[net]\nretry = 1\n"),
                (".github/ci.yml", "on: push\n"),
                (".hidden/x.rs", "fn x() {}\n"),
            ],
        );
        let l = run(b, d.path(), &Config::default()).unwrap();
        assert_eq!(
            parsed_paths(&l, true),
            [
                ".cargo/config.toml",
                ".drgnx/search.toml",
                ".githooks/pre-commit",
                "a.rs",
                "crates/x/.cargo/config.toml"
            ]
        );
        assert_eq!(parsed_paths(&l, false), [".github/ci.yml", ".hidden/x.rs"]);
        // an agent's admission shows the tool folders without `include_ignored`, and not the others
        use hrafn::files::{Caller, visible_name};
        for p in [
            ".drgnx/search.toml",
            ".githooks/pre-commit",
            ".cargo/config.toml",
        ] {
            assert!(visible_name(p, false, Caller::Agent), "{p}");
        }
        for p in [".github/ci.yml", ".hidden/x.rs", ".git/config"] {
            assert!(!visible_name(p, false, Caller::Agent), "{p}");
        }
    })
    .unwrap();
}

/// B1, decision 3 (with the manager's correction). Names that hide a file whatever its content: the user's own deny list
/// (`.env` forms, `*.env`, `*.pem`, `*.key`, private key names without `.pub`, `.ssh/`, `.aws/credentials`) and the key-store
/// types. A name with the word "secret" or "credential" in it (code, notes) hides nothing.
#[test]
fn a_secret_name_hides_a_file_with_harmless_content_and_a_word_in_a_name_does_not() {
    use hrafn::files::{Caller, visible_name};
    let hidden = [
        ".env",
        ".env.local",
        "app/.env.prod.local",
        "secrets.env",
        ".local.env",
        "ci/x.secrets.env",
        "k.pem",
        "keys/k.key",
        "id_rsa",
        "home/id_ed25519",
        "id_ecdsa",
        ".ssh/config",
        ".aws/credentials",
        "store/s.p12",
        "store/s.pfx",
        "store/s.kdbx",
        "store/s.keystore",
        "store/s.jks",
        "store/s.gpg",
    ];
    for p in hidden {
        assert!(!visible_name(p, true, Caller::Agent), "{p} is hidden");
        assert!(!visible_name(p, false, Caller::Agent), "{p} is hidden");
    }
    let shown = [
        "id_rsa.pub",
        "crates/runstav/src/secrets.rs",
        "src/secret_key.rs",
        "notes/credentials.md",
        "app/secrets.txt",
        "docs/environment.md",
        "src/env.rs",
    ];
    for p in shown {
        assert!(visible_name(p, false, Caller::Agent), "{p} is shown");
    }
    saman::entry(|b| {
        let d = repo(
            b,
            &[
                ("src/secret_key.rs", "pub fn k() {}\n"),
                ("app/secrets.txt", "notes\n"),
                ("id_rsa.pub", "ssh-ed25519 AAAA host\n"),
                ("secrets.env", "x=1\n"),
                ("keys/k.key", "x=1\n"),
            ],
        );
        let l = run(b, d.path(), &Config::default()).unwrap();
        assert_eq!(
            parsed_paths(&l, true),
            ["app/secrets.txt", "id_rsa.pub", "src/secret_key.rs"]
        );
        assert_eq!(parsed_paths(&l, false), ["keys/k.key", "secrets.env"]);
    })
    .unwrap();
}

/// The text of a private key block with a body, a GitHub token and an AWS key id, built here so that no scanner finds a
/// secret-shaped text in the tree. All are fake.
fn fake_secrets() -> [(&'static str, String); 3] {
    let pem = format!(
        "-----BEGIN {k} KEY-----\n{body}\n-----END {k} KEY-----\n",
        k = "RSA PRIVATE",
        body = "QUJD".repeat(16)
    );
    let token = format!("TOKEN=gh{}_{}\n", "p", "a1".repeat(18));
    let aws = format!("key = {}{}\n", "AKI", "AIOSFODNN7EXAMPLE");
    [("pem", pem), ("token", token), ("aws", aws)]
}

/// B1, decision 3. A file whose content holds a private key block, a token or a cloud key id is not listed at all, under
/// any name; text that only talks about such a key is listed.
#[test]
fn a_file_with_secret_content_is_not_listed_under_any_name() {
    for (what, text) in fake_secrets() {
        assert!(
            hrafn::files::secret_content(text.as_bytes()),
            "{what} is secret content"
        );
    }
    let talk = format!(
        "the header -----{} PRIVATE KEY----- starts a key block\n",
        "BEGIN"
    );
    assert!(!hrafn::files::secret_content(talk.as_bytes()));
    assert!(!hrafn::files::secret_content(b"fn main() {}\n"));
    saman::entry(|b| {
        let mut manifest: Vec<(String, String)> = fake_secrets()
            .into_iter()
            .map(|(what, text)| (format!("notes/{what}.txt"), text))
            .collect();
        manifest.push(("src/lib.rs".into(), "fn f() {}\n".into()));
        manifest.push(("docs/keys.md".into(), talk));
        let m: Vec<(&str, &str)> = manifest
            .iter()
            .map(|(p, c)| (p.as_str(), c.as_str()))
            .collect();
        let d = repo(b, &m);
        let l = run(b, d.path(), &Config::default()).unwrap();
        assert_eq!(paths(&l), ["docs/keys.md", "src/lib.rs"], "{l:?}");
    })
    .unwrap();
}

#[test]
fn nested_repo_left_out() {
    saman::entry(|b| {
        let d = repo(b, &[("a.el", "a\n")]);
        let inner = d.path().join("vendor/inner");
        eitri::fs::create_dir_all(b, &inner).unwrap();
        git(b, &inner, &["init", "-q"]);
        eitri::replace_file(b, &inner.join("b.el"), b"b\n").unwrap();
        let l = run(b, d.path(), &Config::default()).unwrap();
        assert_eq!(paths(&l), ["a.el"]);
    })
    .unwrap();
}

#[test]
fn generated_marked_not_dropped() {
    saman::entry(|b| {
        let d = repo(
            b,
            &[
                ("a.el", "(defun a ())\n"),
                ("x-autoloads.el", "(x)\n"),
                ("Cargo.lock", "lock\n"),
                ("b.el", ";; Generated by tool\n(b)\n"),
                ("c.el", ";; DO NOT EDIT\n(c)\n"),
                ("d.el", "(d)\n"),
                (
                    ".gitattributes",
                    "d.el linguist-generated\nvend/* linguist-vendored\n",
                ),
                ("vend/v.el", "(v)\n"),
                ("app.min.js", "x\n"),
            ],
        );
        let l = run(b, d.path(), &Config::default()).unwrap();
        let marks: Vec<(&str, bool)> = l
            .iter()
            .filter(|x| x.parsed)
            .map(|x| (x.path.as_str(), x.generated))
            .collect();
        // a marker in the file or a generated name is a mark; what `.gitattributes` calls generated or vendored is listed
        // unparsed (d.el, vend/v.el); a lock file and a minified file are ignored by the built-in rules (Cargo.lock,
        // app.min.js)
        assert_eq!(
            parsed_paths(&l, false),
            [".gitattributes", "d.el", "vend/v.el"]
        );
        assert_eq!(
            marks,
            [
                ("a.el", false),
                ("b.el", true),
                ("c.el", true),
                ("x-autoloads.el", true),
            ]
        );
    })
    .unwrap();
}

#[test]
fn no_embed_lists_the_file_without_embedding() {
    saman::entry(|b| {
        let d = repo(b, &[("a.el", "(a)\n"), ("data/big.json", "{}\n")]);
        let cfg = Config {
            user: hrafn::rules::RuleSet {
                no_embed: vec!["*.json".into()],
                ..Default::default()
            },
            ..Config::default()
        };
        let l = run(b, d.path(), &cfg).unwrap();
        let rows: Vec<(&str, bool)> = l.iter().map(|x| (x.path.as_str(), x.embed)).collect();
        assert_eq!(rows, [("a.el", true), ("data/big.json", false)]);
    })
    .unwrap();
}

#[test]
fn denied_path_never_listed() {
    saman::entry(|b| {
        let d = repo(b, &[("a.el", "a\n"), ("private/b.el", "b\n")]);
        let l = list(
            b,
            d.path(),
            &GitCli,
            &Config::default(),
            &|_: &saman::Blocking, p: &str| !p.starts_with("private/"),
        )
        .unwrap();
        assert_eq!(paths(&l), ["a.el"]);
    })
    .unwrap();
}

#[test]
fn include_exclude_globs_narrow_the_list() {
    saman::entry(|b| {
        let d = repo(
            b,
            &[
                ("a.el", "a\n"),
                ("sub/b.el", "b\n"),
                ("sub/deep/c.el", "c\n"),
                ("notes.md", "n\n"),
                ("lib/v.el", "v\n"),
                ("README", "r\n"),
            ],
        );
        let cfg = |inc: &[&str], exc: &[&str]| Config {
            user: hrafn::rules::RuleSet {
                include: inc.iter().map(|s| s.to_string()).collect(),
                ignore: exc.iter().map(|s| s.to_string()).collect(),
                no_embed: vec![],
            },
            off: false,
        };
        let p = |c: Config| {
            paths(&run(b, d.path(), &c).unwrap())
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        };
        // no slash: any depth
        assert_eq!(
            p(cfg(&["*.el"], &[])),
            ["a.el", "lib/v.el", "sub/b.el", "sub/deep/c.el"]
        );
        // a trailing slash: everything below
        assert_eq!(
            p(cfg(&["*.el"], &["lib/"])),
            ["a.el", "sub/b.el", "sub/deep/c.el"]
        );
        // `*` stays in a component, `**/` crosses directories
        assert_eq!(p(cfg(&["sub/*.el"], &[])), ["sub/b.el"]);
        assert_eq!(p(cfg(&["sub/**/*.el"], &[])), ["sub/b.el", "sub/deep/c.el"]);
        assert_eq!(p(cfg(&["sub/**"], &["**/deep/**"])), ["sub/b.el"]);
        assert_eq!(p(cfg(&[], &["*.el", "*.md"])), ["README"]);
        // it only narrows: a dot file stays unparsed whatever is included
        let d2 = repo(b, &[(".x.el", "x\n"), ("y.el", "y\n")]);
        assert_eq!(
            parsed_paths(&run(b, d2.path(), &cfg(&["*.el"], &[])).unwrap(), true),
            ["y.el"]
        );
    })
    .unwrap();
}

#[test]
fn off_lists_nothing() {
    saman::entry(|b| {
        let d = repo(b, &[("a.el", "a\n")]);
        let cfg = Config {
            off: true,
            ..Config::default()
        };
        assert!(run(b, d.path(), &cfg).unwrap().is_empty());
    })
    .unwrap();
}

#[test]
fn fifo_and_symlink_never_listed() {
    saman::entry(|b| {
        let d = repo(b, &[("a.el", "a\n"), ("target.el", "t\n")]);
        eitri::fs::symlink(b, "target.el", d.path().join("link.el")).unwrap();
        let pipe = d.path().join("pipe.el");
        let st = crate::gitfx::run(
            b,
            "mkfifo",
            None,
            &[&pipe.to_string_lossy()],
            &[],
            Vec::new(),
        );
        assert!(st.status.success());
        let l = run(b, d.path(), &Config::default()).unwrap();
        assert_eq!(paths(&l), ["a.el", "target.el"]);
    })
    .unwrap();
}

#[test]
fn uncommitted_edit_changes_blob() {
    saman::entry(|b| {
        let d = repo(b, &[("a.el", "one\n")]);
        git(
            b,
            d.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "m",
            ],
        );
        let before = run(b, d.path(), &Config::default()).unwrap()[0]
            .blob
            .clone();
        eitri::replace_file(b, &d.path().join("a.el"), b"two\n").unwrap();
        let after = run(b, d.path(), &Config::default()).unwrap()[0]
            .blob
            .clone();
        assert_ne!(before, after);
    })
    .unwrap();
}

/// GitCli, recording the paths each `blobs` call hashed.
struct Hashes(std::cell::RefCell<Vec<Vec<String>>>);

impl hrafn::Git for Hashes {
    fn ls_files(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<Vec<String>> {
        GitCli.ls_files(b, root)
    }
    fn ignored(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<Vec<String>> {
        GitCli.ignored(b, root)
    }
    fn blobs(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> std::io::Result<Vec<String>> {
        self.0.borrow_mut().push(paths.to_vec());
        GitCli.blobs(b, root, paths)
    }
    fn head(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<String> {
        GitCli.head(b, root)
    }
    fn nested(&self, b: &saman::Blocking, root: &Path) -> std::io::Result<Vec<String>> {
        GitCli.nested(b, root)
    }
    fn generated(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> std::io::Result<Vec<String>> {
        GitCli.generated(b, root, paths)
    }
    fn history(
        &self,
        b: &saman::Blocking,
        root: &Path,
        limit: usize,
    ) -> std::io::Result<Vec<hrafn::Commit>> {
        GitCli.history(b, root, limit)
    }
    fn show(
        &self,
        b: &saman::Blocking,
        root: &Path,
        rev: &str,
        path: &str,
    ) -> std::io::Result<Vec<u8>> {
        GitCli.show(b, root, rev, path)
    }
}

/// Sets FILE's modification time back to 2001 (a file changed this moment is read again on every listing); its
/// status-change time still moves, so a backdated edit is seen.
fn backdate(b: &saman::Blocking, file: &Path) {
    let then = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    eitri::open_lock(b, file, 0o600)
        .unwrap()
        .set_modified(then)
        .unwrap();
}

#[test]
fn a_second_listing_hashes_only_what_changed() {
    saman::entry(|b| {
        let d = repo(
            b,
            &[
                ("a.el", ";; DO NOT EDIT\na\n"),
                ("b.el", "b\n"),
                ("c.rs", "fn c() {}\n"),
                (".gitattributes", "x.el linguist-generated\n"),
            ],
        );
        let file = |p: &str| d.path().join(p);
        for p in ["a.el", "b.el", "c.rs", ".gitattributes"] {
            backdate(b, &file(p));
        }
        let git = Hashes(Default::default());
        let mut snap = hrafn::files::Snapshot::default();
        let mut list_again = || {
            git.0.borrow_mut().clear();
            let kinds = hrafn::chunk::Kinds::opened();
            let l = hrafn::files::list_with(
                b,
                d.path(),
                &git,
                &Config::default(),
                &all,
                kinds,
                &mut snap,
            )
            .unwrap()
            .files;
            assert_eq!(
                l,
                run(b, d.path(), &Config::default()).unwrap(),
                "the same list as a cold one"
            );
            let hashed: Vec<String> = git.0.borrow().concat();
            (l, hashed)
        };
        let (l, hashed) = list_again();
        // `.gitattributes` is a dot path: listed unparsed, by its blob
        assert_eq!(hashed, [".gitattributes", "a.el", "b.el", "c.rs"]);
        assert!(!l[0].parsed && l[1].generated && !l[2].generated);
        assert!(list_again().1.is_empty(), "nothing changed, nothing hashed");
        eitri::replace_file(b, &file("b.el"), b"b two\n").unwrap();
        backdate(b, &file("b.el"));
        assert_eq!(list_again().1, ["b.el"]);
        assert!(list_again().1.is_empty());
        // a file written this moment: its time cannot tell a later write in the same tick, so it is read every time
        eitri::replace_file(b, &file("d.el"), b"d\n").unwrap();
        assert_eq!(list_again().1, ["d.el"]);
        assert_eq!(list_again().1, ["d.el"]);
        backdate(b, &file("d.el"));
        assert_eq!(list_again().1, ["d.el"]);
        assert!(list_again().1.is_empty());
        eitri::fs::remove_file(b, file("a.el")).unwrap();
        let (l, hashed) = list_again();
        assert_eq!(
            (paths(&l), hashed.len()),
            (vec![".gitattributes", "b.el", "c.rs", "d.el"], 0)
        );
        // .gitattributes moves the attributes and the clean filters a blob goes through: everything is read again
        eitri::replace_file(b, &file(".gitattributes"), b"c.rs linguist-generated\n").unwrap();
        backdate(b, &file(".gitattributes"));
        let (l, hashed) = list_again();
        // (c.rs is now listed unparsed: the attribute marks it generated)
        assert_eq!(hashed, [".gitattributes", "b.el", "c.rs", "d.el"]);
        assert_eq!(paths(&l), [".gitattributes", "b.el", "c.rs", "d.el"]);
        assert!(!l[2].parsed);
    })
    .unwrap();
}

fn listed(path: &str, class: Class, size: u64) -> Listed {
    Listed {
        path: path.into(),
        blob: "b".into(),
        class,
        lang: Lang::TEXT,
        generated: false,
        embed: true,
        size,
        digest: None,
        parsed: true,
    }
}

#[test]
fn coverage_flags_class_with_no_chunks() {
    let l = vec![
        listed("a.el", Class::Code, 5),
        listed("t/x.el", Class::Test, 5),
    ];
    let c = HashMap::from([("a.el".to_string(), 2u32)]);
    let e = coverage(&l, &c);
    assert!(e.contains(&CoverageError::ClassWithNoChunks(Class::Test)));
    assert!(!e.contains(&CoverageError::ClassWithNoChunks(Class::Code)));
    // a class with no files is not an error
    assert!(!e.contains(&CoverageError::ClassWithNoChunks(Class::Docs)));
}

#[test]
fn coverage_flags_nonempty_file_without_chunks() {
    let l = vec![
        listed("a.el", Class::Code, 5),
        listed("b.el", Class::Code, 5),
        listed("empty.el", Class::Code, 0),
    ];
    let c = HashMap::from([("a.el".to_string(), 1u32)]);
    assert_eq!(
        coverage(&l, &c),
        vec![CoverageError::FileWithoutChunks("b.el".into())]
    );
}

#[test]
fn a_git_call_that_fails_is_an_error_naming_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir_in(eitri::fs::canonicalize(b, std::env::temp_dir()).unwrap())
            .unwrap();
        let e = hrafn::files::ignored_dirs(b, &d.path().join("not-a-repository")).unwrap_err();
        assert!(e.to_string().contains("git ls-files"), "{e}");
    })
    .unwrap();
}
