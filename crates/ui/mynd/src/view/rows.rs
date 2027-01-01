//! A view's items: the visible rows (plus overscan) from the display map, each with its background decorations under
//! its text (inset and rounded, the look's highlight rule) in the content layer; the caret, the other writers' bars and
//! their name tags on the view's overlay layer, so a blink or a cursor move never re-rasters text.

use std::collections::HashMap;
use std::sync::Arc;

use glitnir::decor::{self, Label};
use glitnir::frames::HAIRLINE;
use glitnir::geom::Rect;
use glitnir::prim::Prim;
use glitnir::text::TextRun;
use kvardi::{Lp, Px, Scale};
use mot::Token;
use skjal::{Docs, View};
use skra::WriterId;
use skuggsja::highlight::{Highlighter, segments};
use skuggsja::{
    DisplayCfg, DisplayMap, Highlights, LONG_LINE, NoHighlights, Window, layout_visible,
};
use stafr::{Fonts, LineCache, Role};
use tafl::AnyObj;
use unicode_segmentation::UnicodeSegmentation;
use vefr::Buffer;

use super::columns::{self, Rows};
use super::deco::Range;
use super::many::cursors_word;
use super::marks::Stop;
use super::nav;
use super::picture;
use super::preview;
use super::{Deco, Drawn, Gutter, Pane, Seen, Source, Start, Texts};
use crate::block::{BlockId, BlockName, Kind};
use crate::items::{Emit, Placed};
use crate::layout::LpRect;
use crate::layout::text::{ELLIPSIS, ellipsize};

/// The other writers' tag anchors, and each anchor's name and colour by its sprite key.
struct TagSet<'a> {
    anchors: &'a [decor::Anchor],
    tag_of: &'a HashMap<u64, (String, Token)>,
}

/// What the frame read for a view block before the walk: its focus, its caret's blink phase, and its decorations.
#[derive(Default)]
pub(crate) struct ViewIn {
    pub focused: bool,
    pub blink: bool,
    pub decos: Vec<(Deco, Vec<Range>)>,
}

/// The tab width of a view.
pub(super) const TAB: u32 = 4;

/// The agent colours, by a writer's place among the view's other writers.
const WRITERS: [Token; 6] = [
    Token::A1,
    Token::A2,
    Token::A3,
    Token::A4,
    Token::A5,
    Token::A6,
];

/// The id of display item SUB of row ROW of view block NAME: the top bit set, so it never meets a block's own items.
pub(crate) fn row_id(name: BlockName, row: u64, sub: u64) -> u64 {
    piece_id(name, row, 0, sub)
}

/// [`row_id`] for piece PIECE of a row: a row's text is drawn as one item for each colour, and its number is the piece
/// [`NUMBER`]. A row's number is kept modulo 2^21, far more than the rows of one window.
pub(crate) fn piece_id(name: BlockName, row: u64, piece: u64, sub: u64) -> u64 {
    (1 << 63)
        | ((u64::from(name.instance.0) & 0xffff) << 47)
        | ((u64::from(name.part) & 0xffff) << 31)
        | ((row & 0x1f_ffff) << 10)
        | ((piece & 0xff) << 2)
        | (sub & 3)
}

/// The piece of a row that is its line number, and the pieces that are the surface of the caret's line, the underline of a
/// composed text, the right end of a selection that goes on in the next row (each with SUB 0: a row's text has none), and
/// the mark of a closed fold with what stands beside it.
const NUMBER: u64 = 0xff;
const CURRENT: u64 = 0xfe;
const COMPOSED: u64 = 0xfd;
const GOES_ON: u64 = 0xfc;
const FOLD: u64 = 0xfb;
const FOLD_COUNT: u64 = 0xfa;
const FOLD_CHEVRON: u64 = 0xf9;
/// The tint and the bar of a preview, and the word on it.
pub(super) const PREVIEW: u64 = 0xf8;
pub(super) const PREVIEW_CHIP: u64 = 0xf7;
/// The hairline round what a search found, and the corner of its tint, logical px.
const MATCH: u64 = 0xf6;
const MATCH_RADIUS: f32 = 2.0;
/// A text at the end of a line that is no part of the document, and the room before each.
const GHOST: u64 = 0xf4;
const GHOST_GAP: f32 = 16.0;
/// The most places of the find card that one frame marks.
const MARKS_MOST: usize = 2_000;
/// The edges of the row of a preview that is in the round corner of its card.
pub(super) const PREVIEW_CORNER: u64 = 0xf5;
/// The surface of the lines that came in from the disk (its sides in high contrast), and the bar where lines went away.
const CAME: u64 = 0xf4;
const WENT: u64 = 0xf3;

/// The bar where lines went away on the disk, logical px (`typing.css`, `.ln.out3`): its width, and its height over the
/// border of two rows.
const WENT_BAR: (f32, f32) = (46.0, 2.0);

/// The ground, the bar and the lines under the text of a picture, and its signs and words.
pub(super) const PICTURE: u64 = 0xf2;
pub(super) const PICTURE_WORD: u64 = 0xf1;
/// What an empty view of words says.
const HINT: u64 = 0xf0;

/// The row that the scroll bar's thumb is filed under: no text has this many rows. The marks of the cursors are its
/// piece 1, those of the lines from the disk its piece 2, and those of a picture its piece 3.
const BAR_ROW: u64 = 0x1f_ffff;
/// The mark of lines from the disk in the bar (`.mk.chg`): its width, its height and the room at its right.
const CAME_MARK: (f32, f32, f32) = (3.0, 4.0, 1.0);

/// The scroll bar, logical px (the look's `.sbar`): its width, the room beside the thumb, its corner and the thumb's
/// least height; and the thumb's share of the text colour's opacity (20 %).
const BAR: f32 = 12.0;
const BAR_INSET: f32 = 3.0;
const THUMB_RADIUS: f32 = 3.0;
const THUMB_LEAST: f32 = 24.0;
const THUMB_ALPHA: u8 = 51;
const THUMB_ALPHA_HC: u8 = 115;
/// A cursor's mark in the bar (the look's `.mk.cur`): its height, its corner, and its share of the text colour's
/// opacity (60 %, and all of it in high contrast).
const MARK_HIGH: f32 = 2.0;
const MARK_RADIUS: f32 = 1.0;
const MARK_ALPHA: u8 = 153;
/// The caret, logical px (the look's `.caret`): how far under the top of its line, and how high.
const CARET_TOP: f32 = 1.0;
const CARET_HIGH: f32 = 17.0;

/// The gutter of a view with line numbers, logical px (the look's `.ln`): the change bar, the number's column, and the
/// room between the number and the text.
const GUTTER_BAR: f32 = 5.0;
const NUMBER_WIDTH: f32 = 48.0;
const NUMBER_GAP: f32 = 18.0;
/// The gutter of a view with closed folds (the look's `.fold-ed`): the column of the chevrons, and the number's.
const CHEVRON_WIDTH: f32 = 18.0;
const CHEVRON: f32 = 14.0;
const FOLDS_NUMBER_WIDTH: f32 = 40.0;
const FOLDS_NUMBER_GAP: f32 = 14.0;

/// The mark of a closed fold, logical px (the look's `.fsum`): its height, the room at its ends, before it and after it
/// (a blank follows there), the room between the lines and the cursors, the bar that stands for the cursors, and the room
/// after that bar.
const FOLD_HIGH: f32 = 19.0;
const FOLD_PAD: f32 = 7.0;
const FOLD_BEFORE: f32 = 8.0;
const FOLD_AFTER: f32 = 2.0;
const FOLD_GAP: f32 = 6.0;
const FOLD_CURSOR: (f32, f32) = (2.0, 12.0);
const FOLD_CURSOR_GAP: f32 = 5.0;

/// One background range of a view: what it is drawn as, its chars, its colour, and its object (a presented item's).
struct Back {
    deco: Deco,
    from: usize,
    to: usize,
    colour: Token,
    obj: Option<AnyObj>,
}

/// The letters of a view's text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Face {
    /// Those of a file.
    Code,
    /// Those of the code in a list.
    List,
    /// Those of the interface: the text is words.
    Words,
}

/// A row's text as it is drawn: its runs, one for each piece of one colour, each with its x from where column 0 of the
/// row is, and where its columns are.
struct Shaped {
    pieces: Vec<(Arc<TextRun>, i32, Token)>,
    columns: columns::Row,
    face: Face,
}

/// The mark of a closed fold as it is drawn: its left and right edge and where the text that closes the fold starts and
/// ends, all from the left edge of the view's text.
struct FoldMark {
    left: i32,
    right: i32,
    lines: Arc<TextRun>,
    /// How many cursors are in the fold, when there are any.
    cursors: Option<Arc<TextRun>>,
    tail: Shaped,
    tail_x: i32,
    end: i32,
    /// A selection goes over the whole fold.
    picked: bool,
}

/// The colour of text of the colour COLOUR on a selection: the text's own in the high contrast theme (STRONG), where no
/// colour of the code is clear enough there, and a stronger one for a comment in the others.
fn on_selection(colour: Token, strong: bool) -> Token {
    match colour {
        _ if strong => Token::Fg,
        Token::Comment => Token::Faded,
        other => other,
    }
}

/// The role of text in the colour COLOUR: the look writes a comment in italic, also in a preview, where its colour is the
/// stronger one.
fn role_of(colour: Token, face: Face) -> Role {
    match (matches!(colour, Token::Comment | Token::Faded), face) {
        (_, Face::Words) => Role::Ui,
        (false, Face::Code) => Role::Code,
        (true, Face::Code) => Role::CodeItalic,
        (false, Face::List) => Role::ListCode,
        (true, Face::List) => Role::ListCodeItalic,
    }
}

/// Where TEXT, which starts at column FROM, has the room of GAPS (at which column, how much): before which of its chars.
fn gaps_in(text: &str, from: u32, gaps: &[(u32, i32)]) -> Vec<(usize, i32)> {
    let mut out = Vec::with_capacity(gaps.len());
    if gaps.is_empty() {
        return out;
    }
    let (mut col, mut at) = (from, 0);
    for g in text.graphemes(true) {
        let room: i32 = gaps.iter().filter(|x| x.0 == col).map(|x| x.1).sum();
        if room > 0 {
            out.push((at, room));
        }
        col += skuggsja::tabs::width(g);
        at += g.chars().count();
    }
    out
}

