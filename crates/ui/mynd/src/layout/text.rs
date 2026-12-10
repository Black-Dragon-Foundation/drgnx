//! Text cut to a width: whole grapheme clusters, then the ellipsis. The widths are `stafr`'s fractional advances.

use kvardi::Scale;
use stafr::{Fonts, Role};
use unicode_segmentation::UnicodeSegmentation;

/// The ellipsis a cut text ends with.
pub const ELLIPSIS: &str = "\u{2026}";

/// TEXT as it fits ROOM device px in ROLE at SCALE: itself when it fits, else its longest prefix of whole grapheme
/// clusters with the ellipsis that fits (only the ellipsis, or nothing, when no cluster fits).
pub fn ellipsize(
    b: &saman::Blocking,
    fonts: &Fonts,
    role: Role,
    text: &str,
    room: i32,
    scale: &Scale,
) -> String {
    let room = room as f32;
    let width = |t: &str| stafr::advance(b, fonts, role, t, None, scale);
    if width(text) <= room {
        return text.to_string();
    }
    // the cluster boundaries; the widths grow with the prefix, so the longest that fits is found by halving
    let ends: Vec<usize> = text
        .grapheme_indices(true)
        .map(|(i, g)| i + g.len())
        .collect();
    let fits = |n: usize| {
        let cut = if n == 0 { 0 } else { ends[n - 1] };
        width(&format!("{}{ELLIPSIS}", &text[..cut])) <= room
    };
    let (mut lo, mut hi) = (0usize, ends.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        return if fits(0) {
            ELLIPSIS.to_string()
        } else {
            String::new()
        };
    }
    format!("{}{ELLIPSIS}", &text[..ends[lo - 1]])
}
