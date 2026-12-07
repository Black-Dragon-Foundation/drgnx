//! Glitnir, the editor's compositor library (Rust only: it exports no C symbol).
//!
//! The crate's public API takes ids, rectangles, pixels and parameters only.
//!
//! The scenes, the damage and the sprite cache are the host's main thread's, behind one lock.  A commit hands out an
//! immutable snapshot ([`committed::Committed`]) that another thread composes with its own [`compose::Composer`],
//! without that lock; frame-time records have their own lock ([`stats`]).

use std::cell::Cell;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

pub mod atlas;
pub mod backing;
pub mod blur;
pub mod committed;
pub mod compose;
pub mod damage;
pub mod decor;
pub mod ease;
pub mod edge;
pub mod frames;
pub mod geom;
pub mod history;
pub mod icon;
#[cfg(feature = "images")]
pub mod images;
pub mod kernels;
pub mod layer;
pub mod layout;
pub mod minimap;
pub mod motion;
#[cfg(all(test, feature = "pixman-oracle"))]
mod oracle;
pub mod plan;
pub mod pool;
pub mod prim;
pub mod probe;
pub mod region;
pub mod rng;
pub mod scene;
pub mod shadow;
pub mod snap;
pub mod stack;
pub mod stats;
pub mod status;
pub mod text;

/// The library's global state, behind one lock, used from the host's main thread only.
#[derive(Debug, Default)]
pub(crate) struct State {
    pub(crate) damage: damage::Frames,
    pub(crate) scenes: scene::Scenes,
    /// Shared with the snapshots; a put copies it on write.
    pub(crate) sprites: Arc<decor::Sprites>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

thread_local! {
    static COMPOSE_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Mark the calling thread as a compose thread: it composes snapshots and never touches the global state.  From then
/// on, in a debug build, any access to that state from this thread panics.
pub fn mark_compose_thread() {
    COMPOSE_THREAD.set(true);
}

/// Whether the calling thread is a compose thread (the shell glue refuses to run there).
pub fn is_compose_thread() -> bool {
    COMPOSE_THREAD.get()
}

/// Lock the global state (a poisoned lock is taken as it is).  Debug builds check that the caller is not a compose
/// thread.
pub(crate) fn state() -> MutexGuard<'static, State> {
    debug_assert!(
        !COMPOSE_THREAD.get(),
        "glitnir: a compose thread touched the global state"
    );
    saman::lock(&STATE)
}

#[cfg(test)]
mod state {
    #[test]
    fn state_is_main_thread_only() {
        let compose = saman::spawn_thread("glitnir-test", || {
            crate::mark_compose_thread();
            crate::damage::with(8601, |d| d.is_empty())
        })
        .unwrap();
        let err = compose.join().expect_err("a compose thread took the state");
        let msg = err
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| err.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        assert!(msg.contains("compose thread"), "{msg}");
        // the lock is not poisoned, and other threads go on using it
        let other = saman::spawn_thread("glitnir-test", || {
            crate::damage::with(8601, |d| d.is_empty())
        })
        .unwrap();
        assert!(other.join().unwrap());
        crate::damage::forget(8601);
    }
}

#[cfg(test)]
mod host_free {
    use std::path::{Path, PathBuf};

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                rust_files(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    #[test]
    fn the_crate_names_no_host() {
        // The needles are assembled so that this file does not contain them.
        let needles = [
            ["nid", "hogg"].concat(),
            ["drgn", "x"].concat(),
            ["ema", "cs"].concat(),
        ];
        let mut files = Vec::new();
        rust_files(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        for p in files {
            let lower = eitri::read_string(&p, 1 << 24).unwrap().to_lowercase();
            for n in &needles {
                assert!(!lower.contains(n.as_str()), "{} mentions {n}", p.display());
            }
        }
    }
}

/// What the tests draw with comes from the UI kit's tokens, as every colour does (the ui-kit standard).
#[cfg(test)]
pub(crate) mod testkit {
    /// The dark theme's COLOUR token as `0xAARRGGBB`.
    pub fn argb(token: mot::Token) -> u32 {
        mot::Theme::builtin()[0].colour(token).to_argb()
    }

    /// [`argb`] with its alpha byte replaced by ALPHA.
    pub fn argb_alpha(token: mot::Token, alpha: u32) -> u32 {
        alpha << 24 | argb(token) & 0x00ff_ffff
    }
}
