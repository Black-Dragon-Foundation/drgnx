//! What the window says of the hub is the state that the hub link has (docs/develop/hub-client.md).
//! test-pattern: real socket (the stub hub of `erindi::stub`). Each order is forced: the link's state changes at the named
//! moment, and the test waits for the change on the link's own watch.

use super::*;
use erindi::stub::Stub;
use std::cell::RefCell;
use std::time::Duration;

thread_local! {
    static BEFORE_THE_WATCH: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

/// [`App::with`] has read the link's state for the window, and does not follow the link yet.
pub(in crate::frame) fn before_the_watch() {
    if let Some(f) = BEFORE_THE_WATCH.take() {
        f();
    }
}

/// The status bar's word for the hub, and why it is away.
fn said(app: &mut App) -> (&'static str, String) {
    let m = app.models();
    let words = m.hub.words(m.engine);
    (words.segment, words.away)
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
        let stub = std::rc::Rc::new(RefCell::new(None));
        let (pool, kept) = (Arc::clone(&rt), std::rc::Rc::clone(&stub));
        BEFORE_THE_WATCH.set(Some(Box::new(move || {
            pool.block_on(async {
                let hub = Stub::start_at(&socket, false).await;
                hub.answer("status", serde_json::json!({ "pid": 1 }));
                kept.replace(Some(hub));
                state
                    .wait_for(erindi::State::is_ready)
                    .await
                    .expect("the link ended");
            });
        })));
        let mut app = App::with_hub(b, hub, rt.handle()).unwrap();
        // the link is ready, so the app reads the hub's status: its answer comes after all that the link had to tell
        loop {
            saman::ui::wait_readable(&[app.inbox_fd()]).unwrap();
            let (_, told) = app.poll_hub_told(b).unwrap();
            if told.iter().any(|m| matches!(m, Msg::Embedder(_))) {
                break;
            }
        }
        assert!(app.hub_state().is_some_and(|s| s.is_ready()));
        assert_eq!(said(&mut app), ("hub", String::new()));
        drop((app, stub));
    })
    .unwrap();
}

/// The link fails after the app took its state and before the scene waits for the failure: the scene still says it.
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
        crate::scene::first_failure(b, &mut app).unwrap();
        assert_eq!(
            said(&mut app).1,
            "Hub not connected: the hub closed the connection."
        );
        drop((app, stub));
    })
    .unwrap();
}
