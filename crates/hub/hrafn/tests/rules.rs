//! The three layers of include, ignore and no-embed rules (`hrafn::rules`) and how the file list and the index apply
//! them.
//!
//! test-pattern: pure (D): rules are data, git runs to its exit, nothing here has a clock.

use hrafn::files::{self, Config, Snapshot};
use hrafn::rules::{Decision, Layer, List, RuleSet, Rules, Verdict, builtin_rules};
use hrafn::{CodeStore, GitCli, Listed, list, missing, refresh};
use std::path::Path;

fn set(include: &[&str], ignore: &[&str], no_embed: &[&str]) -> RuleSet {
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect();
    RuleSet {
        include: v(include),
        ignore: v(ignore),
        no_embed: v(no_embed),
    }
}

fn allow_all(_: &saman::Blocking, _: &str) -> bool {
    true
}

fn decide(r: &Rules, path: &str) -> Decision {
    saman::entry(|b| r.decide(b, path, &allow_all)).unwrap()
}

/// Catches: a refusal of `.drgnx/search.toml` that does not say where to look or what to write there, and one that shows
/// what the file holds.
#[test]
fn a_rules_file_that_does_not_read_names_its_line_and_the_repair_and_quotes_nothing() {
    for (text, line, repair) in [
        ("ignore = [\"a\"]\nhunter2 hunter2\n", 2, "not TOML"),
        ("\n\nhunter2 = [\"a\"]\n", 3, "take the other key out"),
        ("\nignore = \"hunter2\"\n", 2, "a list of strings"),
        ("ignore = [\n  \"a\",\n  7,\n]\n", 3, "a string in quotes"),
    ] {
        let why = hrafn::rules::parse_toml(text).unwrap_err().to_string();
        assert!(why.contains(&format!("line {line}: ")), "{why}");
        assert!(why.contains(repair), "{why}");
        assert!(!why.contains("hunter2"), "{why}");
    }
}

fn none() -> RuleSet {
    RuleSet::default()
}

/// The `(verdict, layer)` of a decision.
fn vl(d: &Decision) -> (Verdict, Layer) {
    (d.verdict, d.layer)
}

#[test]
fn later_layer_wins() {
    let builtin = set(&[], &["*.gen"], &[]);
    let repo = set(&[], &["!*.gen"], &[]);
    let user = set(&[], &["a.gen"], &[]);
    let r = Rules::new(&builtin, &repo, &user, &[]);
    // the repo takes `*.gen` back from the built-in list, the user's own line ignores one of them again
    let b = decide(&r, "b.gen");
    assert_eq!(vl(&b), (Verdict::Index, Layer::Repo), "{b:?}");
    assert_eq!(b.rule.as_deref(), Some("!*.gen"));
    assert_eq!(b.list, List::Ignore);
    let a = decide(&r, "a.gen");
    assert_eq!(vl(&a), (Verdict::Ignored, Layer::User), "{a:?}");
    assert_eq!(a.rule.as_deref(), Some("a.gen"));
    // without the user's layer the repo's re-include stands
    let r = Rules::new(&builtin, &repo, &none(), &[]);
    assert_eq!(vl(&decide(&r, "a.gen")), (Verdict::Index, Layer::Repo));
    // without the repo's, the built-in one does
    let r = Rules::new(&builtin, &none(), &none(), &[]);
    assert_eq!(vl(&decide(&r, "a.gen")), (Verdict::Ignored, Layer::Builtin));
    // within a layer the last matching line wins
    let r = Rules::new(
        &none(),
        &set(&[], &["*.x", "!a.x", "a.x"], &[]),
        &none(),
        &[],
    );
    assert_eq!(decide(&r, "a.x").verdict, Verdict::Ignored);
    let r = Rules::new(
        &none(),
        &set(&[], &["*.x", "a.x", "!a.x"], &[]),
        &none(),
        &[],
    );
    assert_eq!(decide(&r, "a.x").verdict, Verdict::Index);
}

