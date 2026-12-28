//! What mynd's tests share: an engine on the sandbox's virtual clock, a File and a Folder model type, a list of files,
//! and a place for an instance.

#![allow(dead_code)]

use std::sync::Arc;

use glitnir::geom::Rect;
use glitnir::layer::{LayerCommit, LayerKind};
use glitnir::prim::Prim;
use kvardi::{Lp, Scale};
use mynd::{Documents, InstanceId, LpRect, Placement, WindowFrame};
use tafl::{Engine, List, Obj, Origin, Splice};

tafl::model! {
    pub struct File {
        pub name: Arc<str>,
        pub dir: Arc<str>,
    }
}

tafl::model! {
    pub struct Folder {
        pub name: Arc<str>,
    }
}

/// A sandbox (temp HOME, virtual clock) and an engine on its clock.
pub fn engine() -> (raun::Sandbox, Engine) {
    let sb = raun::Sandbox::new();
    let pool = Arc::new(saman::Executor::new(1).expect("the work pool"));
    let e = Engine::new(pool, Arc::new(sb.clock().clone()));
    (sb, e)
}

/// A list of N files, `file-0.rs` … in `src`.
pub fn files(e: &mut Engine, n: usize) -> (List<File>, Vec<Obj<File>>) {
    let l = e.list::<File>();
    let objs = e.write(Origin::Model, |w| {
        let objs: Vec<Obj<File>> = (0..n)
            .map(|i| {
                w.insert(File {
                    name: Arc::from(format!("file-{i}.rs")),
                    dir: Arc::from("src"),
                })
            })
            .collect();
        l.splice(
            w,
            Splice::Insert {
                after: None,
                items: objs.iter().map(|o| o.model_ref()).collect(),
            },
        );
        objs
    });
    (l, objs)
}

/// One file object.
pub fn file(e: &mut Engine, name: &str) -> Obj<File> {
    e.write(Origin::Model, |w| {
        w.insert(File {
            name: Arc::from(name),
            dir: Arc::from("src"),
        })
    })
}

/// One folder object.
pub fn folder(e: &mut Engine, name: &str) -> Obj<Folder> {
    e.write(Origin::Model, |w| {
        w.insert(Folder {
            name: Arc::from(name),
        })
    })
}

/// Window 1, a pane of W by H logical px at the origin.
pub fn at(w: f32, h: f32) -> Placement {
    Placement {
        window: 1,
        rect: LpRect::new(Lp(0.0), Lp(0.0), Lp(w), Lp(h)),
    }
}

/// A window's frame state: the fonts, the one line cache, the atlases and a theme.
pub struct Win {
    pub fonts: stafr::Fonts,
    pub cache: stafr::LineCache,
    pub atlases: glitnir::atlas::Atlases,
    pub theme: mot::Theme,
}

/// A window in THEME (`dark`, `light`, `high-contrast`) with the default fonts.
pub fn win(theme: &str) -> Win {
    Win {
        fonts: stafr::Fonts::open(&stafr::FontSettings::default()).expect("the fonts"),
        cache: stafr::LineCache::new(4096),
        atlases: glitnir::atlas::Atlases::default(),
        theme: mot::Theme::builtin()
            .into_iter()
            .find(|t| t.name() == theme)
            .expect("the theme"),
    }
}

/// Scale OUTPUT (no zoom).
pub fn scale(output: f32) -> Scale {
    Scale {
        output,
        ..Scale::default()
    }
}

/// Window 1's frame of ROOTS at scale OUTPUT.
pub fn frame(
    b: &saman::Blocking,
    docs: &mut Documents,
    e: &mut Engine,
    w: &mut Win,
    output: f32,
    roots: &[InstanceId],
) -> Vec<LayerCommit> {
    frame_in(b, docs, e, w, output, 1, roots)
}

/// The frame of window WINDOW.
pub fn frame_in(
    b: &saman::Blocking,
    docs: &mut Documents,
    e: &mut Engine,
    w: &mut Win,
    output: f32,
    window: u64,
    roots: &[InstanceId],
) -> Vec<LayerCommit> {
    docs.frame(
        b,
        WindowFrame {
            engine: e,
            window,
            scale: scale(output),
            fonts: &w.fonts,
            cache: &mut w.cache,
            atlases: &mut w.atlases,
            theme: &w.theme,
        },
        roots,
    )
    .expect("the frame")
}

/// The damage of the one `Content` layer of COMMITS (a frame with no such layer is a failed assertion).
pub fn content_damage(commits: &[LayerCommit]) -> Vec<Rect> {
    let c: Vec<&LayerCommit> = commits
        .iter()
        .filter(|c| c.kind == LayerKind::Content)
        .collect();
    assert_eq!(c.len(), 1, "the frame has {} content layers", c.len());
    c[0].damage.clone()
}

/// Every prim of the `Content` layer's scene.
pub fn content_prims(commits: &[LayerCommit]) -> Vec<Prim> {
    commits
        .iter()
        .filter(|c| c.kind == LayerKind::Content)
        .filter_map(|c| c.scene.as_ref())
        .flat_map(|s| s.layers.iter().flat_map(|l| l.prims.iter().cloned()))
        .collect()
}
