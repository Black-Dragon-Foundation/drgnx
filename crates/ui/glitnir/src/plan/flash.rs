//! `render.flash-damage`: each damaged rectangle tinted by the unit that drew it, in theme tokens.

use super::Unit;
use crate::geom::Rect;
use crate::prim::Prim;

/// The id range of the flash primitives (above every document's).
pub const FLASH_IDS: u64 = 0xf1a5 << 48;

/// The tint's opacity, of 255: the drawing stays readable under it.
const TINT_ALPHA: u32 = 0x50;

/// The token each unit's tint comes from: the CPU blue, the compositor green, the GPU the attention colour.
pub fn token(u: Unit) -> mot::Token {
    match u {
        Unit::Cpu => mot::Token::Info,
        Unit::Compose => mot::Token::Ok,
        Unit::Gpu => mot::Token::Attention,
    }
}

/// The tinted quads over DAMAGE drawn by U in THEME, translucent.
pub fn prims(damage: &[Rect], u: Unit, theme: &mot::Theme) -> Vec<Prim> {
    let c = theme.colour(token(u)).to_argb();
    let ch = |s: u32| ((c >> s) & 0xff) * TINT_ALPHA / 255;
    let fill = TINT_ALPHA << 24 | ch(16) << 16 | ch(8) << 8 | ch(0);
    damage
        .iter()
        .zip(0u64..)
        .map(|(r, n)| Prim::Quad {
            id: FLASH_IDS + n,
            rect: *r,
            radius: 0.0,
            fill,
        })
        .collect()
}
