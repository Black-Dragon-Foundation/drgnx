//! The hub's side of a terminal's life: adoption by pid and start time, the hello's protocol, the session's grace.
//! The workers here are fakes on the terminal's socket (the real worker's rows are in drgnx-term's tests).

use super::*;
use glugg::proto::PROTO;
use tokio::net::UnixListener;

#[derive(Default)]
struct Events(Mutex<Vec<(u64, String, Value)>>);

impl Sink for Events {
    fn send(&self, conn: u64, event: &str, data: Value) -> bool {
        saman::lock(&self.0).push((conn, event.to_owned(), data));
        true
    }
}

/// A fake worker on SOCKET: says hello with PROTO, then hands each line it reads to the receiver.
fn fake_worker(socket: &Path, proto: (u32, u32)) -> mpsc::UnboundedReceiver<In> {
    let l = UnixListener::bind(socket).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    crate::clock::spawn_untracked(module_path!(), async move {
        let (s, _) = l.accept().await.unwrap();
        let (r, mut w) = s.into_split();
        let hello = Out::Hello {
            proto,
            pid: std::process::id(),
            shell_pid: 4242,
        };
        let line = serde_json::to_string(&hello).unwrap() + "\n";
        w.write_all(line.as_bytes()).await.unwrap();
        let mut r = BufReader::new(r);
        let mut line = String::new();
        while r.read_line(&mut line).await.unwrap_or(0) > 0 {
            if let Ok(m) = serde_json::from_str::<In>(&line) {
                annall::done(tx.send(m), "tx send");
            }
            line.clear();
        }
        drop(w);
    });
    rx
}

/// A record of this process (alive, by pid and start time) for terminal ID in DIR.
fn record(b: &saman::Blocking, dir: &Path, id: &str, session: &str) -> Record {
    let pid = std::process::id() as i32;
    let rec = Record {
        id: id.into(),
        unit: None,
        pid,
        start_time: draugr::start_time(b, pid).unwrap(),
        shell_pid: Some(4242),
        socket: dir.join(format!("{id}.sock")),
        view: format!("term:{id}"),
        class: "gui".into(),
        cwd: "/".into(),
        session: Some(session.into()),
        ..Record::default()
    };
    rec.write(b, dir).unwrap();
    rec
}

/// A program of an agent wrote into a terminal: the mark is there when the call returns, the first agent stays, a
/// later write of the record does not take it away, and the record's end does.
#[test]
fn a_terminal_that_an_agent_typed_into_keeps_the_mark() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let rec = record(b, tmp.path(), "aa", "s1");
            let _rx = fake_worker(&rec.socket, PROTO);
            let (t, _ev) = open(tmp.path()).await;
            let typed_by = |t: &Terms| t.started(rec.pid, rec.start_time).and_then(|s| s.typed_by);
            assert_eq!(typed_by(&t), None);
            t.typed_into("aa", "claude").await.unwrap();
            t.typed_into("aa", "codex").await.unwrap();
            assert_eq!(typed_by(&t).as_deref(), Some("claude"));
            rec.write(b, tmp.path()).unwrap();
            assert_eq!(
                registry::typed_by(b, tmp.path(), "aa").as_deref(),
                Some("claude")
            );
            Record::remove(b, tmp.path(), "aa");
            assert_eq!(registry::typed_by(b, tmp.path(), "aa"), None);
        })
    })
    .unwrap();
}

/// A hub that comes after reads the mark beside the record.
#[test]
fn an_adopted_terminal_keeps_that_an_agent_typed_into_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let rec = record(b, tmp.path(), "aa", "s1");
            registry::keep_typed_by(b, tmp.path(), "aa", "claude").unwrap();
            let _rx = fake_worker(&rec.socket, PROTO);
            let (t, _ev) = open(tmp.path()).await;
            let worker = t.started(rec.pid, rec.start_time).expect("a worker");
            assert_eq!(worker.typed_by.as_deref(), Some("claude"));
        })
    })
    .unwrap();
}

/// The next message the worker hears but `term/list`'s status questions (a fake worker never answers them).
async fn next(rx: &mut mpsc::UnboundedReceiver<In>) -> In {
    loop {
        match crate::clock::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the worker heard nothing")
            .expect("the hub dropped the worker")
        {
            In::Status { .. } => {}
            m => return m,
        }
    }
}

/// What the worker heard so far, but status questions.
fn heard(rx: &mut mpsc::UnboundedReceiver<In>) -> Vec<In> {
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|m| !matches!(m, In::Status { .. }))
        .collect()
}

async fn open(dir: &Path) -> (Terms, Arc<Events>) {
    let t = Terms::default();
    let ev = Arc::new(Events::default());
    t.open(dir.to_path_buf(), ev.clone(), 7).await;
    (t, ev)
}

#[test]
fn adopts_by_pid_and_start_time_without_systemd() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let rec = record(b, dir, "aa", "s1");
            let mut rx = fake_worker(&rec.socket, PROTO);
            // a worker that died while no hub ran: a pid that is not the process of its start time
            let mut dead = record(b, dir, "bb", "s1");
            dead.start_time += 1;
            dead.write(b, dir).unwrap();
            let (t, ev) = open(dir).await;
            assert_eq!(
                t.record("aa").map(|r| r.shell_pid),
                Some(Some(4242)),
                "adopted"
            );
            assert_eq!(t.is_old("aa"), Some(false));
            assert!(t.record("bb").is_none(), "the dead one is not adopted");
            assert!(
                !eitri::fs::present_async(&dir.join("bb.json")).await,
                "its record goes"
            );
            // its session says hello again: the worker draws for that connection, from a reset
            t.hello(b, 3, "s1");
            match next(&mut rx).await {
                In::Attach {
                    view, class, hub, ..
                } => assert_eq!((view.as_str(), class.as_str(), hub), ("term:aa", "gui", 7)),
                m => panic!("expected an attach, got {m:?}"),
            }
            assert!(t.send("aa", &In::Text { text: "x".into() }));
            assert!(matches!(next(&mut rx).await, In::Text { .. }));
            let _only_when_used_elsewhere = &ev;
        })
    })
    .unwrap();
}