/// Row LINE shaped, its text from column FROM, a column CELL px wide: each piece after the one before it, with the room of
/// GAPS (at which column, how many px) between them. The pieces go as far as a view WIDTH px wide with column LEFT at its
/// edge can show. A row has at most [`NUMBER`] pieces; the rest of a longer one is one piece in the text's colour. It has
/// the letters FACE. CUT: a row that does not fit ends in dots.
fn shape_row(
    b: &saman::Blocking,
    (fonts, cache, scale): (&Fonts, &mut LineCache, &Scale),
    (line, from, cell): (&skuggsja::DisplayLine, u32, f32),
    gaps: &[(u32, i32)],
    (left, width): (u32, i32),
    (face, cut): (Face, bool),
) -> Shaped {
    let text = line.text.as_str();
    let chars: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain([text.len()])
        .collect();
    let mut pieces = segments(&line.spans, chars.len() - 1);
    let gaps = gaps_in(text, from, gaps);
    for (at, _) in &gaps {
        if let Some(i) = pieces
            .iter()
            .position(|(r, _)| r.start < *at && *at < r.end)
        {
            let (r, token) = pieces[i].clone();
            pieces[i].0.end = *at;
            pieces.insert(i + 1, (*at..r.end, token));
        }
    }
    let last = NUMBER as usize - 1;
    if pieces.len() > last + 1 {
        let end = chars.len() - 1;
        pieces.truncate(last);
        let from = pieces.last().map_or(0, |p| p.0.end);
        pieces.push((from..end, None));
    }
    let dots = role_of(Token::Fg, face);
    let dots = if cut {
        cache.get(b, fonts, dots, ELLIPSIS, None, scale).width()
    } else {
        0
    };
    let mut shaped = Shaped {
        pieces: Vec::with_capacity(pieces.len()),
        columns: columns::Row::new(from, cell),
        face,
    };
    for (r, token) in pieces {
        let piece = &text[chars[r.start]..chars[r.end]];
        if piece.is_empty() {
            continue;
        }
        let token = token.unwrap_or(Token::Fg);
        let role = role_of(token, face);
        let run = cache.get(b, fonts, role, piece, None, scale);
        let room = gaps.iter().find(|g| g.0 == r.start).map_or(0, |g| g.1);
        let x = shaped.columns.end().1 + room;
        if cut {
            let mut with = shaped.columns.clone();
            with.piece(piece, x, &run);
            let room = width.saturating_sub(x.saturating_sub(with.edge_of(left)));
            // the last one can have the room of the dots
            let rest = &text[chars[r.start]..];
            if run.width() > room - dots
                && cache.get(b, fonts, role, rest, None, scale).width() > room
            {
                let words = ellipsize(b, fonts, role, rest, room, scale);
                if !words.is_empty() {
                    let run = cache.get(b, fonts, role, &words, None, scale);
                    shaped.columns.piece(&words, x, &run);
                    shaped.pieces.push((run, x, token));
                }
                break;
            }
        }
        shaped.columns.piece(piece, x, &run);
        shaped.pieces.push((run, x, token));
        let (col, end) = shaped.columns.end();
        if col >= left && end.saturating_sub(shaped.columns.edge_of(left)) >= width {
            break;
        }
    }
    shaped
}

