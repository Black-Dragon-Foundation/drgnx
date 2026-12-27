//! The start page's line about the embedder (`drgnx::embedder`): the hub's `status` is read once the link is ready, and the
//! page says what indexing runs on, or why there is no GPU for it.
//! test-pattern: real socket (the stub hub of `erindi::stub`); the hub's answer is fixed by the test.

use crate::common;
use drgnx::frame::App;
use drgnx::link::Msg;
use drgnx::settings::Files;
use erindi::stub::Stub;
use serde_json::json;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

/// Each test is a sync body on the test's own thread, which holds the blocking token B (`saman::entry`), as the editor's
/// UI thread does. The body ends with what it made, the app before its pool.
macro_rules! tests {
    ($(fn $name:ident($b:ident) $body:block)*) => {
        $(
            #[test]
            fn $name() {
                saman::entry(|$b: &saman::Blocking| {
                    let made = $body;
                    drop(made);
                })
                .unwrap();
            }
        )*
    };
}

fn app_at(b: &saman::Blocking, rt: &saman::Executor, dir: &Path, socket: PathBuf) -> App {
    let pool = rt.handle();
    let hub = erindi::Hub::open_at(socket, erindi::Opts::default(), &pool);
    let mut app = App::open(b, &Files::in_dir(dir), hub, pool).unwrap();
    app.add_window(1, (1440, 900), 120);
    app
}

async fn woken(app: &App) {
    let fd = app.inbox_fd().as_fd().try_clone_to_owned().unwrap();
    tokio::net::UnixStream::from_std(std::os::unix::net::UnixStream::from(fd))
        .unwrap()
        .readable()
        .await
        .unwrap();
}

/// Waits (one bound) until the hub link tells the UI thread the embedder it read, each message handled as the run loop does.
async fn told_embedder(b: &saman::Blocking, app: &mut App) {
    stund::timeout(std::time::Duration::from_secs(10), async {
        loop {
            woken(app).await;
            let (_, msgs) = app.poll_hub_told(b).unwrap();
            if msgs.iter().any(|m| matches!(m, Msg::Embedder(_))) {
                return;
            }
        }
    })
    .await
    .expect("the hub link never told the UI thread what the status says of the embedder");
}

tests! {
fn the_start_page_says_what_indexing_runs_on_once_the_hub_has_said(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let stub = rt.block_on(Stub::start(false));
    stub.answer(
        "status",
        json!({"pid": 1, "embedder": {"state": "planned",
            "device": {"kind": "gpu", "name": "NVIDIA RTX 4090", "why": "the machine has one"}}}),
    );
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    assert!(common::draw(&mut app, b, 1), "the first frame");
    assert!(!app.window_text(1).contains("Indexing"), "nothing is said before the hub says it");
    rt.block_on(told_embedder(b, &mut app));
    common::draw(&mut app, b, 1);
    let text = app.window_text(1);
    assert!(text.contains("Indexing will run on the GPU (NVIDIA RTX 4090)."), "{text}");
    (stub, app, rt)
}

fn a_machine_with_no_gpu_says_so_and_never_the_cpu(b) {
    let rt = saman::Executor::new(1).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let stub = rt.block_on(Stub::start(false));
    stub.answer(
        "status",
        json!({"pid": 1, "embedder": {"state": "none",
            "why": "CUDA reports driver 615 with library 610 (restart needed)."}}),
    );
    let mut app = app_at(b, &rt, dir.path(), stub.socket());
    common::configure(&mut app, 1, (1440, 900));
    assert!(common::draw(&mut app, b, 1), "the first frame");
    rt.block_on(told_embedder(b, &mut app));
    common::draw(&mut app, b, 1);
    let text = app.window_text(1);
    assert!(
        text.contains("No GPU for indexing: CUDA reports driver 615 with library 610 (restart needed)."),
        "{text}"
    );
    assert!(text.contains("it never falls back to the CPU in silence"), "{text}");
    assert!(!text.contains("on the CPU ("), "{text}");
    (stub, app, rt)
}
}