#[test]
fn old_minor_protocol_is_adopted() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let rec = record(b, tmp.path(), "aa", "s1");
            let mut rx = fake_worker(&rec.socket, (PROTO.0, PROTO.1 + 5));
            let (t, _ev) = open(tmp.path()).await;
            assert_eq!(
                t.is_old("aa"),
                Some(false),
                "a newer minor speaks this hub's protocol"
            );
            assert!(t.send("aa", &In::Text { text: "x".into() }));
            assert!(matches!(next(&mut rx).await, In::Text { .. }));
        })
    })
    .unwrap();
}

#[test]
fn major_mismatch_marks_terminal_old() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let rec = record(b, tmp.path(), "aa", "s1");
            let mut rx = fake_worker(&rec.socket, (PROTO.0 + 1, 0));
            let (t, _ev) = open(tmp.path()).await;
            assert_eq!(t.is_old("aa"), Some(true), "from before the update");
            assert!(
                !t.send("aa", &In::Text { text: "x".into() }),
                "nothing but close is sent to it"
            );
            let st = t.list(Duration::from_millis(200), None).await;
            assert!(
                st[0].old && st[0].running,
                "listed as old, its program counted as running: {st:?}"
            );
            assert!(t.send("aa", &In::Close { signal: None }));
            assert!(matches!(next(&mut rx).await, In::Close { .. }));
        })
    })
    .unwrap();
}

/// Terminal ID's entry in `term/list` as session SESSION asks.
async fn listed(t: &Terms, id: &str, session: Option<&str>) -> Status {
    t.list(Duration::from_millis(200), session)
        .await
        .into_iter()
        .find(|s| s.id == id)
        .expect("listed")
}

#[test]
fn orphaned_at_once_detached_after_the_grace() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let rec = record(b, dir, "aa", "s1");
            let mut rx = fake_worker(&rec.socket, PROTO);
            let (t, ev) = open(dir).await;
            t.hello(b, 3, "s1");
            assert!(matches!(next(&mut rx).await, In::Attach { .. }));
            // another editor, live all along
            t.hello(b, 9, "s2");
            let s = listed(&t, "aa", Some("s1")).await;
            assert!(s.mine && !s.orphaned && s.detached_at.is_none(), "{s:?}");
            // times on the hub's clock, the one its session watcher ticks on: a made-up one would be long past the grace late
            // in a run of many tests in one process, and the watcher would detach early
            let at = mono_ms();
            t.gone_at(3, at);
            assert!(
                matches!(next(&mut rx).await, In::Detach),
                "no client: the worker stops drawing"
            );
            let s = listed(&t, "aa", Some("s2")).await;
            assert!(s.orphaned && !s.mine, "offered at once: {s:?}");
            t.tick(b, at + life::GRACE_MS - 1);
            // a reconnect within the grace keeps it
            t.hello(b, 4, "s1");
            assert!(matches!(next(&mut rx).await, In::Attach { .. }));
            assert!(!listed(&t, "aa", Some("s2")).await.orphaned);
            let at = mono_ms();
            t.gone_at(4, at);
            assert!(matches!(next(&mut rx).await, In::Detach));
            t.tick(b, at + life::GRACE_MS);
            let s = listed(&t, "aa", Some("s2")).await;
            assert!(s.detached_at.is_some(), "detached: {s:?}");
            assert!(
                registry::read_all(b, dir)[0].detached_at.is_some(),
                "in the record"
            );
            assert!(
                !heard(&mut rx).iter().any(|m| matches!(m, In::Close { .. })),
                "a detached terminal keeps running"
            );
            let got: Vec<(u64, String, Value)> = saman::lock(&ev.0).clone();
            assert!(
                got.contains(&(9, "term/detached".into(), json!({"ids": ["aa"]}))),
                "the live session hears of it: {got:?}"
            );
        })
    })
    .unwrap();
}

#[test]
fn an_attached_terminal_is_not_offered() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let rec = record(b, tmp.path(), "aa", "s1");
            let mut rx = fake_worker(&rec.socket, PROTO);
            let (t, _ev) = open(tmp.path()).await;
            t.hello(b, 3, "s1");
            assert!(matches!(next(&mut rx).await, In::Attach { .. }));
            t.hello(b, 9, "s2");
            let ask = runstav::methods::term::TermAttach {
                id: "aa".into(),
                cols: 80,
                rows: 24,
                cell_px: (8, 16),
                rows_in_sja: false,
            };
            assert!(
                t.attach_to(b, 9, &ask).is_err(),
                "no stealing from a live editor"
            );
            // the hub's clock, as above
            let at = mono_ms();
            t.gone_at(3, at);
            assert!(matches!(next(&mut rx).await, In::Detach));
            let rec = t.attach_to(b, 9, &ask).unwrap();
            assert_eq!(
                rec.session.as_deref(),
                Some("s2"),
                "moved to the new session"
            );
            match next(&mut rx).await {
                In::Resize {
                    cols: 80,
                    rows: 24,
                    redraw: true,
                    ..
                } => {}
                m => panic!("expected a redrawing resize, got {m:?}"),
            }
            assert!(matches!(next(&mut rx).await, In::Attach { .. }));
            let s = listed(&t, "aa", Some("s2")).await;
            assert!(s.mine && !s.orphaned && s.detached_at.is_none(), "{s:?}");
            // the old session's grace no longer reaches it
            t.tick(b, at + life::GRACE_MS);
            assert!(listed(&t, "aa", Some("s2")).await.detached_at.is_none());
        })
    })
    .unwrap();
}

#[test]
fn a_detached_terminal_survives_a_hub_restart() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let mut rec = record(b, dir, "aa", "s1");
            rec.session = None;
            rec.detached_at = Some(1_700_000_000_000);
            rec.write(b, dir).unwrap();
            let mut rx = fake_worker(&rec.socket, PROTO);
            let (t, _ev) = open(dir).await;
            t.tick(b, 10 * life::GRACE_MS);
            let s = listed(&t, "aa", None).await;
            assert_eq!(s.detached_at, Some(1_700_000_000_000), "{s:?}");
            assert_eq!(heard(&mut rx), [], "nothing sent: not closed");
        })
    })
    .unwrap();
}

