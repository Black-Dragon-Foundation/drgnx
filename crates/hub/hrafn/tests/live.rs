//! The read-time closure of the structural answers (`hrafn::live`): a file that was saved has its row, and its symbols and
//! references come with the next pass; `outline`, `find` and `usages` close that gap by parsing the owed files' bytes at
//! the answer, within a budget, and name what they did not read.
//!
//! test-pattern: pure (D): the store thread answers in order, the files are on a temporary disk, nothing waits.

use hrafn::aside::{Asides, Body};
use hrafn::files::Caller;
use hrafn::live::OWED_MAX;
use hrafn::map::usages_in;
use hrafn::snapshot::Change;
use hrafn::symbols::{Find, Match, SymbolsError, find, find_in, outline_in};
use hrafn::{CodeStore, DoorKind, FileRow, Scope, TreeId, View, classify};
use std::path::Path;
use std::sync::Arc;

/// `hrafn::live` for these tests: `read` has no parse-time budget (the real one is 150 ms of the machine's clock, which a
/// loaded machine spends on the first grammar load), so what a test asserts never depends on the machine's speed. The
/// budget's own rule is the test `a_spent_parse_budget_leaves_every_owed_file_unread`.
use unbudgeted::live;

mod unbudgeted {
    pub mod live {
        pub use hrafn::live::*;
        use hrafn::rules::Allow;
        use hrafn::{CodeStore, StoreError, View};
        use std::path::Path;
        use std::sync::Arc;
        use std::time::Duration;

        pub async fn read(
            store: &CodeStore,
            view: View,
            root: &Path,
            allow: Arc<Allow<'static>>,
        ) -> Result<Live, StoreError> {
            read_within(store, view, root, allow, Duration::MAX).await
        }
    }
}

/// The file before the save: one definition.
const BEFORE: &str = "pub fn old_name() {}\n";

/// The file after the save: two blank lines first, so every line moved; `fresh_name` is on line 3, and `another` calls it
/// on line 5.
const AFTER: &str = "\n\npub fn fresh_name() {}\n\npub fn another() { fresh_name(); }\n";

fn allow_all() -> Arc<hrafn::rules::Allow<'static>> {
    Arc::new(|_: &saman::Blocking, _: &str| true)
}

fn exact(name: &str) -> Find {
    Find {
        name: name.into(),
        mode: Match::Exact,
        kinds: Vec::new(),
        glob: None,
        scope: Scope::All,
        k: 20,
    }
}

/// A store holding `src/a.rs` as BEFORE (parsed), and a tree `t`.
async fn store(b: &saman::Blocking, root: &Path) -> (tempfile::TempDir, CodeStore, TreeId) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::open_store_on(&dir.path().join("code.db"))
        .await
        .unwrap();
    write(b, root, "src/a.rs", BEFORE);
    owe_and_pass(&s, View::Base, "src/a.rs", BEFORE, true).await;
    let t = s
        .tree_open("t", "/w/t", "/g/t", DoorKind::Cli)
        .await
        .unwrap();
    (dir, s, t)
}

fn write(b: &saman::Blocking, root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::replace_file(b, &p, text.as_bytes()).unwrap();
}

/// VIEW's row of PATH for TEXT: written as a save (its parse owed), or, with PASSED, parsed as tier 1 parses it.
async fn owe_and_pass(s: &CodeStore, view: View, path: &str, text: &str, passed: bool) {
    let (lang, class) = classify(path, text.as_bytes());
    let blob = format!("b-{path}-{}", text.len());
    let row = FileRow {
        path: path.into(),
        blob: Some(blob.clone()),
        class: class.as_str().into(),
        lang: lang.as_str().into(),
        generated: false,
        size: text.len() as u64,
        indexed_at: 1,
        parsed: true,
    };
    if passed {
        let listed = hrafn::Listed {
            path: path.into(),
            blob,
            class,
            lang,
            generated: false,
            embed: true,
            size: text.len() as u64,
            digest: None,
            parsed: true,
        };
        let bytes = text.as_bytes().to_vec();
        let (chunks, symbols) =
            crate::on_class(move |b| hrafn::index::built(b, crate::set(b), &listed, &bytes)).await;
        s.write_file(view, row, chunks, symbols).await.unwrap();
    } else {
        s.apply(vec![Change::Saved {
            view,
            row,
            grams: None,
            stat: None,
            seq: 1,
            at: 0,
        }])
        .await
        .unwrap();
    }
}

/// A save of PATH to TEXT: the file on disk, the row owed.
async fn save(b: &saman::Blocking, s: &CodeStore, view: View, root: &Path, path: &str, text: &str) {
    write(b, root, path, text);
    owe_and_pass(s, view, path, text, false).await;
}