impl Emit<'_> {
    /// View block B's items at R (device px) inside CLIP, and what it drew (kept for hits, the meaning and tests).
    pub(crate) fn view(
        &mut self,
        b2: &saman::Blocking,
        b: BlockId,
        r: Rect,
        clip: Rect,
    ) -> villa::Result<()> {
        let tree = self.tree;
        let Some(n) = tree.get(b) else {
            return Ok(());
        };
        let Kind::View(vk) = &n.kind else {
            return Ok(());
        };
        let (name, src, gutter) = (n.key, vk.src, vk.gutter);
        let empty = ViewIn::default();
        let views = self.views;
        let vin = views.get(&b).unwrap_or(&empty);
        // the overlay: one floating layer per view (or the layer the walk is in), drawn after its rows
        let float = match self.into {
            Some(i) => i,
            None => {
                self.floats.push((b, Vec::new(), (0, 0)));
                self.floats.len() - 1
            }
        };
        // the card that the view is in, for its corners
        let up = |x: &BlockId| tree.get(*x).and_then(|n| n.parent);
        let is_card = |x: &BlockId| matches!(tree.get(*x).map(|n| &n.kind), Some(Kind::Card(_)));
        let card = std::iter::successors(n.parent, up).find(is_card);
        let card = card.and_then(|x| self.lay.placed.get(&x));
        let card = card.map(|p| p.rect.to_px(self.scale));
        let drawn = match src {
            Source::View(v) => {
                let at = Placed { r, clip };
                self.view_rows(b2, (name, gutter, card), v.key(), at, vin, float)?
            }
            Source::Excerpts(x) => self.excerpt_rows(b2, name, x.key(), r, clip)?,
        };
        // the words that stand in an empty view until something is typed
        if let (Some(hint), Source::View(v)) = (n.mods.hint.as_deref(), src)
            && self.text.is_blank(v)
        {
            let line = Lp(super::words::LINE).to_px(self.scale).0;
            let r = Rect { h: line, ..r };
            let style = (Role::Ui, Token::Subtle);
            self.text(
                b2,
                piece_id(name, 0, HINT, 0),
                style,
                hint,
                Placed { r, clip },
                0,
            )?;
        }
        self.text.drawn.insert(b, drawn);
        Ok(())
    }

    /// The line height of the code font, device px.
    fn code_lh(&self, b: &saman::Blocking) -> i32 {
        self.fonts
            .metrics(b, Role::Code, self.scale)
            .line_height
            .0
            .max(1)
    }

    /// Row text TEXT in the letters FACE as item ID in its row ROW_R (device px), clipped to CLIP, in the colour COLOUR; the
    /// x after it.
    fn row_text(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        (text, face): (&str, Face),
        row_r: Rect,
        clip: Rect,
        colour: Token,
    ) -> villa::Result<i32> {
        if text.is_empty() {
            return Ok(row_r.x);
        }
        let role = role_of(colour, face);
        let run = self.cache.get(b, self.fonts, role, text, None, self.scale);
        self.place_run(b, id, (&run, face), row_r, clip, colour)?;
        Ok(row_r.x + run.width())
    }

    /// The shaped text RUN in the letters FACE as item ID from the start of ROW_R, clipped to it and to CLIP, in the colour
    /// COLOUR.
    fn place_run(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        (run, face): (&TextRun, Face),
        row_r: Rect,
        clip: Rect,
        colour: Token,
    ) -> villa::Result<()> {
        // one base line for the letters of a row, also where some of them are italic
        let role = role_of(Token::Fg, face);
        self.place_role(b, id, (run, role), row_r, clip, colour)
    }

    /// [`Emit::place_run`] for a RUN of the role ROLE: it stands in the middle of ROW_R by the height of its own letters.
    pub(super) fn place_role(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        (run, role): (&TextRun, Role),
        row_r: Rect,
        clip: Rect,
        colour: Token,
    ) -> villa::Result<()> {
        let m = self.fonts.metrics(b, role, self.scale);
        let mut run = run.clone();
        run.x = row_r.x;
        run.baseline = row_r.y + (row_r.h + m.ascent.0 - m.descent.0) / 2;
        run.color = self.theme.colour(colour).to_argb();
        // a line that runs past the view is cut at its edge, with no ellipsis
        run.ellipsis = None;
        run.clip = row_r.intersect(&clip);
        stafr::place_masks(self.fonts, &mut run, self.atlases)?;
        self.push_content(Prim::Text { id, run });
        Ok(())
    }

    /// The shaped row ROW, column 0 of it at ORIGIN, in the band ROW_R and inside CLIP. What is between the two x of one
    /// of SELECTED (in their order, none over another) is drawn in the colour that is clear enough on a selection
    /// ([`on_selection`]); the runs stay where they are, so a selection moves no glyph.
    fn draw_row(
        &mut self,
        b: &saman::Blocking,
        name: BlockName,
        (row, shaped): (u64, &Shaped),
        (origin, row_r, clip): (i32, Rect, Rect),
        selected: &[(i32, i32)],
    ) -> villa::Result<()> {
        let right = row_r.x + row_r.w;
        let strong = self.theme.current_rings();
        for (i, (run, x, token)) in shaped.pieces.iter().enumerate() {
            let x = origin.saturating_add(*x);
            if x >= clip.x + clip.w {
                break;
            }
            let at = Rect::new(Px(x), Px(row_r.y), Px(right - x), Px(row_r.h));
            let end = x.saturating_add(run.width());
            let run = (&**run, shaped.face);
            let ink = on_selection(*token, strong);
            let over = &selected[selected.partition_point(|s| s.1 <= x)..];
            let over = &over[..over.partition_point(|s| s.0 < end)];
            if over.is_empty() || !(strong || ink != *token) {
                self.place_run(b, piece_id(name, row, i as u64, 1), run, at, clip, *token)?;
                continue;
            }
            let mut from = i32::MIN / 2;
            let mut parts = Vec::with_capacity(2 * over.len() + 1);
            for s in over {
                parts.push((from, s.0, 1, *token));
                parts.push((s.0, s.1, 3, ink));
                from = s.1;
            }
            parts.push((from, i32::MAX / 2, 2, *token));
            for (a, z, sub, colour) in parts {
                if a >= z || x >= z || end <= a {
                    continue;
                }
                let part = Rect::new(Px(a), Px(row_r.y), Px(z - a), Px(row_r.h));
                let id = piece_id(name, row, i as u64, sub);
                self.place_run(b, id, run, at, clip.intersect(&part), colour)?;
            }
        }
        Ok(())
    }

    /// The mark of the closed fold in row ROW, whose text starts at the left edge of ROW_R, inside CLIP, and the text that
    /// closes the fold after it.
    fn draw_fold(
        &mut self,
        b: &saman::Blocking,
        name: BlockName,
        (row, mark): (u64, &FoldMark),
        (row_r, clip): (Rect, Rect),
        selected: &[(i32, i32)],
    ) -> villa::Result<()> {
        let s = self.scale;
        let px = |lp: f32| Lp(lp).to_px(s).0;
        let high = px(FOLD_HIGH).min(row_r.h);
        let rect = Rect::new(
            Px(row_r.x + mark.left),
            Px(row_r.y + (row_r.h - high) / 2),
            Px(mark.right - mark.left),
            Px(high),
        );
        if rect.x < clip.x + clip.w && rect.x + rect.w > clip.x {
            let radius = self.theme.metric(Token::RChip).to_px_f32(s);
            let ring = if mark.picked {
                Some(Token::BorderStrong)
            } else {
                self.push_content(Prim::Quad {
                    id: piece_id(name, row, FOLD, 0),
                    rect: rect.intersect(&clip),
                    radius,
                    fill: self.theme.colour(Token::Control).to_argb(),
                });
                self.theme.current_rings().then_some(Token::Border)
            };
            if let Some(ring) = ring {
                self.push_content(Prim::Ring {
                    id: piece_id(name, row, FOLD, 1),
                    rect: rect.intersect(&clip),
                    radius,
                    width: u32::try_from(HAIRLINE.to_px(s).0.max(1)).unwrap_or(1),
                    argb: self.theme.colour(ring).to_argb(),
                });
            }
            let from = rect.x + px(FOLD_PAD);
            let ink = if mark.picked { Token::Fg } else { Token::Muted };
            // the look sets the code letters of the mark a px lower than its middle
            let lines = Rect::new(
                Px(from),
                Px(rect.y + px(1.0)),
                Px(mark.lines.width()),
                Px(rect.h),
            );
            let id = piece_id(name, row, FOLD, 2);
            self.place_role(b, id, (&mark.lines, Role::SmallCode), lines, clip, ink)?;
            if let Some(run) = &mark.cursors {
                let x = lines.x + lines.w + px(FOLD_GAP);
                let (w, h) = (px(FOLD_CURSOR.0).max(1), px(FOLD_CURSOR.1));
                self.push_content(Prim::Quad {
                    id: piece_id(name, row, FOLD_COUNT, 0),
                    rect: Rect::new(Px(x), Px(rect.y + (rect.h - h) / 2), Px(w), Px(h))
                        .intersect(&clip),
                    radius: 0.0,
                    fill: self.theme.colour(Token::Fg).to_argb(),
                });
                let at = Rect::new(
                    Px(x + w + px(FOLD_CURSOR_GAP)),
                    Px(rect.y),
                    Px(run.width()),
                    Px(rect.h),
                );
                let id = piece_id(name, row, FOLD_COUNT, 1);
                self.place_role(b, id, (run, Role::Small), at, clip, Token::Fg)?;
            }
        }
        let at = (row_r.x + mark.tail_x, row_r, clip);
        self.draw_row(b, name, (row, &mark.tail), at, selected)
    }

    /// Item P into the layer the walk is in (the view's rows are in its parent's layer).
    pub(super) fn push_content(&mut self, p: Prim) {
        match self.into.and_then(|i| self.floats.get_mut(i)) {
            Some((_, f, (ox, oy))) => {
                let (ox, oy) = (*ox, *oy);
                f.push(p.translated(-ox, -oy));
            }
            None => self.out.push(p),
        }
    }

    /// Item P into float F (window coordinates in, the float's own out).
    fn push_float(&mut self, f: usize, p: Prim) {
        if let Some((_, items, (ox, oy))) = self.floats.get_mut(f) {
            let (ox, oy) = (*ox, *oy);
            items.push(p.translated(-ox, -oy));
        }
    }

    /// A view of the pane with key PANE: its rows, its backgrounds, and its overlay into float FLOAT. CARD is where the card
    /// that it is in stands.
    /// The colour of a scroll bar's thumb.
    fn thumb_ink(&self) -> u32 {
        let mut ink = self.theme.colour(Token::Fg);
        // high contrast: 45 % of the text's colour is 3:1 or more against the background
        ink.a = if self.theme.current_rings() {
            THUMB_ALPHA_HC
        } else {
            THUMB_ALPHA
        };
        ink.to_argb()
    }

    fn view_rows(
        &mut self,
        b: &saman::Blocking,
        (name, gutter_of, card): (BlockName, Gutter, Option<Rect>),
        pane: tafl::Key,
        Placed { r, clip }: Placed,
        vin: &ViewIn,
        float: usize,
    ) -> villa::Result<Drawn> {
        let s = self.scale;
        let eff = s.effective();
        // a text of words has the lines of a text, a part of a file has the letters of the code in a list on the lines of a
        // file
        let words = gutter_of == Gutter::Words;
        let words = words.then(|| self.text.words_cfg(b, (self.fonts, s), r.w as f32 / eff));
        let code_lh = self.code_lh(b);
        let (lh, face) = match gutter_of {
            Gutter::Words => (Lp(super::words::LINE).to_px(s).0.max(1), Face::Words),
            Gutter::Part { .. } => (code_lh, Face::List),
            Gutter::None | Gutter::File => (code_lh, Face::Code),
        };
        let letters = role_of(Token::Fg, face);
        // the advance of one column, as the shaper gives it (not rounded to a px: columns add it up)
        let cell_px = stafr::advance(b, self.fonts, letters, "0", None, s);
        // one read of the store for the whole view: its buffer and its cursors (no IO, nothing waits under it)
        self.text.apply_wrap(pane);
        let store = self.text.store.clone();
        let st = store.state();
        let Texts {
            panes,
            names,
            colour,
            highlights,
            guards,
            marks,
            hover_mark,
            ..
        } = &mut *self.text;
        let (me, names) = (st.me, &*names);
        let Some(p) = panes.get_mut(&pane) else {
            return Ok(Drawn::default());
        };
        let view = st.view(p.n)?;
        let doc = st.docs.get(view.doc)?;
        let buf = doc.buffer();
        let file = matches!(gutter_of, Gutter::File | Gutter::Part { .. });
        // a part of a file says where it is from: its numbers are there in each case
        let numbers = file && (self.rules.line_numbers || matches!(gutter_of, Gutter::Part { .. }));
        // the text can be a part of a large file, from a later line on: until the whole is there no bar can say where it is
        let first_number = gutter_of.first() + doc.begins().line;
        let is_part = doc.begins().line > 0;
        // the gutter is as wide as the look's, or as the last line's number needs; with a closed fold it has a chevron
        let folds = numbers && !view.folds.ranges(buf)?.is_empty();
        let (number_gap, number_least, chevrons) = if folds {
            (FOLDS_NUMBER_GAP, FOLDS_NUMBER_WIDTH, CHEVRON_WIDTH)
        } else {
            (NUMBER_GAP, NUMBER_WIDTH, 0.0)
        };
        // the debugger's column is left of the change bar, in a whole file only
        let debug_marks = marks
            .get(&view.doc)
            .filter(|_| numbers && gutter_of == Gutter::File)
            .cloned();
        // the lines of this view whose column the pointer is on, in each window that shows it
        let pointed = hover_mark.values().filter(|h| h.0 == pane);
        let pointed: Vec<usize> = pointed.map(|h| h.1).collect();
        let column = if debug_marks.is_some() {
            super::marks::COLUMN
        } else {
            0.0
        };
        let column_px = Lp(column).to_px(s).0;
        let gutter = if numbers {
            let last = buf.lines() + first_number - 1;
            let digits = last.to_string().len() as f32;
            let number = (digits * cell_px).ceil() as i32 + Lp(number_gap).to_px(s).0;
            let before = Lp(column + GUTTER_BAR + chevrons).to_px(s).0;
            (before + number.max(Lp(number_least).to_px(s).0)).min(r.w)
        } else {
            0
        };
        let whole = r;
        // the rows that are whole in the view, and the room at the right for the bar of a text that has more of them:
        // the text of a file ends before it, bar or not (the current line's surface goes on to the edge)
        let fit = u64::try_from(r.h / lh).unwrap_or(0).max(1);
        let bar = if file {
            Lp(BAR).to_px(s).0.min(r.w - gutter)
        } else {
            0
        };
        let r = Rect::new(Px(r.x + gutter), Px(r.y), Px(r.w - gutter - bar), Px(r.h));
        let cfg = match words {
            // the edges of a box are rounded to whole px: the rows are those that the layout gave the view its height for
            Some(now) => p.cfg.filter(|was| was.near(&now)).unwrap_or(now),
            None => DisplayCfg {
                tab_width: doc.tab(),
                width: Lp(r.w as f32 / eff),
                cell: Lp(cell_px / eff),
                last_empty: super::last_empty(doc),
                words: None,
                hang: doc.language.0 == "markdown",
            },
        };
        // the colours of the text, or of the last text that was parsed, moved through the edits since
        let hl: &dyn Highlights = match colour {
            Some(c) if doc.language.0 != "text" => {
                let h = highlights.entry(view.doc).or_insert_with(|| {
                    let guard = guards.remove(&view.doc);
                    Highlighter::start_guarded(
                        buf,
                        &doc.language.0,
                        &c.grammars,
                        &c.languages,
                        &c.pool,
                        c.limit,
                        Some(c.wake.clone()),
                        guard.map(|g| Box::new(g) as skuggsja::highlight::Guard),
                    )
                });
                h.sync(buf);
                h
            }
            _ => {
                // a text of no language has no parse
                if doc.language.0 == "text" {
                    guards.remove(&view.doc);
                }
                &NoHighlights
            }
        };
        // the user's own, the main one first
        let own = view.cursors.get(me, buf).unwrap_or_default();
        let caret = own.first().map(|s| s.head);
        sync_map(p, buf, view, cfg, caret)?;
        // a line that is wider than the view takes the room of a bar at the lower edge
        let cols = (r.w as f32 / cell_px).floor().max(1.0) as u32;
        let wide = p
            .map
            .as_ref()
            .map_or(0, |m| m.widest(buf, m.top_row(&view.scroll), fit + 1));
        let sideways = file && wide > cols;
        let high = Lp(BAR).to_px(s).0.min(r.h);
        let r = if sideways {
            Rect::new(Px(r.x), Px(r.y), Px(r.w), Px(r.h - high))
        } else {
            r
        };
        let fit = u64::try_from(r.h / lh).unwrap_or(0).max(1);
        // the one scale of the scroll bar and of the marks on it: the rows of the display, where a fold is one
        let total = p.map.as_ref().map_or(1, DisplayMap::display_lines).max(1);
        // a view of words is scrolled by its rows: a paragraph can be higher than the view
        p.down = p.down.min(total.saturating_sub(fit));
        let down = words.map(|_| p.down);
        // a scroll by pixels stands between two rows: the rows are drawn that much higher. It holds while the view is
        // as the scroll left it
        if p.under.px > 0.0 {
            let now = down.or_else(|| p.map.as_ref().map(|m| m.top_row(&view.scroll)));
            let row_of = |c: usize| p.map.as_ref().map(|m| m.to_display(buf, c).row);
            let onto = caret != p.under.head && caret.and_then(row_of) == now;
            if now != Some(p.under.top) || onto {
                p.under = super::Under::default();
            }
        }
        let up = ((p.under.px * eff).round() as i32).clamp(0, lh - 1);
        let top_line = view.scroll.top_line;
        if let Some(lines) = nav::lines_from(buf, top_line) {
            let cursor = caret.map(|c| {
                let line = buf.line_of_char(c);
                let start = buf.line_chars(line).map_or(c, |r| r.start);
                (line, c.saturating_sub(start))
            });
            p.kept = Some(nav::Kept {
                top: top_line,
                lines,
                cursor,
            });
        }
        let bars = bar > 0 && total > fit && !is_part;
        let thumb = if bars {
            thumb_high(r.h, Lp(THUMB_LEAST).to_px(s).0, fit, total)
        } else {
            0
        };
        let across = sideways.then(|| {
            let all = wide.saturating_add(1);
            let long = thumb_high(
                r.w,
                Lp(THUMB_LEAST).to_px(s).0,
                u64::from(cols),
                u64::from(all),
            );
            super::Across {
                y: (r.y + r.h) as f32 / eff,
                cols: all,
                fit: cols,
                thumb: long as f32 / eff,
                cell: cell_px / eff,
            }
        });
        let rows_before = p.seen.map(|s| s.rows);
        p.seen = Some(Seen {
            across,
            rows: fit,
            total,
            line_h: lh as f32 / eff,
            up: up as f32 / eff,
            left: gutter as f32 / eff,
            x: r.x as f32 / eff,
            y: r.y as f32 / eff,
            width: r.w as f32 / eff,
            height: r.h as f32 / eff,
            thumb: thumb as f32 / eff,
            px: 1.0 / eff,
            bar_x: bars.then(|| (r.x + r.w) as f32 / eff),
        });
        // the line that the view had to go to before it was drawn: how high it is is known now. The place is set and the
        // rows are drawn from there, so no frame shows another one
        let line = match &mut p.start {
            Some(Start::Jump { line, .. }) => line.take(),
            Some(Start::Place(_)) | None => None,
        };
        let middle = |map: &DisplayMap, row: u64| {
            map.line_of_row(row.saturating_sub(fit / 2).min(total.saturating_sub(fit)))
        };
        let mut to = None;
        if let Some(line) = line {
            p.reveal.get_or_insert(view.scroll.left_col);
            to = p.map.as_ref().and_then(|map| {
                let (row, top) = (map.row_of_line(line), map.top_row(&view.scroll));
                (row < top || row >= top + fit).then(|| middle(map, row))
            });
        } else if let Some(before) = rows_before.filter(|b| *b > fit) {
            // the view got lower (a tile opened under it): a stopped line that it showed stays in it
            to = p
                .map
                .as_ref()
                .zip(debug_marks.as_ref())
                .and_then(|(map, m)| {
                    let top = map.top_row(&view.scroll);
                    let stops = m.stops.iter().filter(|(_, s)| **s != Stop::Frame);
                    stops
                        .filter_map(|(line, _)| line.checked_sub(first_number))
                        .map(|line| map.row_of_line(line))
                        .find(|row| (top + fit..top + before).contains(row))
                        .map(|row| middle(map, row))
                });
        }
        if let Some((to, part)) = to {
            let n = p.n;
            drop(st);
            store.scroll_at(n, to, part);
            let at = Placed { r: whole, clip };
            return self.view_rows(b, (name, gutter_of, card), pane, at, vin, float);
        }
        let (n, reveal, looks) = (p.n, p.reveal.take(), p.looks.clone());
        // a row of words is never wider than its view
        let wraps = p.map.as_ref().is_some_and(DisplayMap::wraps);
        let reveal = reveal.filter(|_| words.is_none() && !wraps);
        let Some(map) = p.map.as_ref() else {
            return Ok(Drawn::default());
        };
        // what the view shows before it is in the text: from here on it is drawn from a copy that has it
        let through = match &mut p.preview {
            Some(preview) => preview.through(buf, (map, view), fit),
            None => None,
        };
        let text = buf;
        let colours = match (&through, &p.preview) {
            (Some(t), Some(preview)) => Some(preview.colours(t, hl)),
            _ => None,
        };
        let hl: &dyn Highlights = match &colours {
            Some(c) => c,
            None => hl,
        };
        let (buf, map, own) = match &through {
            Some(t) => {
                let own = view.cursors.get(me, &t.buf).unwrap_or_default();
                (&t.buf, &t.map, t.cursors(own))
            }
            None => (buf, map, own),
        };
        let caret = own.first().map(|s| s.head);
        let gaps_of = |row: u64| -> Vec<(u32, i32)> {
            let gaps = through.as_ref().map(|t| t.room_in(row));
            let gaps = gaps.unwrap_or_default().into_iter();
            gaps.map(|(col, room)| (col, Lp(room).to_px(s).0)).collect()
        };
        // the layout counts lines of code: the rows of words are asked for by their number
        let by_row = down.map(|down| {
            let (line, part) = map.line_of_row(down);
            // one row more when the first stands partly above the view
            let rows = part as f32 + fit as f32 + if up > 0 { 2.0 } else { 1.0 };
            let scroll = skjal::Scroll {
                top_line: line,
                left_col: 0,
                top_sub: 0,
            };
            (scroll, Lp(rows * code_lh as f32 / eff))
        });
        let win = Window {
            scroll: by_row.as_ref().map_or(&view.scroll, |x| &x.0),
            height: by_row.as_ref().map_or(Lp((r.h + up) as f32 / eff), |x| x.1),
            scale: s,
        };
        let vis = layout_visible(b, map, buf, &win, self.fonts, self.cache, hl)?;
        let top = down.unwrap_or_else(|| map.top_row(&view.scroll));
        // the strip of the scroll bar stays out: its thumb goes the other way
        let area = Rect::new(Px(whole.x), Px(r.y), Px(gutter + r.w), Px(r.h));
        self.stands.push(crate::layers::Stand {
            name,
            pane,
            area: area.intersect(&clip),
            line: lh,
            at: i64::try_from(top)
                .unwrap_or(i64::MAX)
                .saturating_mul(i64::from(lh))
                .saturating_add(i64::from(up)),
        });
        // the rows are cut at the text's own top and bottom; the bars under them are not
        let under_text = clip;
        let clip = clip.intersect(&Rect::new(Px(whole.x), Px(r.y), Px(whole.w), Px(r.h)));
        let y_of = |row: u64| row_y(r.y - up, row, top, lh);
        let shown = |row: u64| {
            let y = y_of(row);
            y + lh > r.y && y < r.y + r.h
        };
        // the rows that show, and the chars in them: a cursor or a selection beyond those is not drawn, however many are
        let last_row = top + u64::try_from((r.h.max(1) - 1 + up) / lh).unwrap_or(0);
        let in_view = {
            let mut lines = vis.lines.iter().map(|l| &l.0).filter(|l| shown(l.row));
            let first = lines.next();
            let last = lines.next_back().or(first);
            let from = first.map_or(0, |l| l.chars.start);
            from..last.map_or(0, |l| l.fold.as_ref().map_or(l.chars.end, |f| f.to))
        };
        let touches = |a: usize, z: usize| a <= in_view.end && z >= in_view.start;
        // the backgrounds: the decorations, then every writer's selections
        let mut backs: Vec<Back> = Vec::new();
        for (deco, ranges) in &vin.decos {
            for x in ranges {
                let (Ok(from), Ok(to)) = (buf.resolve(&x.from), buf.resolve(&x.to)) else {
                    continue;
                };
                backs.push(Back {
                    deco: *deco,
                    from: from.min(to),
                    to: from.max(to),
                    colour: colour_of(*deco),
                    obj: Some(x.obj),
                });
            }
        }
        // the places that the find card looks for, those that show: a long text has no list of them here
        if let Some(found) = &p.found {
            let line = |at: usize| buf.line_of_char(at.min(buf.len_chars()));
            let places = (line(in_view.start)..=line(in_view.end))
                .flat_map(|l| found.matcher.in_line(buf, l).unwrap_or_default());
            let inside = |place: &std::ops::Range<usize>| {
                let part = found.within.as_ref();
                part.is_none_or(|w| w.start <= place.start && place.end <= w.end)
            };
            for place in places.filter(inside).take(MARKS_MOST) {
                let current = found.current == Some(place.start);
                backs.push(Back {
                    deco: Deco::Match,
                    from: place.start,
                    to: place.end,
                    colour: if current {
                        Token::Sel
                    } else {
                        colour_of(Deco::Match)
                    },
                    obj: None,
                });
            }
        }
        for m in &p.problems {
            let (Ok(from), Ok(to)) = (buf.resolve(&m.from), buf.resolve(&m.to)) else {
                continue;
            };
            if touches(from, to.max(from)) {
                backs.push(Back {
                    deco: Deco::Problem,
                    from,
                    to: to.max(from),
                    colour: m.colour,
                    obj: None,
                });
            }
        }
        let writers = view.cursors.writers();
        let mut carets: Vec<(WriterId, usize)> = Vec::new();
        for w in &writers {
            let theirs = if *w == me {
                Vec::new()
            } else {
                view.cursors.get(*w, buf).unwrap_or_default()
            };
            for sel in if *w == me { &own } else { &theirs } {
                let at = sel.range();
                if !touches(at.start, at.end) {
                    continue;
                }
                carets.push((*w, sel.head));
                if !sel.is_empty() {
                    let colour = if *w == me && vin.focused {
                        Token::Sel
                    } else {
                        Token::SelQuiet
                    };
                    backs.push(Back {
                        deco: Deco::Selection,
                        from: at.start,
                        to: at.end,
                        colour,
                        obj: None,
                    });
                }
            }
        }
        // the line of the user's main caret has a surface, across the gutter too; the lines of a picture have their own
        let current = caret
            .filter(|_| match gutter_of {
                Gutter::None | Gutter::Words => false,
                Gutter::File => looks.is_none(),
                Gutter::Part { .. } => vin.focused,
            })
            .map(|head| map.to_display(buf, head).row)
            .filter(|row| shown(*row));
        let at_left = view.scroll.left_col;
        // a very long line's text is a part of it: it starts at that part's column
        let from_of = |line: &skuggsja::DisplayLine| -> u32 {
            if at_left == 0 {
                return 0;
            }
            let start = buf
                .line_chars(line.buffer_line)
                .map_or(line.chars.start, |l| l.start);
            u32::try_from(line.chars.start.saturating_sub(start)).unwrap_or(u32::MAX)
        };
        // how far the view is moved to the side: the text before it is cut off at the left edge. A cursor that is to
        // show is found in its row as that row is shaped, and the edge goes to where it shows
        let mut left = u32::try_from(at_left).unwrap_or(u32::MAX);
        let measure = Rows::new(eff, cell_px, self.rules.cursor_width);
        if let (Some(was), Some(head)) = (reveal, caret) {
            let at = map.to_display(buf, head);
            if let Some((line, _)) = vis.lines.iter().find(|(l, _)| l.row == at.row) {
                let shaped = shape_row(
                    b,
                    (self.fonts, &mut *self.cache, s),
                    (line, from_of(line), cell_px),
                    &gaps_of(line.row),
                    (at.col, r.w),
                    (face, false),
                );
                let was = u32::try_from(was).unwrap_or(u32::MAX);
                left = shaped.columns.side(at.col, was, r.w, measure.caret());
            }
        }
        // the lines that came in from the disk and that the user has not been to: those that show. A preview moves those
        // after it down
        let rows_now = |rows: std::ops::Range<usize>| match &through {
            Some(t) => t.lines_now(text, &rows),
            None => rows,
        };
        let came = {
            let mut lines = vis.lines.iter().map(|l| &l.0).filter(|l| shown(l.row));
            let first = lines.next().map(|l| l.chars.start);
            let last = lines.next_back().map(|l| l.chars.start).or(first);
            let line = |c: usize| {
                let c = through.as_ref().map_or(c, |t| t.base_of(c));
                text.line_of_char(c.min(text.len_chars()))
            };
            let mut came = match (first.filter(|_| file), last) {
                (Some(first), Some(last)) => doc.came_at(line(first)..line(last) + 1),
                _ => Vec::new(),
            };
            for c in &mut came {
                c.rows = rows_now(c.rows.clone());
            }
            came
        };
        let is_from_disk = |line: usize| {
            let next = came.partition_point(|c| c.rows.end <= line);
            came[next..].iter().any(|c| c.rows.contains(&line))
        };
        let mut columns = measure;
        let mut shapes: HashMap<u64, Shaped> = HashMap::new();
        for (line, _) in &vis.lines {
            // the rows that show, and one more on each side: a drag beyond the view goes there next
            let near = [line.row.saturating_sub(1), line.row, line.row + 1];
            if near.into_iter().any(shown) {
                // the first row of a preview ends in dots before the word on it
                let word = through.as_ref().and_then(|t| t.word_in(line.row));
                let end = word.map(|word| {
                    let fonts = (self.fonts, &mut *self.cache, s);
                    let end = preview::first_row_end(b, fonts, whole, &word) - r.x;
                    end.clamp(0, r.w.max(0))
                });
                let mut shaped = shape_row(
                    b,
                    (self.fonts, &mut *self.cache, s),
                    (line, from_of(line), cell_px),
                    &gaps_of(line.row),
                    (left, end.unwrap_or(r.w)),
                    (face, face == Face::List || end.is_some()),
                );
                // a comment is too weak on the ground of these lines
                let tinted = is_from_disk(line.buffer_line)
                    || looks
                        .as_ref()
                        .is_some_and(|l| l.is_tinted(line.buffer_line));
                if !self.theme.current_rings() && tinted {
                    let comments = shaped.pieces.iter_mut();
                    for piece in comments.filter(|p| p.2 == Token::Comment) {
                        piece.2 = Token::Faded;
                    }
                }
                columns.insert(line.row, shaped.columns.clone());
                shapes.insert(line.row, shaped);
            }
        }
        // where a cursor at a column of a row is, from the left edge of the text
        let x_of = |row: u64, col: u32| {
            let edges = columns.row(row);
            edges.x_of(col).saturating_sub(edges.edge_of(left))
        };
        // where the characters between two columns of a row are, from the left edge of the text
        let parts_of = |row: u64, from: u32, to: u32| {
            let edges = columns.row(row);
            let cut = edges.edge_of(left);
            let parts = edges.parts(from, to).into_iter();
            parts
                .map(|(a, z)| ((a - cut).max(0), z - cut))
                .filter(|(a, z)| a < z)
                .collect::<Vec<_>>()
        };
        // the marks of the closed folds: what each hides, and how many of the user's cursors are in it
        let mut heads: Vec<usize> = own.iter().map(|s| s.head).collect();
        heads.sort_unstable();
        let mut folded: HashMap<u64, FoldMark> = HashMap::new();
        for (line, _) in vis.lines.iter().filter(|l| shown(l.0.row)) {
            let (Some(f), Some(shaped)) = (&line.fold, shapes.get(&line.row)) else {
                continue;
            };
            let px = |lp: f32| Lp(lp).to_px(s).0;
            let mut shape =
                |role: Role, text: &str| self.cache.get(b, self.fonts, role, text, None, s);
            let lines = shape(Role::SmallCode, &f.words());
            let inside = heads.partition_point(|c| *c <= f.to)
                - heads.partition_point(|c| *c <= line.chars.end);
            let cursors = (inside > 0).then(|| shape(Role::Small, &cursors_word(inside)));
            let text_end = shaped
                .columns
                .end()
                .1
                .saturating_sub(shaped.columns.edge_of(left));
            let at = text_end.saturating_add(px(FOLD_BEFORE));
            let count = cursors.as_ref().map_or(0, |c| {
                px(FOLD_GAP) + px(FOLD_CURSOR.0).max(1) + px(FOLD_CURSOR_GAP) + c.width()
            });
            let right = at.saturating_add(2 * px(FOLD_PAD) + lines.width() + count);
            let tail_x = right.saturating_add(px(FOLD_AFTER) + columns::cells(1, cell_px));
            let closing = skuggsja::DisplayLine {
                pad: 0,
                row: line.row,
                buffer_line: line.buffer_line,
                chars: f.tail_from..f.tail_from + f.tail.chars().count(),
                text: f.tail.clone(),
                fold: None,
                spans: Vec::new(),
            };
            let closing = skuggsja::coloured(map, buf, closing, hl);
            let fonts = (self.fonts, &mut *self.cache, s);
            let tail = shape_row(
                b,
                fonts,
                (&closing, 0, cell_px),
                &[],
                (0, r.w),
                (face, false),
            );
            let over =
                |k: &Back| k.deco == Deco::Selection && k.from <= line.chars.end && k.to >= f.to;
            let mark = FoldMark {
                left: at,
                right,
                lines,
                cursors,
                end: tail_x.saturating_add(tail.columns.end().1),
                tail,
                tail_x,
                picked: backs.iter().any(over),
            };
            folded.insert(line.row, mark);
        }
        // what is selected in each row: some colours of the code are too weak on it
        let mut picked: HashMap<u64, Vec<(i32, i32)>> = HashMap::new();
        let inset = Lp(1.0).to_px(s).0;
        let radius = self.theme.metric(Token::RChip).to_px_f32(s);
        let mut drawn = Drawn::default();
        let mut quads: Vec<Prim> = Vec::new();
        if let Some(row) = current {
            let band = Rect::new(Px(whole.x), Px(y_of(row)), Px(whole.w), Px(lh)).intersect(&clip);
            quads.push(Prim::Quad {
                id: piece_id(name, row, CURRENT, 0),
                rect: band,
                radius: 0.0,
                fill: self.theme.colour(Token::CurrentLine).to_argb(),
            });
            // high contrast: the surface alone is not seen, so the line has a hairline round it
            if self.theme.current_rings() {
                quads.push(Prim::Ring {
                    id: piece_id(name, row, CURRENT, 1),
                    rect: band,
                    radius: 0.0,
                    width: u32::try_from(HAIRLINE.to_px(s).0.max(1)).unwrap_or(1),
                    argb: self.theme.colour(Token::BorderSubtle).to_argb(),
                });
            }
        }
        // a stopped line has its band over the caret's
        if let Some(marks) = &debug_marks {
            for (line, _) in vis.lines.iter().filter(|l| shown(l.0.row)) {
                let Some(stop) = marks.stops.get(&(line.buffer_line + first_number)) else {
                    continue;
                };
                let band = Rect::new(Px(whole.x), Px(y_of(line.row)), Px(whole.w), Px(lh));
                quads.push(Prim::Quad {
                    id: piece_id(name, line.row, super::marks::BAND, 0),
                    rect: band.intersect(&clip),
                    radius: 0.0,
                    fill: self.theme.colour(stop.band()).to_argb(),
                });
            }
        }
        let line_px = Lp(1.0).to_px(s).0.max(1);
        for c in &came {
            let info = self.theme.colour(Token::Info).to_argb();
            if c.rows.is_empty() {
                // over the border of the row before and the row after
                let y = if c.rows.start < buf.lines() {
                    y_of(map.row_of_line(c.rows.start))
                } else {
                    y_of(map.display_lines())
                };
                let high = Lp(WENT_BAR.1).to_px(s).0.max(1);
                let at = Rect::new(
                    Px(whole.x + column_px),
                    Px((y - high / 2).max(whole.y)),
                    Px(Lp(WENT_BAR.0).to_px(s).0.min(whole.w)),
                    Px(high),
                );
                let row = u64::try_from(c.rows.start).unwrap_or(0);
                let rect = at.intersect(&whole).intersect(&clip);
                if rect.w > 0 && rect.h > 0 {
                    quads.push(Prim::Quad {
                        id: piece_id(name, row, WENT, 0),
                        rect,
                        radius: 0.0,
                        fill: info,
                    });
                    drawn.came.push(self_lp(rect, eff));
                }
                continue;
            }
            let mine = vis.lines.iter().map(|l| &l.0);
            let mut mine = mine.filter(|l| shown(l.row) && c.rows.contains(&l.buffer_line));
            let Some(first) = mine.next() else {
                continue;
            };
            let last = mine.next_back().unwrap_or(first);
            // a block that goes on over the edge of the view has no side there
            let starts = map.row_of_line(c.rows.start) == first.row;
            let mut after = vis.lines.iter().map(|l| &l.0);
            let goes_on = after
                .find(|l| l.row == last.row + 1)
                .is_some_and(|l| c.rows.contains(&l.buffer_line));
            let top = y_of(first.row) - if starts { 0 } else { lh };
            let end = y_of(last.row) + if goes_on { 2 * lh } else { lh };
            let block = Rect::new(Px(whole.x), Px(top), Px(whole.w), Px(end - top));
            let area = whole.intersect(&clip);
            drawn.came.push(self_lp(block.intersect(&area), eff));
            if self.theme.current_rings() {
                let (x, y, w, h) = (block.x, block.y, block.w, block.h);
                let sides = [
                    (x, y, w, line_px),
                    (x, y + h - line_px, w, line_px),
                    (x, y, line_px, h),
                    (x + w - line_px, y, line_px, h),
                ];
                for (i, (x, y, w, h)) in (0..).zip(sides) {
                    quads.push(Prim::Quad {
                        id: piece_id(name, first.row, CAME, i),
                        rect: Rect::new(Px(x), Px(y), Px(w), Px(h)).intersect(&area),
                        radius: 0.0,
                        fill: info,
                    });
                }
            } else {
                quads.push(Prim::Quad {
                    id: piece_id(name, first.row, CAME, 0),
                    rect: block.intersect(&area),
                    radius: 0.0,
                    fill: self.theme.colour(Token::InfoTint).to_argb(),
                });
            }
        }
        for bk in &backs {
            let (a, z) = (map.to_display(buf, bk.from), map.to_display(buf, bk.to));
            // a selection up to the end of a closed fold goes to the end of the text that closes it
            let closed = folded
                .get(&z.row)
                .filter(|f| f.picked && bk.deco == Deco::Selection)
                .filter(|_| map.row_of_char(buf, bk.to).is_none());
            for row in a.row.max(top)..=z.row.min(last_row) {
                if !shown(row) {
                    continue;
                }
                // a surface of a whole line goes on under the strip of the bar, the text's ranges do not
                let whole_line = matches!(
                    bk.deco,
                    Deco::CurrentLine | Deco::Link | Deco::Added | Deco::Removed | Deco::Problem
                );
                let parts = if whole_line {
                    vec![(0, r.w + bar)]
                } else {
                    let from = if row == a.row { a.col } else { 0 };
                    // past the end of the text: to the end of what closes a fold, or to the edge when it goes on
                    let beyond = if row < z.row {
                        Some(r.w)
                    } else {
                        closed.map(|f| f.end)
                    };
                    let to = if beyond.is_some() {
                        columns.row(row).end().0.max(from)
                    } else {
                        z.col
                    };
                    let mut parts = parts_of(row, from, to);
                    if let Some(end) = beyond {
                        let text_end = x_of(row, to).max(0);
                        match parts.last_mut() {
                            Some(last) if last.1 >= text_end => last.1 = last.1.max(end),
                            _ => parts.push((text_end, end)),
                        }
                    }
                    parts
                        .into_iter()
                        .map(|(x0, x1)| (x0.min(r.w), x1.min(r.w)))
                        .filter(|(x0, x1)| x0 < x1)
                        .collect()
                };
                let last = parts.last().copied();
                for (x0, x1) in parts {
                    if bk.deco == Deco::Selection {
                        picked.entry(row).or_default().push((r.x + x0, r.x + x1));
                    }
                    let row_r = Rect::new(Px(r.x + x0), Px(y_of(row)), Px(x1 - x0), Px(lh));
                    drawn.decos.push((bk.deco, self_lp(row_r, eff), bk.obj));
                    let fill = self.theme.colour(bk.colour).to_argb();
                    // the corners of a match are those of a match in a text of the kit
                    let radius = if bk.deco == Deco::Match {
                        Lp(MATCH_RADIUS).to_px_f32(s)
                    } else {
                        radius
                    };
                    let q = if matches!(bk.deco, Deco::Presented | Deco::Problem) {
                        let line = Lp(1.0).to_px(s).0.max(1);
                        Prim::Quad {
                            id: row_id(name, row, 0),
                            rect: Rect::new(
                                Px(row_r.x),
                                Px(row_r.y + row_r.h - line),
                                Px(row_r.w),
                                Px(line),
                            )
                            .intersect(&clip),
                            radius: 0.0,
                            fill,
                        }
                    } else {
                        Prim::Quad {
                            id: row_id(name, row, 0),
                            rect: Rect::new(
                                Px(row_r.x),
                                Px(row_r.y + inset),
                                Px(row_r.w),
                                Px(row_r.h - 2 * inset),
                            )
                            .intersect(&clip),
                            radius,
                            fill,
                        }
                    };
                    // a selection that goes on in the next row has square corners at the right
                    let goes_on =
                        bk.deco == Deco::Selection && row < z.row && last == Some((x0, x1));
                    let on = goes_on.then(|| match &q {
                        Prim::Quad { rect, .. } => {
                            let w = (radius.ceil() as i32).min(rect.w);
                            Rect::new(Px(rect.x + rect.w - w), Px(rect.y), Px(w), Px(rect.h))
                        }
                        _ => row_r,
                    });
                    quads.push(q);
                    // what a search found has a hairline round its tint; high contrast has a line under the letters, as
                    // in a text of the kit
                    if bk.deco == Deco::Match {
                        let line = HAIRLINE.to_px(s).0.max(1);
                        let id = piece_id(name, row, MATCH, 0);
                        quads.push(if self.theme.current_rings() {
                            Prim::Quad {
                                id,
                                rect: Rect::new(
                                    Px(row_r.x),
                                    Px(row_r.y + row_r.h - inset - 2 * line),
                                    Px(row_r.w),
                                    Px(2 * line),
                                )
                                .intersect(&clip),
                                radius: 0.0,
                                fill: self.theme.colour(Token::Fg).to_argb(),
                            }
                        } else {
                            Prim::Ring {
                                id,
                                rect: Rect::new(
                                    Px(row_r.x - line),
                                    Px(row_r.y + inset - line),
                                    Px(row_r.w + 2 * line),
                                    Px(row_r.h - 2 * inset + 2 * line),
                                )
                                .intersect(&clip),
                                radius: radius + line as f32,
                                width: u32::try_from(line).unwrap_or(1),
                                argb: self.theme.colour(Token::Accent).to_argb(),
                            }
                        });
                    }
                    if let Some(rect) = on {
                        quads.push(Prim::Quad {
                            id: piece_id(name, row, GOES_ON, 0),
                            rect,
                            radius: 0.0,
                            fill,
                        });
                    }
                }
            }
        }
        for spans in picked.values_mut() {
            apart(spans);
        }
        // the caret and the others' bars, with their tags (layer-local anchors over the view's rectangle)
        let mut overlay: Vec<Prim> = Vec::new();
        let mut anchors: Vec<decor::Anchor> = Vec::new();
        let mut tag_of: HashMap<u64, (String, Token)> = HashMap::new();
        let others: Vec<WriterId> = writers.iter().copied().filter(|w| *w != me).collect();
        let bar_w = Lp(self.rules.cursor_width).to_px(s).0.max(1);
        // they blink together; in a file without the focus they stay, so that its place is seen
        let lit = if vin.focused {
            vin.blink
        } else {
            gutter_of == Gutter::File && looks.is_none()
        };
        for (w, head) in &carets {
            if *w == me && map.row_of_char(buf, *head).is_none() {
                // the mark of the fold says that it is there
                continue;
            }
            let at = map.to_display(buf, *head);
            let edges = columns.row(at.row);
            let across = edges
                .caret_x(at.col, bar_w)
                .saturating_sub(edges.edge_of(left));
            if !shown(at.row) || across < 0 || across > r.w {
                continue;
            }
            let bar = Rect::new(Px(r.x + across), Px(y_of(at.row)), Px(bar_w), Px(lh));
            if *w == me {
                if lit {
                    // the look's `.caret`: 17 px, a px under the top of its line, in the text's colour; a quiet one while
                    // the keys are not here
                    let ink = if vin.focused {
                        Token::Fg
                    } else {
                        Token::Subtle
                    };
                    let one = Rect::new(
                        Px(bar.x),
                        Px(bar.y + Lp(CARET_TOP).to_px(s).0),
                        Px(bar.w),
                        Px(Lp(CARET_HIGH).to_px(s).0.min(lh)),
                    );
                    overlay.push(Prim::Quad {
                        id: row_id(name, at.row, 2),
                        rect: one.intersect(&clip),
                        radius: 0.0,
                        fill: self.theme.colour(ink).to_argb(),
                    });
                    drawn.carets.push(self_lp(one, eff));
                    if vin.focused && caret == Some(*head) {
                        drawn.caret = Some(self_lp(one, eff));
                    }
                }
                continue;
            }
            let k = others.iter().position(|o| o == w).unwrap_or(0);
            let colour = WRITERS[k % WRITERS.len()];
            overlay.push(Prim::Quad {
                id: row_id(name, at.row, 3),
                rect: bar.intersect(&clip),
                radius: 0.0,
                fill: self.theme.colour(colour).to_argb(),
            });
            if let Some(n) = names.get(w).cloned() {
                let key = k as u64;
                if tag_of.insert(key, (n, colour)).is_none() {
                    let one = columns::cells(1, cell_px);
                    anchors.push(decor::Anchor {
                        glyph: Rect::new(Px(bar.x - r.x), Px(bar.y - r.y), Px(one), Px(lh)),
                        clip: Rect::new(Px(0), Px(0), Px(r.w), Px(r.h)),
                        sprite: key,
                        row_top: 0,
                    });
                }
            }
        }
        // the text of an input method, at the caret: a thin underline, 3 px under the base line (the look's `.pre`)
        if let (Some(text), Some(head)) = (&p.preedit, caret) {
            let end = map.to_display(buf, head);
            let from = end.col.saturating_sub(skuggsja::tabs::cols(text, TAB));
            if shown(end.row) {
                let m = self.fonts.metrics(b, letters, s);
                let base = y_of(end.row) + (lh + m.ascent.0 - m.descent.0) / 2;
                for (i, (x0, x1)) in (0..).zip(parts_of(end.row, from, end.col)) {
                    overlay.push(Prim::Quad {
                        id: piece_id(name, end.row, COMPOSED, i),
                        rect: Rect::new(
                            Px(r.x + x0),
                            Px(base + Lp(3.0).to_px(s).0),
                            Px((x1.min(r.w) - x0).max(0)),
                            Px(Lp(1.0).to_px(s).0.max(1)),
                        )
                        .intersect(&clip),
                        radius: 0.0,
                        fill: self.theme.colour(Token::Fg).to_argb(),
                    });
                }
            }
        }
        let ghosts = p.ghosts.by_line();
        let line_dots = p.line_dots.clone();
        // the rows' text (only the rows in the view are kept as drawn), each line's number on its first row
        let mut texts: Vec<(&skuggsja::DisplayLine, Rect, Option<String>, bool)> = Vec::new();
        for (line, _) in &vis.lines {
            if !shown(line.row) {
                continue;
            }
            let row_r = Rect::new(Px(r.x), Px(y_of(line.row)), Px(r.w), Px(lh));
            let first = map.row_of_line(line.buffer_line) == line.row;
            let number = match (&through, &looks) {
                _ if !numbers || !first => None,
                (_, Some(looks)) => looks.number(line.buffer_line),
                (Some(t), None) => t.number(text, line.buffer_line),
                (None, None) => Some(line.buffer_line + first_number),
            };
            let number = number.map(|n| n.to_string());
            texts.push((line, row_r, number, first));
        }
        // where the display row ROW is on the bar, for a mark HIGH px high
        let in_all = map.display_lines().max(1) as f64;
        let on_bar = |row: u64, high: i32| {
            let middle = ((row as f64 + 0.5) / in_all * f64::from(r.h)) as i32;
            (middle - high / 2).clamp(0, (r.h - high).max(0))
        };
        // where the cursors are in the whole text, on the scroll bar: one line for those that would be on one another
        let mut marks: Vec<i32> = Vec::new();
        if bars && own.len() > 1 {
            let high = Lp(MARK_HIGH).to_px(s).0.max(1);
            for head in &heads {
                let row = map
                    .row_of_char(buf, *head)
                    .unwrap_or_else(|| map.row_of_line(buf.line_of_char(*head)));
                marks.push(on_bar(row, high));
            }
            marks.sort_unstable();
            marks.dedup();
        }
        let end_of = |row: u64| x_of(row, columns.row(row).end().0);
        let bands = through
            .as_ref()
            .map(|t| t.bands(&shown, &x_of, &end_of))
            .unwrap_or_default();
        let at_rows = preview::Rows {
            x: r.x,
            whole,
            clip: whole.intersect(&clip),
            high: lh,
            y_of: &y_of,
            card,
        };
        // one mark for each block of lines from the disk
        let mut came_marks: Vec<i32> = Vec::new();
        if bars {
            let high = Lp(CAME_MARK.1).to_px(s).0.max(1);
            for c in doc.came_some(usize::try_from(r.h / high).unwrap_or(0)) {
                let rows = rows_now(c.rows);
                let line = rows.start + rows.len() / 2;
                let row = map.row_of_line(line.min(buf.lines().saturating_sub(1)));
                came_marks.push(on_bar(row, high));
            }
            came_marks.dedup();
        }
        // one mark for each place of a picture
        let mut look_marks: Vec<(i32, Token)> = Vec::new();
        if let Some(looks) = looks.as_ref().filter(|_| bars) {
            let high = Lp(picture::MARK_HIGH).to_px(s).0.max(1);
            for (lines, colour) in &looks.marks {
                let middle = lines.start + lines.len() / 2;
                look_marks.push((on_bar(map.row_of_line(middle), high), *colour));
            }
            look_marks.dedup();
        }
        // where the texts after the end of a line start: on the row that has that end
        let ghost_rows: HashMap<u64, i32> = texts
            .iter()
            .filter(|_| !ghosts.is_empty())
            .filter_map(|(line, ..)| {
                let end = ghosts
                    .get(&line.buffer_line)
                    .and_then(|_| buf.line_chars(line.buffer_line))?;
                let end = map.to_display(buf, end.end);
                (end.row == line.row).then(|| (line.row, x_of(end.row, end.col)))
            })
            .collect();
        // each dot of a part of a line, in the blank cells before its char: its row, from where to where, and the char
        let cells = u32::try_from(skuggsja::DOT_CELLS).unwrap_or(0);
        let mut dots = Vec::new();
        for (line, _) in vis.lines.iter().filter(|l| shown(l.0.row)) {
            if folded.contains_key(&line.row) {
                continue;
            }
            for (i, &(char, dot)) in (0u64..).zip(&line_dots) {
                if char >= line.chars.start && char < line.chars.end {
                    let col = map.to_display(buf, char).col;
                    let from = x_of(line.row, col.saturating_sub(cells));
                    dots.push((line.row, i, (from, x_of(line.row, col)), char, dot));
                }
            }
        }
        p.rows = columns;
        if let Some(looks) = &looks {
            let area = whole.intersect(&clip);
            for (line, _) in vis.lines.iter().filter(|l| shown(l.0.row)) {
                let band = Rect::new(Px(whole.x), Px(y_of(line.row)), Px(whole.w), Px(lh));
                let band = band.intersect(&area);
                if band.w > 0 && band.h > 0 {
                    let at = (line.row, line.buffer_line);
                    self.picture_ground(name, looks, at, band, &mut drawn);
                }
            }
        }
        for q in quads {
            self.push_content(q);
        }
        self.preview_tint(name, &bands, &at_rows, &mut drawn);
        for (line, row_r, number, first) in &texts {
            if let Some(number) = number {
                let w = self
                    .cache
                    .get(b, self.fonts, letters, number, None, s)
                    .width();
                let right = whole.x + gutter - Lp(number_gap).to_px(s).0;
                let at = Rect::new(Px(right - w), Px(row_r.y), Px(w), Px(lh));
                let id = piece_id(name, line.row, NUMBER, 1);
                // the number of the caret's line is the strong one
                let stopped = debug_marks
                    .as_ref()
                    .is_some_and(|m| m.stops.contains_key(&(line.buffer_line + first_number)));
                let ink = if current == Some(line.row) || stopped {
                    Token::Fg
                } else if is_from_disk(line.buffer_line)
                    || looks
                        .as_ref()
                        .is_some_and(|l| l.is_tinted(line.buffer_line))
                {
                    Token::Muted
                } else {
                    Token::Subtle
                };
                let words = (number.as_str(), face);
                self.row_text(b, id, words, at, whole.intersect(&clip), ink)?;
                // the marks are at the first row of their line, which has the number
                if let Some(marks) = &debug_marks {
                    let line_no = line.buffer_line + first_number;
                    let mut of = (
                        marks.dots.get(&line_no).copied(),
                        marks.stops.get(&line_no).copied(),
                    );
                    if of == (None, None) && pointed.contains(&line_no) {
                        of.0 = Some(super::marks::Dot::Pale);
                    }
                    let cell = Rect::new(Px(whole.x), Px(row_r.y), Px(column_px), Px(lh));
                    if of != (None, None) && cell.intersect(&whole.intersect(&clip)) == cell {
                        self.draw_marks(name, line.row, cell, of);
                    }
                }
            }
            let selected = picked.get(&line.row).map_or(&[][..], Vec::as_slice);
            let inside = r.intersect(&clip);
            if let Some(shaped) = shapes.get(&line.row) {
                let origin = r.x.saturating_sub(shaped.columns.edge_of(left));
                let at = (origin, *row_r, inside);
                self.draw_row(b, name, (line.row, shaped), at, selected)?;
            }
            for &(_, i, (from, to), char, dot) in dots.iter().filter(|d| d.0 == line.row) {
                let x = r.x.saturating_add(from);
                let end = r.x.saturating_add(to);
                let cell = Rect::new(Px(x), Px(row_r.y), Px((end - x).max(0)), Px(lh));
                if cell.intersect(&inside) == cell {
                    self.draw_line_dot(name, line.row, i, cell, dot);
                    drawn.line_dots.push((self_lp(cell, eff), char));
                }
            }
            if let Some(looks) = &looks {
                let of = picture::Row {
                    row: line.row,
                    line: line.buffer_line,
                    first: *first,
                    rect: *row_r,
                    columns: shapes.get(&line.row).map(|x| &x.columns),
                    left,
                };
                self.picture_words(b, name, looks, &of, (whole, clip))?;
            }
            if let Some(mark) = folded.get(&line.row) {
                self.draw_fold(b, name, (line.row, mark), (*row_r, inside), selected)?;
                let at = Rect::new(
                    Px(whole.x + column_px + Lp(GUTTER_BAR).to_px(s).0),
                    Px(row_r.y),
                    Px(Lp(CHEVRON_WIDTH).to_px(s).0),
                    Px(lh),
                );
                // a picture has no clip of its own: it shows with its whole row
                if folds && at.intersect(&whole.intersect(&clip)) == at {
                    let id = piece_id(name, line.row, FOLD_CHEVRON, 0);
                    self.icon(id, "chevron-right", CHEVRON, at, Token::Muted);
                }
            }
            if let (Some(of), Some(end)) =
                (ghosts.get(&line.buffer_line), ghost_rows.get(&line.row))
            {
                let mut x = r.x.saturating_add(*end);
                for (i, (words, token)) in (0..).zip(of) {
                    x = x.saturating_add(Lp(GHOST_GAP).to_px(s).0);
                    let w = self
                        .cache
                        .get(b, self.fonts, letters, words, None, s)
                        .width();
                    let at = Rect::new(Px(x), Px(row_r.y), Px(w), Px(lh));
                    let id = piece_id(name, line.row, GHOST, i);
                    let inside = r.intersect(&clip);
                    self.row_text(b, id, (words.as_str(), face), at, inside, *token)?;
                    drawn.ghosts.push((words.clone(), self_lp(at, eff)));
                    x = x.saturating_add(w);
                }
            }
            drawn
                .rows
                .push((line.row, line.words(), self_lp(*row_r, eff)));
            drawn.tail = line.buffer_line > 0
                && line.chars.is_empty()
                && line.chars.start == buf.len_chars();
        }
        self.preview_word(b, name, &bands, &at_rows)?;
        if let Some(a) = across {
            let long = thumb_high(
                r.w,
                Lp(THUMB_LEAST).to_px(s).0,
                u64::from(a.fit),
                u64::from(a.cols),
            );
            let last = u64::from(a.cols.saturating_sub(a.fit));
            let x = r.x + thumb_offset(r.w - long, left as u64, last);
            let inset = Lp(BAR_INSET).to_px(s).0;
            self.push_content(Prim::Quad {
                id: piece_id(name, BAR_ROW, 4, 0),
                rect: Rect::new(Px(x), Px(r.y + r.h + inset), Px(long), Px(high - 2 * inset))
                    .intersect(&under_text),
                radius: Lp(THUMB_RADIUS).to_px_f32(s),
                fill: self.thumb_ink(),
            });
        }
        if bars {
            let track = Rect::new(Px(r.x + r.w), Px(r.y), Px(bar), Px(r.h));
            let high = thumb_high(track.h, Lp(THUMB_LEAST).to_px(s).0, fit, total);
            let room = track.h - high;
            let last = total - fit;
            let top = top.min(last);
            let y = track.y + thumb_offset(room, top, last);
            let inset = Lp(BAR_INSET).to_px(s).0;
            self.push_content(Prim::Quad {
                id: piece_id(name, BAR_ROW, 0, 0),
                rect: Rect::new(Px(track.x + inset), Px(y), Px(bar - 2 * inset), Px(high))
                    .intersect(&clip),
                radius: Lp(THUMB_RADIUS).to_px_f32(s),
                fill: self.thumb_ink(),
            });
            let (wide, high) = (
                Lp(CAME_MARK.0).to_px(s).0.max(1),
                Lp(CAME_MARK.1).to_px(s).0,
            );
            let x = track.x + track.w - Lp(CAME_MARK.2).to_px(s).0 - wide;
            for y in came_marks {
                let rect = Rect::new(Px(x), Px(track.y + y), Px(wide), Px(high.max(1)));
                self.push_content(Prim::Quad {
                    id: piece_id(name, BAR_ROW, 2, 0),
                    rect: rect.intersect(&clip),
                    radius: Lp(MARK_RADIUS).to_px_f32(s),
                    fill: self.theme.colour(Token::Info).to_argb(),
                });
                drawn.came_marks.push(self_lp(rect, eff));
            }
            let side = Lp(picture::MARK_SIDE).to_px(s).0;
            let high = Lp(picture::MARK_HIGH).to_px(s).0.max(1);
            for (y, colour) in look_marks {
                let wide = Px((track.w - 2 * side).max(1));
                let rect = Rect::new(Px(track.x + side), Px(track.y + y), wide, Px(high));
                self.push_content(Prim::Quad {
                    id: piece_id(name, BAR_ROW, 3, 0),
                    rect: rect.intersect(&clip),
                    radius: Lp(MARK_RADIUS).to_px_f32(s),
                    fill: self.theme.colour(colour).to_argb(),
                });
                drawn.look_marks.push(self_lp(rect, eff));
            }
            let mut ink = self.theme.colour(Token::Fg);
            if !self.theme.current_rings() {
                ink.a = MARK_ALPHA;
            }
            let high = Lp(MARK_HIGH).to_px(s).0.max(1);
            for y in marks {
                let rect = Rect::new(Px(track.x), Px(track.y + y), Px(track.w), Px(high));
                self.push_content(Prim::Quad {
                    id: piece_id(name, BAR_ROW, 1, 0),
                    rect: rect.intersect(&clip),
                    radius: Lp(MARK_RADIUS).to_px_f32(s),
                    fill: ink.to_argb(),
                });
                drawn.marks.push(self_lp(rect, eff));
            }
        }
        for p in overlay {
            self.push_float(float, p);
        }
        let tags = TagSet {
            anchors: &anchors,
            tag_of: &tag_of,
        };
        self.tags(b, name, r, tags, float, &mut drawn)?;
        if let Some(p) = self.text.panes.get_mut(&pane) {
            p.through = through;
        }
        // the move to the side that shows the cursor: written when nothing reads the store any more
        if usize::try_from(left).unwrap_or(usize::MAX) != at_left {
            drop(st);
            store.scroll_left(n, usize::try_from(left).unwrap_or(usize::MAX));
        }
        Ok(drawn)
    }

    /// The other writers' name tags: a chip with the name, placed by `glitnir::decor` (below a cursor on the view's
    /// first row, above it on the others, past a neighbour's tag).
    fn tags(
        &mut self,
        b: &saman::Blocking,
        name: BlockName,
        r: Rect,
        TagSet { anchors, tag_of }: TagSet<'_>,
        float: usize,
        drawn: &mut Drawn,
    ) -> villa::Result<()> {
        let s = self.scale;
        let pad = Lp(4.0).to_px(s).0;
        let m = self.fonts.metrics(b, Role::Caption, s);
        let h = m.line_height.0 + pad;
        let mut sizes: HashMap<u64, (i32, i32, u64)> = HashMap::new();
        for (k, (n, _)) in tag_of {
            let w = self
                .cache
                .get(b, self.fonts, Role::Caption, n, None, s)
                .width()
                + 2 * pad;
            sizes.insert(*k, (w, h, 0));
        }
        let mut labels: Vec<Label> = Vec::new();
        decor::place_by(0, r, anchors, &|k| sizes.get(&k).copied(), &mut labels);
        let eff = s.effective();
        let radius = self.theme.metric(Token::RChip).to_px_f32(s);
        for (i, l) in labels.iter().enumerate() {
            let Some((n, colour)) = tag_of.get(&l.sprite) else {
                continue;
            };
            let sub = 1000 + i as u64;
            self.push_float(
                float,
                Prim::Quad {
                    id: row_id(name, sub, 0),
                    rect: l.visible(),
                    radius,
                    fill: self.theme.colour(*colour).to_argb(),
                },
            );
            let run = self.cache.get(b, self.fonts, Role::Caption, n, None, s);
            let mut run = (*run).clone();
            stafr::place_masks(self.fonts, &mut run, self.atlases)?;
            run.x = l.rect.x + pad;
            run.baseline = l.rect.y + (l.rect.h + m.ascent.0 - m.descent.0) / 2;
            run.color = self.theme.colour(Token::OnAccent).to_argb();
            run.clip = l.visible();
            self.push_float(
                float,
                Prim::Text {
                    id: row_id(name, sub, 1),
                    run,
                },
            );
            drawn.tags.push((n.clone(), self_lp(l.rect, eff)));
        }
        Ok(())
    }

    /// Minimap B of view V at R (device px): a strip at R's right edge with a bar per line (its indent and its length,
    /// a row of `MINIMAP_ROW` px a line, as many as R holds) and the band of the rows the view shows, on a floating
    /// layer of its own.
    pub(crate) fn minimap(
        &mut self,
        b2: &saman::Blocking,
        b: BlockId,
        v: tafl::Obj<super::ViewModel>,
        r: Rect,
        clip: Rect,
    ) -> villa::Result<()> {
        let tree = self.tree;
        let Some(n) = tree.get(b) else {
            return Ok(());
        };
        let name = n.key;
        let s = self.scale;
        let strip = Lp(crate::spatial::MINIMAP_W).to_px(s).0.min(r.w);
        let row = Lp(crate::spatial::MINIMAP_ROW).to_px(s).0.max(1);
        let lh = self.code_lh(b2);
        let x0 = r.x + r.w - strip;
        let mut bars: Vec<Prim> = Vec::new();
        {
            let Some(n) = self.text.panes.get(&v.key()).map(|p| p.n) else {
                return Ok(());
            };
            let st = self.text.store.state();
            let view = st.view(n)?;
            let buf = st.docs.get(view.doc)?.buffer();
            let rows = usize::try_from(r.h / row).unwrap_or(0);
            let per_col = (strip as f32 / 100.0).max(0.5);
            let fill = self.theme.colour(Token::Muted).to_argb();
            for line in 0..buf.lines().min(rows) {
                let Some(chars) = buf.line_chars(line) else {
                    break;
                };
                // the map's bar ends at its own width: the start of a long line is enough
                let text = buf.slice(chars.start..chars.start + chars.len().min(LONG_LINE));
                let body = text.trim_start();
                if body.is_empty() {
                    continue;
                }
                let indent = (text.chars().count() - body.chars().count()) as f32;
                let len = body.chars().count() as f32;
                let x = x0 + (indent * per_col) as i32;
                let w = ((len * per_col) as i32).clamp(1, (x0 + strip - x).max(1));
                bars.push(Prim::Quad {
                    id: row_id(name, line as u64, 0),
                    rect: Rect::new(Px(x), Px(r.y + line as i32 * row), Px(w), Px(row))
                        .intersect(&clip),
                    radius: 0.0,
                    fill,
                });
            }
            let shown = (r.h + lh - 1) / lh;
            let top = view.scroll.top_line as i32;
            bars.push(Prim::Quad {
                id: row_id(name, 0, 1),
                rect: Rect::new(Px(x0), Px(r.y + top * row), Px(strip), Px(shown * row)),
                radius: 0.0,
                fill: self.theme.colour(Token::Control).to_argb(),
            });
        }
        let float = match self.into {
            Some(i) => i,
            None => {
                self.floats.push((b, Vec::new(), (0, 0)));
                self.floats.len() - 1
            }
        };
        for q in bars {
            self.push_float(float, q);
        }
        Ok(())
    }

    /// An excerpt set's rows: each excerpt's lines in order, each from its own document.
    fn excerpt_rows(
        &mut self,
        b: &saman::Blocking,
        name: BlockName,
        set: tafl::Key,
        r: Rect,
        clip: Rect,
    ) -> villa::Result<Drawn> {
        let lh = self.code_lh(b);
        let eff = self.scale.effective();
        let lines = {
            let Some(n) = self.text.sets.get(&set).map(|s| s.n) else {
                return Ok(Drawn::default());
            };
            let st = self.text.store.state();
            excerpt_lines(st.set(n)?, &st.docs)
        };
        let mut drawn = Drawn::default();
        for (row, text) in lines.into_iter().enumerate() {
            let y = r.y + row as i32 * lh;
            if y >= r.y + r.h {
                break;
            }
            let row_r = Rect::new(Px(r.x), Px(y), Px(r.w), Px(lh));
            self.row_text(
                b,
                row_id(name, row as u64, 1),
                (&text, Face::Code),
                row_r,
                r.intersect(&clip),
                Token::Fg,
            )?;
            drawn.rows.push((row as u64, text, self_lp(row_r, eff)));
        }
        Ok(drawn)
    }
}