#[test]
fn session_end_keeps_the_terminals_it_names() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let a = record(b2, tmp.path(), "aa", "s1");
            let b = record(b2, tmp.path(), "bb", "s1");
            let mut ra = fake_worker(&a.socket, PROTO);
            let mut rb = fake_worker(&b.socket, PROTO);
            let (t, ev) = open(tmp.path()).await;
            t.hello(b2, 3, "s1");
            t.hello(b2, 9, "s2");
            assert!(matches!(next(&mut ra).await, In::Attach { .. }));
            assert!(matches!(next(&mut rb).await, In::Attach { .. }));
            assert_eq!(t.end_session(b2, "s1", &["aa".to_owned()]), 1, "one closed");
            assert!(matches!(next(&mut ra).await, In::Detach), "kept, detached");
            assert!(matches!(next(&mut rb).await, In::Close { signal: None }));
            let s = listed(&t, "aa", Some("s2")).await;
            assert!(s.detached_at.is_some() && !s.mine, "{s:?}");
            assert!(saman::lock(&ev.0).contains(&(
                9,
                "term/detached".into(),
                json!({"ids": ["aa"]})
            )));
        })
    })
    .unwrap();
}

#[test]
fn hello_alone_keeps_terminals_where_they_draw() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let rec = record(b, tmp.path(), "aa", "s1");
            let mut rx = fake_worker(&rec.socket, PROTO);
            let (t, _ev) = open(tmp.path()).await;
            // a connection of the session that does not subscribe (the editor's call connection) moves nothing
            t.note_session(5, "s1");
            assert_eq!(t.session_of(5).as_deref(), Some("s1"));
            assert!(t.send("aa", &In::Text { text: "x".into() }));
            assert!(
                matches!(next(&mut rx).await, In::Text { .. }),
                "no attach came before the text"
            );
        })
    })
    .unwrap();
}

#[test]
fn an_editor_holding_rows_in_sja_gets_them_on_the_raw_line() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let rec = record(b, tmp.path(), "aa", "s1");
            let mut rx = fake_worker(&rec.socket, PROTO);
            let (t, ev) = open(tmp.path()).await;
            t.hello(b, 3, "s1");
            let patch = || Out::Patch {
                patch: Box::new(rodd::Patch {
                    view: "term:aa".into(),
                    class: "gui".into(),
                    hub: 7,
                    base: 0,
                    version: 1,
                    env_epoch: 2,
                    ops: vec![],
                    images: vec![],
                    styles: vec![],
                    term: None,
                    model: None,
                }),
            };
            // the env says where the rows are held; the worker hears the epoch either way
            assert!(t.env("aa", 2, false));
            t.on_line("aa", patch());
            assert!(t.env("aa", 2, true));
            t.on_line("aa", patch());
            // the worker hears the hello's attach, then each env
            while !matches!(next(&mut rx).await, In::Env { env_epoch: 2 }) {}
            let got: Vec<(u64, String, Value)> = saman::lock(&ev.0).clone();
            let got: Vec<&(u64, String, Value)> = got
                .iter()
                .filter(|(_, e, _)| e.starts_with("view-"))
                .collect();
            assert_eq!(got.len(), 2, "{got:?}");
            assert_eq!((got[0].0, got[0].1.as_str()), (3, "view-patch"));
            assert_eq!(got[0].2["view"], "term:aa");
            assert_eq!((got[1].0, got[1].1.as_str()), (3, "view-model"));
            assert_eq!(got[1].2["view"], "term:aa");
            assert_eq!(
                got[1].2["rows"], got[0].2,
                "the rows line carries the patch whole"
            );
        })
    })
    .unwrap();
}

#[test]
fn clean_exit_closes_at_once() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let a = record(b2, tmp.path(), "aa", "s1");
            let b = record(b2, tmp.path(), "bb", "s2");
            let mut ra = fake_worker(&a.socket, PROTO);
            let mut rb = fake_worker(&b.socket, PROTO);
            let (t, _ev) = open(tmp.path()).await;
            t.end_session(b2, "s1", &[]);
            assert!(matches!(next(&mut ra).await, In::Close { signal: None }));
            assert!(rb.try_recv().is_err(), "another session's terminal stays");
        })
    })
    .unwrap();
}

#[test]
fn a_clipboard_read_reaches_the_owner_and_its_answer_the_worker() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let rec = record(b, dir, "aa", "s1");
            let l = UnixListener::bind(&rec.socket).unwrap();
            let (heard_tx, mut heard) = mpsc::unbounded_channel();
            let worker = crate::clock::spawn_untracked(module_path!(), async move {
                let (s, _) = l.accept().await.unwrap();
                let (r, mut w) = s.into_split();
                for out in [
                    Out::Hello {
                        proto: PROTO,
                        pid: 1,
                        shell_pid: 4242,
                    },
                    Out::ClipboardRead {
                        req: 5,
                        primary: false,
                    },
                ] {
                    w.write_all((serde_json::to_string(&out).unwrap() + "\n").as_bytes())
                        .await
                        .unwrap();
                    crate::clock::sleep(Duration::from_millis(100)).await;
                }
                let mut r = BufReader::new(r);
                let mut line = String::new();
                while r.read_line(&mut line).await.unwrap_or(0) > 0 {
                    if let Ok(m @ In::ClipboardReply { .. }) = serde_json::from_str::<In>(&line) {
                        annall::done(heard_tx.send(m), "heard_tx send");
                    }
                    line.clear();
                }
            });
            let (t, ev) = open(dir).await;
            t.hello(b, 3, "s1");
            for _ in 0..100 {
                if saman::lock(&ev.0)
                    .iter()
                    .any(|(_, e, _)| e == "term/clipboard-read")
                {
                    break;
                }
                crate::clock::sleep(Duration::from_millis(20)).await;
            }
            let got = saman::lock(&ev.0).clone();
            assert!(
                got.contains(&(
                    3,
                    "term/clipboard-read".into(),
                    json!({"id": "aa", "req": 5, "primary": false})
                )),
                "{got:?}"
            );
            assert!(t.send(
                "aa",
                &In::ClipboardReply {
                    req: 5,
                    text: Some("hi".into())
                }
            ));
            let m = crate::clock::timeout(Duration::from_secs(5), heard.recv())
                .await
                .expect("the worker never heard the answer");
            assert_eq!(
                m,
                Some(In::ClipboardReply {
                    req: 5,
                    text: Some("hi".into())
                })
            );
            worker.abort();
        })
    })
    .unwrap();
}

