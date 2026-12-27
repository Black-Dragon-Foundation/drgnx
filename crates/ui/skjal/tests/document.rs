//! Documents and views: independent views on one document, cursors that follow anchors through remote edits, follow,
//! an edit that never calls the hub, an undo that is sent and returns, a read-only mapped open, and the crate's
//! dependency boundary.
//!
//! test-pattern: pure (D) over real files in the sandbox's temp HOME; the port is a stub.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use skjal::{Document, ReqId, Sel, StreamPort, UndoScope, View};
use skra::{DocId, Event, EventId, Op, StreamId, Version, WriterId};
use vefr::Edit;

const ME: WriterId = WriterId([1; 16]);
const YOU: WriterId = WriterId([2; 16]);

/// A port that counts its calls and records the undo requests; its hub never answers.
struct Stub {
    calls: AtomicUsize,
    undos: Mutex<Vec<(StreamId, WriterId, UndoScope, ReqId)>>,
    root: PathBuf,
}

impl Stub {
    fn new(root: PathBuf) -> Stub {
        Stub {
            calls: AtomicUsize::new(0),
            undos: Mutex::new(Vec::new()),
            root,
        }
    }
}

impl StreamPort for Stub {
    fn undo(&self, stream: StreamId, writer: WriterId, scope: UndoScope, req: ReqId) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        skjal_lock(&self.undos).push((stream, writer, scope, req));
    }

    fn journal_root(&self) -> PathBuf {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.root.clone()
    }

    fn taken(&self, _doc: skra::DocId) -> Option<skra::JournalPos> {
        None
    }
}

fn skjal_lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

fn file(b: &saman::Blocking, sb: &raun::Sandbox, name: &str, text: &str) -> PathBuf {
    let p = sb.home().join(name);
    let mut f = eitri::create_exclusive(b, &p, 0o600).expect("a file in the sandbox");
    f.write_all(text.as_bytes()).expect("write");
    p
}

fn ins(at: usize, s: &str) -> Edit {
    Edit {
        at,
        del: 0,
        ins: s.into(),
    }
}

fn text(d: &Document) -> String {
    d.buffer().slice(0..d.buffer().len_chars())
}

fn remote(doc: DocId, writer: WriterId, seq: u64, op: fn(DocId) -> Op) -> Event {
    Event {
        id: EventId { writer, seq },
        parents: Version::default(),
        task: None,
        time_ms: 0,
        op: op(doc),
    }
}

#[test]
fn two_panes_on_one_document_keep_independent_views() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let d =
            Document::open_file(b, &file(b, &sb, "a.txt", "hello world\n"), false).expect("open");
        let mut left = View::new(d.id);
        let mut right = View::new(d.id);
        left.cursors
            .set(ME, d.buffer(), &[Sel { anchor: 0, head: 5 }]);
        right
            .cursors
            .set(ME, d.buffer(), &[Sel { anchor: 6, head: 6 }]);
        left.scroll.top_line = 40;
        left.folds.fold(d.buffer(), 0, 5);
        assert_eq!(right.scroll.top_line, 0, "scroll is the pane's own");
        assert!(right.folds.ranges(d.buffer()).expect("folds").is_empty());
        assert_eq!(
            left.cursors.get(ME, d.buffer()).expect("left"),
            vec![Sel { anchor: 0, head: 5 }]
        );
        assert_eq!(
            right.cursors.get(ME, d.buffer()).expect("right"),
            vec![Sel { anchor: 6, head: 6 }]
        );
        assert_eq!(left.doc, right.doc, "one document under both");
    })
    .unwrap();
}