/// The lines of every excerpt of X, in order.
pub(crate) fn excerpt_lines(x: &skjal::Excerpts, docs: &Docs) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0..x.len() {
        let Ok(t) = x.text_of(i, docs) else {
            continue;
        };
        let t = t.strip_suffix('\n').unwrap_or(&t);
        out.extend(t.split('\n').map(str::to_string));
    }
    out
}

/// Pane P's display map of VIEW for CFG, caught up with BUF: made again when the width or the cell changed, synced
/// when it is older than its buffer; the preedit is its inlay at the user's caret. The view may go as far as the rows of
/// the map go, also before a frame draws them.
pub(super) fn sync_map(
    p: &mut Pane,
    buf: &Buffer,
    view: &View,
    cfg: DisplayCfg,
    caret: Option<usize>,
) -> villa::Result<()> {
    if p.cfg != Some(cfg) || p.map.is_none() {
        p.map = Some(DisplayMap::new(buf, view, cfg)?);
        p.cfg = Some(cfg);
    }
    let Some(map) = p.map.as_mut() else {
        return Ok(());
    };
    if map.version() != buf.local_version() || map.wraps() != (view.wrap == skjal::Wrap::Soft) {
        map.sync(buf, view)?;
    }
    // the lines that are looked at: round the top of the view and round the cursor
    let around = 2 * p.seen.as_ref().map_or(100, |s| s.rows);
    map.ensure(buf, view.scroll.top_line, around);
    if let Some(at) = caret {
        map.ensure(buf, buf.line_of_char(at), around);
    }
    match (&p.preedit, caret) {
        (Some(t), Some(at)) => map.set_inlay(at, t),
        _ => map.clear_inlay(),
    }
    map.set_dots(p.line_dots.iter().map(|d| d.0).collect());
    if let Some(seen) = &mut p.seen {
        seen.total = map.display_lines().max(1);
    }
    Ok(())
}