#[test]
fn negation_reincludes() {
    let repo = set(&[], &["!crates/x/golden/keep.rs"], &[]);
    let r = Rules::new(&builtin_rules(), &repo, &none(), &[]);
    let keep = decide(&r, "crates/x/golden/keep.rs");
    assert_eq!(vl(&keep), (Verdict::Index, Layer::Repo), "{keep:?}");
    let other = decide(&r, "crates/x/golden/other.rs");
    assert_eq!(vl(&other), (Verdict::Ignored, Layer::Builtin), "{other:?}");
    assert_eq!(other.rule.as_deref(), Some("**/golden/**"));
    assert_eq!(other.list, List::Ignore);
}

#[test]
fn include_is_an_allowlist() {
    let repo = set(&["src/**", "*.md"], &["src/gen/**"], &[]);
    let r = Rules::new(&none(), &repo, &none(), &[]);
    assert_eq!(decide(&r, "src/a.rs").verdict, Verdict::Index);
    assert_eq!(decide(&r, "README.md").verdict, Verdict::Index);
    let out = decide(&r, "docs/a.txt");
    assert_eq!(
        (out.verdict, out.layer, out.list),
        (Verdict::Ignored, Layer::Repo, List::Include),
        "{out:?}"
    );
    // the ignore list still applies inside the allowlist
    let gen_ = decide(&r, "src/gen/x.rs");
    assert_eq!((gen_.verdict, gen_.list), (Verdict::Ignored, List::Ignore));
    // a later layer's allowlist replaces the earlier one
    let user = set(&["src/a/**"], &[], &[]);
    let r = Rules::new(&none(), &repo, &user, &[]);
    assert_eq!(decide(&r, "src/a/x.rs").verdict, Verdict::Index);
    let out = decide(&r, "src/b.rs");
    assert_eq!(
        (out.verdict, out.layer, out.list),
        (Verdict::Ignored, Layer::User, List::Include)
    );
    // and no list at all lets everything in
    let r = Rules::new(&none(), &none(), &none(), &[]);
    assert_eq!(decide(&r, "anything/at/all.rs").verdict, Verdict::Index);
}

#[test]
fn deny_list_beats_every_layer() {
    // every layer tries to take them all back
    let all = set(
        &["**"],
        &["!**", "!private/**", "!.env", "!id_rsa", "!sub/nested/**"],
        &[],
    );
    let r = Rules::new(&all, &all, &all, &["sub/nested".to_string()]);
    let deny = |_: &saman::Blocking, p: &str| !p.starts_with("private/");
    saman::entry(|b| {
        for path in [
            "private/a.rs",
            ".env",
            "id_rsa",
            ".hidden/x.rs",
            "dir/.dot.rs",
            "sub/nested/a.rs",
            "new\nline.rs",
        ] {
            let d = r.decide(b, path, &deny);
            assert_eq!(vl(&d), (Verdict::Ignored, Layer::Builtin), "{path}: {d:?}");
            assert!(d.rule.is_some(), "{path} says why");
        }
        assert_eq!(r.decide(b, "ok.rs", &deny).verdict, Verdict::Index);
    })
    .unwrap();
}