#[test]
fn exit_reaches_the_owner_and_the_record_goes() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let rec = record(b, dir, "aa", "s1");
            let l = UnixListener::bind(&rec.socket).unwrap();
            let worker = crate::clock::spawn_untracked(module_path!(), async move {
                let (s, _) = l.accept().await.unwrap();
                let (_r, mut w) = s.into_split();
                for out in [
                    Out::Hello {
                        proto: PROTO,
                        pid: 1,
                        shell_pid: 4242,
                    },
                    Out::Title {
                        title: "vim".into(),
                    },
                    Out::Exit {
                        code: Some(0),
                        signal: None,
                    },
                ] {
                    w.write_all((serde_json::to_string(&out).unwrap() + "\n").as_bytes())
                        .await
                        .unwrap();
                    // the hub reassigns the owner at its hello first
                    crate::clock::sleep(Duration::from_millis(100)).await;
                }
            });
            let (t, ev) = open(dir).await;
            t.hello(b, 3, "s1");
            crate::clock::timeout(Duration::from_secs(5), worker)
                .await
                .expect("the hub never connected to the worker")
                .unwrap();
            for _ in 0..50 {
                if t.record("aa").is_none() {
                    break;
                }
                crate::clock::sleep(Duration::from_millis(20)).await;
            }
            assert!(t.record("aa").is_none());
            assert!(
                !eitri::fs::present_async(&dir.join("aa.json")).await,
                "its record goes"
            );
            let got: Vec<(u64, String)> = saman::lock(&ev.0)
                .iter()
                .map(|(c, e, _)| (*c, e.clone()))
                .collect();
            assert_eq!(
                got,
                [(3, "term/title".to_owned()), (3, "term/exit".to_owned())]
            );
        })
    })
    .unwrap();
}

#[test]
fn wait_exit_gives_a_command_end_s_status_or_the_program_s_exit() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let rec = record(b, dir, "aa", "s1");
            let l = UnixListener::bind(&rec.socket).unwrap();
            // the worker writes each batch when the test says so, after the test has started waiting
            let (go, mut gone) = mpsc::unbounded_channel::<Vec<Out>>();
            let worker = crate::clock::spawn("test:term-wait-exit", async move {
                let (s, _) = l.accept().await.unwrap();
                let (_r, mut w) = s.into_split();
                let hello = Out::Hello {
                    proto: PROTO,
                    pid: 1,
                    shell_pid: 4242,
                };
                w.write_all((serde_json::to_string(&hello).unwrap() + "\n").as_bytes())
                    .await
                    .unwrap();
                while let Some(batch) = gone.recv().await {
                    for out in batch {
                        w.write_all((serde_json::to_string(&out).unwrap() + "\n").as_bytes())
                            .await
                            .unwrap();
                    }
                }
            });
            let (t, _ev) = open(dir).await;
            t.hello(b, 3, "s1");
            for _ in 0..50 {
                if t.record("aa").is_some() {
                    break;
                }
                crate::clock::sleep(Duration::from_millis(20)).await;
            }
            // OSC 133: a prompt and a command start say nothing; the command's end with its status does
            let first = t.wait_exit("aa");
            go.send(vec![
                Out::Prompt {
                    kind: 1,
                    exit: None,
                },
                Out::Prompt {
                    kind: 3,
                    exit: None,
                },
                Out::Prompt {
                    kind: 4,
                    exit: Some(3),
                },
            ])
            .unwrap();
            let got = crate::clock::timeout(Duration::from_secs(5), first).await;
            assert_eq!(got, Ok(Some(3)), "the command end's status");
            // the program's end: a signal reads as 128 + it, as a shell says
            let second = t.wait_exit("aa");
            go.send(vec![Out::Exit {
                code: None,
                signal: Some(9),
            }])
            .unwrap();
            let got = crate::clock::timeout(Duration::from_secs(5), second).await;
            assert_eq!(got, Ok(Some(137)), "the program's end");
            // no such terminal (this one ended): at once
            let got = crate::clock::timeout(Duration::from_secs(5), t.wait_exit("aa")).await;
            assert_eq!(got, Ok(None));
            drop(go);
            annall::done(
                crate::clock::timeout(Duration::from_secs(5), worker).await,
                "crate::clock::timeout",
            );
        })
    })
    .unwrap();
}

/// A fake worker on SOCKET that says hello, then goes away at the first status question without answering it (a
/// worker whose program ended between the question and its answer).
fn worker_gone_at_status(socket: &Path) -> crate::clock::Spawned<()> {
    let l = UnixListener::bind(socket).unwrap();
    crate::clock::spawn_untracked(module_path!(), async move {
        let (s, _) = l.accept().await.unwrap();
        let (r, mut w) = s.into_split();
        let hello = Out::Hello {
            proto: PROTO,
            pid: std::process::id(),
            shell_pid: 4242,
        };
        let line = serde_json::to_string(&hello).unwrap() + "\n";
        w.write_all(line.as_bytes()).await.unwrap();
        let mut r = BufReader::new(r);
        let mut line = String::new();
        while r.read_line(&mut line).await.unwrap_or(0) > 0 {
            if matches!(serde_json::from_str::<In>(&line), Ok(In::Status { .. })) {
                return;
            }
            line.clear();
        }
    })
}

#[test]
fn a_worker_that_ends_unanswered_releases_the_list() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            // The list waits for each worker's answer on the hub's clock, which stands still while a request is served under
            // the test clock: a worker that ended without answering must end that wait, not leave it to the deadline.
            let tmp = tempfile::tempdir().unwrap();
            let rec = record(b, tmp.path(), "aa", "s1");
            let worker = worker_gone_at_status(&rec.socket);
            let (t, _ev) = open(tmp.path()).await;
            let st = t.list(Duration::from_secs(24 * 3600), None).await;
            assert!(st.iter().all(|s| s.id != "aa") || st[0].running, "{st:?}");
            annall::done(worker.await, "tests");
        })
    })
    .unwrap();
}

