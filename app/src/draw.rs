//! What a window draws: one function for the live window (`App::commit`) and for `drgnx scene`, so a scene's picture is
//! the live window's.

use glitnir::atlas::Atlases;
use glitnir::committed::Committed;
use glitnir::geom::Rect;
use kvardi::Scale;
use mot::Theme;
use std::sync::Arc;

/// The window's scene at SIZE (device px).
pub fn window_scene(
    _size: (i32, i32),
    _title: &str,
    _theme: &Theme,
    _scale: &Scale,
    _fonts: &stafr::Fonts,
    _cache: &mut stafr::LineCache,
    _atlases: &mut Atlases,
) -> Arc<Committed> {
    Arc::default()
}

/// What changed from OLD to NEW.
pub fn damage(_old: Option<&Committed>, _new: &Committed, _full: Rect) -> Vec<Rect> {
    Vec::new()
}