#[test]
fn defaults_list_is_the_designs() {
    let r = Rules::new(&builtin_rules(), &none(), &none(), &[]);
    // each of design section 11's patterns, by a sample path
    for path in [
        // fuzz corpora
        "fuzz/corpus/seed1",
        "a/fuzz/corpus/deep/seed2",
        "crates/x-fuzz/corpus/seed3",
        // snapshots and goldens
        "src/ui/render.snap",
        "crates/x/golden/out.txt",
        "tests/snapshots/a.txt",
        // images and SVG
        "docs/logo.png",
        "assets/icon.svg",
        "a/b/photo.jpg",
        "x.gif",
        "x.webp",
        "x.ico",
        // the hub's run records
        "recordings/drgnx/2026-12-06-run.jsonl",
        "recordings/a.jsonl",
        // licence texts
        "LICENSE",
        "LICENSE-MIT",
        "LICENSE.md",
        "sub/LICENSE",
        "COPYING",
        "COPYING.LESSER",
        "LICENSES/MIT.txt",
        "THIRD_PARTY.md",
        // lock files, minified files
        "Cargo.lock",
        "web/yarn.lock",
        "package-lock.json",
        "static/app.min.js",
        "static/app.min.css",
        // vendored code
        "vendor/github.com/x/y.go",
        "third_party/zlib/zlib.c",
    ] {
        let d = decide(&r, path);
        assert_eq!(vl(&d), (Verdict::Ignored, Layer::Builtin), "{path}: {d:?}");
        assert_eq!(d.list, List::Ignore, "{path}");
        assert!(d.rule.is_some(), "{path}");
    }
    // and what they must not take
    for path in [
        "src/main.rs",
        "docs/guide.md",
        "README.md",
        "src/license_check.rs",
        "fuzz/fuzz_targets/parse.rs",
        "crates/x-fuzz/src/main.rs",
        "tests/render.rs",
        "src/vendored.rs",
        "lib/third_party_notes.rs",
        "src/recordings.rs",
        "docs/recordings/guide.md",
    ] {
        let d = decide(&r, path);
        assert_eq!(d.verdict, Verdict::Index, "{path}: {d:?}");
    }
}

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    crate::gitfx::git(b, dir, args);
}

/// A repository of MANIFEST (everything added to the index) under the real path of the temp dir.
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

/// [`repo`] for an async test, on [`crate::on_class`].
async fn repo_async(manifest: &[(&str, &str)]) -> tempfile::TempDir {
    let manifest: Vec<(String, String)> = manifest
        .iter()
        .map(|(p, c)| (p.to_string(), c.to_string()))
        .collect();
    crate::on_class(move |b| {
        let manifest: Vec<(&str, &str)> = manifest
            .iter()
            .map(|(p, c)| (p.as_str(), c.as_str()))
            .collect();
        repo(b, &manifest)
    })
    .await
}

fn run(b: &saman::Blocking, dir: &Path, cfg: &Config) -> std::io::Result<Vec<Listed>> {
    list(b, dir, &GitCli, cfg, &allow_all)
}

/// [`run`] for an async test, on the blocking class.
async fn run_on(dir: &Path, cfg: &Config) -> std::io::Result<Vec<Listed>> {
    let (dir, cfg) = (dir.to_path_buf(), cfg.clone());
    crate::on_class(move |b| run(b, &dir, &cfg)).await
}

/// The parsed paths (dot paths and marked-generated files are listed unparsed, outside the rules these tests set).
fn names(l: &[Listed]) -> Vec<&str> {
    l.iter()
        .filter(|x| x.parsed)
        .map(|x| x.path.as_str())
        .collect()
}

fn user(rules: RuleSet) -> Config {
    Config {
        user: rules,
        off: false,
    }
}

#[test]
fn linguist_generated_is_ignored_by_default() {
    saman::entry(|b| {
        let d = repo(
            b,
            &[
                ("a.rs", "fn a() {}\n"),
                ("gen.rs", "fn g() {}\n"),
                ("vend/v.rs", "fn v() {}\n"),
                (
                    ".gitattributes",
                    "gen.rs linguist-generated\nvend/* linguist-vendored\n",
                ),
            ],
        );
        let l = run(b, d.path(), &Config::default()).unwrap();
        assert_eq!(names(&l), ["a.rs"], "not a generated mark: out of the list");
        let w = files::why(
            b,
            d.path(),
            &GitCli,
            &Config::default(),
            &allow_all,
            "gen.rs",
        )
        .unwrap();
        assert_eq!(vl(&w), (Verdict::Ignored, Layer::Builtin));
        assert_eq!(w.list, List::Ignore);
        assert!(w.rule.unwrap().contains("linguist"));
        assert_eq!(
            files::why(b, d.path(), &GitCli, &Config::default(), &allow_all, "a.rs")
                .unwrap()
                .verdict,
            Verdict::Index
        );
    })
    .unwrap();
}