/// A fake worker on SOCKET whose program reads the clipboard at once: hello, then `clipboard-read` REQ; each line it
/// hears goes to the receiver.
fn worker_reading_clipboard(socket: &Path, req: u64) -> mpsc::UnboundedReceiver<In> {
    let l = UnixListener::bind(socket).unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    crate::clock::spawn_untracked(module_path!(), async move {
        let (s, _) = l.accept().await.unwrap();
        let (r, mut w) = s.into_split();
        let hello = Out::Hello {
            proto: PROTO,
            pid: std::process::id(),
            shell_pid: 4242,
        };
        let read = Out::ClipboardRead {
            req,
            primary: false,
        };
        for m in [hello, read] {
            let line = serde_json::to_string(&m).unwrap() + "\n";
            w.write_all(line.as_bytes()).await.unwrap();
        }
        let mut r = BufReader::new(r);
        let mut line = String::new();
        while r.read_line(&mut line).await.unwrap_or(0) > 0 {
            if let Ok(m) = serde_json::from_str::<In>(&line) {
                annall::done(tx.send(m), "tx send");
            }
            line.clear();
        }
        drop(w);
    });
    rx
}

#[test]
fn an_unanswered_clipboard_read_is_denied_on_the_hubs_clock() {
    saman::entry(|b| {
        saman::block_on_paused(async move {
            // The worker's read waits for the editor; the hub answers "no" once CLIPBOARD_WAIT has passed on its own clock,
            // never sooner, so a test's clock (not the wall) decides when a read times out.
            let tmp = tempfile::tempdir().unwrap();
            let rec = record(b, tmp.path(), "aa", "s1");
            let mut rx = worker_reading_clipboard(&rec.socket, 9);
            let (_t, _ev) = open(tmp.path()).await;
            let t0 = crate::clock::now();
            let reply = loop {
                let m = crate::clock::timeout(Duration::from_secs(3600), rx.recv())
                    .await
                    .expect("the hub never answered the read")
                    .expect("the hub dropped the worker");
                if let In::ClipboardReply { .. } = m {
                    break m;
                }
            };
            assert!(
                matches!(reply, In::ClipboardReply { req: 9, text: None }),
                "{reply:?}"
            );
            assert!(crate::clock::now().duration_since(t0) >= CLIPBOARD_WAIT);
        })
    })
    .unwrap();
}

/// Whether F is ready after some polls, with the other tasks run in between.
async fn ready_after_polls<F: std::future::Future>(f: &mut std::pin::Pin<Box<F>>) -> bool {
    for _ in 0..50 {
        if std::future::poll_fn(|cx| std::task::Poll::Ready(f.as_mut().poll(cx)))
            .await
            .is_ready()
        {
            return true;
        }
        tokio::task::yield_now().await;
    }
    false
}

// [E] events: with no closed editor session there is no grace to wait for: the wait is pending for ever, and no clock
// wakes it (the grace's end is one deadline, set when a close begins)
#[test]
fn the_grace_wait_is_none_without_a_close() {
    saman::block_on_current(async {
        let mut none = Box::pin(grace_ends(None));
        assert!(!ready_after_polls(&mut none).await, "no close, no wait");
    });
}

/// How a start under test goes: BIN in the worker's place, the limit and the time that counts as slow.
fn start(bin: &Path, limit: Duration, slow: Duration) -> Start {
    Start {
        bin: bin.to_path_buf(),
        limit,
        slow,
    }
}

/// A program at DIR/`worker` with BODY (sh); its `$2` is the socket's path.
fn script(b: &saman::Blocking, dir: &Path, body: &str) -> PathBuf {
    let p = dir.join("worker");
    hlaup::write(b, &p, format!("#!/bin/sh\n{body}\n")).unwrap();
    p
}

/// A terminal that runs COMMAND with ENV beside the PATH.
fn ask(command: &[&str], env: &[(&str, &str)]) -> Spawn {
    let mut all = vec![("PATH".to_owned(), stig::var("PATH").unwrap_or_default())];
    all.extend(env.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())));
    Spawn {
        cwd: "/".into(),
        command: command.iter().map(|&c| c.to_owned()).collect(),
        env: all,
        cols: 40,
        rows: 5,
        class: "gui".into(),
        ..Spawn::default()
    }
}

/// The one record in DIR, once it is written.
async fn one_record(dir: &Path) -> Record {
    skuld::wait_until_async("the start's record", 20, || async {
        let at = dir.to_path_buf();
        crate::clock::blocking(move |b| registry::read_all(b, &at).pop())
            .await
            .ok()
            .flatten()
    })
    .await
}

/// The number that a program wrote to PATH, once it did.
async fn number_in(path: &Path) -> i32 {
    skuld::wait_until_async("a program's number", 20, || async {
        eitri::fs::read_to_string_async(path)
            .await
            .ok()
            .and_then(|s| s.strip_suffix('\n').and_then(|n| n.parse().ok()))
    })
    .await
}

/// Until the process PID has ended (one that nobody has waited for yet has ended too).
async fn gone(what: &str, pid: i32) {
    crate::clock::real_timeout(Duration::from_secs(20), draugr::exit::ended(pid, None))
        .await
        .unwrap_or_else(|_| panic!("{what}: the process still runs"))
        .unwrap();
}

/// Until DIR holds no record.
async fn no_record(dir: &Path) {
    skuld::wait_until_async("the start's record goes", 20, || async {
        let at = dir.to_path_buf();
        crate::clock::blocking(move |b| registry::read_all(b, &at).is_empty())
            .await
            .unwrap()
            .then_some(())
    })
    .await;
}

// a worker that ends before it serves is an answer at once, with its status and its last word; the start's
// environment and the command's arguments can hold keys, and neither is in the answer or in the hub's log
#[test]
fn a_worker_that_ends_at_its_start_says_why_and_names_no_key() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let bin = script(
                b,
                tmp.path(),
                "for last; do :; done\necho first >&2\necho \"no engine for $API_KEY and $last\" >&2\nexit 7",
            );
            let dir = tmp.path().join("term");
            let (t, _ev) = open(&dir).await;
            let log = annall::daily::capture();
            let e = t
                .spawn_from(
                    1,
                    Some("s1".into()),
                    ask(
                        &["/bin/sh", "-c", "sk-canary-argument"],
                        &[("API_KEY", "sk-canary-variable")],
                    ),
                    false,
                    &start(&bin, Duration::from_secs(10), Duration::from_secs(5)),
                )
                .await
                .expect_err("the worker ended")
                .to_string();
            assert!(
                e.contains("ended at its start (exit 7)") && e.contains("no engine for"),
                "the answer has the status and the last line: {e}"
            );
            let log = String::from_utf8_lossy(&saman::lock(&log)).into_owned();
            assert!(log.contains("took_ms"), "the log has the time: {log}");
            assert!(
                !e.contains("sk-canary") && !log.contains("sk-canary"),
                "a key: {e}\n{log}"
            );
            no_record(&dir).await;
        })
    })
    .unwrap();
}

