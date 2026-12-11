//! Corner caps: four layers of `radius` x `radius` device px over a card's corners, above its bands. Each shows the
//! gap colour outside the corner's arc and nothing inside it, so the content scrolls under a rounded corner and no
//! band is rastered for it. (The rule was `glitnir::scene`'s `card_corners`: the corners of a card are drawn over its
//! content in the gap colour.)

use crate::shell::Window;
use glitnir::geom::Rect;
use glitnir::layer::{LayerId, LayerKind};
use kvardi::Px;

/// The caps of CARD (device px in PARENT) with corners of RADIUS device px, in THEME's gap colour; top-left,
/// top-right, bottom-left, bottom-right. The window shows them at its next commit.
pub fn caps(
    w: &mut dyn Window,
    parent: LayerId,
    card: Rect,
    radius: i32,
    theme: &mot::Theme,
) -> villa::Result<[LayerId; 4]> {
    let r = radius.min(card.w / 2).min(card.h / 2);
    if r <= 0 {
        return Err(villa::Error::invalid(
            "A corner cap needs a radius of at least one device pixel.",
        ));
    }
    let gap = theme.colour(mot::Token::Gap).to_argb();
    let (x0, y0) = (card.x, card.y);
    let (x1, y1) = (card.x + card.w - r, card.y + card.h - r);
    // each corner: where the cap goes, and the arc's centre in the cap
    let corners = [
        ((x0, y0), (r, r)),
        ((x1, y0), (0, r)),
        ((x0, y1), (r, 0)),
        ((x1, y1), (0, 0)),
    ];
    let mut out = [parent; 4];
    for (n, ((x, y), (cx, cy))) in corners.into_iter().enumerate() {
        let l = w.layer(LayerKind::Cap, Some(parent))?;
        let (b, buf) = w.buffer(l, r, r)?;
        // SAFETY: the buffer was just handed out, and no other slice of it lives.
        let (px, stride) = unsafe { super::words(buf) };
        let cap = cap_pixels(r, cx, cy, gap);
        for (row, from) in cap.chunks_exact(r as usize).enumerate() {
            px[row * stride..][..r as usize].copy_from_slice(from);
        }
        w.set_buffer(l, b, &[Rect::new(Px(0), Px(0), Px(r), Px(r))])?;
        w.set_position(l, x, y)?;
        out[n] = l;
    }
    Ok(out)
}

/// One cap's pixels: RADIUS x RADIUS premultiplied ARGB, the corner's centre at (`cx`, `cy`) of the square (0 or
/// RADIUS), GAP outside the arc and clear inside it, with the arc anti-aliased.
pub fn cap_pixels(radius: i32, cx: i32, cy: i32, gap: u32) -> Vec<u32> {
    let r = radius.max(0);
    let mut out = Vec::with_capacity((r * r) as usize);
    for y in 0..r {
        for x in 0..r {
            let dx = f64::from(x) + 0.5 - f64::from(cx);
            let dy = f64::from(y) + 0.5 - f64::from(cy);
            let outside = ((dx * dx + dy * dy).sqrt() - f64::from(r) + 0.5).clamp(0.0, 1.0);
            out.push(scaled(gap, outside));
        }
    }
    out
}

/// Premultiplied ARGB C times coverage K.
fn scaled(c: u32, k: f64) -> u32 {
    if k >= 1.0 {
        return c;
    }
    let ch = |s: u32| ((f64::from((c >> s) & 0xff) * k).round() as u32) << s;
    ch(24) | ch(16) | ch(8) | ch(0)
}