/// An owed file is outlined from its bytes on disk now, at the lines they have: no stored row of it answers.
#[test]
fn an_owed_file_is_outlined_from_its_bytes_on_disk() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let root = tempfile::tempdir().unwrap();
            let (_dir, s, _t) = store(b, root.path()).await;
            save(b, &s, View::Base, root.path(), "src/a.rs", AFTER).await;
            assert_eq!(s.owed_paths().await.unwrap(), ["src/a.rs"]);
            let l = live::read(&s, View::Base, root.path(), allow_all())
                .await
                .unwrap();
            assert_eq!(l.files.len(), 1, "{l:?}");
            assert!(l.unread.is_empty(), "{l:?}");
            let o = outline_in(&s, View::Base, "src/a.rs", &l).await;
            let o = o.unwrap_or_else(|e| panic!("an owed file has no outline: {e}"));
            let seen: Vec<(&str, u32)> = o
                .entries
                .iter()
                .map(|e| (e.name.as_str(), e.line_start))
                .collect();
            assert_eq!(seen, [("fresh_name", 3), ("another", 5)]);
            assert_eq!(o.lang, "rust");
            // the index alone has nothing of the saved file: that is the gap
            if let Ok(gap) = outline_in(&s, View::Base, "src/a.rs", &live::Live::default()).await {
                assert!(
                    gap.entries.iter().all(|e| e.name != "fresh_name"),
                    "{gap:?}"
                );
            }
        });
    })
    .unwrap();
}

/// `find` with the owed files: their definitions are in the answer (at the lines of their bytes), the other files' rows
/// still answer, and the index alone has none of them.
#[test]
fn a_find_has_the_owed_files_definitions() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let root = tempfile::tempdir().unwrap();
            let (_dir, s, _t) = store(b, root.path()).await;
            write(b, root.path(), "src/b.rs", "pub fn kept_name() {}\n");
            owe_and_pass(&s, View::Base, "src/b.rs", "pub fn kept_name() {}\n", true).await;
            save(b, &s, View::Base, root.path(), "src/a.rs", AFTER).await;
            let l = live::read(&s, View::Base, root.path(), allow_all())
                .await
                .unwrap();
            let got = find_in(&s, View::Base, &exact("fresh_name"), &l)
                .await
                .unwrap();
            let at: Vec<(&str, u32)> = got
                .hits
                .iter()
                .map(|h| (h.path.as_str(), h.line_start))
                .collect();
            assert_eq!(at, [("src/a.rs", 3)], "{got:?}");
            assert_eq!(got.hits[0].kind, "function");
            let kept = find_in(&s, View::Base, &exact("kept_name"), &l)
                .await
                .unwrap();
            assert_eq!(
                kept.hits.len(),
                1,
                "a file that is not owed answers from its rows"
            );
            let gap = find(&s, View::Base, &exact("fresh_name")).await.unwrap();
            assert!(gap.hits.is_empty(), "the index alone lags: {gap:?}");
        });
    })
    .unwrap();
}

/// Past the budget the files are named, not guessed: a file read answers, one that was not read is out of the answer.
#[test]
fn past_the_budget_the_owed_files_are_named_and_not_answered() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let root = tempfile::tempdir().unwrap();
            let (_dir, s, _t) = store(b, root.path()).await;
            let total = OWED_MAX + 8;
            for i in 0..total {
                let text = format!("pub fn n{i:02}_fn() {{}}\n");
                save(
                    b,
                    &s,
                    View::Base,
                    root.path(),
                    &format!("src/n{i:02}.rs"),
                    &text,
                )
                .await;
            }
            let l = live::read(&s, View::Base, root.path(), allow_all())
                .await
                .unwrap();
            assert_eq!(l.files.len(), OWED_MAX, "{:?}", l.unread);
            let want: Vec<String> = (OWED_MAX..total)
                .map(|i| format!("src/n{i:02}.rs"))
                .collect();
            assert_eq!(l.unread, want, "the rest are named, in path order");
            let read = find_in(&s, View::Base, &exact("n00_fn"), &l).await.unwrap();
            assert_eq!(read.hits.len(), 1);
            let last = format!("n{:02}_fn", total - 1);
            let unread = find_in(&s, View::Base, &exact(&last), &l).await.unwrap();
            assert!(
                unread.hits.is_empty(),
                "an unread file is not guessed: {unread:?}"
            );
            assert!(matches!(
                outline_in(&s, View::Base, &want[0], &l).await,
                Err(SymbolsError::NotIndexed)
            ));
        });
    })
    .unwrap();
}