/// B1. `why` answers "ignored" for a file that git does not list (a local file in `.git/info/exclude` or `.gitignore`),
/// for a file whose content is a secret, and "index" for a tool dot folder's file: what the hook asks before it refuses.
#[test]
fn why_says_what_the_index_holds() {
    saman::entry(|b| {
        let pem = format!(
            "-----BEGIN {k} KEY-----\n{body}\n-----END {k} KEY-----\n",
            k = "RSA PRIVATE",
            body = "QUJD".repeat(16)
        );
        let d = repo(
            b,
            &[
                ("a.rs", "fn a() {}\n"),
                (".gitignore", "local.md\n"),
                ("local.md", "notes\n"),
                ("notes/key.txt", pem.as_str()),
                (".githooks/pre-commit", "#!/bin/sh\necho hi\n"),
            ],
        );
        let why =
            |p: &str| files::why(b, d.path(), &GitCli, &Config::default(), &allow_all, p).unwrap();
        assert_eq!(why("a.rs").verdict, Verdict::Index);
        assert_eq!(why(".githooks/pre-commit").verdict, Verdict::Index);
        let local = why("local.md");
        assert_eq!(local.verdict, Verdict::Ignored);
        assert!(
            local.rule.as_deref().is_some_and(|r| r.contains("git")),
            "{local:?}"
        );
        let key = why("notes/key.txt");
        assert_eq!(key.verdict, Verdict::Ignored);
        assert!(
            key.rule.as_deref().is_some_and(|r| r.contains("secret")),
            "{key:?}"
        );
    })
    .unwrap();
}

/// A file that the search keeps out by its name says which list and which pattern of it did that.
#[test]
fn why_names_the_list_and_the_pattern_of_a_secret_name() {
    saman::entry(|b| {
        let d = repo(b, &[("src/credentials.rs", "fn a() {}\n")]);
        let why =
            |p: &str| files::why(b, d.path(), &GitCli, &Config::default(), &allow_all, p).unwrap();
        for (path, pattern) in [
            ("k/server.pem", "*.pem"),
            ("auth.json", "auth.json"),
            ("app/.env.local", ".env.*"),
            ("home/id_rsa", "id_rsa*"),
            ("h/.ssh/config", ".ssh/"),
            ("_netrc", "netrc"),
            ("n/etc/npmrc", "etc/npmrc"),
        ] {
            let d = why(path);
            assert_eq!(d.verdict, Verdict::Ignored, "{path}");
            let rule = d.rule.unwrap_or_default();
            assert!(rule.contains("names of secret files"), "{path}: {rule}");
            assert!(rule.contains(&format!("`{pattern}`")), "{path}: {rule}");
        }
        assert_eq!(why("src/credentials.rs").verdict, Verdict::Index);
    })
    .unwrap();
}

async fn store_of(d: &Path) -> CodeStore {
    crate::open_store_on(&d.join(".git/code.db")).await.unwrap()
}

async fn index(_b: &saman::Blocking, s: &CodeStore, d: &Path, l: &[Listed]) {
    let root = d.to_path_buf();
    let read = hrafn::read_with(move |b, p| eitri::fs::read(b, root.join(p)));
    refresh(s, l, &read, &[]).await.unwrap();
}

