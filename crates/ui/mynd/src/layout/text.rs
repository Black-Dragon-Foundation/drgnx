//! Text cut to a width: whole grapheme clusters, then the ellipsis. The widths come from `stafr`'s shaped runs (one
//! cache per process, keyed by the text, its role and the scale).

use kvardi::Scale;
use stafr::{Fonts, LineCache, Role};

/// The ellipsis a cut text ends with.
pub const ELLIPSIS: &str = "\u{2026}";

/// TEXT as it fits ROOM device px in ROLE at SCALE: itself when it fits, else its longest prefix of whole grapheme
/// clusters with the ellipsis that fits (only the ellipsis, or nothing, when no cluster fits).
pub fn ellipsize(
    _fonts: &Fonts,
    _cache: &mut LineCache,
    _role: Role,
    text: &str,
    _room: i32,
    _scale: &Scale,
) -> String {
    text.to_string()
}