/// Set for the process that is the worker of the test below: where its shell writes its number.
const HELD_WORKER: &str = "HOLL_TEST_HELD_WORKER";

// a worker that runs a shell on its terminal and never serves: at the limit the start says so, and the worker, its
// children and its shell (a session of its own) are gone; a program beside them is not touched
#[test]
fn a_start_at_its_limit_ends_the_worker_and_its_shell_only() {
    if let Some(at) = stig::var(HELD_WORKER) {
        // this process is the worker: the shell on a terminal of its own, then it hangs
        saman::entry(|b| {
            let env = [("PATH".to_owned(), stig::var("PATH").unwrap_or_default())];
            let line = format!("echo $$ > '{at}'; exec sleep 1000");
            let _pty = glugg::pty::Pty::spawn(
                b,
                "/bin/sh",
                &["-c".into(), line],
                "/",
                &env,
                glugg::pty::winsize(40, 5, (0, 0)),
            )
            .unwrap();
            stund::real::sleep_blocking(Duration::from_secs(1000));
        })
        .unwrap();
        return;
    }
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let (shell_at, child_at) = (tmp.path().join("shell"), tmp.path().join("child"));
            let me = std::env::current_exe().unwrap();
            let bin = script(
                b,
                tmp.path(),
                &format!(
                    "sleep 1000 &\necho $! > '{}'\nexec '{}' --exact --nocapture \
                     term::tests::a_start_at_its_limit_ends_the_worker_and_its_shell_only",
                    child_at.display(),
                    me.display()
                ),
            );
            let mut beside = crate::proc::Command::new("sleep");
            beside.arg("1000").new_session();
            let mut beside = beside
                .spawn(
                    b,
                    crate::proc::Io::Null,
                    crate::proc::Io::Null,
                    crate::proc::Io::Null,
                )
                .unwrap();
            let dir = tmp.path().join("term");
            let (t, _ev) = open(&dir).await;
            let how = start(&bin, Duration::from_secs(6), Duration::from_secs(60));
            let held = shell_at.to_string_lossy().into_owned();
            let libs = stig::var("LD_LIBRARY_PATH").unwrap_or_default();
            let env = [(HELD_WORKER, held.as_str()), ("LD_LIBRARY_PATH", &libs)];
            let asked = t.spawn_from(1, Some("s1".into()), ask(&["/bin/sh"], &env), false, &how);
            let seen = async {
                let worker = one_record(&dir).await.pid;
                (
                    worker,
                    number_in(&child_at).await,
                    number_in(&shell_at).await,
                )
            };
            let (e, (worker, child, shell)) = tokio::join!(asked, seen);
            let e = e.expect_err("the worker never serves").to_string();
            assert!(e.contains("the terminal did not start in 6 s"), "{e}");
            gone("the worker ends", worker).await;
            gone("the worker's child ends", child).await;
            gone("the shell ends", shell).await;
            no_record(&dir).await;
            assert!(
                beside.try_wait().unwrap().is_none(),
                "a program beside the terminal still runs"
            );
            beside.kill().unwrap();
            annall::done(beside.wait(), "the program beside");
        })
    })
    .unwrap();
}

/// A program that serves nothing, in a group of its own, and its record in DIR as terminal ID of session `s1`, with the
/// shell's pid SHELL (none: no hub finished its start).
fn held(
    b: &saman::Blocking,
    dir: &Path,
    id: &str,
    shell: Option<u32>,
) -> (crate::proc::Child, Record) {
    let mut cmd = crate::proc::Command::new("sleep");
    cmd.arg("1000").new_session();
    let null = || crate::proc::Io::Null;
    let child = cmd.spawn(b, null(), null(), null()).unwrap();
    let mut rec = record(b, dir, id, "s1");
    rec.pid = child.id() as i32;
    rec.start_time = draugr::start_time(b, rec.pid).unwrap();
    rec.shell_pid = shell;
    rec.write(b, dir).unwrap();
    (child, rec)
}

// a worker that ended and that nobody has waited for yet serves no terminal: its record goes, and no hub waits for its hello
#[test]
fn a_worker_that_is_a_zombie_is_not_alive() {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (mut child, rec) = held(b, dir.path(), "t1", None);
        assert!(adopt::alive(b, &rec));
        child.kill().unwrap();
        // ended, and left as it is: a zombie
        waitid(
            WaitId::Pid(Pid::from_raw(rec.pid).unwrap()),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        )
        .unwrap();
        assert!(!adopt::alive(b, &rec), "ended, not reaped");
        child.wait().unwrap();
        assert!(!adopt::alive(b, &rec));
    })
    .unwrap();
}

/// Catches: two writes of one terminal's record overlap, and the older one lands last: a terminal that the user
/// detached comes back as attached after the hub's next start.
#[test]
fn a_second_write_of_a_record_waits_for_the_first() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let rec = record(b, tmp.path(), "aa", "s1");
            let _rx = fake_worker(&rec.socket, PROTO);
            let (t, _ev) = open(tmp.path()).await;
            let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
            // the second writer: the table changes and its record is written
            let second = {
                let (t, ran) = (t.clone(), ran.clone());
                move |b: &saman::Blocking| {
                    ran.store(true, std::sync::atomic::Ordering::Release);
                    t.keep(b, "aa");
                }
            };
            let (inside, table) = (second.clone(), t.clone());
            // it comes inside the first write when nothing holds it off; else it waits, as on a thread of its own
            *saman::lock(&t.inner.between) = Some(Box::new(move |b| {
                if let Some(term) = lock(&table.inner.state).terms.get_mut("aa") {
                    term.rec.detached_at = Some(5);
                }
                let keeping = table.inner.keeping.get_or_init(saman::Serial::new);
                if keeping.try_enter().is_some() {
                    inside(b);
                }
            }));
            t.keep(b, "aa");
            if !ran.load(std::sync::atomic::Ordering::Acquire) {
                second(b);
            }
            let text = eitri::fs::read_to_string(b, tmp.path().join("aa.json")).unwrap();
            let kept: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(kept["detached_at"], 5, "{kept}");
        })
    })
    .unwrap();
}

