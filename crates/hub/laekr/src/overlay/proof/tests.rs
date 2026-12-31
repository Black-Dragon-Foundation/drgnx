//! The proof by a language server, on a real streams service and real files; only the server's answers are given.
//!
//! test-pattern: real store (D). One service for each test; nothing sleeps.

use std::sync::Mutex;

use hefill::handle::{Checkout, line_hash};

use super::super::rename::from_args;
use super::*;

const DEF: &str = "def area(r):\n    return r\n";
const USE: &str = "from a import area\nx = area(1)\ny = other.area\n";

type Answer = dyn Fn(&ServerAsk) -> villa::Result<ServerSaid> + Send + Sync;

struct Fake {
    /// The server of each file, or why none.
    server: Result<&'static str, &'static str>,
    answer: Box<Answer>,
    /// The texts that the server got, and the files that are kept out.
    got: Mutex<Vec<PathBuf>>,
    set: Arc<ParserSet>,
}

impl Prover for Fake {
    fn here<'a>(&'a self, _root: &'a Path, path: &'a Path) -> Boxed<'a, Result<String, String>> {
        // a document has no server
        let server = match path.extension().is_some_and(|e| e == "md") {
            true => Err(String::new()),
            false => self.server.map(str::to_owned).map_err(str::to_owned),
        };
        Box::pin(async move { server })
    }
    fn said<'a>(&'a self, ask: ServerAsk) -> Boxed<'a, villa::Result<ServerSaid>> {
        saman::lock(&self.got).extend(ask.texts.keys().cloned());
        let said = (self.answer)(&ask);
        Box::pin(async move { said })
    }
    fn kept_out<'a>(&'a self, paths: Vec<PathBuf>) -> Boxed<'a, villa::Result<Refusals>> {
        let kept = paths.iter().map(|_| None).collect();
        Box::pin(async move { Ok(kept) })
    }
    fn parsers(&self) -> Arc<ParserSet> {
        self.set.clone()
    }
    fn door<'a>(&'a self, _root: &'a Path, _paths: Vec<String>) -> Boxed<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

fn run<F: std::future::Future>(f: F) -> F::Output {
    saman::Executor::new(2).unwrap().block_on(f)
}

async fn fake(
    server: Result<&'static str, &'static str>,
    answer: impl Fn(&ServerAsk) -> villa::Result<ServerSaid> + Send + Sync + 'static,
) -> Fake {
    let set = crate::clock::blocking(|b| Arc::new(muninn::parse_worker::test_set(b)))
        .await
        .unwrap();
    Fake {
        server,
        answer: Box::new(answer),
        got: Mutex::default(),
        set,
    }
}

/// A service, and the seat of a session in a folder with FILES.
async fn project(dir: &Path, files: &[(&str, &str)]) -> (Service, Seat) {
    let (at, root) = (dir.join("streams"), dir.join("w"));
    let svc = crate::clock::blocking(move |b| {
        let bus = straumr::Bus::new(straumr::Limits::default());
        Service::open(b, &at, bus).unwrap()
    })
    .await
    .unwrap();
    let owned: Vec<(PathBuf, String)> = files
        .iter()
        .map(|(p, t)| (root.join(p), (*t).to_owned()))
        .collect();
    let made = root.clone();
    crate::clock::blocking(move |b| {
        eitri::fs::create_dir_all(b, &made).unwrap();
        for (p, t) in owned {
            eitri::replace_file(b, &p, t.as_bytes()).unwrap();
        }
    })
    .await
    .unwrap();
    svc.open_project(&root, "main").await.unwrap();
    let seat = Seat {
        key: "ext:claude:1-ab".to_owned(),
        root,
        branch: "main".to_owned(),
        checkout: Checkout::main(),
        made: Default::default(),
        token: None,
    };
    (svc, seat)
}

fn asked(to: &str) -> Rename {
    let def = format!("a.py:1@{}", line_hash("def area(r):\n"));
    from_args(&serde_json::json!({"def": def, "to": to})).unwrap()
}

