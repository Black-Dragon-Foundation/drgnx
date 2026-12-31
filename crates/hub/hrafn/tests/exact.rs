//! The exact engine (Hrafn h6 T2, T3, T6): text and regular expressions over a snapshot, complete over the visible
//! text files; the one admission per caller; bytes checked against the snapshot's blobs; the edit set and its
//! conflicts.
//!
//! test-pattern: pure (D) over a real repository in a temp dir: git lists and hashes, the store is the real one.

use hrafn::exact::{Case, Conflict, ExactAnswer, ExactQuery, Skip, check, edit_set};
use hrafn::files::Caller;
use hrafn::{CodeStore, Config, GitCli, Listed, Snapshot, View, list, refresh};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let o = crate::gitfx::out(b, dir, args);
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        o.stderr_text().trim()
    );
}

/// REL under ROOT with BYTES, written on saman's `FS` class (the tests are async).
async fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let (p, bytes) = (root.join(rel), bytes.to_vec());
    saman::blocking::FS
        .run("exact-test-write", move |b| {
            eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
            eitri::replace_file(b, &p, &bytes).unwrap();
        })
        .await
        .unwrap();
}

const ALLOW_ALL: fn(&saman::Blocking, &str) -> bool = |_, _| true;

/// A repository with FILES committed, indexed by tier 1 as the hub indexes it.
pub(crate) struct Repo {
    _dir: tempfile::TempDir,
    pub(crate) root: PathBuf,
    pub(crate) store: CodeStore,
}

impl Repo {
    pub(crate) async fn new(b2: &saman::Blocking, files: &[(&str, &[u8])]) -> Repo {
        let dir = tempfile::tempdir_in(
            eitri::fs::canonicalize_async(&std::env::temp_dir())
                .await
                .unwrap(),
        )
        .unwrap();
        let root = dir.path().join("r");
        eitri::fs::create_dir_async(&root).await.unwrap();
        git(b2, &root, &["init", "-q", "-b", "main"]);
        for (p, b) in files {
            write(&root, p, b).await;
        }
        git(b2, &root, &["add", "-A", "-f"]);
        git(b2, &root, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let store = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        let r = Repo {
            _dir: dir,
            root,
            store,
        };
        r.index(b2).await;
        r
    }

    /// The listing of the checkout, as the hub lists it, on the blocking class.
    pub(crate) async fn listed(&self) -> Vec<Listed> {
        let root = self.root.clone();
        crate::on_class(move |b| list(b, &root, &GitCli, &Config::default(), &ALLOW_ALL))
            .await
            .unwrap()
    }

    pub(crate) async fn index(&self, _b: &saman::Blocking) {
        let root = self.root.clone();
        refresh(
            &self.store,
            &self.listed().await,
            &hrafn::read_with(move |b, p| eitri::fs::read(b, root.join(p))),
            &[],
        )
        .await
        .unwrap();
    }

    pub(crate) async fn snap(&self) -> Arc<Snapshot> {
        self.store.snapshot(View::Base).await.unwrap()
    }

    pub(crate) async fn scan(&self, q: &ExactQuery) -> ExactAnswer {
        crate::scan_on(&self.snap().await, &self.root, ALLOW_ALL, q, None)
            .await
            .unwrap()
    }
}

fn text(p: &str) -> ExactQuery {
    ExactQuery {
        pattern: p.into(),
        ..ExactQuery::default()
    }
}

fn regex(p: &str) -> ExactQuery {
    ExactQuery {
        pattern: p.into(),
        regex: true,
        ..ExactQuery::default()
    }
}

fn at(a: &ExactAnswer) -> Vec<(String, u32)> {
    a.hits.iter().map(|h| (h.path.clone(), h.line)).collect()
}

/// Pattern D. Complete: every line a plain line scan finds, in every visible text file, parsed or not (a file over
/// the parse cap and one `.gitattributes` marks generated are searched too), ordered by path then line.
#[test]
fn finds_every_line_a_line_scan_finds() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let big = format!("{}needle at the end\n", "x\n".repeat(600_000));
            let r = Repo::new(
                b,
                &[
                    ("a.rs", b"fn needle() {}\n// no\nlet n = needle;\n"),
                    ("b/c.md", b"a needle\n"),
                    ("big.txt", big.as_bytes()),
                    (".gitattributes", b"gen/** linguist-generated\n"),
                    ("gen/out.rs", b"const NEEDLE: &str = \"needle\";\n"),
                    ("z.txt", b"nothing here\n"),
                ],
            )
            .await;
            let a = r.scan(&text("needle")).await;
            assert!(a.complete, "{a:?}");
            let big_line = big.lines().count() as u32;
            assert_eq!(
                at(&a),
                [
                    ("a.rs".to_string(), 1),
                    ("a.rs".to_string(), 3),
                    ("b/c.md".to_string(), 1),
                    ("big.txt".to_string(), big_line),
                    // smart case: `NEEDLE` and `needle` are two matches on one line, one hit each
                    ("gen/out.rs".to_string(), 1),
                    ("gen/out.rs".to_string(), 1),
                ]
            );
            assert!(a.epoch > 0 && a.epoch == r.snap().await.epoch);
        });
    })
    .unwrap();
}