/// What is typed after an event of another writer names every event it stands on: with the other's alone, the hub would
/// take the typing as concurrent with what the same editor typed before.
#[test]
fn an_edit_after_a_remote_event_names_both_heads() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut d = Document::open_file(b, &file(b, &sb, "a.txt", "hello\n"), false).expect("open");
        d.edit(b, ME, ins(0, "a")).expect("typing");
        let mine = d.version().0[0];
        let theirs = remote(d.id, YOU, 0, |doc| Op::Insert {
            doc,
            pos: 0,
            text: "b".into(),
        });
        d.apply_remote(b, std::slice::from_ref(&theirs))
            .expect("a concurrent event");
        assert_eq!(d.version(), &Version::of(vec![mine, theirs.id]));
        d.edit(b, ME, ins(0, "c")).expect("typing on both");
        let last = d.version().clone();
        assert_eq!(last.0.len(), 1, "one head again: {last:?}");
        // an event that names the head takes its place
        let mut next = remote(d.id, YOU, 1, |doc| Op::Insert {
            doc,
            pos: 0,
            text: "d".into(),
        });
        next.parents = last;
        d.apply_remote(b, std::slice::from_ref(&next))
            .expect("an event after it");
        assert_eq!(d.version(), &Version::of(vec![next.id]));
    })
    .unwrap();
}

/// The hub sends the editor its own events back, and may send one twice: the document takes each event once. It keeps
/// the numbers it has, not the highest one, so an event with a lower number that it does not have is still taken.
#[test]
fn an_event_the_document_has_is_not_applied_again() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut d = Document::open_file(b, &file(b, &sb, "a.txt", "x"), false).expect("open");
        d.edit(b, ME, ins(1, "a")).expect("typing");
        let mine = Event {
            id: d.version().0[0],
            parents: Version::default(),
            task: None,
            time_ms: 0,
            op: Op::Insert {
                doc: d.id,
                pos: 1,
                text: "a".into(),
            },
        };
        d.apply_remote(b, std::slice::from_ref(&mine))
            .expect("the echo");
        assert_eq!(text(&d), "xa");
        let insert = |seq, pos: usize| {
            let mut ev = remote(d.id, YOU, seq, |doc| Op::Insert {
                doc,
                pos: 0,
                text: "y".into(),
            });
            ev.op = Op::Insert {
                doc: d.id,
                pos,
                text: seq.to_string(),
            };
            ev
        };
        let (later, earlier) = (insert(1, 0), insert(0, 0));
        d.apply_remote(b, &[later.clone(), later.clone()])
            .expect("twice in one batch");
        assert_eq!(text(&d), "1xa");
        d.apply_remote(b, &[earlier, later]).expect("one new");
        assert_eq!(text(&d), "01xa");
    })
    .unwrap();
}

#[test]
fn a_remote_edit_moves_every_writers_cursors_by_anchor() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut d =
            Document::open_file(b, &file(b, &sb, "a.txt", "hello world\n"), false).expect("open");
        let mut v = View::new(d.id);
        v.cursors.set(
            ME,
            d.buffer(),
            &[Sel {
                anchor: 6,
                head: 11,
            }],
        );
        v.cursors
            .set(YOU, d.buffer(), &[Sel { anchor: 2, head: 2 }]);
        d.apply_remote(
            b,
            &[remote(d.id, YOU, 0, |doc| Op::Insert {
                doc,
                pos: 0,
                text: ">> ".into(),
            })],
        )
        .expect("apply");
        assert_eq!(text(&d), ">> hello world\n");
        v.rebase(d.buffer()).expect("rebase");
        assert_eq!(
            v.cursors.get(ME, d.buffer()).expect("mine"),
            vec![Sel {
                anchor: 9,
                head: 14
            }],
            "my selection moved by the 3 chars inserted before it"
        );
        assert_eq!(
            v.cursors.get(YOU, d.buffer()).expect("yours"),
            vec![Sel { anchor: 5, head: 5 }]
        );
        d.apply_remote(
            b,
            &[remote(d.id, YOU, 1, |doc| Op::Delete {
                doc,
                pos: 0,
                len: 3,
                text: ">> ".into(),
            })],
        )
        .expect("apply");
        assert_eq!(
            v.cursors.get(ME, d.buffer()).expect("mine"),
            vec![Sel {
                anchor: 6,
                head: 11
            }],
            "and back"
        );
    })
    .unwrap();
}