fn all() -> Vec<String> {
    vec!["a.py".to_owned(), "b.py".to_owned()]
}

fn place(root: &Path, rel: &str, line: u32, column: u32, text: &str) -> ServerPlace {
    ServerPlace {
        path: root.join(rel),
        line,
        column,
        end_line: line,
        end_column: column + 4,
        text: text.to_owned(),
    }
}

/// The edits of the definition, the import and the call of `area`, over the disk's texts.
fn edits(ask: &ServerAsk) -> ServerSaid {
    let root = &ask.root;
    ServerSaid {
        places: vec![
            place(root, "a.py", 0, 4, "size"),
            place(root, "b.py", 0, 14, "size"),
            place(root, "b.py", 1, 4, "size"),
        ],
        marks: vec![
            (root.join("a.py"), eitri::text_mark(DEF)),
            (root.join("b.py"), eitri::text_mark(USE)),
        ],
        text: None,
    }
}

/// The edits of the rename; and for the word of `other.area` what LAST says.
fn rename_answer(
    last: impl Fn(&ServerAsk) -> ServerSaid + Send + Sync + 'static,
) -> impl Fn(&ServerAsk) -> villa::Result<ServerSaid> + Send + Sync + 'static {
    move |ask| {
        Ok(match ask.what {
            ServerWhat::Rename(_) => edits(ask),
            _ => last(ask),
        })
    }
}

/// `other.area` goes to a definition of another file.
fn elsewhere(ask: &ServerAsk) -> ServerSaid {
    ServerSaid {
        places: vec![place(&ask.root, "b.py", 9, 0, "")],
        ..ServerSaid::default()
    }
}

async fn text_of(svc: &Service, seat: &Seat, rel: &str) -> Option<String> {
    let files = svc.overlay_files(seat).await.unwrap();
    files.into_iter().find(|c| c.path == rel)?.after
}

#[test]
fn a_rename_by_the_server_writes_its_edits_and_leaves_another_definition() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF), ("b.py", USE)]).await;
        let f = fake(Ok("pyright"), rename_answer(elsewhere)).await;
        let done = rename(&f, &svc, &seat, &asked("size"), &all(), &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(done.by.as_deref(), Some("pyright"));
        let b = text_of(&svc, &seat, "b.py").await.unwrap();
        assert_eq!(b, "from a import size\nx = size(1)\ny = other.area\n");
    });
}

#[test]
fn a_place_that_the_server_says_nothing_about_stops_the_rename() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF), ("b.py", USE)]).await;
        let f = fake(Ok("pyright"), rename_answer(|_| ServerSaid::default())).await;
        let err = rename(&f, &svc, &seat, &asked("size"), &all(), &[])
            .await
            .unwrap_err();
        assert!(err.message().contains("says nothing"), "{err}");
        assert_eq!(text_of(&svc, &seat, "a.py").await, None);
    });
}

#[test]
fn a_server_that_does_not_answer_changes_nothing_also_in_rust() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let rs = "fn area() {}\n";
        let (svc, seat) = project(d.path(), &[("a.rs", rs)]).await;
        let f = fake(Ok("rust-analyzer"), |_| {
            Err(villa::Error::unavailable("the server is loading"))
        })
        .await;
        let def = format!("a.rs:1@{}", line_hash(rs));
        let ask = from_args(&serde_json::json!({"def": def, "to": "size"})).unwrap();
        let err = rename(&f, &svc, &seat, &ask, &["a.rs".to_owned()], &[])
            .await
            .unwrap_err();
        assert!(err.message().contains("the server is loading"), "{err}");
        assert_eq!(text_of(&svc, &seat, "a.rs").await, None);
    });
}

#[test]
fn a_server_that_does_not_rename_the_definition_itself_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF), ("b.py", USE)]).await;
        let f = fake(Ok("pyright"), |ask| {
            let mut said = edits(ask);
            said.places.remove(0);
            Ok(said)
        })
        .await;
        let err = rename(&f, &svc, &seat, &asked("size"), &all(), &[])
            .await
            .unwrap_err();
        assert!(err.message().contains("definition itself"), "{err}");
        assert_eq!(text_of(&svc, &seat, "b.py").await, None);
    });
}