/// (chunks, embedded chunks) of one path.
async fn chunk_counts(s: &CodeStore, path: &str) -> (i64, i64) {
    let path = path.to_string();
    s.handle()
        .read(move |c| {
            Ok(c.query_row(
                "select count(*), coalesce(sum(c.embed), 0) from file f join chunk c on c.parse = f.parse
                  where f.tree = 0 and f.path = ?1",
                [&path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .unwrap()
}

#[test]
fn no_embed_is_listed_without_vectors() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let d = repo_async(&[
                ("a.rs", "fn alpha_thing() {}\n"),
                (
                    "data/table.json",
                    "{\"words\": \"several words of plain text for one chunk\"}\n",
                ),
            ])
            .await;
            let cfg = user(set(&[], &[], &["*.json"]));
            let l = run_on(d.path(), &cfg).await.unwrap();
            assert_eq!(
                names(&l),
                ["a.rs", "data/table.json"],
                "listed, not ignored"
            );
            let s = store_of(d.path()).await;
            index(b, &s, d.path(), &l).await;
            let (n, embedded) = chunk_counts(&s, "data/table.json").await;
            assert!(n > 0, "keyword and symbol search have its chunks");
            assert_eq!(embedded, 0, "no vectors wanted");
            assert!(chunk_counts(&s, "a.rs").await.1 > 0);
            let cache = crate::open_writer_on(
                d.path().join(".git/vectors"),
                "7ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee57ee5",
                "{}",
            )
            .await
            .unwrap();
            let wanted = missing(&s, &cache, 100).await.unwrap();
            assert!(!wanted.is_empty());
            assert!(
                wanted.iter().all(|(_, _, t)| !t.contains("plain text")),
                "missing() never offers a no-embed file: {wanted:?}"
            );
        })
    })
    .unwrap();
}

/// The rule moves, the file's blob does not: its chunks are written again, with the flag the rule now says.
#[test]
fn a_no_embed_rule_added_later_rewrites_the_chunks() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let d = repo_async(&[(
                "data/table.json",
                "{\"words\": \"several words of plain text for one chunk\"}\n",
            )])
            .await;
            let s = store_of(d.path()).await;
            let l = run_on(d.path(), &Config::default()).await.unwrap();
            index(b, &s, d.path(), &l).await;
            let (n, embedded) = chunk_counts(&s, "data/table.json").await;
            assert!(n > 0 && embedded == n, "embedded at first");
            let l = run_on(d.path(), &user(set(&[], &[], &["*.json"])))
                .await
                .unwrap();
            index(b, &s, d.path(), &l).await;
            assert_eq!(chunk_counts(&s, "data/table.json").await.1, 0);
            // and taken away again
            let l = run_on(d.path(), &Config::default()).await.unwrap();
            index(b, &s, d.path(), &l).await;
            let (n, embedded) = chunk_counts(&s, "data/table.json").await;
            assert!(n > 0 && embedded == n);
        })
    })
    .unwrap();
}

#[test]
fn toml_that_cannot_be_read_turns_search_off() {
    saman::entry(|b| {
        let d = repo(b, &[("a.rs", "fn a() {}\n")]);
        let toml = d.path().join(".drgnx/search.toml");
        // a directory where the file should be
        eitri::fs::create_dir_all(b, &toml).unwrap();
        let e = run(b, d.path(), &Config::default()).unwrap_err();
        assert!(e.to_string().contains("search.toml cannot be read"), "{e}");
        eitri::fs::remove_dir(b, &toml).unwrap();
        // the other ways a file is unreadable: empty, not TOML, a key that is none of the three, a list that holds a
        // number, a value that is no list, over 64 KiB
        let big = format!("ignore = [\"{}\"]\n", "x".repeat(70 * 1024));
        for bad in [
            "",
            "ignore = [",
            "exclude = [\"a\"]\n",
            "ignore = [1]\n",
            "ignore = \"a\"\n",
            big.as_str(),
        ] {
            eitri::replace_file(b, &toml, bad.as_bytes()).unwrap();
            let e = run(b, d.path(), &Config::default()).expect_err(bad);
            assert!(e.to_string().contains("search.toml cannot be read"), "{e}");
            assert!(
                files::why(b, d.path(), &GitCli, &Config::default(), &allow_all, "a.rs").is_err(),
                "why says so too"
            );
        }
        // readable: fine (the file itself is listed since B1: the tool dot folders are indexed, decision 2)
        eitri::replace_file(b, &toml, b"ignore = []\n").unwrap();
        assert_eq!(
            names(&run(b, d.path(), &Config::default()).unwrap()),
            [".drgnx/search.toml", "a.rs"]
        );
    })
    .unwrap();
}

