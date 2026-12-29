//! What mynd's gate benches share: the tests' engine, window and frame helpers and sample types, and the gate report
//! (tafl's: a `vag::Report` per bench, exit 1 on a missed bar). Each bench uses part of it, as each test uses part of
//! `tests/common` (which says the same).

#![allow(dead_code)]

#[path = "../../../tafl/benches/common/mod.rs"]
mod gate;
#[path = "../../tests/samples/message.rs"]
pub mod message;
#[path = "../../tests/samples/models.rs"]
pub mod models;
#[path = "../../tests/samples/docs.rs"]
pub mod samples;
#[path = "../../tests/common/mod.rs"]
mod t;

use std::path::{Path, PathBuf};

pub use gate::*;
use kvardi::Lp;
use mynd::{Args, Documents, InstanceId, LpRect, Placement};
pub use t::*;
use tafl::{Engine, Obj, Origin};

/// A sample's Luau file.
pub fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/samples")
        .join(format!("{name}.luau"))
}

/// The Luau status bar (`tests/samples/status_bar.luau`), loaded in LUA and opened at the bottom W×24 of a W×H window.
pub fn status_bar(
    b: &saman::Blocking,
    lua: &mut mynd::lua::Lua,
    docs: &mut Documents,
    e: &mut Engine,
    w: f32,
    h: f32,
) -> InstanceId {
    docs.present::<models::Segment>();
    docs.expose::<models::Segment>();
    lua.load(b, e, docs, &sample("status_bar"))
        .expect("load the status bar");
    let args = ["main", "hub ready", "Ln 1, Col 1", "Rust", "2 notices"]
        .into_iter()
        .fold(Args::new(), |a, t| {
            let s: Obj<models::Segment> = e.write(Origin::Model, |wr| {
                wr.insert(models::Segment {
                    text: std::sync::Arc::from(t),
                })
            });
            a.with_obj(s)
        });
    docs.open(
        e,
        "status_bar",
        args,
        Placement {
            window: 1,
            rect: LpRect::new(Lp(0.0), Lp(h - 24.0), Lp(w), Lp(24.0)),
        },
    )
    .expect("open the status bar")
}

/// The time F took, in ms (the real clock).
pub fn ms<R>(f: impl FnOnce() -> R) -> (R, f64) {
    let t0 = stund::now();
    let r = f();
    (r, stund::now().saturating_sub(t0).as_secs_f64() * 1e3)
}