#[test]
fn while_no_server_can_run_rust_is_left_to_the_built_rules() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.rs", "fn area() {}\n")]).await;
        let f = fake(Err("off"), |_| Ok(ServerSaid::default())).await;
        let ask = from_args(&serde_json::json!({"def": "a.rs:1", "to": "size"})).unwrap();
        let done = rename(&f, &svc, &seat, &ask, &["a.rs".to_owned()], &[]).await;
        assert_eq!(done.unwrap(), None);
    });
}

#[test]
fn with_no_server_another_language_lists_each_place_as_open() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF), ("b.py", USE)]).await;
        let f = fake(Err("off"), |_| panic!("no server is asked")).await;
        let err = rename(&f, &svc, &seat, &asked("size"), &all(), &[])
            .await
            .unwrap_err();
        assert!(err.message().contains("3 uses"), "{err}");
        assert_eq!(text_of(&svc, &seat, "a.py").await, None);
    });
}

#[test]
fn a_text_that_is_not_the_one_the_server_saw_is_not_written() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF), ("b.py", USE)]).await;
        let f = fake(Ok("pyright"), |ask| {
            let mut said = edits(ask);
            said.marks[1].1 = eitri::text_mark("another text");
            Ok(said)
        })
        .await;
        let err = rename(&f, &svc, &seat, &asked("size"), &all(), &[])
            .await
            .unwrap_err();
        assert!(err.message().contains("changed while"), "{err}");
        assert_eq!(text_of(&svc, &seat, "a.py").await, None);
    });
}

#[test]
fn an_edit_of_a_file_that_the_session_may_not_change_refuses_the_rename() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF), ("b.py", USE)]).await;
        let f = fake(Ok("pyright"), rename_answer(elsewhere)).await;
        let only = ["a.py".to_owned()];
        let err = rename(&f, &svc, &seat, &asked("size"), &only, &[])
            .await
            .unwrap_err();
        assert!(err.message().contains("may not change"), "{err}");
        assert_eq!(text_of(&svc, &seat, "a.py").await, None);
    });
}

#[test]
fn an_edit_of_a_text_that_does_not_hold_the_name_refuses_the_rename() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF), ("b.py", USE)]).await;
        let f = fake(Ok("pyright"), |ask| {
            let mut said = edits(ask);
            said.places.push(place(&ask.root, "a.py", 1, 4, "size"));
            Ok(said)
        })
        .await;
        let err = rename(&f, &svc, &seat, &asked("size"), &all(), &[])
            .await
            .unwrap_err();
        assert!(err.message().contains("does not hold"), "{err}");
        assert_eq!(text_of(&svc, &seat, "a.py").await, None);
    });
}

#[test]
fn a_file_that_is_kept_from_the_session_goes_to_no_server() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF), ("b.py", USE)]).await;
        let edits = [("a.py", 2, "    return r  # n\n"), ("b.py", 3, "y = 2\n")];
        for (path, line, new) in edits {
            let change = hefill::apply::Change {
                at: hefill::apply::Target::Range {
                    path: path.to_owned(),
                    start: line,
                    end: line,
                },
                new: new.to_owned(),
            };
            svc.overlay_edit(&seat, vec![change]).await.unwrap();
        }
        let f = fake(Ok("pyright"), |_| Err(villa::Error::unavailable("enough"))).await;
        let only = ["a.py".to_owned()];
        rename(&f, &svc, &seat, &asked("size"), &only, &[])
            .await
            .unwrap_err();
        assert_eq!(*saman::lock(&f.got), [seat.root.join("a.py")]);
    });
}