/// R (device px) in logical px at EFF.
pub(super) fn self_lp(r: Rect, eff: f32) -> LpRect {
    LpRect::new(
        Lp(r.x as f32 / eff),
        Lp(r.y as f32 / eff),
        Lp(r.w as f32 / eff),
        Lp(r.h as f32 / eff),
    )
}

/// The colour a background decoration of kind D is drawn in.
fn colour_of(d: Deco) -> Token {
    match d {
        Deco::Selection => Token::SelQuiet,
        Deco::Match | Deco::Link => Token::AccentTint,
        Deco::CurrentLine => Token::CurrentLine,
        Deco::Added => Token::AddBg,
        Deco::Removed => Token::DelBg,
        Deco::Cursor | Deco::Presented => Token::Accent,
        Deco::Problem => Token::Error,
    }
}

/// SPANS in their order, those that lie over one another as one: two that only touch stay two.
fn apart(spans: &mut Vec<(i32, i32)>) {
    spans.sort_unstable();
    spans.dedup_by(|next, last| {
        let over = next.0 < last.1;
        if over {
            last.1 = last.1.max(next.1);
        }
        over
    });
}

/// How far under the track's top the thumb is, in px, with ROOM px to move in and the view's first row TOP of LAST. The
/// draw and the pointer use this one rule.
pub(super) fn thumb_offset(room: i32, top: u64, last: u64) -> i32 {
    (room as u64 * top.min(last) / last.max(1)) as i32
}

