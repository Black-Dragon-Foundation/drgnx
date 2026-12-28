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
use vefr::Buffer;

use super::columns::{self, CARET_WIDE, Rows};
use super::deco::Range;
use super::nav;
use super::{Deco, Drawn, Pane, Seen, Source, Texts};
use crate::block::{BlockId, BlockName, Kind};
use crate::items::{Emit, Placed};
use crate::layout::LpRect;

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
const TAB: u32 = 4;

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
fn piece_id(name: BlockName, row: u64, piece: u64, sub: u64) -> u64 {
    (1 << 63)
        | ((u64::from(name.instance.0) & 0xffff) << 47)
        | ((u64::from(name.part) & 0xffff) << 31)
        | ((row & 0x1f_ffff) << 10)
        | ((piece & 0xff) << 2)
        | (sub & 3)
}

/// The piece of a row that is its line number, and the pieces that are the surface of the caret's line, the underline of a
/// composed text, and the right end of a selection that goes on in the next row (each with SUB 0: a row's text has none).
const NUMBER: u64 = 0xff;
const CURRENT: u64 = 0xfe;
const COMPOSED: u64 = 0xfd;
const GOES_ON: u64 = 0xfc;

/// The row that the scroll bar's thumb is filed under: no text has this many rows.
const BAR_ROW: u64 = 0x1f_ffff;

/// The scroll bar, logical px (the look's `.sbar`): its width, the room beside the thumb, its corner and the thumb's
/// least height; and the thumb's share of the text colour's opacity (20 %).
const BAR: f32 = 12.0;
const BAR_INSET: f32 = 3.0;
const THUMB_RADIUS: f32 = 3.0;
const THUMB_LEAST: f32 = 24.0;
const THUMB_ALPHA: u8 = 51;
const THUMB_ALPHA_HC: u8 = 115;
/// The caret, logical px (the look's `.caret`): how far under the top of its line, and how high.
const CARET_TOP: f32 = 1.0;
const CARET_HIGH: f32 = 17.0;

/// The gutter of a view with line numbers, logical px (the look's `.ln`): the change bar, the number's column, and the
/// room between the number and the text.
const GUTTER_BAR: f32 = 5.0;
const NUMBER_WIDTH: f32 = 48.0;
const NUMBER_GAP: f32 = 18.0;

/// One background range of a view: what it is drawn as, its chars, its colour, and its object (a presented item's).
struct Back {
    deco: Deco,
    from: usize,
    to: usize,
    colour: Token,
    obj: Option<AnyObj>,
}