/// Pattern D. The line model: a CRLF line's `\r` is outside the hit's text, a BOM does not hide a match at the
/// start, bytes that are not UTF-8 are searched as they are, and ranges are bytes of the file as it is.
#[test]
fn crlf_bom_and_non_utf8_lines() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(
                b,
                &[
                    ("crlf.txt", b"one\r\ntwo needle\r\nthree\r\n"),
                    ("bom.txt", b"\xEF\xBB\xBFneedle first\n"),
                    ("latin1.txt", b"caf\xE9 needle\n"),
                ],
            )
            .await;
            let a = r.scan(&text("needle")).await;
            let by: Vec<(&str, u32, &str, std::ops::Range<usize>)> = a
                .hits
                .iter()
                .map(|h| (h.path.as_str(), h.line, h.text.as_str(), h.range.clone()))
                .collect();
            assert_eq!(
                by,
                [
                    ("bom.txt", 1, "\u{FEFF}needle first", 3..9),
                    ("crlf.txt", 2, "two needle", 9..15),
                    ("latin1.txt", 1, "caf\u{FFFD} needle", 5..11),
                ]
            );
        });
    })
    .unwrap();
}

/// Pattern D. Case (smart by default, Unicode simple folding when insensitive) and whole words.
#[test]
fn case_folding_and_words() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &[("a.txt", b"Widget\nwidget\nWIDGETS\n\xC3\x9Cber\n")]).await;
            let lines = |a: &ExactAnswer| a.hits.iter().map(|h| h.line).collect::<Vec<_>>();
            assert_eq!(
                lines(&r.scan(&text("widget")).await),
                [1, 2, 3],
                "smart: lower is any case"
            );
            assert_eq!(
                lines(&r.scan(&text("Widget")).await),
                [1],
                "smart: an upper letter is exact"
            );
            let sensitive = ExactQuery {
                case: Case::Sensitive,
                ..text("widget")
            };
            assert_eq!(lines(&r.scan(&sensitive).await), [2]);
            let folded = ExactQuery {
                case: Case::Insensitive,
                ..text("üBER")
            };
            assert_eq!(lines(&r.scan(&folded).await), [4], "Unicode folding");
            let word = ExactQuery {
                word: true,
                ..text("widget")
            };
            assert_eq!(lines(&r.scan(&word).await), [1, 2], "not WIDGETS");
        });
    })
    .unwrap();
}

/// Pattern D. A multi-line match is asked for explicitly; it starts at its first line and its range spans the lines.
#[test]
fn multiline_matches_only_when_asked() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &[("a.txt", b"x\nfoo\nbar\n")]).await;
            assert!(r.scan(&regex(r"foo\nbar")).await.hits.is_empty());
            let q = ExactQuery {
                multiline: true,
                ..regex(r"foo\nbar")
            };
            let a = r.scan(&q).await;
            assert_eq!(at(&a), [("a.txt".to_string(), 2)]);
            assert_eq!(a.hits[0].range, 2..9);
        });
    })
    .unwrap();
}