#[test]
fn a_place_that_the_server_gives_to_this_definition_and_did_not_rename_stops_the_rename() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF), ("b.py", USE)]).await;
        let here = |ask: &ServerAsk| ServerSaid {
            places: vec![place(&ask.root, "a.py", 0, 4, "")],
            ..ServerSaid::default()
        };
        let f = fake(Ok("pyright"), rename_answer(here)).await;
        let err = rename(&f, &svc, &seat, &asked("size"), &all(), &[])
            .await
            .unwrap_err();
        assert!(err.message().contains("did not rename it"), "{err}");
        assert_eq!(text_of(&svc, &seat, "a.py").await, None);
    });
}

#[test]
fn a_server_is_asked_about_200_places_at_most() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let many = "area\n".repeat(ASKED_MAX + 5);
        let (svc, seat) = project(d.path(), &[("a.py", DEF), ("c.py", &many)]).await;
        let count = Arc::new(Mutex::new(0));
        let counted = count.clone();
        let f = fake(Ok("pyright"), move |ask| {
            Ok(match ask.what {
                ServerWhat::Rename(_) => ServerSaid {
                    places: vec![place(&ask.root, "a.py", 0, 4, "size")],
                    ..ServerSaid::default()
                },
                _ => {
                    *saman::lock(&counted) += 1;
                    elsewhere(ask)
                }
            })
        })
        .await;
        let files = ["a.py".to_owned(), "c.py".to_owned()];
        let err = rename(&f, &svc, &seat, &asked("size"), &files, &[])
            .await
            .unwrap_err();
        assert!(err.message().contains("too many places"), "{err}");
        assert_eq!(*saman::lock(&count), ASKED_MAX);
    });
}

#[test]
fn a_text_that_changed_before_the_write_stops_it() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF)]).await;
        let held = BTreeMap::from([("a.py".to_owned(), "def old():\n".to_owned())]);
        let change = hefill::apply::Change {
            at: hefill::apply::Target::Range {
                path: "a.py".to_owned(),
                start: 1,
                end: 1,
            },
            new: "def size(r):\n".to_owned(),
        };
        let err = svc
            .overlay_proven(&seat, held, vec![change])
            .await
            .unwrap_err();
        assert!(err.message().contains("changed while"), "{err}");
        assert_eq!(text_of(&svc, &seat, "a.py").await, None);
    });
}

#[test]
fn a_deleted_file_of_the_servers_language_is_named() {
    let file = |path: &str, after: Option<&str>| Changed {
        path: path.to_owned(),
        before: None,
        after: after.map(str::to_owned),
    };
    let overlay = [
        file("notes.md", None),
        file("b.py", Some("x")),
        file("c.py", None),
    ];
    let python = |p: &str| p.ends_with(".py");
    assert_eq!(deleted(&overlay, &python), Some("c.py"));
    assert_eq!(deleted(&overlay[..2], &python), None);
}

#[test]
fn a_check_says_which_server_does_not_run_and_what_turns_it_on() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", "a = 1\n")]).await;
        let change = hefill::apply::Change {
            at: hefill::apply::Target::Range {
                path: "a.py".to_owned(),
                start: 1,
                end: 1,
            },
            new: "a = x\n".to_owned(),
        };
        svc.overlay_edit(&seat, vec![change]).await.unwrap();
        let why = "the language server pyright does not run: `drgnx servers allow`";
        for (server, lines) in [(Err(why), 1), (Err(""), 0)] {
            let f = fake(server, |_| panic!("no server is asked")).await;
            let mut verdict = Verdict {
                files: vec!["a.py".to_owned()],
                ..Verdict::default()
            };
            problems(&f, &svc, &seat, &mut verdict).await.unwrap();
            assert_eq!(verdict.no_types.len(), lines, "{server:?}");
        }
    });
}