/// The parse-time budget is a bound on the answer's work: with none of it left, no owed file is read, each is named in
/// path order, and none of them is answered from its stored row. (The budget is a parameter, so the order is forced and
/// no clock is read.)
#[test]
fn a_spent_parse_budget_leaves_every_owed_file_unread() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let root = tempfile::tempdir().unwrap();
            let (_dir, s, _t) = store(b, root.path()).await;
            for i in 0..3 {
                let text = format!("pub fn n{i}_fn() {{}}\n");
                save(
                    b,
                    &s,
                    View::Base,
                    root.path(),
                    &format!("src/n{i}.rs"),
                    &text,
                )
                .await;
            }
            let l = live::read_within(
                &s,
                View::Base,
                root.path(),
                allow_all(),
                std::time::Duration::ZERO,
            )
            .await
            .unwrap();
            assert!(l.files.is_empty(), "{:?}", l.files);
            assert_eq!(l.unread, ["src/n0.rs", "src/n1.rs", "src/n2.rs"]);
            let got = find_in(&s, View::Base, &exact("n0_fn"), &l).await.unwrap();
            assert!(
                got.hits.is_empty(),
                "an unread file is not guessed: {got:?}"
            );
        });
    })
    .unwrap();
}

/// A path the deny-list refuses is never read, never named.
#[test]
fn a_denied_path_is_never_read() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let root = tempfile::tempdir().unwrap();
            let (_dir, s, _t) = store(b, root.path()).await;
            save(
                b,
                &s,
                View::Base,
                root.path(),
                "src/secret.rs",
                "pub fn secret_name() {}\n",
            )
            .await;
            save(
                b,
                &s,
                View::Base,
                root.path(),
                "src/open.rs",
                "pub fn open_name() {}\n",
            )
            .await;
            let l = live::read(
                &s,
                View::Base,
                root.path(),
                Arc::new(|_: &saman::Blocking, p: &str| p != "src/secret.rs"),
            )
            .await
            .unwrap();
            assert_eq!(
                l.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
                ["src/open.rs"],
                "{l:?}"
            );
            assert!(l.unread.is_empty() && !l.holds("src/secret.rs"), "{l:?}");
            let got = find_in(&s, View::Base, &exact("secret_name"), &l)
                .await
                .unwrap();
            assert!(got.hits.is_empty(), "{got:?}");
        });
    })
    .unwrap();
}

/// `usages` with the owed files: the definition and the use of a name in a saved file are in the answer at their lines;
/// the file's own definition is not counted as a use.
#[test]
fn usages_have_the_owed_files_definitions_and_uses() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let root = tempfile::tempdir().unwrap();
            let (_dir, s, _t) = store(b, root.path()).await;
            save(b, &s, View::Base, root.path(), "src/a.rs", AFTER).await;
            let l = live::read(&s, View::Base, root.path(), allow_all())
                .await
                .unwrap();
            let u = usages_in(&s, View::Base, "fresh_name", Scope::All, 10, &l)
                .await
                .unwrap();
            let defined: Vec<(&str, u32)> = u
                .defined
                .iter()
                .map(|h| (h.path.as_str(), h.line_start))
                .collect();
            assert_eq!(defined, [("src/a.rs", 3)], "{u:?}");
            let used: Vec<(&str, u32)> =
                u.usages.iter().map(|x| (x.path.as_str(), x.line)).collect();
            assert_eq!(used, [("src/a.rs", 5)], "{u:?}");
            assert_eq!(u.usages[0].enclosing.as_deref(), Some("another"));
        });
    })
    .unwrap();
}

/// A worktree's view owes its own files: the tree's row is owed, the bytes come from the tree's root.
#[test]
fn a_tree_view_reads_the_owed_files_of_its_tree() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let base_root = tempfile::tempdir().unwrap();
            let tree_root = tempfile::tempdir().unwrap();
            let (_dir, s, t) = store(b, base_root.path()).await;
            save(b, &s, View::Tree(t), tree_root.path(), "src/a.rs", AFTER).await;
            let l = live::read(&s, View::Tree(t), tree_root.path(), allow_all())
                .await
                .unwrap();
            let got = find_in(&s, View::Tree(t), &exact("fresh_name"), &l)
                .await
                .unwrap();
            assert_eq!(got.hits.len(), 1, "{got:?}");
            assert_eq!(got.hits[0].line_start, 3);
            // the base owes nothing: its own rows answer for it
            let base = live::read(&s, View::Base, base_root.path(), allow_all())
                .await
                .unwrap();
            assert!(base.files.is_empty() && base.unread.is_empty(), "{base:?}");
        });
    })
    .unwrap();
}

/// The session's overlay as a query takes it: PAIRS are path and text (none: the overlay deletes the file).
fn overlaid(b: &saman::Blocking, root: &Path, pairs: &[(&str, Option<&str>)]) -> Asides {
    let overlay = pairs
        .iter()
        .map(|(p, t)| {
            let body = t.map_or(Body::Gone, |t| Body::Text(Arc::from(t.as_bytes())));
            ((*p).to_owned(), body)
        })
        .collect();
    Asides::of(b, root, Caller::Agent, overlay, Vec::new(), &*allow_all())
}