/// Line ends of both kinds, empty lines, a last line with no line break and a file of no bytes.
const AROUND: &[(&str, &str)] = &[
    ("blank.rs", "\n\nmod editor;\n\n"),
    (
        "crlf.rs",
        "mod editor;\r\n\r\nuse mod_editor;\r\nmod editor;\r\n",
    ),
    ("empty.rs", ""),
    (
        "lf.rs",
        "mod editor;\n\nmod editors;\nuse x; \nmy_mod editor;\nx\ny\nmod editor;",
    ),
    ("newline.rs", "\n"),
];

/// Where a hit stands: its path, line, column and length in bytes.
type Place = (String, u32, u32, usize);

/// What a plain run of Q's pattern over AROUND finds: line by line without the `\n`, or over the whole text when Q is
/// multi-line.
fn plain_run(q: &ExactQuery) -> Vec<Place> {
    let re = regex::bytes::RegexBuilder::new(&q.pattern)
        .multi_line(q.multiline)
        .build()
        .unwrap();
    let mut out = Vec::new();
    for (path, text) in AROUND {
        let bytes = text.as_bytes();
        if q.multiline {
            for m in re.find_iter(bytes) {
                // no line stands after the last line end
                if m.start() == bytes.len() && (bytes.is_empty() || bytes.ends_with(b"\n")) {
                    continue;
                }
                let before = &bytes[..m.start()];
                let line = before.iter().filter(|b| **b == b'\n').count() + 1;
                let col = m.start()
                    - before
                        .iter()
                        .rposition(|b| *b == b'\n')
                        .map_or(0, |i| i + 1);
                out.push(((*path).to_owned(), line as u32, col as u32, m.len()));
            }
        } else {
            for (i, line) in bytes.split_inclusive(|b| *b == b'\n').enumerate() {
                let line = line.strip_suffix(b"\n").unwrap_or(line);
                for m in re.find_iter(line) {
                    out.push(((*path).to_owned(), i as u32 + 1, m.start() as u32, m.len()));
                }
            }
        }
    }
    out
}

/// HITS in the files of AROUND.
fn places(hits: &[hrafn::exact::ExactHit]) -> Vec<Place> {
    hits.iter()
        .filter(|h| h.path.ends_with(".rs"))
        .map(|h| (h.path.clone(), h.line, h.col, h.range.len()))
        .collect()
}