#[test]
fn follow_tracks_another_writers_cursor() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut d =
            Document::open_file(b, &file(b, &sb, "a.txt", "abcdefghij"), false).expect("open");
        let mut v = View::new(d.id);
        assert_eq!(v.followed(d.buffer()).expect("none"), None);
        v.follow = Some(YOU);
        assert_eq!(v.followed(d.buffer()).expect("no cursor yet"), None);
        v.cursors
            .set(YOU, d.buffer(), &[Sel { anchor: 4, head: 4 }]);
        assert_eq!(v.followed(d.buffer()).expect("at 4"), Some(4));
        d.apply_remote(
            b,
            &[remote(d.id, ME, 0, |doc| Op::Insert {
                doc,
                pos: 0,
                text: "xx".into(),
            })],
        )
        .expect("apply");
        assert_eq!(
            v.followed(d.buffer()).expect("moved"),
            Some(6),
            "the followed cursor moved with the text"
        );
        v.rebase(d.buffer()).expect("rebase");
        v.cursors
            .set(YOU, d.buffer(), &[Sel { anchor: 1, head: 1 }]);
        assert_eq!(
            v.followed(d.buffer()).expect("moved by the writer"),
            Some(1)
        );
    })
    .unwrap();
}

#[test]
fn edit_never_calls_the_hub() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let port = Stub::new(sb.home().join("journals"));
        let mut d = Document::open_file(b, &file(b, &sb, "a.txt", "text"), false)
            .expect("open")
            .with_journal_root(port.journal_root());
        assert_eq!(
            port.calls.load(Ordering::SeqCst),
            1,
            "the root is asked once, at start"
        );
        for i in 0..200 {
            d.edit(b, ME, ins(i, "x")).expect("edit");
        }
        d.edit(
            b,
            ME,
            Edit {
                at: 0,
                del: 3,
                ins: "yy".into(),
            },
        )
        .expect("replace");
        assert!(d.has_journal(), "the first edit opened the journal");
        assert_eq!(
            port.calls.load(Ordering::SeqCst),
            1,
            "200 edits made no call on the port"
        );
        d.sync_journal(b).expect("sync");
        let (events, _) =
            skra::Journal::read_from(b, &port.root, d.id, skra::JournalPos::default())
                .expect("the journal reads");
        assert_eq!(
            events.len(),
            202,
            "200 inserts, then a delete and an insert"
        );
    })
    .unwrap();
}

#[test]
fn undo_sends_and_returns_without_waiting() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let port = Stub::new(sb.home().join("journals"));
        let mut d = Document::open_file(b, &file(b, &sb, "a.txt", "hello"), false).expect("open");
        d.stream = Some(StreamId(7));
        d.edit(b, ME, ins(5, " world")).expect("mine");
        d.apply_remote(
            b,
            &[remote(d.id, YOU, 0, |doc| Op::Insert {
                doc,
                pos: 0,
                text: "!!".into(),
            })],
        )
        .expect("yours");
        assert_eq!(text(&d), "!!hello world");
        let req = d.undo(ME, &port).expect("the document has a stream");
        {
            let sent = skjal_lock(&port.undos);
            assert_eq!(sent.len(), 1, "the request was sent");
            assert_eq!((sent[0].0, sent[0].1, sent[0].3), (StreamId(7), ME, req));
        }
        assert_eq!(
            text(&d),
            "!!hello world",
            "nothing changed until the hub answers"
        );
        // the hub's answer, later: the inverse of my change only
        d.apply_remote(
            b,
            &[remote(d.id, ME, 1, |doc| Op::Delete {
                doc,
                pos: 7,
                len: 6,
                text: " world".into(),
            })],
        )
        .expect("the inverse");
        assert_eq!(text(&d), "!!hello", "only my chars went");
    })
    .unwrap();
}

#[test]
fn open_file_read_only_maps_the_file_and_refuses_edits() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let big = "a line of text\n".repeat(10_000);
        let mut d = Document::open_file(b, &file(b, &sb, "big.txt", &big), true).expect("open");
        assert_eq!(d.buffer().len_chars(), big.len());
        assert_eq!(
            d.binding.as_deref().and_then(|p| p.file_name()),
            Some("big.txt".as_ref())
        );
        let e = d
            .edit(b, ME, ins(0, "x"))
            .expect_err("a read-only document refuses");
        assert_eq!(e.kind(), villa::Kind::Refused);
        assert!(!d.has_journal(), "a read-only document has no journal");
        assert_eq!(d.buffer().len_chars(), big.len(), "nothing changed");
    })
    .unwrap();
}

