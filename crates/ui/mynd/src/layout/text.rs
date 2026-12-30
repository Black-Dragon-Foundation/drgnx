//! Text cut to a width: whole grapheme clusters, then the ellipsis. The widths are `stafr`'s fractional advances. And text
//! in lines: of one look ([`wrap_lines`]) or of several ([`wrap_runs`]).

use kvardi::Scale;
use stafr::{Fonts, Role};
use unicode_segmentation::UnicodeSegmentation;

use crate::block::Ink;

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

/// The code TEXT in lines no wider than ROOM device px, as [`wrap_lines`], but every blank stays: the indent of code and
/// the blanks in a command are a part of what it does. Only the blanks at which a line is broken go.
pub(crate) fn wrap_code(
    b: &saman::Blocking,
    fonts: &Fonts,
    role: Role,
    text: &str,
    room: i32,
    scale: &Scale,
) -> Vec<String> {
    let runs = [(Ink::Plain, text.to_owned())];
    let lines = wrap_runs(b, (fonts, scale), |_| role, &runs, (room as f32, 0.0));
    let text = |line: Vec<Piece>| line.into_iter().map(|p| p.text).collect();
    lines.into_iter().map(text).collect()
}

/// Words of one look in a line of a text of several: where they start and how wide they are, device px. Code has its room
/// at each side in its width.
#[derive(Clone, Debug)]
pub(crate) struct Piece {
    pub x: f32,
    pub w: f32,
    pub ink: Ink,
    pub text: String,
    /// The byte of the whole text at which it starts.
    pub at: usize,
}

/// How wide words of a look are.
type Wide<'a> = &'a dyn Fn(Ink, &str) -> f32;

/// LINE with TEXT, which starts at byte AT of the whole, after it.
fn with(line: &[Piece], ink: Ink, (text, at): (&str, usize), wide: Wide) -> Vec<Piece> {
    let mut out = line.to_vec();
    match out.last_mut() {
        Some(p) if p.ink == ink => {
            p.text.push_str(text);
            p.w = wide(ink, &p.text);
        }
        _ => out.push(Piece {
            x: width(line),
            w: wide(ink, text),
            ink,
            text: text.to_owned(),
            at,
        }),
    }
    out
}

fn width(line: &[Piece]) -> f32 {
    line.last().map_or(0.0, |p| p.x + p.w)
}

/// What is between two blanks in a text of several looks: its parts, and the look of each blank before it, each with the
/// byte of the whole text at which it starts.
#[derive(Default)]
struct Word<'a> {
    parts: Vec<(Ink, &'a str, usize)>,
    blanks: Vec<(Ink, usize)>,
}

/// The words of RUNS in their lines: a newline ends one.
fn words_of(runs: &[(Ink, String)]) -> Vec<Vec<Word<'_>>> {
    let mut lines = Vec::new();
    let mut line = Vec::new();
    let mut word = Word::default();
    let mut before = 0;
    for (ink, text) in runs {
        let mut from = 0;
        for (i, c) in text.char_indices().filter(|(_, c)| c.is_whitespace()) {
            if from < i {
                word.parts.push((*ink, &text[from..i], before + from));
            }
            from = i + c.len_utf8();
            if !word.parts.is_empty() {
                line.push(std::mem::take(&mut word));
            }
            if c == '\n' {
                word.blanks.clear();
                lines.push(std::mem::take(&mut line));
            } else {
                word.blanks.push((*ink, before + i));
            }
        }
        if from < text.len() {
            word.parts.push((*ink, &text[from..], before + from));
        }
        before += text.len();
    }
    if !word.parts.is_empty() {
        line.push(word);
    }
    lines.push(line);
    lines
}

/// RUNS in lines no wider than ROOM device px, broken at blanks, each look in its ROLE; PAD is the room at each side of
/// code. A word wider than ROOM goes on in the next line, as in [`wrap_lines`]. The blanks at the start of a line of RUNS
/// stay (code has its indent), and those where it is broken go.
pub(crate) fn wrap_runs(
    b: &saman::Blocking,
    (fonts, scale): (&Fonts, &Scale),
    role: impl Fn(Ink) -> Role,
    runs: &[(Ink, String)],
    (room, pad): (f32, f32),
) -> Vec<Vec<Piece>> {
    let wide = |ink: Ink, text: &str| {
        let sides = if ink == Ink::Code { 2.0 * pad } else { 0.0 };
        stafr::advance(b, fonts, role(ink), text, None, scale) + sides
    };
    let mut out = Vec::new();
    for words in words_of(runs) {
        let mut line: Vec<Piece> = Vec::new();
        for word in words {
            let mut next = line.clone();
            for (ink, at) in &word.blanks {
                next = with(&next, *ink, (" ", *at), &wide);
            }
            for (ink, text, at) in &word.parts {
                next = with(&next, *ink, (text, *at), &wide);
            }
            if width(&next) <= room {
                line = next;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            for (ink, text, from) in &word.parts {
                let mut rest = *text;
                loop {
                    let from = from + text.len() - rest.len();
                    let fits = |t: &str| width(&with(&line, *ink, (t, from), &wide)) <= room;
                    let at = if fits(rest) {
                        rest.len()
                    } else {
                        match part(rest, &fits) {
                            // not one letter has room, also in a line of its own
                            0 if line.is_empty() => rest.len(),
                            at => at,
                        }
                    };
                    if at > 0 {
                        line = with(&line, *ink, (&rest[..at], from), &wide);
                    }
                    rest = &rest[at..];
                    if rest.is_empty() {
                        break;
                    }
                    out.push(std::mem::take(&mut line));
                }
            }
        }
        out.push(line);
    }
    out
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
