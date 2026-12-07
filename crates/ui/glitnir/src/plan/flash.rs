//! `render.flash-damage`: each damaged rectangle tinted by the unit that drew it, in theme tokens.

use super::Unit;
use crate::geom::Rect;
use crate::prim::Prim;

/// The id range of the flash primitives (above every document's).
pub const FLASH_IDS: u64 = 0xf1a5 << 48;

/// The token each unit's tint comes from.
pub fn token(u: Unit) -> mot::Token {
    let _stub = u;
    mot::Token::Error
}

/// The tinted quads over DAMAGE drawn by U in THEME, translucent.
pub fn prims(damage: &[Rect], u: Unit, theme: &mot::Theme) -> Vec<Prim> {
    let _stub = (damage, u, theme);
    Vec::new()
}