/// Pattern D. A pattern that looks at what stands around its match (`^`, `$`, `\b`, the line ends) finds what a plain run
/// of it finds: in the indexed files, in files that changed after the snapshot and in texts that are not saved.
#[test]
fn what_stands_around_a_match_is_what_a_plain_run_sees() {
    let held: Vec<(&str, Option<&str>)> = AROUND.iter().map(|(p, t)| (*p, Some(*t))).collect();
    let unsaved = crate::exact_texts::texts(&held);
    let by_line = [
        ";$",
        "^mod editor;$",
        "^mod editor;",
        "mod editor;$",
        r"\bmod\b",
        r"\bedit",
        r"editor\b",
        r"editor;\b",
        "^",
        "$",
        "^$",
        r"^\s*$",
        r";\s*$",
        r"\s+",
        "[^;]$",
        r";\r$",
        "(?m);$",
        r"editor;\z",
    ];
    let multiline = [
        r";\n",
        r"^\n",
        r"$\nmod",
        r"x$\ny",
        r"editor;$|x\ny",
        r"^$|x\ny",
        r"^[^\n]*$",
        r";\r?$\n",
    ];
    let queries: Vec<ExactQuery> = by_line
        .iter()
        .map(|p| (p, false))
        .chain(multiline.iter().map(|p| (p, true)))
        .map(|(p, multiline)| ExactQuery {
            multiline,
            limit: 10_000,
            ..regex(p)
        })
        .collect();
    saman::entry(|b| {
        saman::block_on_current(async {
            // files that hold none of the words, so that the index has files to leave out
            let decoys: Vec<(String, String)> = (0..40)
                .map(|i| (format!("z{i:02}.txt"), format!("{i}")))
                .collect();
            let older: Vec<(&str, String)> = AROUND
                .iter()
                .map(|(p, t)| (*p, format!("{t}\nolder\n")))
                .collect();
            let decoys = decoys.iter().map(|(p, t)| (p.as_str(), t.as_bytes()));
            let now: Vec<(&str, &[u8])> = AROUND
                .iter()
                .map(|(p, t)| (*p, t.as_bytes()))
                .chain(decoys.clone())
                .collect();
            let then: Vec<(&str, &[u8])> = older
                .iter()
                .map(|(p, t)| (*p, t.as_bytes()))
                .chain(decoys)
                .collect();
            let indexed = Repo::new(b, &now).await;
            let changed = Repo::new(b, &then).await;
            crate::settle(&indexed.store).await;
            crate::settle(&changed.store).await;
            for (path, text) in AROUND {
                write(&changed.root, path, text.as_bytes()).await;
            }
            let mut narrowed = false;
            for q in &queries {
                let want = plain_run(q);
                for (route, repo) in [("indexed", &indexed), ("changed", &changed)] {
                    let (snap, narrow) = repo
                        .store
                        .snapshot_narrowed(View::Base, hrafn::exact::need(q))
                        .await
                        .unwrap();
                    narrowed |= narrow.is_some();
                    let a = crate::scan_on(&snap, &repo.root, ALLOW_ALL, q, narrow.as_ref())
                        .await
                        .unwrap();
                    assert_eq!(places(&a.hits), want, "{route}: {:?}", q.pattern);
                }
                let hits = hrafn::exact::scan_texts(q, &unsaved).unwrap();
                assert_eq!(places(&hits), want, "unsaved: {:?}", q.pattern);
            }
            assert!(narrowed, "the index left files out for some pattern");
        });
    })
    .unwrap();
}

/// A file of one line with 100,000 matches costs what a file of short lines does: the hits keep a window each, the
/// count's limit cuts them, and the answer says that it is not complete.
#[test]
fn one_long_line_of_many_matches_gives_a_bounded_answer() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let line = "abcdefghij".repeat(100_000);
            let r = Repo::new(b, &[("min.js", line.as_bytes())]).await;
            let a = r.scan(&text("a")).await;
            assert!(!a.complete);
            assert_eq!(a.hits.len(), 10_000);
            let bytes: usize = a.hits.iter().map(hrafn::exact::ExactHit::weight).sum();
            assert!(bytes <= 10_000 * (hrafn::exact::LINE_WINDOW + 1), "{bytes}");
        });
    })
    .unwrap();
}

/// Matches that are long themselves (their text is a capture, which a replace needs whole) stop at the limit of bytes of
/// one answer: the first of them in path order are there, and the answer says that it is not complete.
#[test]
fn long_matches_stop_at_the_bytes_of_one_answer() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let text_of_file = format!("x{}\n", "y".repeat(90_000)).repeat(10);
            let names: Vec<String> = (0..24).map(|i| format!("f{i:02}.txt")).collect();
            let files: Vec<(&str, &[u8])> = names
                .iter()
                .map(|n| (n.as_str(), text_of_file.as_bytes()))
                .collect();
            let r = Repo::new(b, &files).await;
            let q = ExactQuery {
                regex: true,
                ..text("x.*")
            };
            let a = r.scan(&q).await;
            assert!(!a.complete);
            let bytes: usize = a.hits.iter().map(hrafn::exact::ExactHit::weight).sum();
            assert!(bytes <= hrafn::exact::TEXTS_MOST, "{bytes}");
            // each hit weighs its window and its capture: 93 of them fit
            assert_eq!(a.hits.len(), hrafn::exact::TEXTS_MOST / (90_001 + 400));
            assert_eq!(a.hits[0].path, "f00.txt");
            assert_eq!(a.hits[91].path, "f09.txt");
        });
    })
    .unwrap();
}