/// Catches: each silent worker gets the whole bound of its own: ten that hang hold the list ten times as long.
#[test]
fn silent_workers_share_the_one_bound_of_a_list() {
    saman::entry(|b| {
        saman::block_on_paused(async move {
            let tmp = tempfile::tempdir().unwrap();
            let first = record(b, tmp.path(), "aa", "s1");
            let second = record(b, tmp.path(), "bb", "s1");
            let _rx = (
                fake_worker(&first.socket, PROTO),
                fake_worker(&second.socket, PROTO),
            );
            let (t, _ev) = open(tmp.path()).await;
            let t0 = crate::clock::now();
            let bound = Duration::from_secs(10);
            assert_eq!(t.list(bound, None).await.len(), 2);
            let took = crate::clock::now().duration_since(t0);
            assert!(took < bound * 2, "{took:?}");
        })
    })
    .unwrap();
}

/// A [`fake_worker`] that comes to serve on SOCKET while the hub waits for it.
async fn serves(socket: &Path) -> mpsc::UnboundedReceiver<In> {
    use std::os::unix::fs::PermissionsExt;
    let rx = fake_worker(socket, PROTO);
    // as the real worker: the mode after the bind, so the folder's last word comes when it listens
    let mode = std::fs::Permissions::from_mode(0o600);
    eitri::fs::set_permissions_async(socket, mode)
        .await
        .unwrap();
    rx
}

/// A hub's terminals in DIR, where a start that no hub finished has LIMIT.
async fn open_within(dir: &Path, limit: Duration) -> Terms {
    let t = Terms::default();
    t.open_within(dir.to_path_buf(), Arc::new(Events::default()), 7, limit)
        .await;
    t
}

/// Catches: a worker that is busy at the hub's start is in no list until the hub starts again: its program runs on,
/// and the user can neither see it nor close it.
#[test]
fn a_worker_that_answers_late_is_listed_then() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let rec = record(b, tmp.path(), "aa", "s1");
            let l = UnixListener::bind(&rec.socket).unwrap();
            crate::clock::spawn_untracked(module_path!(), async move {
                // the first connection hears nothing and is kept open; the second one hears the hello
                let (_silent, _) = l.accept().await.unwrap();
                let (mut s, _) = l.accept().await.unwrap();
                let hello = Out::Hello {
                    proto: PROTO,
                    pid: std::process::id(),
                    shell_pid: 4242,
                };
                let line = serde_json::to_string(&hello).unwrap() + "\n";
                s.write_all(line.as_bytes()).await.unwrap();
                use tokio::io::AsyncReadExt as _;
                let mut rest = Vec::new();
                annall::done(s.read_to_end(&mut rest).await, "the hub's end");
            });
            let t = open_within(tmp.path(), Duration::from_millis(50)).await;
            skuld::wait_until_async("the late worker adopted", 30, || async {
                t.record("aa").map(|_| ())
            })
            .await;
        })
    })
    .unwrap();
}

/// The ids of the records in DIR.
fn ids(b: &saman::Blocking, dir: &Path) -> Vec<String> {
    registry::read_all(b, dir)
        .into_iter()
        .map(|r| r.id)
        .collect()
}

// Catches: a worker that runs on for ever and that no hub knows, after the hub stopped in the middle of its start. One
// whose start was finished is not touched, also when it does not answer now
#[test]
fn a_start_that_no_hub_finished_ends_at_the_limit() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let (mut half, rec) = held(b, tmp.path(), "aa", None);
            let (mut whole, _) = held(b, tmp.path(), "bb", Some(4242));
            let t = open_within(tmp.path(), Duration::from_secs(1)).await;
            gone("the worker that never served", rec.pid).await;
            annall::done(half.wait(), "the worker that never served");
            skuld::wait_until_async("its record goes", 20, || async {
                (ids(b, tmp.path()) == ["bb"]).then_some(())
            })
            .await;
            assert!(
                whole.try_wait().unwrap().is_none(),
                "a terminal whose start was finished still runs"
            );
            assert!(t.record("aa").is_none() && t.record("bb").is_none());
            whole.kill().unwrap();
            annall::done(whole.wait(), "the other worker");
        })
    })
    .unwrap();
}

// Catches: a healthy worker that is ended, or lost, because the hub restarted before it served: it is adopted when it
// says its hello. Its editor session is back before that, so it is not detached as one of a session that is gone. The
// other terminals do not wait for it
#[test]
fn a_worker_that_serves_after_the_hubs_restart_is_adopted() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let (mut late, rec) = held(b, dir, "aa", None);
            let other = record(b, dir, "bb", "s1");
            let _other = fake_worker(&other.socket, PROTO);
            let t = open_within(dir, Duration::from_secs(60)).await;
            assert!(t.record("bb").is_some(), "the other terminal is adopted");
            assert!(t.record("aa").is_none(), "this one does not serve yet");
            t.hello(b, 3, "s1");
            let _rx = serves(&rec.socket).await;
            let adopted = skuld::wait_until_async("the late worker is adopted", 20, || async {
                t.record("aa")
            })
            .await;
            assert_eq!(adopted.shell_pid, Some(4242));
            skuld::wait_until_async("its record says that it started", 20, || async {
                registry::read_all(b, dir)
                    .into_iter()
                    .find(|r| r.id == "aa" && r.shell_pid == Some(4242))
            })
            .await;
            t.tick(b, mono_ms() + 10 * life::GRACE_MS);
            assert_eq!(
                t.record("aa").and_then(|r| r.detached_at),
                None,
                "its session lives"
            );
            assert!(late.try_wait().unwrap().is_none(), "nothing ended it");
            late.kill().unwrap();
            annall::done(late.wait(), "the late worker");
        })
    })
    .unwrap();
}

