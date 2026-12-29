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

/// TEXT as it fits ROOM device px, cut in the middle: itself when it fits, else as many grapheme clusters of its start
/// and of its end (the start one more, when the number is odd) as fit round the ellipsis (only the ellipsis, or
/// nothing, when no cluster fits).
pub fn ellipsize_middle(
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
    // where the clusters start, and the text's end
    let at: Vec<usize> = text
        .grapheme_indices(true)
        .map(|(i, _)| i)
        .chain([text.len()])
        .collect();
    let clusters = at.len() - 1;
    let cut = |kept: usize| {
        let head = at[kept.div_ceil(2)];
        let tail = at[clusters - kept / 2];
        format!("{}{ELLIPSIS}{}", &text[..head], &text[tail..])
    };
    let (mut lo, mut hi) = (0usize, clusters.saturating_sub(1));
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if width(&cut(mid)) <= room {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let out = cut(lo);
    if width(&out) <= room {
        out
    } else {
        String::new()
    }
}

/// The path TEXT as it fits ROOM device px: itself when it fits, else as much of the start of its folder as fits before
/// the ellipsis and its whole last name. A last name that has no room of its own is cut in the middle with the rest.
pub fn ellipsize_folder(
    b: &saman::Blocking,
    fonts: &Fonts,
    role: Role,
    text: &str,
    room: i32,
    scale: &Scale,
) -> String {
    let width = |t: &str| stafr::advance(b, fonts, role, t, None, scale);
    if width(text) <= room as f32 {
        return text.to_string();
    }
    let (folder, name) = text.split_at(text.rfind('/').unwrap_or(0));
    let cut = |end: usize| format!("{}{ELLIPSIS}{name}", &folder[..end]);
    // where the clusters of the folder start: the widths grow with what is kept
    let ends: Vec<usize> = folder.grapheme_indices(true).map(|(i, _)| i).collect();
    let fits = ends.partition_point(|end| width(&cut(*end)) <= room as f32);
    match fits.checked_sub(1) {
        Some(last) => cut(ends[last]),
        None => ellipsize_middle(b, fonts, role, text, room, scale),
    }
}

/// TEXT in lines no wider than ROOM device px, broken at spaces. A word wider than ROOM (a long path) goes on in the next
/// line: after a slash when one is in the second half of what fits, else between two grapheme clusters.
pub fn wrap_lines(
    b: &saman::Blocking,
    fonts: &Fonts,
    role: Role,
    text: &str,
    room: i32,
    scale: &Scale,
) -> Vec<String> {
    let room = room as f32;
    let fits = |t: &str| stafr::advance(b, fonts, role, t, None, scale) <= room;
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        if let Some(line) = lines.last_mut()
            && fits(&format!("{line} {word}"))
        {
            line.push(' ');
            line.push_str(word);
            continue;
        }
        let mut rest = word;
        while !fits(rest) {
            let at = part(rest, &fits);
            if at == 0 {
                break;
            }
            lines.push(rest[..at].to_owned());
            rest = &rest[at..];
        }
        lines.push(rest.to_owned());
    }
    lines
}

/// Where WORD, which does not fit, is broken; 0 when not one cluster of it FITS.
fn part(word: &str, fits: &impl Fn(&str) -> bool) -> usize {
    let ends: Vec<usize> = word
        .grapheme_indices(true)
        .map(|(i, g)| i + g.len())
        .collect();
    // the widths grow with the prefix
    let n = ends.partition_point(|end| fits(&word[..*end]));
    let most = n.checked_sub(1).map_or(0, |last| ends[last]);
    match word[..most].rfind('/') {
        Some(slash) if slash >= most / 2 => slash + 1,
        _ => most,
    }
}