/// `live::read` for a session: its overlay is given, and the parse has no time budget (as `unbudgeted` does).
async fn read_for(s: &CodeStore, root: &Path, o: Option<&Asides>) -> hrafn::live::Live {
    hrafn::live::read_asides(
        s,
        View::Base,
        root,
        allow_all(),
        o,
        std::time::Duration::MAX,
    )
    .await
    .unwrap()
}

/// The paths and lines that `find_in` gives for the exact name NAME.
async fn found(s: &CodeStore, l: &hrafn::live::Live, name: &str) -> Vec<(String, u32)> {
    find_in(s, View::Base, &exact(name), l)
        .await
        .unwrap()
        .hits
        .iter()
        .map(|h| (h.path.clone(), h.line_start))
        .collect()
}

/// A symbol that only the overlay has is found by the session that owns it, at the line of the overlay's text, and the
/// stored row of a file that the overlay changes does not answer for that file.
#[test]
fn a_symbol_added_in_the_overlay_is_found_by_its_session() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let root = tempfile::tempdir().unwrap();
            let (_dir, s, _t) = store(b, root.path()).await;
            let o = overlaid(
                b,
                root.path(),
                &[
                    ("src/a.rs", Some(AFTER)),
                    ("src/new.rs", Some("\npub fn brand_new() {}\n")),
                ],
            );
            let l = read_for(&s, root.path(), Some(&o)).await;
            assert_eq!(
                found(&s, &l, "brand_new").await,
                [("src/new.rs".to_owned(), 2)]
            );
            assert_eq!(
                found(&s, &l, "fresh_name").await,
                [("src/a.rs".to_owned(), 3)]
            );
            assert!(
                found(&s, &l, "old_name").await.is_empty(),
                "the stored row of a changed file is out of the answer"
            );
            // the disk was never written: the overlay's bytes are the ones parsed
            assert_eq!(
                eitri::fs::read_to_string(b, root.path().join("src/a.rs")).unwrap(),
                BEFORE
            );
            assert!(!eitri::fs::exists(b, root.path().join("src/new.rs")).unwrap());
        });
    })
    .unwrap();
}

/// A session with no overlay of its own reads the index as it is: it finds nothing of another session's texts.
#[test]
fn another_session_does_not_see_the_overlay() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let root = tempfile::tempdir().unwrap();
            let (_dir, s, _t) = store(b, root.path()).await;
            let mine = overlaid(
                b,
                root.path(),
                &[("src/new.rs", Some("pub fn brand_new() {}\n"))],
            );
            let mine = read_for(&s, root.path(), Some(&mine)).await;
            assert_eq!(found(&s, &mine, "brand_new").await.len(), 1, "{mine:?}");
            let theirs = read_for(&s, root.path(), None).await;
            assert!(
                theirs.files.is_empty() && theirs.removed.is_empty(),
                "{theirs:?}"
            );
            assert!(found(&s, &theirs, "brand_new").await.is_empty());
            assert_eq!(
                found(&s, &theirs, "old_name").await.len(),
                1,
                "the index still answers"
            );
        });
    })
    .unwrap();
}

/// A file that the overlay deletes is not answered: not by its stored rows, not by the disk's bytes.
#[test]
fn a_file_deleted_in_the_overlay_is_not_answered() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let root = tempfile::tempdir().unwrap();
            let (_dir, s, _t) = store(b, root.path()).await;
            let o = overlaid(b, root.path(), &[("src/a.rs", None)]);
            let l = read_for(&s, root.path(), Some(&o)).await;
            assert_eq!(l.removed, ["src/a.rs"], "{l:?}");
            assert!(l.holds("src/a.rs"), "{l:?}");
            assert!(found(&s, &l, "old_name").await.is_empty());
            let o = outline_in(&s, View::Base, "src/a.rs", &l).await;
            assert!(o.is_err() || o.is_ok_and(|o| o.entries.is_empty()));
        });
    })
    .unwrap();
}

/// A text that the parse budget does not reach is named, so its lag is never silent.
#[test]
fn a_text_past_the_parse_budget_is_named_in_unread() {
    saman::entry(|b| {
        saman::block_on_current(async {
            let root = tempfile::tempdir().unwrap();
            let (_dir, s, _t) = store(b, root.path()).await;
            let o = overlaid(
                b,
                root.path(),
                &[("src/new.rs", Some("pub fn brand_new() {}\n"))],
            );
            let l = hrafn::live::read_asides(
                &s,
                View::Base,
                root.path(),
                allow_all(),
                Some(&o),
                std::time::Duration::ZERO,
            )
            .await
            .unwrap();
            assert!(l.files.is_empty(), "{l:?}");
            assert_eq!(l.unread, ["src/new.rs"]);
        });
    })
    .unwrap();
}
