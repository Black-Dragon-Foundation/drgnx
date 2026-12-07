//! The window's base layer: the cards (the panes' surfaces) on the gap. Radius, gap, hairline and shadow are the
//! approved look's (`docs/specs/.../the-look`, `.card`): a card has the `r-card` radius, sits 6 logical px from the next
//! one and from the window's edge, has a hairline edge and a soft shadow, and the focused card's hairline is the focus
//! colour. Every length is logical and becomes pixels through `Lp::to_px`; every colour is a theme token.
//!
//! The panes' content is drawn over the cards by the views; the focus ring inside a card is theirs too. Until the
//! title row is a document, [`title_text`] places the project's name in it, and [`background`] is the gap under all.

use crate::geom::Rect;
use crate::prim::Prim;
use crate::text::TextRun;
use kvardi::{Lp, Px, Scale};
use mot::{Rgba, Theme, Token};

/// The gap between cards, and between a card and the window's edge.
pub const GAP: Lp = Lp(6.0);

/// The width of a card's hairline.
pub const HAIRLINE: Lp = Lp(1.0);

/// Where the title row's text starts, from the window's left edge: the look's title bar has 14 logical px of padding,
/// the project's 18 px mark and an 8 px gap before the name.
pub const TITLE_TEXT_X: Lp = Lp(40.0);

/// The gap in device pixels at SCALE.
pub fn gap_px(scale: &Scale) -> i32 {
    GAP.to_px(scale).0
}

/// The window's base: the gap colour over the whole window of SIZE (device pixels), under the cards.
pub fn background(id: u64, size: (i32, i32), theme: &Theme) -> Prim {
    Prim::Quad {
        id,
        rect: Rect::new(Px(0), Px(0), Px(size.0), Px(size.1)),
        radius: 0.0,
        fill: premultiplied(theme.colour(Token::Gap)),
    }
}

/// RUN (shaped on a pen line from x 0 and baseline 0) as the title row's text: from [`TITLE_TEXT_X`], centred in ROW's
/// height by the font's ASCENT and DESCENT (device pixels), in the `fg` colour, clipped to the row less a gap at its
/// right end.
pub fn title_text(
    id: u64,
    mut run: TextRun,
    row: Rect,
    (ascent, descent): (i32, i32),
    theme: &Theme,
    scale: &Scale,
) -> Prim {
    let x = row.x + TITLE_TEXT_X.to_px(scale).0;
    run.x = x;
    run.baseline = row.y + (row.h + ascent - descent) / 2;
    run.color = premultiplied(theme.colour(Token::Fg));
    run.clip = Rect::new(
        Px(x),
        Px(row.y),
        Px((row.x + row.w - gap_px(scale) - x).max(0)),
        Px(row.h),
    );
    Prim::Text { id, run }
}

/// BODY cut into a row of cards: each width in WIDTHS is fixed (`Some`, logical) or takes the rest (`None`; more than
/// one `None` share it equally). A gap lies between the cards and at both ends of the row.
pub fn tile_row(body: Rect, widths: &[Option<Lp>], scale: &Scale) -> Vec<Rect> {
    let gap = gap_px(scale);
    let n = widths.len() as i32;
    let fixed: Vec<Option<i32>> = widths.iter().map(|w| w.map(|l| l.to_px(scale).0)).collect();
    let fixed_sum: i32 = fixed.iter().flatten().sum();
    let flex = fixed.iter().filter(|w| w.is_none()).count() as i32;
    let free = (body.w - gap * (n + 1) - fixed_sum).max(0);
    let mut x = body.x + gap;
    let mut left = free;
    let mut seen = 0;
    let mut out = Vec::with_capacity(widths.len());
    for w in &fixed {
        let w = match w {
            Some(w) => *w,
            None => {
                seen += 1;
                // the last flexible card takes what the division left
                let share = if seen == flex { left } else { free / flex };
                left -= share;
                share
            }
        };
        out.push(Rect::new(Px(x), Px(body.y), Px(w), Px(body.h)));
        x += w + gap;
    }
    out
}

/// COLOUR as `0xAARRGGBB`, premultiplied by its own alpha (what a prim's translucent colour is).
pub fn premultiplied(colour: Rgba) -> u32 {
    let a = u32::from(colour.a);
    let c = |v: u8| (u32::from(v) * a + 127) / 255;
    (a << 24) | (c(colour.r) << 16) | (c(colour.g) << 8) | c(colour.b)
}

/// The look's window-frame shadow (`--sh-modal`: a blurred drop) around RECT, in every theme (clear in high contrast).
/// The decoration's margin (`skel::csd`) is the room it falls in.
pub fn window_shadow(id: u64, rect: Rect, theme: &Theme, scale: &Scale) -> Prim {
    Prim::Shadow {
        id,
        rect,
        radius: theme.metric(Token::RModal).to_px_f32(scale),
        blur: theme.metric(Token::ShModalBlur).to_px_f32(scale),
        offset: (0.0, theme.metric(Token::ShModalY).to_px_f32(scale)),
        spread: 0.0,
        argb: premultiplied(theme.colour(Token::ShModal)),
    }
}

/// A primitive's id: the card's, and which part of the card it is.
fn part(card: u64, part: u8) -> u64 {
    (card << 8) | u64::from(part)
}

/// The base layer's primitives for CARDS (an id and a rectangle each, in device pixels): per card its shadow, its
/// surface and its hairline, in that order. The ids are stable: the same card makes the same ids at any size.
pub fn build(
    cards: &[(u64, Rect)],
    focused: Option<u64>,
    theme: &Theme,
    scale: &Scale,
) -> Vec<Prim> {
    let radius = theme.metric(Token::RCard).to_px_f32(scale);
    let hairline = u32::try_from(HAIRLINE.to_px(scale).0.max(1)).unwrap_or(1);
    let shadow = premultiplied(theme.colour(Token::ShCard));
    let mut out = Vec::with_capacity(cards.len() * 3);
    for &(id, rect) in cards {
        out.push(Prim::Shadow {
            id: part(id, 0),
            rect,
            radius,
            blur: theme.metric(Token::ShCardBlur).to_px_f32(scale),
            offset: (0.0, theme.metric(Token::ShCardY).to_px_f32(scale)),
            spread: 0.0,
            argb: shadow,
        });
        out.push(Prim::Quad {
            id: part(id, 1),
            rect,
            radius,
            fill: theme.colour(Token::Panel).to_argb(),
        });
        // the look's `.card` edge is `--sh-card`'s ring layer (`0 0 0 1px`): the `sh-card-ring` colour over the surface
        // (in high contrast a clear #8c909a); the focused card's is the focus colour
        let edge = if focused == Some(id) {
            theme.colour(Token::Focus).to_argb()
        } else {
            premultiplied(theme.colour(Token::ShCardRing))
        };
        out.push(Prim::Ring {
            id: part(id, 2),
            rect,
            radius,
            width: hairline,
            argb: edge,
        });
    }
    out
}
