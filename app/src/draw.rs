//! What a window draws: one function for the live window (`App::commit`) and for `drgnx scene`, so a scene's picture is
//! the live window's. For now it is the window's frames (the gap, the three cards) and the project's name in the title
//! row; the documents replace its body (the Living Document UI's Task 5), and its callers stay.

use crate::frames::{CARD_EDITOR, body, cards};
use glitnir::atlas::Atlases;
use glitnir::committed::Committed;
use glitnir::damage::Frames;
use glitnir::frames::{background, build, title_text};
use glitnir::geom::Rect;
use glitnir::prim::Prim;
use glitnir::scene::{LayerDesc, Scene};
use kvardi::{Px, Scale};
use mot::Theme;
use stafr::Role;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// The primitive ids of the window's own parts: the background and the title text (the cards' are `card << 8 | part`).
pub const BACKGROUND: u64 = 0;
pub const TITLE: u64 = 0x10 << 8;

/// The scene's layers: its root (the window's frame layer) and the one window layer that holds the primitives.
const ROOT_LAYER: u64 = 1;
const WINDOW_LAYER: u64 = 2;

/// The window's scene at SIZE (device px): the gap, the cards (the editor's focused) and TITLE in the title row, at
/// SCALE in THEME. The title's glyphs go into ATLASES, which the compose reads.
pub fn window_scene(
    size: (i32, i32),
    title: &str,
    theme: &Theme,
    scale: &Scale,
    fonts: &stafr::Fonts,
    cache: &mut stafr::LineCache,
    atlases: &mut Atlases,
) -> villa::Result<Arc<Committed>> {
    let mut prims = vec![background(BACKGROUND, size, theme)];
    prims.extend(build(
        &cards(size, theme, scale),
        Some(CARD_EDITOR),
        theme,
        scale,
    ));
    let run = cache.get(fonts, Role::UiStrong, title, None, scale);
    for g in &run.glyphs {
        stafr::rasterise(fonts, g.key, atlases)?;
    }
    let m = fonts.metrics(Role::UiStrong, scale);
    let row = Rect::new(
        Px(0),
        Px(0),
        Px(size.0),
        Px(body(size, theme, scale).y.min(size.1)),
    );
    prims.push(title_text(
        TITLE,
        (*run).clone(),
        row,
        (m.ascent.0, m.descent.0),
        theme,
        scale,
    ));
    let all = Rect::new(Px(0), Px(0), Px(size.0), Px(size.1));
    let layer = |id, parent, kind| LayerDesc {
        id,
        parent,
        kind,
        rect: all,
        scale: f64::from(scale.effective()),
        visible: 1,
    };
    let refused = |code: i32| {
        villa::Error::internal("The window's scene refused a layer.").with_detail(code.to_string())
    };
    let mut s = Scene::default();
    s.upsert(&layer(ROOT_LAYER, 0, 1)).map_err(refused)?;
    s.upsert(&layer(WINDOW_LAYER, ROOT_LAYER, 2))
        .map_err(refused)?;
    s.set_prims(WINDOW_LAYER, prims.into()).map_err(refused)?;
    s.commit(ROOT_LAYER, &mut Frames::new());
    Ok(s.snapshot())
}

/// Every primitive of C, by id.
fn by_id(c: &Committed) -> BTreeMap<u64, &Prim> {
    c.layers
        .iter()
        .flat_map(|p| p.prims.iter())
        .map(|p| (p.id(), p))
        .collect()
}

/// What changed from OLD to NEW within FULL (the window, device px): the old and new bounds of every primitive that
/// changed, came or went. With no OLD (a first frame), all of FULL.
pub fn damage(old: Option<&Committed>, new: &Committed, full: Rect) -> Vec<Rect> {
    let Some(old) = old else {
        return vec![full];
    };
    let (o, n) = (by_id(old), by_id(new));
    let ids: BTreeSet<u64> = o.keys().chain(n.keys()).copied().collect();
    let mut out = Vec::new();
    for id in ids {
        let (a, b) = (o.get(&id), n.get(&id));
        if a != b {
            out.extend(a.map(|p| p.bounds()));
            out.extend(b.map(|p| p.bounds()));
        }
    }
    out.into_iter()
        .map(|r| r.intersect(&full))
        .filter(|r| !r.is_empty())
        .collect()
}