/// How high the scroll bar's thumb is on a TRACK of px, for a view of ROWS of TOTAL rows: not under LEAST. The draw and
/// the pointer use this one rule.
fn thumb_high(track: i32, least: i32, rows: u64, total: u64) -> i32 {
    let part = (track as u64 * rows / total.max(1)) as i32;
    part.clamp(least.min(track), track)
}

/// Where the row ROW is, when the row TOP is at Y and a row is LH high. A row very far from the top is far out of the
/// view: its place is clamped, not wrapped round.
fn row_y(y: i32, row: u64, top: u64, lh: i32) -> i32 {
    let down = (row as i64 - top as i64).saturating_mul(i64::from(lh));
    let far = i64::from(i32::MAX / 2);
    y + down.clamp(-far, far) as i32
}

#[cfg(test)]
mod tests {
    use super::{apart, row_y};

    #[test]
    fn selections_over_one_another_are_one_and_those_that_touch_are_two() {
        let mut spans = vec![(40, 50), (0, 10), (10, 20), (15, 30)];
        apart(&mut spans);
        assert_eq!(spans, [(0, 10), (10, 30), (40, 50)]);
    }

    #[test]
    fn a_row_very_far_from_the_top_stays_far_on_its_side() {
        assert_eq!(row_y(10, 3, 1, 21), 52);
        assert!(row_y(0, 200_000_000, 0, 21) > 1_000_000);
        assert!(row_y(0, 0, 200_000_000, 21) < -1_000_000);
    }
}