/// A project whose `b.py` has a changed line, and what [`prune`] makes of it with ANSWER.
async fn pruned(
    dir: &Path,
    answer: impl Fn(&ServerAsk) -> villa::Result<ServerSaid> + Send + Sync + 'static,
) -> (
    Service,
    Seat,
    villa::Result<super::super::imports::Imported>,
) {
    let (svc, seat) = project(dir, &[("b.py", "import os\nx = 1\n")]).await;
    let change = hefill::apply::Change {
        at: hefill::apply::Target::Range {
            path: "b.py".to_owned(),
            start: 2,
            end: 2,
        },
        new: "x = 2\n".to_owned(),
    };
    svc.overlay_edit(&seat, vec![change]).await.unwrap();
    let f = fake(Ok("pyright"), answer).await;
    let mut done = super::super::imports::Imported::default();
    let made = match prune(&f, &svc, &seat, &["b.py".to_owned()]).await {
        Ok(p) => p.write(&f, &svc, &seat, &mut done).await.map(|()| done),
        Err(e) => Err(e),
    };
    (svc, seat, made)
}

/// The server that takes the unused import of line 1 out, of the file REL.
fn takes_out(
    rel: &'static str,
) -> impl Fn(&ServerAsk) -> villa::Result<ServerSaid> + Send + Sync + 'static {
    move |ask: &ServerAsk| {
        let places = match &ask.what {
            ServerWhat::Source(kind) if kind == "source.removeUnusedImports" => vec![ServerPlace {
                path: ask.root.join(rel),
                line: 0,
                column: 0,
                end_line: 1,
                end_column: 0,
                text: String::new(),
            }],
            _ => Vec::new(),
        };
        Ok(ServerSaid {
            places,
            ..ServerSaid::default()
        })
    }
}

#[test]
fn prune_writes_what_the_server_takes_out() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat, done) = pruned(d.path(), takes_out("b.py")).await;
        assert!(done.unwrap().text().contains("pyright"));
        assert_eq!(text_of(&svc, &seat, "b.py").await.unwrap(), "x = 2\n");
    });
}

#[test]
fn an_import_change_of_another_file_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat, done) = pruned(d.path(), takes_out("c.py")).await;
        let err = done.unwrap_err();
        assert!(err.message().contains("another file"), "{err}");
        let text = text_of(&svc, &seat, "b.py").await.unwrap();
        assert_eq!(text, "import os\nx = 2\n");
    });
}

#[test]
fn a_server_with_no_import_change_is_said() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (_svc, _seat, done) = pruned(d.path(), |_| Ok(ServerSaid::default())).await;
        let text = done.unwrap().text();
        assert!(text.contains("offers no change"), "{text}");
    });
}

/// The references of `area`: the definition, the import and the call.
fn references(ask: &ServerAsk) -> villa::Result<ServerSaid> {
    Ok(match ask.what {
        ServerWhat::References => ServerSaid {
            places: vec![
                place(&ask.root, "a.py", 0, 4, ""),
                place(&ask.root, "b.py", 0, 14, ""),
                place(&ask.root, "b.py", 1, 4, ""),
            ],
            ..ServerSaid::default()
        },
        _ => elsewhere(ask),
    })
}

fn added() -> super::super::signature::Signature {
    let def = format!("a.py:1@{}", line_hash("def area(r):\n"));
    let edits = serde_json::json!([{"add": {"at": 1, "decl": "u=None", "value": "2"}}]);
    super::super::signature::from_args(&serde_json::json!({"def": def, "edits": edits})).unwrap()
}

#[test]
fn a_signature_changes_the_calls_that_the_server_lists() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF), ("b.py", USE)]).await;
        let f = fake(Ok("pyright"), references).await;
        let done = signature(&f, &svc, &seat, &added(), &all(), &[])
            .await
            .unwrap();
        assert_eq!(done.calls, 1);
        let a = text_of(&svc, &seat, "a.py").await.unwrap();
        assert_eq!(a, "def area(r, u=None):\n    return r\n");
        let b = text_of(&svc, &seat, "b.py").await.unwrap();
        assert_eq!(b, "from a import area\nx = area(1, 2)\ny = other.area\n");
    });
}

