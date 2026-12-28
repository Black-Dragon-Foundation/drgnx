//! What the window shows of the hub link and of the settings is what they are, also when they change while the app starts
//! (docs/develop/hub-client.md, "State").
//! test-pattern: real socket (the stub hub of `erindi::stub`). Each order is forced (`crate::order`): the change comes at the
//! named point, and the test waits for events only.

use super::*;
use crate::order::{self, Point};
use erindi::stub::Stub;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

/// The status bar's word for the hub, and why it is away.
fn said(app: &mut App) -> (&'static str, String) {
    let m = app.models();
    let words = m.hub.words(m.engine);
    (words.segment, words.away)
}

/// All that the link told APP up to the hub's answer to the status, which the app reads once the link is ready.
fn told_to_the_status(b: &saman::Blocking, app: &mut App) -> Vec<Msg> {
    let mut all = Vec::new();
    while !all.iter().any(|m| matches!(m, Msg::Embedder(_))) {
        saman::ui::wait_readable(&[app.inbox_fd()]).unwrap();
        all.extend(app.poll_hub_told(b).unwrap().1);
    }
    all
}

/// How many times APP asked STUB for its status. A call that is made now is answered after all the calls before it.
fn status_reads(rt: &saman::Executor, app: &App, stub: &mut Stub) -> usize {
    let hub = app.link.as_ref().unwrap().hub();
    rt.block_on(hub.call::<_, serde_json::Value>(
        "last",
        &serde_json::json!({}),
        Duration::from_secs(60),
    ))
    .unwrap();
    std::iter::from_fn(|| stub.try_next())
        .filter(|v| v["method"] == "status")
        .count()
}

/// The hub answers while the editor starts, after the window took the link's state and before it follows the link.
#[test]
fn a_hub_that_answers_while_the_editor_starts_is_shown() {
    saman::entry(|b| {
        let rt = Arc::new(saman::Executor::new(1).unwrap());
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("drgnx").join("hub-x.sock");
        let hub = erindi::Hub::open_at(socket.clone(), erindi::Opts::default(), &rt.handle());
        let mut state = hub.watch_state();
        let stub = Rc::new(RefCell::new(None));
        let (pool, kept) = (Arc::clone(&rt), Rc::clone(&stub));
        order::at(Point::LinkRead, move |_| {
            pool.block_on(async {
                let hub = Stub::start_at(&socket, false).await;
                hub.answer("status", serde_json::json!({ "pid": 1 }));
                kept.replace(Some(hub));
                state
                    .wait_for(erindi::State::is_ready)
                    .await
                    .expect("the link ended");
            });
        });
        let mut app = App::with_hub(b, hub, rt.handle()).unwrap();
        told_to_the_status(b, &mut app);
        assert_eq!(said(&mut app), ("hub", String::new()));
        let mut stub = stub.take().unwrap();
        assert_eq!(status_reads(&rt, &app, &mut stub), 1);
        drop((app, stub));
    })
    .unwrap();
}

/// The link is ready before the app is made: the app shows it, reads the status once and is told of no change.
#[test]
fn a_link_that_is_ready_at_the_start_is_no_change() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let mut stub = rt.block_on(Stub::start(false));
        stub.answer("status", serde_json::json!({ "pid": 1 }));
        let hub = erindi::Hub::open_at(stub.socket(), erindi::Opts::default(), &rt.handle());
        let mut state = hub.watch_state();
        rt.block_on(async {
            state
                .wait_for(erindi::State::is_ready)
                .await
                .expect("the link ended");
        });
        let mut app = App::with_hub(b, hub, rt.handle()).unwrap();
        assert_eq!(said(&mut app), ("hub", String::new()));
        let told = told_to_the_status(b, &mut app);
        assert!(!told.contains(&Msg::Hub), "{told:?}");
        assert_eq!(status_reads(&rt, &app, &mut stub), 1);
        drop((app, stub));
    })
    .unwrap();
}

/// A font setting changes after the app read the fonts: the new one is shown.
#[test]
fn a_font_that_changes_while_the_editor_starts_is_shown() {
    saman::entry(|b| {
        let notices = Arc::new(Notices::new());
        let settings = Settings::in_memory(notices.clone()).unwrap();
        let shared = settings.shared();
        order::at(Point::FontsRead, move |b| {
            shared
                .set_override(b, "font.code.size", serde_json::json!(16.0), None, "test")
                .unwrap();
        });
        let inbox = inbox::inbox().unwrap();
        let mut app = App::with(b, settings, notices, inbox, Recent::none(), None).unwrap();
        app.poll_settings().unwrap();
        assert_eq!(app.fonts().settings().get(stafr::Role::Code).size.0, 16.0);
    })
    .unwrap();
}

/// The link fails after the app took its state and before the scene waits for the first dial: the scene still says it.
#[test]
fn a_scene_that_waits_for_the_links_failure_draws_it() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let stub = rt.block_on(Stub::start(false));
        // the link does not dial again in this test
        let hour = Duration::from_secs(3600);
        let opts = erindi::Opts {
            redial: erindi::Redial {
                first: hour,
                max: hour,
                give_up: hour,
            },
            ..erindi::Opts::default()
        };
        let hub = erindi::Hub::open_at(stub.socket(), opts, &rt.handle());
        let mut state = hub.watch_state();
        rt.block_on(async {
            state
                .wait_for(erindi::State::is_ready)
                .await
                .expect("the link ended");
        });
        let mut app = App::with_hub(b, hub, rt.handle()).unwrap();
        stub.drop_connection();
        rt.block_on(async {
            state
                .wait_for(|s| s.failure().is_some())
                .await
                .expect("the link ended");
        });
        crate::scene::first_dial(b, &mut app, Duration::from_secs(60)).unwrap();
        assert_eq!(
            said(&mut app).1,
            "Hub not connected: the hub closed the connection."
        );
        drop((app, stub));
    })
    .unwrap();
}

/// A hub that accepts and never says a word: the scene is an error at its bound, never a picture without the hub's state.
#[test]
fn a_scene_whose_first_dial_does_not_end_is_an_error() {
    saman::entry(|b| {
        let rt = saman::Executor::new(1).unwrap();
        let stub = rt.block_on(Stub::start(false));
        // the stub serves one connection at a time: this one
        let open = || erindi::Hub::open_at(stub.socket(), erindi::Opts::default(), &rt.handle());
        let first = open();
        rt.block_on(stub.hello_answered(1));
        let hub = open();
        let mut app = App::with_hub(b, hub, rt.handle()).unwrap();
        let e = crate::scene::first_dial(b, &mut app, Duration::ZERO).unwrap_err();
        assert!(e.to_string().contains("The scene is not drawn"), "{e}");
        drop((app, first, stub));
    })
    .unwrap();
}
