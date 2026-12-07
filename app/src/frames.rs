//! The window's cards: where the panes' surfaces are on the gap, from the window's size (docs/develop/viewer.md,
//! "Window frames"). The workbench's own rectangles replace [`cards`] when the documents come; the cards' look (radius,
//! gap, hairline, shadow) is `glitnir::frames`'.

use glitnir::frames::tile_row;
use glitnir::geom::Rect;
use kvardi::{Lp, Px, Scale};
use mot::{Theme, Token};

/// The explorer's width and the agent panel's, in logical px (the approved look's window).
pub const EXPLORER: Lp = Lp(248.0);
pub const AGENT: Lp = Lp(392.0);

/// The card ids: the explorer, the editor and the agent panel.
pub const CARD_EXPLORER: u64 = 1;
pub const CARD_EDITOR: u64 = 2;
pub const CARD_AGENT: u64 = 3;

/// The part of a window of SIZE (device px) between the title row and the status bar.
pub fn body(size: (i32, i32), theme: &Theme, scale: &Scale) -> Rect {
    let top = theme.metric(Token::TitleH).to_px(scale).0;
    let bottom = theme.metric(Token::StatusH).to_px(scale).0;
    Rect::new(
        Px(0),
        Px(top),
        Px(size.0),
        Px((size.1 - top - bottom).max(0)),
    )
}

/// The three cards of a window of SIZE.
pub fn cards(size: (i32, i32), theme: &Theme, scale: &Scale) -> Vec<(u64, Rect)> {
    let rects = tile_row(
        body(size, theme, scale),
        &[Some(EXPLORER), None, Some(AGENT)],
        scale,
    );
    [CARD_EXPLORER, CARD_EDITOR, CARD_AGENT]
        .into_iter()
        .zip(rects)
        .collect()
}
