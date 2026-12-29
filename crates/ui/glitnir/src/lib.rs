//! Glitnir, the editor's compositor library (Rust only: it exports no C symbol).
//!
//! The crate's public API takes ids, rectangles, pixels and parameters only. It keeps no global store: a layer's
//! picture ([`committed::Committed`]) is an immutable value the UI thread makes and the raster thread paints
//! ([`paint`]) into a buffer of the window ([`pool`]); frame-time records have their own lock ([`stats`]).

pub mod atlas;
pub mod backing;
pub mod blur;
pub mod committed;
pub mod damage;
pub mod decor;
pub mod ease;
pub mod edge;
pub mod frames;
pub mod geom;
pub mod icon;
#[cfg(feature = "images")]
pub mod images;
pub mod kernels;
pub mod layer;
pub mod masks;
pub mod minimap;
pub mod motion;
#[cfg(all(test, feature = "pixman-oracle"))]
mod oracle;
pub mod paint;
pub mod path;
pub mod plan;
pub mod pool;
pub mod prim;
pub mod probe;
pub mod region;
pub mod rng;
pub mod shadow;
mod shape;
pub mod slots;
pub mod snap;
pub mod stack;
pub mod stats;
pub mod text;

#[cfg(test)]
mod host_free {
    use std::path::{Path, PathBuf};

    fn rust_files(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
        for e in eitri::fs::read_dir(b, dir).unwrap() {
            let p = e.unwrap().path();
            if eitri::fs::is_dir(b, &p) {
                rust_files(b, &p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    #[test]
    fn the_crate_names_no_host() {
        saman::entry(|b| {
            // The needles are assembled so that this file does not contain them.
            let needles = [
                ["nid", "hogg"].concat(),
                ["drgn", "x"].concat(),
                ["ema", "cs"].concat(),
            ];
            let mut files = Vec::new();
            rust_files(
                b,
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
                &mut files,
            );
            for p in files {
                let lower = eitri::read_string(b, &p, 1 << 24).unwrap().to_lowercase();
                for n in &needles {
                    assert!(!lower.contains(n.as_str()), "{} mentions {n}", p.display());
                }
            }
        })
        .unwrap();
    }
}

/// What the tests draw with comes from the UI kit's tokens, as every colour does (the ui-kit standard).
#[cfg(test)]
pub(crate) mod testkit {
    /// The dark theme's COLOUR token as `0xAARRGGBB`.
    pub fn argb(token: mot::Token) -> u32 {
        mot::Theme::builtin()[0].colour(token).to_argb()
    }
}