/// The refusal of a signature change of `area`, whose definition is at the line and column DEF of `a.py` with the text
/// TEXT, with the call at CALL and the new parameter DECL.
fn signature_refused(
    text: &'static str,
    (def, call): ((u32, u32), (u32, u32)),
    decl: &str,
) -> String {
    let d = tempfile::tempdir().unwrap();
    let head = text.split_inclusive('\n').nth(def.0 as usize).unwrap();
    let at = format!("a.py:{}@{}", def.0 + 1, line_hash(head));
    let edits = serde_json::json!([{"add": {"at": 1, "decl": decl, "value": "2"}}]);
    let args = serde_json::json!({"def": at, "edits": edits});
    let change = super::super::signature::from_args(&args).unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", text)]).await;
        let f = fake(Ok("pyright"), move |ask| {
            let places = [def, call].map(|(l, c)| place(&ask.root, "a.py", l, c, ""));
            Ok(match ask.what {
                ServerWhat::References => ServerSaid {
                    places: places.to_vec(),
                    ..ServerSaid::default()
                },
                _ => ServerSaid::default(),
            })
        })
        .await;
        let files = ["a.py".to_owned()];
        let err = signature(&f, &svc, &seat, &change, &files, &[])
            .await
            .unwrap_err();
        assert_eq!(text_of(&svc, &seat, "a.py").await, None, "{err}");
        err.message().to_owned()
    })
}

#[test]
fn a_method_called_with_fewer_arguments_keeps_its_signature() {
    let text = "class S:\n    def area(self, r):\n        return r\n\n\ns = S()\ns.area(1)\n";
    let err = signature_refused(text, ((1, 8), (6, 2)), "u=None");
    assert!(err.contains("the value that it is called on"), "{err}");
}

#[test]
fn a_list_with_a_comment_or_with_no_comma_keeps_its_signature() {
    let text = "def area(r):\n    return r\n\n\narea(1,  # one\n)\n";
    let err = signature_refused(text, ((0, 4), (4, 0)), "u=None");
    assert!(err.contains("has a comment"), "{err}");
    let text = "def area(r):\n    return r\n\n\narea(1 2)\n";
    let err = signature_refused(text, ((0, 4), (4, 0)), "u=None");
    assert!(err.contains("commas"), "{err}");
}

#[test]
fn a_signature_that_would_not_parse_is_not_written() {
    let text = "def area(r):\n    return r\n\n\narea(1)\n";
    let err = signature_refused(text, ((0, 4), (4, 0)), "u=(");
    assert!(err.contains("does not parse"), "{err}");
}

#[test]
fn a_signature_with_no_server_says_how_to_get_one() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", DEF)]).await;
        let why = "the language server pyright does not run: `drgnx servers allow`";
        let f = fake(Err(why), |_| panic!("no server is asked")).await;
        let err = signature(&f, &svc, &seat, &added(), &all(), &[])
            .await
            .unwrap_err();
        assert!(err.message().contains("drgnx servers allow"), "{err}");
        assert!(!err.message().contains("only a Rust"), "{err}");
    });
}

mod moved;

#[test]
fn a_problem_of_a_server_is_listed_on_a_changed_line_and_stops_no_commit() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let (svc, seat) = project(d.path(), &[("a.py", "a = 1\nb = 2\nc = 3\nd = 4\n")]).await;
        let change = hefill::apply::Change {
            at: hefill::apply::Target::Range {
                path: "a.py".to_owned(),
                start: 4,
                end: 4,
            },
            new: "d = x\n".to_owned(),
        };
        svc.overlay_edit(&seat, vec![change]).await.unwrap();
        let f = fake(Ok("pyright"), |ask| {
            Ok(ServerSaid {
                places: vec![
                    place(&ask.root, "a.py", 0, 0, "error: old"),
                    place(&ask.root, "a.py", 3, 4, "error: x is not defined"),
                ],
                ..ServerSaid::default()
            })
        })
        .await;
        let mut verdict = Verdict {
            files: vec!["a.py".to_owned()],
            ..Verdict::default()
        };
        problems(&f, &svc, &seat, &mut verdict).await.unwrap();
        assert_eq!(
            verdict.problems,
            [Problem::Server {
                path: "a.py".to_owned(),
                line: 4,
                text: "error: x is not defined".to_owned(),
            }]
        );
        assert!(!verdict.problems.iter().any(Problem::stops));
    });
}