/// A row's text as it is drawn: its runs, one for each piece of one colour, each with its x from where column 0 of the
/// row is, and where its columns are.
struct Shaped {
    pieces: Vec<(Arc<TextRun>, i32, Token)>,
    columns: columns::Row,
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

/// The role of text in the colour COLOUR: the look writes a comment in italic.
fn role_of(colour: Token) -> Role {
    if colour == Token::Comment {
        Role::CodeItalic
    } else {
        Role::Code
    }
}

/// Row LINE shaped, its text from column FROM, a column CELL px wide: each piece after the one before it. The pieces go
/// as far as a view WIDTH px wide with column LEFT at its edge can show. A row has at most [`NUMBER`] pieces; the rest
/// of a longer one is one piece in the text's colour.
fn shape_row(
    b: &saman::Blocking,
    (fonts, cache, scale): (&Fonts, &mut LineCache, &Scale),
    (line, from, cell): (&skuggsja::DisplayLine, u32, f32),
    (left, width): (u32, i32),
) -> Shaped {
    let text = line.text.as_str();
    let chars: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain([text.len()])
        .collect();
    let mut pieces = segments(&line.spans, chars.len() - 1);
    let last = NUMBER as usize - 1;
    if pieces.len() > last + 1 {
        let end = chars.len() - 1;
        pieces.truncate(last);
        let from = pieces.last().map_or(0, |p| p.0.end);
        pieces.push((from..end, None));
    }
    let mut shaped = Shaped {
        pieces: Vec::with_capacity(pieces.len()),
        columns: columns::Row::new(from, cell),
    };
    for (r, token) in pieces {
        let piece = &text[chars[r.start]..chars[r.end]];
        if piece.is_empty() {
            continue;
        }
        let token = token.unwrap_or(Token::Fg);
        let run = cache.get(b, fonts, role_of(token), piece, None, scale);
        let x = shaped.columns.end().1;
        shaped.columns.piece(piece, x, &run);
        shaped.pieces.push((run, x, token));
        let (col, end) = shaped.columns.end();
        if col >= left && end.saturating_sub(shaped.columns.x_of(left)) >= width {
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
        let (name, src, numbers) = (n.key, vk.src, vk.numbers);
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
        let drawn = match src {
            Source::View(v) => {
                let at = Placed { r, clip };
                self.view_rows(b2, (name, numbers), v.key(), at, vin, float)?
            }
            Source::Excerpts(x) => self.excerpt_rows(b2, name, x.key(), r, clip)?,
        };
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

    /// Row text TEXT as item ID in its row ROW_R (device px), clipped to CLIP, in the colour COLOUR; the x after it.
    fn row_text(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        text: &str,
        row_r: Rect,
        clip: Rect,
        colour: Token,
    ) -> villa::Result<i32> {
        if text.is_empty() {
            return Ok(row_r.x);
        }
        let run = self
            .cache
            .get(b, self.fonts, role_of(colour), text, None, self.scale);
        self.place_run(b, id, &run, row_r, clip, colour)?;
        Ok(row_r.x + run.width())
    }

    /// The shaped text RUN as item ID from the start of ROW_R, clipped to it and to CLIP, in the colour COLOUR.
    fn place_run(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        run: &TextRun,
        row_r: Rect,
        clip: Rect,
        colour: Token,
    ) -> villa::Result<()> {
        for g in &run.glyphs {
            stafr::rasterise(self.fonts, g.key, self.atlases)?;
        }
        let m = self.fonts.metrics(b, Role::Code, self.scale);
        let mut run = run.clone();
        run.x = row_r.x;
        run.baseline = row_r.y + (row_r.h + m.ascent.0 - m.descent.0) / 2;
        run.color = self.theme.colour(colour).to_argb();
        // a line that runs past the view is cut at its edge, with no ellipsis
        run.ellipsis = None;
        run.clip = row_r.intersect(&clip);
        self.push_content(Prim::Text { id, run });
        Ok(())
    }

    /// The shaped row ROW, column 0 of it at ORIGIN, in the band ROW_R and inside CLIP. What is between the two x of
    /// SELECTED is drawn in the colour that is clear enough on a selection ([`on_selection`]); the runs stay where they are,
    /// so a selection moves no glyph.
    fn draw_row(
        &mut self,
        b: &saman::Blocking,
        name: BlockName,
        (row, shaped): (u64, &Shaped),
        (origin, row_r, clip): (i32, Rect, Rect),
        selected: Option<(i32, i32)>,
    ) -> villa::Result<()> {
        let right = row_r.x + row_r.w;
        let strong = self.theme.current_rings();
        for (i, (run, x, token)) in shaped.pieces.iter().enumerate() {
            let x = origin.saturating_add(*x);
            if x >= clip.x + clip.w {
                break;
            }
            let at = Rect::new(Px(x), Px(row_r.y), Px(right - x), Px(row_r.h));
            let ink = on_selection(*token, strong);
            let Some((from, to)) = selected.filter(|_| strong || ink != *token) else {
                self.place_run(b, piece_id(name, row, i as u64, 1), run, at, clip, *token)?;
                continue;
            };
            let parts = [
                (i32::MIN / 2, from, 1, *token),
                (from, to, 3, ink),
                (to, i32::MAX / 2, 2, *token),
            ];
            for (a, z, sub, colour) in parts {
                if x >= z || x.saturating_add(run.width()) <= a {
                    continue;
                }
                let part = Rect::new(Px(a), Px(row_r.y), Px(z - a), Px(row_r.h));
                let id = piece_id(name, row, i as u64, sub);
                self.place_run(b, id, run, at, clip.intersect(&part), colour)?;
            }
        }
        Ok(())
    }

    /// Item P into the layer the walk is in (the view's rows are in its parent's layer).
    fn push_content(&mut self, p: Prim) {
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

    /// A view of the pane with key PANE: its rows, its backgrounds, and its overlay into float FLOAT.
    fn view_rows(
        &mut self,
        b: &saman::Blocking,
        (name, numbers): (BlockName, bool),
        pane: tafl::Key,
        Placed { r, clip }: Placed,
        vin: &ViewIn,
        float: usize,
    ) -> villa::Result<Drawn> {
        let s = self.scale;
        let eff = s.effective();
        let lh = self.code_lh(b);
        // the advance of one column, as the shaper gives it (not rounded to a px: columns add it up)
        let cell_px = stafr::advance(b, self.fonts, Role::Code, "0", None, s);
        // one read of the store for the whole view: its buffer and its cursors (no IO, nothing waits under it)
        let store = self.text.store.clone();
        let st = store.state();
        let Texts {
            panes,
            names,
            colour,
            highlights,
            ..
        } = &mut *self.text;
        let (me, names) = (st.me, &*names);
        let Some(p) = panes.get_mut(&pane) else {
            return Ok(Drawn::default());
        };
        let view = st.view(p.n)?;
        let doc = st.docs.get(view.doc)?;
        let buf = doc.buffer();
        // the gutter is as wide as the look's, or as the last line's number needs
        let gutter = if numbers {
            let digits = buf.lines().to_string().len() as f32;
            let number = (digits * cell_px).ceil() as i32 + Lp(NUMBER_GAP).to_px(s).0;
            (Lp(GUTTER_BAR).to_px(s).0 + number.max(Lp(NUMBER_WIDTH).to_px(s).0)).min(r.w)
        } else {
            0
        };
        let whole = r;
        // the rows that are whole in the view, and the room at the right for the bar of a text that has more of them:
        // the text of a file ends before it, bar or not (the current line's surface goes on to the edge)
        let total = super::drawn_lines(doc) as u64;
        let fit = u64::try_from(r.h / lh).unwrap_or(0).max(1);
        let bar = if numbers {
            Lp(BAR).to_px(s).0.min(r.w - gutter)
        } else {
            0
        };
        let r = Rect::new(Px(r.x + gutter), Px(r.y), Px(r.w - gutter - bar), Px(r.h));
        let cfg = DisplayCfg {
            tab_width: TAB,
            width: Lp(r.w as f32 / eff),
            cell: Lp(cell_px / eff),
            last_empty: super::last_empty(doc),
        };
        // the colours of the text, or of the last text that was parsed, moved through the edits since
        let hl: &dyn Highlights = match colour {
            Some(c) if doc.language.0 != "text" => {
                let h = highlights.entry(view.doc).or_insert_with(|| {
                    Highlighter::start_waking(
                        buf,
                        &doc.language.0,
                        &c.grammars,
                        &c.pool,
                        c.limit,
                        Some(c.wake.clone()),
                    )
                });
                h.sync(buf);
                h
            }
            _ => &NoHighlights,
        };
        let caret = view
            .cursors
            .get(me, buf)
            .ok()
            .and_then(|v| v.first().map(|s| s.head));
        sync_map(p, buf, view, cfg, caret)?;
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
        let thumb = if bar > 0 && total > fit {
            thumb_high(r.h, Lp(THUMB_LEAST).to_px(s).0, fit, total)
        } else {
            0
        };
        p.seen = Some(Seen {
            rows: fit,
            total,
            line_h: lh as f32 / eff,
            x: r.x as f32 / eff,
            y: r.y as f32 / eff,
            width: r.w as f32 / eff,
            height: r.h as f32 / eff,
            thumb: thumb as f32 / eff,
            px: 1.0 / eff,
            bar_x: (bar > 0 && total > fit).then(|| (r.x + r.w) as f32 / eff),
        });
        let (n, reveal) = (p.n, p.reveal.take());
        let Some(map) = p.map.as_ref() else {
            return Ok(Drawn::default());
        };
        let win = Window {
            scroll: &view.scroll,
            height: Lp(r.h as f32 / eff),
            scale: s,
        };
        let vis = layout_visible(b, map, buf, &win, self.fonts, self.cache, hl)?;
        let top = map.row_of_line(view.scroll.top_line);
        // the strip of the scroll bar stays out: its thumb goes the other way
        let area = Rect::new(Px(whole.x), Px(r.y), Px(gutter + r.w), Px(r.h));
        self.stands.push(crate::layers::Stand {
            name,
            pane,
            area: area.intersect(&clip),
            line: lh,
            at: i64::try_from(top)
                .unwrap_or(i64::MAX)
                .saturating_mul(i64::from(lh)),
        });
        let y_of = |row: u64| row_y(r.y, row, top, lh);
        let shown = |row: u64| {
            let y = y_of(row);
            y + lh > r.y && y < r.y + r.h
        };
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
        let writers = view.cursors.writers();
        let mut carets: Vec<(WriterId, usize)> = Vec::new();
        for w in &writers {
            for sel in view.cursors.get(*w, buf).unwrap_or_default() {
                carets.push((*w, sel.head));
                if sel.anchor != sel.head {
                    let colour = if *w == me && vin.focused {
                        Token::Sel
                    } else {
                        Token::SelQuiet
                    };
                    backs.push(Back {
                        deco: Deco::Selection,
                        from: sel.anchor.min(sel.head),
                        to: sel.anchor.max(sel.head),
                        colour,
                        obj: None,
                    });
                }
            }
        }
        // the line of the user's caret has a surface, across the gutter too
        let current = carets
            .iter()
            .find(|(w, _)| numbers && *w == me)
            .map(|(_, head)| map.to_display(buf, *head).row)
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
        let measure = Rows::new(eff, cell_px);
        if let (Some(was), Some(head)) = (reveal, caret) {
            let at = map.to_display(buf, head);
            if let Some((line, _)) = vis.lines.iter().find(|(l, _)| l.row == at.row) {
                let shaped = shape_row(
                    b,
                    (self.fonts, &mut *self.cache, s),
                    (line, from_of(line), cell_px),
                    (at.col, r.w),
                );
                let was = u32::try_from(was).unwrap_or(u32::MAX);
                left = shaped.columns.side(at.col, was, r.w, measure.caret());
            }
        }
        let mut columns = measure;
        let mut shapes: HashMap<u64, Shaped> = HashMap::new();
        for (line, _) in &vis.lines {
            // the rows that show, and one more on each side: a drag beyond the view goes there next
            let near = [line.row.saturating_sub(1), line.row, line.row + 1];
            if near.into_iter().any(shown) {
                let shaped = shape_row(
                    b,
                    (self.fonts, &mut *self.cache, s),
                    (line, from_of(line), cell_px),
                    (left, r.w),
                );
                columns.insert(line.row, shaped.columns.clone());
                shapes.insert(line.row, shaped);
            }
        }
        // where a column of a row is, from the left edge of the text
        let x_of = |row: u64, col: u32| {
            let edges = columns.row(row);
            edges.x_of(col).saturating_sub(edges.x_of(left))
        };
        // what is selected in each row: some colours of the code are too weak on it
        let mut picked: HashMap<u64, (i32, i32)> = HashMap::new();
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
        for bk in &backs {
            let (a, z) = (map.to_display(buf, bk.from), map.to_display(buf, bk.to));
            for row in a.row..=z.row {
                if !shown(row) {
                    continue;
                }
                let x0 = if row == a.row {
                    x_of(row, a.col).max(0)
                } else {
                    0
                };
                let x1 = if row == z.row {
                    x_of(row, z.col).max(0)
                } else {
                    r.w
                };
                if x1 <= x0 && bk.deco != Deco::CurrentLine && bk.deco != Deco::Link {
                    continue;
                }
                // a surface of a whole line goes on under the strip of the bar, the text's ranges do not
                let (x0, x1) = if bk.deco == Deco::CurrentLine
                    || bk.deco == Deco::Link
                    || bk.deco == Deco::Added
                    || bk.deco == Deco::Removed
                {
                    (0, r.w + bar)
                } else {
                    (x0.min(r.w), x1.min(r.w))
                };
                if bk.deco == Deco::Selection {
                    let hull = picked.entry(row).or_insert((r.x + x0, r.x + x1));
                    *hull = (hull.0.min(r.x + x0), hull.1.max(r.x + x1));
                }
                let row_r = Rect::new(Px(r.x + x0), Px(y_of(row)), Px(x1 - x0), Px(lh));
                drawn.decos.push((bk.deco, self_lp(row_r, eff), bk.obj));
                let fill = self.theme.colour(bk.colour).to_argb();
                let q = if bk.deco == Deco::Presented {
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
                let on = (bk.deco == Deco::Selection && row < z.row).then(|| match &q {
                    Prim::Quad { rect, .. } => {
                        let w = (radius.ceil() as i32).min(rect.w);
                        Rect::new(Px(rect.x + rect.w - w), Px(rect.y), Px(w), Px(rect.h))
                    }
                    _ => row_r,
                });
                quads.push(q);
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
        // the caret and the others' bars, with their tags (layer-local anchors over the view's rectangle)
        let mut overlay: Vec<Prim> = Vec::new();
        let mut anchors: Vec<decor::Anchor> = Vec::new();
        let mut tag_of: HashMap<u64, (String, Token)> = HashMap::new();
        let others: Vec<WriterId> = writers.iter().copied().filter(|w| *w != me).collect();
        let bar_w = Lp(CARET_WIDE).to_px(s).0.max(1);
        for (w, head) in &carets {
            let at = map.to_display(buf, *head);
            let across = x_of(at.row, at.col);
            if !shown(at.row) || across < 0 || across > r.w {
                continue;
            }
            let bar = Rect::new(Px(r.x + across), Px(y_of(at.row)), Px(bar_w), Px(lh));
            if *w == me {
                if vin.focused && vin.blink {
                    // the look's `.caret`: 17 px, a px under the top of its line, in the text's colour
                    let own = Rect::new(
                        Px(bar.x),
                        Px(bar.y + Lp(CARET_TOP).to_px(s).0),
                        Px(bar.w),
                        Px(Lp(CARET_HIGH).to_px(s).0.min(lh)),
                    );
                    overlay.push(Prim::Quad {
                        id: row_id(name, at.row, 2),
                        rect: own.intersect(&clip),
                        radius: 0.0,
                        fill: self.theme.colour(Token::Fg).to_argb(),
                    });
                    drawn.caret = Some(self_lp(own, eff));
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
                let (x0, x1) = (x_of(end.row, from).max(0), x_of(end.row, end.col).min(r.w));
                let m = self.fonts.metrics(b, Role::Code, s);
                let base = y_of(end.row) + (lh + m.ascent.0 - m.descent.0) / 2;
                overlay.push(Prim::Quad {
                    id: piece_id(name, end.row, COMPOSED, 0),
                    rect: Rect::new(
                        Px(r.x + x0),
                        Px(base + Lp(3.0).to_px(s).0),
                        Px((x1 - x0).max(0)),
                        Px(Lp(1.0).to_px(s).0.max(1)),
                    )
                    .intersect(&clip),
                    radius: 0.0,
                    fill: self.theme.colour(Token::Fg).to_argb(),
                });
            }
        }
        // the rows' text (only the rows in the view are kept as drawn), each line's number on its first row
        let mut texts: Vec<(&skuggsja::DisplayLine, Rect, Option<String>)> = Vec::new();
        for (line, _) in &vis.lines {
            if !shown(line.row) {
                continue;
            }
            let row_r = Rect::new(Px(r.x), Px(y_of(line.row)), Px(r.w), Px(lh));
            let number = (numbers && map.row_of_line(line.buffer_line) == line.row)
                .then(|| (line.buffer_line + 1).to_string());
            texts.push((line, row_r, number));
        }
        p.rows = columns;
        for q in quads {
            self.push_content(q);
        }
        for (line, row_r, number) in &texts {
            if let Some(number) = number {
                let w = self
                    .cache
                    .get(b, self.fonts, Role::Code, number, None, s)
                    .width();
                let right = whole.x + gutter - Lp(NUMBER_GAP).to_px(s).0;
                let at = Rect::new(Px(right - w), Px(row_r.y), Px(w), Px(lh));
                let id = piece_id(name, line.row, NUMBER, 1);
                // the number of the caret's line is the strong one
                let ink = if current == Some(line.row) {
                    Token::Fg
                } else {
                    Token::Subtle
                };
                self.row_text(b, id, number, at, whole.intersect(&clip), ink)?;
            }
            if let Some(shaped) = shapes.get(&line.row) {
                let origin = r.x.saturating_sub(shaped.columns.x_of(left));
                let selected = picked.get(&line.row).copied();
                let at = (origin, *row_r, r.intersect(&clip));
                self.draw_row(b, name, (line.row, shaped), at, selected)?;
            }
            drawn
                .rows
                .push((line.row, line.text.clone(), self_lp(*row_r, eff)));
            drawn.tail = line.buffer_line > 0
                && line.chars.is_empty()
                && line.chars.start == buf.len_chars();
        }
        if bar > 0 && total > fit {
            let track = Rect::new(Px(r.x + r.w), Px(r.y), Px(bar), Px(r.h));
            let high = thumb_high(track.h, Lp(THUMB_LEAST).to_px(s).0, fit, total);
            let room = track.h - high;
            let last = total - fit;
            let top = top.min(last);
            let y = track.y + thumb_offset(room, top, last);
            let inset = Lp(BAR_INSET).to_px(s).0;
            let mut ink = self.theme.colour(Token::Fg);
            // high contrast: 45 % of the text's colour is 3:1 or more against the background
            ink.a = if self.theme.current_rings() {
                THUMB_ALPHA_HC
            } else {
                THUMB_ALPHA
            };
            self.push_content(Prim::Quad {
                id: piece_id(name, BAR_ROW, 0, 0),
                rect: Rect::new(Px(track.x + inset), Px(y), Px(bar - 2 * inset), Px(high))
                    .intersect(&clip),
                radius: Lp(THUMB_RADIUS).to_px_f32(s),
                fill: ink.to_argb(),
            });
        }
        for p in overlay {
            self.push_float(float, p);
        }
        let tags = TagSet {
            anchors: &anchors,
            tag_of: &tag_of,
        };
        self.tags(b, name, r, tags, float, &mut drawn)?;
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
            for g in &run.glyphs {
                stafr::rasterise(self.fonts, g.key, self.atlases)?;
            }
            let mut run = (*run).clone();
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
                &text,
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
/// when it is older than its buffer; the preedit is its inlay at the user's caret.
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
    if map.version() != buf.local_version() {
        map.sync(buf, view)?;
    }
    match (&p.preedit, caret) {
        (Some(t), Some(at)) => map.set_inlay(at, t),
        _ => map.clear_inlay(),
    }
    Ok(())
}

/// R (device px) in logical px at EFF.
fn self_lp(r: Rect, eff: f32) -> LpRect {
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
    }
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
    use super::row_y;

    #[test]
    fn a_row_very_far_from_the_top_stays_far_on_its_side() {
        assert_eq!(row_y(10, 3, 1, 21), 52);
        assert!(row_y(0, 200_000_000, 0, 21) > 1_000_000);
        assert!(row_y(0, 0, 200_000_000, 21) < -1_000_000);
    }
}