// Catches: a terminal that stays empty, because its session subscribed before the terminal was adopted. A connection of the
// session that did not subscribe takes nothing
#[test]
fn an_adopted_terminal_draws_where_its_session_subscribed_before() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let (mut child, rec) = held(b, dir, "aa", None);
            let (mut other_child, mut other) = held(b, dir, "bb", None);
            other.session = Some("s2".into());
            other.write(b, dir).unwrap();
            let t = Terms::default();
            let ev = Arc::new(Events::default());
            t.open_within(dir.to_path_buf(), ev.clone(), 7, Duration::from_secs(60))
                .await;
            t.note_session(2, "s1");
            t.hello(b, 3, "s1");
            t.note_session(4, "s1");
            t.note_session(5, "s2");

            let mut rx = serves(&rec.socket).await;
            let first = next(&mut rx).await;
            assert!(
                matches!(&first, In::Attach { view, .. } if view == "term:aa"),
                "{first:?}"
            );
            t.on_line("aa", Out::Bell);
            let bell = (3, "term/bell".to_owned(), json!({"id": "aa"}));
            assert_eq!(*saman::lock(&ev.0), [bell]);

            let mut rx = serves(&other.socket).await;
            skuld::wait_until_async("the other terminal is adopted", 20, || async {
                t.record("bb")
            })
            .await;
            assert!(t.send("bb", &In::Text { text: "x".into() }));
            let first = next(&mut rx).await;
            assert!(matches!(first, In::Text { .. }), "it draws: {first:?}");
            for child in [&mut child, &mut other_child] {
                child.kill().unwrap();
                annall::done(child.wait(), "a worker");
            }
        })
    })
    .unwrap();
}

/// A first setting of a terminal.
fn settings() -> Vec<(String, Value)> {
    vec![("scrollback".into(), json!(5000))]
}

// Catches: a terminal that runs without the user's settings, because the hub ended before the worker had them. The next
// hub sends them, once: the record of a finished start has none
#[test]
fn the_first_settings_reach_a_worker_whose_start_no_hub_finished() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            let (mut child, mut rec) = held(b, dir, "aa", None);
            rec.config = settings();
            rec.write(b, dir).unwrap();
            let t = open_within(dir, Duration::from_secs(60)).await;
            t.hello(b, 3, "s1");
            let mut rx = serves(&rec.socket).await;
            let first = next(&mut rx).await;
            assert!(
                matches!(&first, In::Config { config } if *config == settings()),
                "{first:?}"
            );
            let kept = skuld::wait_until_async("its record says that it started", 20, || async {
                let all = registry::read_all(b, dir);
                all.into_iter().find(|r| r.shell_pid == Some(4242))
            })
            .await;
            assert_eq!(kept.config, []);
            child.kill().unwrap();
            annall::done(child.wait(), "the worker");
        })
    })
    .unwrap();
}

// Catches: a hub that waits to the limit for a worker that has ended
#[test]
fn a_start_that_no_hub_finished_goes_with_its_worker() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let (mut half, _) = held(b, tmp.path(), "aa", None);
            let _t = open_within(tmp.path(), Duration::from_secs(1000)).await;
            half.kill().unwrap();
            annall::done(half.wait(), "the worker");
            no_record(tmp.path()).await;
        })
    })
    .unwrap();
}

// Catches: a worker whose scope is not registered yet that counts as dead, so its record goes and no hub knows it
#[test]
fn a_scope_speaks_for_a_worker_only_after_its_start() {
    let mut rec = Record {
        unit: Some("drgnx-term-aa".into()),
        ..Record::default()
    };
    assert_eq!(adopt::scope_of(&rec), None, "its start is not finished");
    rec.shell_pid = Some(4242);
    assert_eq!(adopt::scope_of(&rec), Some("drgnx-term-aa"));
}

// Catches: a worker with no record, when the hub drops the start between the process and its record. The call is dropped
// after the step that starts the process began
#[test]
fn a_start_that_is_dropped_leaves_a_record_of_its_worker() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let tmp = tempfile::tempdir().unwrap();
            let bin = script(b, tmp.path(), "exec sleep 1000");
            let dir = tmp.path().join("term");
            let (t, _ev) = open(&dir).await;
            let how = start(&bin, Duration::from_secs(20), Duration::from_secs(60));
            let mut spawn = ask(&["/bin/sh"], &[]);
            spawn.config = settings();
            let mut asked = Box::pin(t.spawn_from(1, Some("s1".into()), spawn, false, &how));
            // the worker's log is made in the step before its start: once the step after that one wakes the call, the
            // process is there
            let log = || {
                eitri::fs::read_dir(b, &dir)
                    .unwrap()
                    .filter_map(Result::ok)
                    .any(|e| e.path().extension().is_some_and(|x| x == "log"))
            };
            let mut logged = false;
            std::future::poll_fn(|cx| {
                if logged {
                    return std::task::Poll::Ready(());
                }
                logged = log();
                assert!(asked.as_mut().poll(cx).is_pending(), "nothing serves");
                std::task::Poll::Pending
            })
            .await;
            drop(asked);
            let rec = one_record(&dir).await;
            draugr::kill_group(rec.pid, Duration::ZERO, &draugr::RealSignaller).await;
            assert!(rec.start_time > 0 && rec.shell_pid.is_none(), "{rec:?}");
            assert_eq!(rec.config, settings(), "the worker never had them");
        })
    })
    .unwrap();
}

// the time of a slow start is in the log, once; a start that is not slow says nothing
#[test]
fn a_slow_start_is_told_once_with_its_time() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for (slow, told) in [(Duration::ZERO, 1), (Duration::from_secs(60), 0)] {
                let tmp = tempfile::tempdir().unwrap();
                let bin = script(b, tmp.path(), "exec sleep 1000");
                let dir = tmp.path().join("term");
                let (t, _ev) = open(&dir).await;
                let log = annall::daily::capture();
                let how = start(&bin, Duration::from_secs(20), slow);
                let mut spawn = ask(&["/bin/sh"], &[]);
                spawn.config = settings();
                let asked = t.spawn_from(1, Some("s1".into()), spawn, false, &how);
                let serves = async {
                    let rec = one_record(&dir).await;
                    let rx = serves(&rec.socket).await;
                    (rec.pid, rx)
                };
                let (rec, (worker, mut rx)) = tokio::join!(asked, serves);
                rec.expect("the terminal starts");
                let first = next(&mut rx).await;
                assert!(
                    matches!(&first, In::Config { config } if *config == settings()),
                    "{first:?}"
                );
                assert!(matches!(next(&mut rx).await, In::Attach { .. }));
                assert_eq!(one_record(&dir).await.config, [], "the worker has them");
                let log = String::from_utf8_lossy(&saman::lock(&log)).into_owned();
                assert_eq!(log.matches("took_ms").count(), told, "{log}");
                draugr::kill_group(worker, Duration::ZERO, &draugr::RealSignaller).await;
            }
        })
    })
    .unwrap();
}