#[test]
fn the_language_is_saved_as_a_document_setting() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let mut d =
            Document::open_file(b, &file(b, &sb, "a.rs", "fn main() {}\n"), false).expect("open");
        // a document knows no language of its own: whoever opens the file says it
        assert_eq!(d.language.0, "text");
        let settings = skipan::Settings::new();
        settings
            .define(
                skjal::LANGUAGE_KEY,
                skipan::Kind::Str,
                serde_json::json!("text"),
            )
            .expect("define");
        d.set_language(b, &settings, skjal::LanguageId("markdown".into()))
            .expect("set");
        let scope = skipan::Scope {
            document: Some(d.id.0.to_string()),
            ..skipan::Scope::default()
        };
        let got: String = settings
            .snapshot()
            .get_in(skjal::LANGUAGE_KEY, &scope)
            .expect("read");
        assert_eq!(got, "markdown");
    })
    .unwrap();
}

/// The target triple this build runs on (`host:` of `rustc -vV`). The guard checks the graph that the host build has: a
/// package for another platform (an Android-only crate) is no part of it, and `cargo metadata --offline` needs no copy of
/// it in the cargo home.
fn host_triple(b: &saman::Blocking) -> String {
    let rustc = stig::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let spec = draugr::spawn::Spec {
        program: rustc.into(),
        args: vec!["-vV".into()],
        env: stig::vars(),
        cwd: None,
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let out =
        draugr::run::run(b, spec, std::time::Duration::from_secs(30)).expect("rustc -vV runs");
    assert!(out.status.success(), "rustc -vV: {}", out.stderr_text());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .expect("rustc -vV names its host")
        .trim()
        .to_string()
}

/// The packages `skjal` depends on (normal dependencies, transitively) on the host platform, from `cargo metadata`.
fn closure(b: &saman::Blocking) -> Vec<String> {
    let cargo = stig::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let host = host_triple(b);
    let spec = draugr::spawn::Spec {
        program: cargo.into(),
        args: [
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--offline",
            "--filter-platform",
            host.as_str(),
            "--manifest-path",
        ]
        .iter()
        .map(Into::into)
        .chain([manifest.into_os_string()])
        .collect(),
        env: stig::vars(),
        cwd: None,
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let out = draugr::run::run(b, spec, std::time::Duration::from_secs(120))
        .expect("cargo metadata runs");
    assert!(
        out.status.success(),
        "cargo metadata: {}",
        out.stderr_text()
    );
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).expect("metadata is JSON");
    let nodes = meta["resolve"]["nodes"].as_array().expect("resolve nodes");
    let by_id = |id: &str| nodes.iter().find(|n| n["id"] == id);
    let root = nodes
        .iter()
        .find(|n| {
            n["id"]
                .as_str()
                .is_some_and(|s| s.contains("/skjal#") || s.contains("skjal@"))
        })
        .expect("skjal is in the graph");
    let mut seen = vec![root["id"].as_str().expect("id").to_string()];
    let mut i = 0;
    while i < seen.len() {
        let id = seen[i].clone();
        i += 1;
        let Some(node) = by_id(&id) else { continue };
        for dep in node["deps"].as_array().into_iter().flatten() {
            let normal = dep["dep_kinds"]
                .as_array()
                .is_some_and(|k| k.iter().any(|k| k["kind"].is_null()));
            let to = dep["pkg"].as_str().unwrap_or_default().to_string();
            if normal && !seen.contains(&to) {
                seen.push(to);
            }
        }
    }
    let pkgs = meta["packages"].as_array().expect("packages");
    seen.iter()
        .filter_map(|id| pkgs.iter().find(|p| p["id"] == id.as_str()))
        .filter_map(|p| p["name"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn skjal_depends_on_no_store_or_blocking_client() {
    saman::entry(|b| {
        let names = closure(b);
        for banned in [
            "rusqlite",
            "urdr",
            "runstav",
            "ratatoskr",
            "norn",
            "hattr",
            "stjorn",
            "spor",
            "bifrost",
        ] {
            assert!(
                !names.iter().any(|n| n == banned),
                "skjal's closure holds {banned}: {names:?}"
            );
        }
        assert!(names.iter().any(|n| n == "vefr") && names.iter().any(|n| n == "skra"));
    })
    .unwrap();
}