/// Pattern D. A file with a NUL in its first 8 KiB is binary: skipped and said, and the answer is still complete
/// over the visible text files.
#[test]
fn binary_files_are_skipped_and_said() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &[("a.bin", b"needle\0\x01"), ("b.txt", b"needle\n")]).await;
            let a = r.scan(&text("needle")).await;
            assert_eq!(at(&a), [("b.txt".to_string(), 1)]);
            assert_eq!(a.skipped, [("a.bin".to_string(), Skip::Binary)]);
            assert!(a.complete);
        });
    })
    .unwrap();
}

/// Pattern D. Visibility, one function per caller: a dot path and a gitignored file come in with `include_ignored`
/// for anyone; a secret-looking name never for an agent, and for the user only with `include_ignored`.
#[test]
fn visibility_rows_per_caller() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(
                b,
                &[
                    (".gitignore", b"build/\n"),
                    ("a.rs", b"needle\n"),
                    (".github/ci.yml", b"needle\n"),
                    ("id_rsa.pem", b"needle\n"),
                ],
            )
            .await;
            write(&r.root, "build/out.txt", b"needle\n").await;
            let paths = |a: &ExactAnswer| a.hits.iter().map(|h| h.path.clone()).collect::<Vec<_>>();
            let ask = |caller, include_ignored| ExactQuery {
                caller,
                include_ignored,
                ..text("needle")
            };
            assert_eq!(paths(&r.scan(&ask(Caller::Agent, false)).await), ["a.rs"]);
            assert_eq!(paths(&r.scan(&ask(Caller::User, false)).await), ["a.rs"]);
            assert_eq!(
                paths(&r.scan(&ask(Caller::Agent, true)).await),
                [".github/ci.yml", "a.rs", "build/out.txt"],
                "an agent never sees a secret name"
            );
            assert_eq!(
                paths(&r.scan(&ask(Caller::User, true)).await),
                [".github/ci.yml", "a.rs", "build/out.txt", "id_rsa.pem"]
            );
        });
    })
    .unwrap();
}

/// Pattern D (h6b, one-engine design §3a rule 2). `include_ignored` takes the files git ignores through the one
/// admission: one the deny-list refuses never answers, for an agent or the user.
#[test]
fn an_ignored_file_on_the_deny_list_never_answers() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &[(".gitignore", b"build/\n"), ("a.rs", b"needle\n")]).await;
            write(&r.root, "build/out.txt", b"needle\n").await;
            write(&r.root, "build/private/notes.txt", b"needle\n").await;
            let deny = |_: &saman::Blocking, p: &str| !p.starts_with("build/private/");
            let snap = r.snap().await;
            for caller in [Caller::Agent, Caller::User] {
                let q = ExactQuery {
                    caller,
                    include_ignored: true,
                    ..text("needle")
                };
                let a = crate::scan_on(&snap, &r.root, deny, &q, None)
                    .await
                    .unwrap();
                let paths: Vec<&str> = a.hits.iter().map(|h| h.path.as_str()).collect();
                assert_eq!(paths, ["a.rs", "build/out.txt"], "{caller:?}");
                assert!(a.complete, "a refused file is not a gap: {a:?}");
            }
        });
    })
    .unwrap();
}

/// Pattern D. A file edited after the snapshot is searched in its newer bytes (read at query time, never skipped): the
/// hit is in the file as it is now and carries the blob of those bytes, so an edit set built from it still finds a
/// conflict when the file moves again. The answer says which files it read newer.
#[test]
fn a_file_changed_since_the_snapshot_is_searched_in_its_newer_bytes() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &[("a.txt", b"needle\n"), ("b.txt", b"needle\n")]).await;
            let snap = r.snap().await;
            write(&r.root, "b.txt", b"other\nneedle now\n").await;
            let a = crate::scan_on(&snap, &r.root, ALLOW_ALL, &text("needle"), None)
                .await
                .unwrap();
            assert_eq!(
                at(&a),
                [("a.txt".to_string(), 1), ("b.txt".to_string(), 2)],
                "the newer bytes are searched"
            );
            assert!(a.moved.is_empty(), "nothing is skipped: {:?}", a.moved);
            assert_eq!(a.newer, ["b.txt"]);
            let disk = crate::gitfx::git(b, &r.root, &["hash-object", "b.txt"]);
            let hit = a.hits.iter().find(|h| h.path == "b.txt").unwrap();
            assert_eq!(hit.blob, disk, "the hit carries the blob of its bytes");
            assert!(a.complete, "every visible file was searched to its end");
        });
    })
    .unwrap();
}