#[test]
fn the_repo_file_is_a_layer_read_at_every_listing() {
    saman::entry(|b| {
    let d = repo(b, &[
        ("a.rs", "fn a() {}\n"),
        ("notes/n.md", "notes\n"),
        ("data/t.json", "{}\n"),
        ("licence-check/LICENSE", "text\n"),
    ]);
    let toml = d.path().join(".drgnx/search.toml");
    eitri::fs::create_dir_all(b, toml.parent().unwrap()).unwrap();
    eitri::replace_file(b, &toml, b"# the team's rules\nignore = [\"notes/\", \"!licence-check/LICENSE\"]\nno-embed = [\"*.json\"]\n")
    .unwrap();
    let mut snap = Snapshot::default();
    let cfg = Config::default();
    let kinds = hrafn::chunk::Kinds::opened();
    let l = files::list_with(b, d.path(), &GitCli, &cfg, &allow_all, kinds, &mut snap)
        .unwrap()
        .files;
    let rows: Vec<(&str, bool)> = l
        .iter()
        .filter(|x| x.parsed)
        .map(|x| (x.path.as_str(), x.embed))
        .collect();
    assert_eq!(
        rows,
        [
            // the repo file is itself listed since B1 (the tool dot folders are indexed, decision 2)
            (".drgnx/search.toml", true),
            ("a.rs", true),
            ("data/t.json", false),
            ("licence-check/LICENSE", true)
        ]
    );
    // an edit of the file takes effect at the next listing, with the same snapshot
    eitri::replace_file(b, &toml, b"ignore = [\"a.rs\"]\n").unwrap();
    let l = files::list_with(b, d.path(), &GitCli, &cfg, &allow_all, kinds, &mut snap)
        .unwrap()
        .files;
    assert_eq!(names(&l), [".drgnx/search.toml", "data/t.json", "notes/n.md"]);
}).unwrap();
}

#[test]
fn why_names_the_layer_that_decided() {
    saman::entry(|b2| {
        let d = repo(
            b2,
            &[
                ("a.rs", "fn a() {}\n"),
                ("vendor/v.rs", "fn v() {}\n"),
                ("src/r.rs", "fn r() {}\n"),
                ("src/u.rs", "fn u() {}\n"),
                ("data/t.json", "{}\n"),
            ],
        );
        eitri::fs::create_dir_all(b2, d.path().join(".drgnx")).unwrap();
        eitri::replace_file(
            b2,
            &d.path().join(".drgnx/search.toml"),
            b"ignore = [\"src/r.rs\"]\n",
        )
        .unwrap();
        let cfg = user(set(&[], &["src/u.rs"], &["*.json"]));
        let why = |p: &str| files::why(b2, d.path(), &GitCli, &cfg, &allow_all, p).unwrap();
        let b = why("vendor/v.rs");
        assert_eq!(vl(&b), (Verdict::Ignored, Layer::Builtin));
        assert_eq!(
            (b.list, b.rule.as_deref()),
            (List::Ignore, Some("vendor/**"))
        );
        let r = why("src/r.rs");
        assert_eq!(vl(&r), (Verdict::Ignored, Layer::Repo));
        assert_eq!(
            (r.list, r.rule.as_deref()),
            (List::Ignore, Some("src/r.rs"))
        );
        let u = why("src/u.rs");
        assert_eq!(vl(&u), (Verdict::Ignored, Layer::User));
        assert_eq!(
            (u.list, u.rule.as_deref()),
            (List::Ignore, Some("src/u.rs"))
        );
        let n = why("data/t.json");
        assert_eq!(vl(&n), (Verdict::NoEmbed, Layer::User));
        assert_eq!(n.list, List::NoEmbed);
        let a = why("a.rs");
        assert_eq!(vl(&a), (Verdict::Index, Layer::Builtin));
        assert_eq!((a.list, a.rule), (List::Default, None));
        // a file that is not there is not indexed either
        assert_eq!(why("nope.rs").verdict, Verdict::Ignored);
    })
    .unwrap();
}