/// Pattern D. Past `newer_max` the files that changed are not read at query time: they are `moved` (named, not searched)
/// and the answer is incomplete, so the reader is told where it lags.
#[test]
fn past_the_newer_bound_the_changed_files_are_named_not_searched() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(
                b,
                &[
                    ("a.txt", b"needle\n"),
                    ("b.txt", b"needle\n"),
                    ("c.txt", b"needle\n"),
                    ("d.txt", b"needle\n"),
                ],
            )
            .await;
            let snap = r.snap().await;
            for f in ["b.txt", "c.txt", "d.txt"] {
                write(&r.root, f, b"other\nneedle now\n").await;
            }
            let q = ExactQuery {
                newer_max: 0,
                ..text("needle")
            };
            let a = crate::scan_on(&snap, &r.root, ALLOW_ALL, &q, None)
                .await
                .unwrap();
            assert_eq!(at(&a), [("a.txt".to_string(), 1)]);
            assert_eq!(a.moved, ["b.txt", "c.txt", "d.txt"]);
            assert!(a.newer.is_empty());
            assert!(!a.complete, "a file not read leaves the answer incomplete");
        });
    })
    .unwrap();
}

/// Pattern D. The limit cuts the hits and says so.
#[test]
fn a_limit_makes_the_answer_incomplete() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(b, &[("a.txt", b"n\nn\nn\n")]).await;
            let q = ExactQuery {
                limit: 2,
                ..text("n")
            };
            let a = r.scan(&q).await;
            assert_eq!(a.hits.len(), 2);
            assert!(!a.complete);
        });
    })
    .unwrap();
}

/// Pattern D. The edit set: each hit's bytes in its blob and the text that replaces them (groups expanded); a newer
/// snapshot where a file moved, or is gone, names it as a conflict, once.
#[test]
fn edit_set_and_its_conflicts() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let r = Repo::new(
                b,
                &[
                    ("a.rs", b"let foo_1 = foo_2;\n"),
                    ("b.rs", b"foo_3\n"),
                    ("c.rs", b"foo_4\n"),
                ],
            )
            .await;
            let q = regex(r"foo_(\d)");
            let a = r.scan(&q).await;
            let set = edit_set(&q, &a, "bar_$1").unwrap();
            assert_eq!(set.epoch, a.epoch);
            let edits: Vec<(&str, std::ops::Range<usize>, &str)> = set
                .edits
                .iter()
                .map(|e| (e.path.as_str(), e.range.clone(), e.new_text.as_str()))
                .collect();
            assert_eq!(
                edits,
                [
                    ("a.rs", 4..9, "bar_1"),
                    ("a.rs", 12..17, "bar_2"),
                    ("b.rs", 0..5, "bar_3"),
                    ("c.rs", 0..5, "bar_4"),
                ]
            );
            let old_a = r.snap().await.get("a.rs").unwrap().blob.clone();
            assert!(
                set.edits
                    .iter()
                    .all(|e| e.path != "a.rs" || e.blob == old_a)
            );
            assert!(check(&set, &*r.snap().await).is_empty(), "nothing moved");
            write(&r.root, "a.rs", b"let foo_1 = 2;\n").await;
            eitri::fs::remove_file_async(r.root.join("c.rs"))
                .await
                .unwrap();
            r.index(b).await;
            let newer = r.snap().await;
            let now_a = newer.get("a.rs").unwrap().blob.clone();
            assert_eq!(
                check(&set, &newer),
                [
                    Conflict::Changed {
                        path: "a.rs".into(),
                        was: old_a,
                        now: now_a
                    },
                    Conflict::Gone {
                        path: "c.rs".into()
                    },
                ]
            );
        });
    })
    .unwrap();
}
