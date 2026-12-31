//! A view can show a text at its cursors before it is in the document ([`Documents::show_preview`]): what a paste of it
//! would give. The picture is made for each frame from a copy of the text with the change in it ([`Through`]), so it is
//! always one of the text as it is now. Nothing but the drawing of this one view reads the copy: not the document, its
//! journal, another view, a search or a screen reader.
//!
//! Each cursor that the view shows has its text. Together they take at most half of the view's rows, and a short one leaves
//! its rows to the others; a longer one ends with how many lines are left out, and its last line.

use std::ops::Range;

use glitnir::frames::HAIRLINE;
use glitnir::geom::Rect;
use glitnir::prim::Prim;
use kvardi::{Lp, Px, Scale};
use mot::Token;
use skjal::View;
use skuggsja::highlight::Highlighter;
use skuggsja::{DisplayMap, Highlights};
use stafr::{Fonts, LineCache, Role};
use tafl::{Engine, Obj, Origin};
use vefr::{Buffer, Edit, Stamp};

use super::rows::{PREVIEW, PREVIEW_CHIP, PREVIEW_CORNER, piece_id, self_lp};
use super::{Drawn, PastePlace, ViewModel, thousands};
use crate::block::BlockName;
use crate::host::Documents;
use crate::items::Emit;

/// The most lines of a text, and the most chars of a line, that a preview keeps: more than a view shows.
const LINES_MOST: usize = 400;
const LINE_MOST: usize = 4096;
/// The least rows that a text has room for: a line, how many are left out, and the last line.
const ROOM_LEAST: usize = 3;

/// The look of a preview, logical px: the bar at its left, how far left of the text's edge it stands, the room between
/// the cursor and a text that starts in a line, and the room after a text that ends in one.
const BAR: f32 = 2.0;
const BAR_LEFT: f32 = 4.0;
pub(super) const ROOM_BEFORE: f32 = 7.0;
pub(super) const ROOM_AFTER: f32 = 3.0;
/// The word on it (the look's `.pvt`): its height, the room at its ends, how far under the top of the row, its corner, how
/// far from the right edge, and how far after the text of a line.
const CHIP_HIGH: f32 = 16.0;
const CHIP_PAD: f32 = 6.0;
const CHIP_TOP: f32 = 2.0;
const CHIP_RADIUS: f32 = 4.0;
const CHIP_RIGHT: f32 = 18.0;
const CHIP_AFTER: f32 = 10.0;
const WORD: &str = "Preview";
/// The dotted line under an offered text, logical px: a dot, and from one dot to the next; and the most dots of a row.
const DOT: f32 = 2.0;
const DOT_STEP: f32 = 4.0;
const DOTS_MOST: i32 = 512;
// the pieces of a row that the dots are, after those of the tint
const DOTS: u64 = 16;

/// The start of a text, as far as a view can show it.
struct Head {
    lines: Vec<String>,
    /// How many lines the text has.
    total: usize,
    last: String,
    /// Where the lines start in [`Preview::code`], and where the last one does.
    from: usize,
    last_from: usize,
}

/// A text cut to the rows that there are for it.
#[derive(Debug, PartialEq, Eq)]
struct Cut {
    text: String,
    /// How many chars of it, from its start, are the lines of the text.
    code: usize,
    /// The chars that say how many lines are left out.
    more: Option<Range<usize>>,
}

impl Head {
    /// The head of TEXT, whose lines go to the end of CODE too, which has CHARS chars.
    fn of(text: &str, (code, chars): (&mut String, &mut usize)) -> Head {
        let clean = |l: &str| -> String {
            let l = l.strip_suffix('\r').unwrap_or(l);
            l.chars().take(LINE_MOST).collect()
        };
        let lines: Vec<String> = text.split('\n').take(LINES_MOST).map(clean).collect();
        if *chars > 0 {
            code.push('\n');
            *chars += 1;
        }
        let total = text.bytes().filter(|b| *b == b'\n').count() + 1;
        let last = clean(text.rsplit('\n').next().unwrap_or_default());
        let from = *chars;
        let mut joined = lines.join("\n");
        // the last line is one of them, or comes after them
        if lines.len() < total {
            joined.push('\n');
            joined.push_str(&last);
        }
        *chars += joined.chars().count();
        code.push_str(&joined);
        Head {
            total,
            last_from: *chars - last.chars().count(),
            last,
            lines,
            from,
        }
    }

    /// The text for ROOM rows; with COLS a longer line takes more rows than one.
    fn cut(&self, room: usize, cols: Option<u32>) -> Cut {
        let fit = |room: usize| {
            let sums = self.lines.iter().scan(0, |sum, l| {
                *sum += rows_of(l, cols);
                Some(*sum)
            });
            sums.take_while(|sum| *sum <= room).count()
        };
        let whole = self.lines.len() == self.total;
        let k = fit(room.saturating_sub(2)).max(1);
        let hidden = self.total.saturating_sub(k + 1);
        if whole && (hidden == 0 || fit(room) == self.total) {
            let text = self.lines.join("\n");
            let code = text.chars().count();
            return Cut {
                text,
                code,
                more: None,
            };
        }
        let mut text = self.lines[..k.min(self.lines.len())].join("\n");
        let code = text.chars().count();
        let lines = if hidden == 1 { "line" } else { "lines" };
        let words = format!("{} more {lines}", thousands(hidden));
        let more = code + 1..code + 1 + words.chars().count();
        text.push('\n');
        text.push_str(&words);
        text.push('\n');
        text.push_str(&self.last);
        Cut {
            text,
            code,
            more: Some(more),
        }
    }

    /// How many rows the whole text takes; more than there can be when not all of it is kept.
    fn need(&self, cols: Option<u32>) -> usize {
        if self.lines.len() < self.total {
            return usize::MAX;
        }
        self.lines.iter().map(|l| rows_of(l, cols)).sum()
    }
}

/// The rows that LINE takes: with COLS a longer line takes more than one.
fn rows_of(line: &str, cols: Option<u32>) -> usize {
    cols.map_or(1, |c| line.chars().count() / c.max(1) as usize + 1)
}

/// The rows for each of the texts that need NEEDS rows, of ROWS in all: what a short text does not need goes to the longer
/// ones.
fn rooms(needs: &[usize], rows: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..needs.len()).collect();
    order.sort_by_key(|i| needs[*i]);
    let mut out = vec![0; needs.len()];
    let (mut left, mut texts) = (rows, needs.len());
    for i in order {
        out[i] = needs[i].min(left / texts);
        left -= out[i];
        texts -= 1;
    }
    out
}

/// What a view shows at its cursors.
pub(crate) struct Preview {
    place: PastePlace,
    /// The text of each cursor, in the order of the text; one for all of them when they get the same.
    heads: Vec<Head>,
    /// The lines of the heads one after the other, for their colours.
    code: Buffer,
    colours: Option<Highlighter>,
    /// The text changed at a place of the preview since it was last asked.
    touched: bool,
    /// The word on each text says which one it is.
    numbered: bool,
    /// An offered text ([`Documents::show_offer`]): the words after it, which name the key that takes it.
    offer: Option<String>,
}

/// The text of one cursor in the copy.
struct Put {
    /// Which of the user's cursors it is.
    cursor: usize,
    /// What it takes the place of, in the text.
    was: Range<usize>,
    /// Where it is, in the copy.
    now: Range<usize>,
    /// Its lines in [`Preview::code`]: where they start, and how many chars.
    code: (usize, usize),
    /// The words about the lines that are left out, in the copy.
    more: Option<Range<usize>>,
    /// Where the last line of the whole text starts in [`Preview::code`]: it comes after those words.
    last: usize,
    /// It starts at the start of a line, and its last line has no text: it is whole lines before that line.
    above: bool,
    /// Which of several marked texts it is, from 1.
    number: Option<usize>,
}

/// The text as a view shows it with its preview: a copy of the text, and the display map of the copy.
pub(crate) struct Through {
    pub buf: Buffer,
    pub map: DisplayMap,
    puts: Vec<Put>,
    offer: Option<String>,
}

/// One row of a preview: its left and right edge from the left edge of the text (none: the edge of the row).
pub(super) struct Band {
    pub row: u64,
    left: Option<i32>,
    right: Option<i32>,
    /// The whole text is in this row.
    alone: bool,
    /// It is the first row: where the text of that row ends, and which of several texts it is.
    first: Option<(i32, Option<usize>)>,
    /// Of an offered text: the words after it.
    offer: Option<String>,
}

impl Preview {
    /// The text BUF may have changed: whether a change was at a place of the preview is noted, and the places are those of
    /// now.
    fn renew(&mut self, buf: &Buffer) {
        self.touched |= self.place.touched(buf);
        self.place.stand(buf, |_| false);
    }

    /// Whether it is an offered text and no paste.
    pub(super) fn is_offer(&self) -> bool {
        self.offer.is_some()
    }

    /// Whether its colours are still on their way.
    pub(super) fn waits(&self) -> bool {
        self.colours.as_ref().is_some_and(Highlighter::waits)
    }

    /// The copy for a view of ROWS rows over BUF. None when there is nothing to show: no cursor is in sight.
    pub(super) fn through(
        &mut self,
        buf: &Buffer,
        (map, view): (&DisplayMap, &View),
        rows: u64,
    ) -> Option<Through> {
        self.renew(buf);
        if let Some(c) = &mut self.colours {
            c.sync(&self.code);
        }
        let sels = self.place.now(buf)?;
        let top = map.top_row(&view.scroll);
        let mut order: Vec<usize> = (0..sels.len()).collect();
        order.sort_by_key(|i| sels[*i].range().start);
        let seen: Vec<(usize, usize)> = order
            .into_iter()
            .enumerate()
            .filter(|(_, i)| {
                map.row_of_char(buf, sels[*i].range().start)
                    .is_some_and(|row| (top..top + rows).contains(&row))
            })
            .collect();
        let cols = (view.wrap == skjal::Wrap::Soft).then(|| map.cols());
        let mut heads = Vec::with_capacity(seen.len());
        for (place, _) in &seen {
            heads.push(match self.heads.as_slice() {
                [one] => one,
                many => many.get(*place)?,
            });
        }
        let needs: Vec<usize> = heads.iter().map(|h| h.need(cols)).collect();
        let half = usize::try_from(rows / 2).unwrap_or(usize::MAX);
        let rooms = rooms(&needs, half);
        let mut puts: Vec<Put> = Vec::with_capacity(seen.len());
        let mut edits: Vec<Edit> = Vec::with_capacity(seen.len());
        // the end of what went, in the text; and how many chars went and came until there
        let (mut end, mut gone, mut came) = (0, 0, 0);
        for (((place, cursor), head), room) in seen.into_iter().zip(heads).zip(rooms) {
            let cut = head.cut(room.clamp(ROOM_LEAST, LINES_MOST - 1), cols);
            let r = sels[cursor].range();
            let was = r.start.max(end)..r.end.max(end);
            let n = cut.text.chars().count();
            let at = was.start - gone + came;
            let line = buf.line_chars(buf.line_of_char(was.start))?;
            puts.push(Put {
                cursor,
                was: was.clone(),
                now: at..at + n,
                code: (head.from, cut.code),
                more: cut.more.map(|m| at + m.start..at + m.end),
                last: head.last_from,
                above: line.start == was.start && cut.text.ends_with('\n'),
                number: self.numbered.then_some(place + 1),
            });
            end = was.end;
            gone += was.len();
            came += n;
            edits.push(Edit {
                at: was.start,
                del: was.len(),
                ins: cut.text,
            });
        }
        if puts.is_empty() {
            return None;
        }
        let (mut copy, mut shown) = (buf.fork(), map.fork());
        // from the last to the first: no edit moves the place of the next one, and the map measures the lines of each
        for e in edits.into_iter().rev() {
            copy.apply(e, Stamp::default()).ok()?;
            shown.sync(&copy, view).ok()?;
        }
        Some(Through {
            buf: copy,
            map: shown,
            puts,
            offer: self.offer.clone(),
        })
    }

    /// The colours of the copy T: TEXT's for the text, and the preview's own for what comes in.
    pub(super) fn colours<'a>(&'a self, t: &'a Through, text: &'a dyn Highlights) -> Colours<'a> {
        Colours {
            text,
            code: self.colours.as_ref(),
            t,
        }
    }
}

impl Through {
    /// The char of the text that char C of the copy is; a char of the preview is the place of the preview.
    pub fn base_of(&self, c: usize) -> usize {
        let before = self.puts.partition_point(|p| p.now.start < c);
        match before.checked_sub(1).map(|i| &self.puts[i]) {
            None => c,
            Some(p) if c < p.now.end => p.was.start,
            Some(p) => p.was.end + (c - p.now.end),
        }
    }

    /// The number that line LINE of the copy has in the text BASE, from 1; none for a line that the preview adds.
    pub fn number(&self, base: &Buffer, line: usize) -> Option<usize> {
        let start = self.buf.line_chars(line)?.start;
        for p in &self.puts {
            let first = start == p.now.start && !p.above;
            let after = start == p.now.end && p.above;
            if (p.now.start..=p.now.end).contains(&start) && !first && !after {
                return None;
            }
        }
        Some(base.line_of_char(self.base_of(start)) + 1)
    }

    /// The lines of the copy that the lines ROWS of the text BASE are. A preview at the edge of them is outside.
    pub fn lines_now(&self, base: &Buffer, rows: &Range<usize>) -> Range<usize> {
        let now = |line: usize, first: bool| {
            let Some(at) = base.line_chars(line).map(|l| l.start) else {
                return line + self.buf.lines() - base.lines();
            };
            let of = |p: &Put| {
                if at < p.was.start || at == p.was.start && !(first && p.above) {
                    return None;
                }
                Some(p.now.end + at.saturating_sub(p.was.end))
            };
            let c = self.puts.iter().rev().find_map(of).unwrap_or(at);
            self.buf.line_of_char(c)
        };
        now(rows.start, !rows.is_empty())..now(rows.end, false)
    }

    /// The user's cursors in the copy: OWN, with each that has a text at the start of it.
    pub fn cursors(&self, mut own: Vec<skjal::Sel>) -> Vec<skjal::Sel> {
        for p in &self.puts {
            if let Some(s) = own.get_mut(p.cursor) {
                *s = skjal::Sel::caret(p.now.start);
            }
        }
        own
    }

    /// The word on the text that starts in row ROW; none when no text does.
    pub fn word_in(&self, row: u64) -> Option<String> {
        if self.offer.is_some() {
            return None;
        }
        let starts = |p: &&Put| self.map.to_display(&self.buf, p.now.start).row == row;
        self.puts.iter().find(starts).map(|p| word_of(p.number))
    }

    /// The room that the rows of the copy have between their letters: at which column of row ROW, and how much, logical px.
    pub fn room_in(&self, row: u64) -> Vec<(u32, f32)> {
        let mut out = Vec::new();
        // an offered text is drawn as typed text is
        let puts = self.offer.is_none().then_some(&self.puts);
        for p in puts.into_iter().flatten() {
            let a = self.map.to_display(&self.buf, p.now.start);
            let z = self.map.to_display(&self.buf, p.now.end);
            if a.row == row && (a.col > 0 || a.row == z.row) {
                out.push((a.col, ROOM_BEFORE));
            }
            if z.row == row && z.col > 0 {
                out.push((z.col, ROOM_AFTER));
            }
        }
        out
    }

    /// The rows of the preview that SHOW. X_OF: where a column of a row is; END_OF: where the text of a row ends.
    pub(super) fn bands(
        &self,
        shows: &dyn Fn(u64) -> bool,
        x_of: &dyn Fn(u64, u32) -> i32,
        end_of: &dyn Fn(u64) -> i32,
    ) -> Vec<Band> {
        let mut out = Vec::new();
        for p in &self.puts {
            let a = self.map.to_display(&self.buf, p.now.start);
            let z = self.map.to_display(&self.buf, p.now.end);
            let alone = a.row == z.row;
            for row in (a.row..=z.row).filter(|row| shows(*row)) {
                let (starts, ends) = (row == a.row, row == z.row);
                if ends && !alone && z.col == 0 {
                    continue;
                }
                let to = x_of(row, z.col);
                let (left, right) = if self.offer.is_some() {
                    let from = x_of(row, if starts { a.col } else { 0 });
                    (Some(from), Some(if ends { to } else { end_of(row) }))
                } else {
                    let left = (starts && (alone || a.col > 0)).then(|| x_of(row, a.col));
                    (left, (ends && (alone || to < end_of(row))).then_some(to))
                };
                out.push(Band {
                    row,
                    left,
                    right,
                    alone,
                    first: starts.then(|| (end_of(row), p.number)),
                    offer: self.offer.clone(),
                });
            }
        }
        out
    }
}

/// The colours of a copy: those of the text where it is the text, and those of what comes in.
pub(super) struct Colours<'a> {
    text: &'a dyn Highlights,
    code: Option<&'a Highlighter>,
    t: &'a Through,
}

impl Highlights for Colours<'_> {
    fn spans(&self, chars: Range<usize>) -> Vec<(Range<usize>, Token)> {
        let mut out: Vec<(Range<usize>, Token)> = Vec::new();
        // the spans of FROM, whose chars are those of the copy from AT on
        let mut take = |hl: &dyn Highlights, from: Range<usize>, at: usize| {
            if !from.is_empty() {
                let within = |c: usize| c.clamp(from.start, from.end) - from.start + at;
                let spans = hl.spans(from.clone()).into_iter();
                out.extend(spans.map(|(r, t)| (within(r.start)..within(r.end), t)));
            }
        };
        let mut at = chars.start;
        for p in &self.t.puts {
            if p.now.end <= at {
                continue;
            }
            if p.now.start >= chars.end {
                break;
            }
            if at < p.now.start {
                let from = self.t.base_of(at);
                take(self.text, from..from + (p.now.start - at), at);
            }
            // its lines, the words about those that are left out, and its last line
            let end = p.now.end;
            let more = p.more.clone().unwrap_or(end..end);
            let last = (more.end + 1).min(end)..end;
            let lines = p.now.start..p.now.start + p.code.1;
            for (now, from) in [(lines, Some(p.code.0)), (more, None), (last, Some(p.last))] {
                let seen = now.start.max(chars.start)..now.end.min(chars.end);
                if seen.is_empty() {
                    continue;
                }
                if self.t.offer.is_some() {
                    take(&Muted, seen.clone(), seen.start);
                    continue;
                }
                match (from, self.code) {
                    (None, _) => take(&Muted, seen.clone(), seen.start),
                    (Some(from), Some(code)) => {
                        let a = from + (seen.start - now.start);
                        take(&OnTint(code), a..a + seen.len(), seen.start);
                    }
                    (Some(_), None) => {}
                }
            }
            at = p.now.end.min(chars.end);
        }
        if at < chars.end {
            let from = self.t.base_of(at);
            take(self.text, from..from + (chars.end - at), at);
        }
        out
    }
}

/// Words that are no text of a file.
struct Muted;

impl Highlights for Muted {
    fn spans(&self, chars: Range<usize>) -> Vec<(Range<usize>, Token)> {
        vec![(chars, Token::Muted)]
    }
}

/// The colours of a text on the tint of a preview: the one of a comment is too weak there.
struct OnTint<'a>(&'a Highlighter);

impl Highlights for OnTint<'_> {
    fn spans(&self, chars: Range<usize>) -> Vec<(Range<usize>, Token)> {
        let mut out = self.0.spans(chars);
        for (_, token) in &mut out {
            if *token == Token::Comment {
                *token = Token::Faded;
            }
        }
        out
    }
}

/// Where a view's rows are, device px: the left edge of the text, the whole view, and the height of a row.
pub(super) struct Rows<'a> {
    pub x: i32,
    pub whole: Rect,
    pub clip: Rect,
    /// Where the card that the view is in stands.
    pub card: Option<Rect>,
    pub high: i32,
    pub y_of: &'a dyn Fn(u64) -> i32,
}

/// Where the word on a preview in the view WHOLE stands at the latest, and the width of its surface; the word itself is RUN
/// px wide.
fn word_at(whole: Rect, run: i32, s: &Scale) -> (i32, i32) {
    let px = |lp: f32| Lp(lp).to_px(s).0;
    let w = run + 2 * px(CHIP_PAD);
    (whole.x + whole.w - px(CHIP_RIGHT) - w, w)
}

/// The word on the text NUMBER of a preview.
fn word_of(number: Option<usize>) -> String {
    number.map_or_else(|| WORD.to_owned(), |n| format!("{WORD} {n}"))
}

/// Where the text of the first row of a preview ends in the view WHOLE: before WORD on it, with room between them.
pub(super) fn first_row_end(
    b: &saman::Blocking,
    (fonts, cache, s): (&Fonts, &mut LineCache, &Scale),
    whole: Rect,
    word: &str,
) -> i32 {
    let run = cache.get(b, fonts, Role::Tag, word, None, s).width();
    word_at(whole, run, s).0 - Lp(CHIP_AFTER).to_px(s).0
}

impl Emit<'_> {
    /// The surfaces of the rows BANDS of a preview in view block NAME: the tint, with the bar at its left.
    pub(super) fn preview_tint(
        &mut self,
        name: BlockName,
        bands: &[Band],
        rows: &Rows<'_>,
        drawn: &mut Drawn,
    ) {
        let s = self.scale;
        let px = |lp: f32| Lp(lp).to_px(s).0;
        let edge = rows.whole.x + rows.whole.w;
        let tint = self.theme.colour(Token::AccentTint).to_argb();
        let accent = self.theme.colour(Token::Accent).to_argb();
        let corner = Lp(CHIP_RADIUS).to_px_f32(s);
        let wide = px(BAR).max(1);
        let quad = |x: i32, y: i32, w: i32| Rect::new(Px(x), Px(y), Px(w), Px(rows.high));
        for band in bands {
            let y = (rows.y_of)(band.row);
            if band.offer.is_some() {
                let from = rows.x + band.left.unwrap_or(0);
                let to = rows.x + band.right.unwrap_or(0);
                let (dot, step) = (px(DOT).max(1), px(DOT_STEP).max(2));
                let low = y + rows.high - dot;
                for i in 0..((to - from) / step).min(DOTS_MOST) {
                    let at = Rect::new(Px(from + i * step), Px(low), Px(dot), Px(px(1.0).max(1)));
                    self.push_content(Prim::Quad {
                        id: piece_id(name, band.row, PREVIEW, DOTS + u64::from(i.unsigned_abs())),
                        rect: at.intersect(&rows.clip),
                        radius: 0.0,
                        fill: self.theme.colour(Token::Muted).to_argb(),
                    });
                }
                let seen = quad(from, y, (to - from).max(0)).intersect(&rows.clip);
                drawn.preview.push(self_lp(seen, s.effective()));
                continue;
            }
            // one that starts in a line is cut where the text of the view is
            let (bar, from) = match band.left {
                Some(x) => (rows.x + x + px(ROOM_BEFORE - 2.0 * BAR), rows.x),
                None => (rows.x - px(BAR_LEFT), rows.whole.x),
            };
            let clip = quad(from, y, (edge - from).max(0)).intersect(&rows.clip);
            let right = band.right.map(|x| rows.x + x + px(ROOM_AFTER));
            let right = right.map_or(edge, |x| x.min(edge)).max(bar + wide);
            let area = quad(bar + wide, y, right - bar - wide);
            // the tint of a text in a line has round corners, but not at the bar
            let round = if band.alone { corner } else { 0.0 };
            let square = quad(area.x, y, (round.ceil() as i32).min(area.w));
            // where the view is in the round lower corner of its card, the tint has that corner
            let deep = self.theme.metric(Token::RCard).to_px_f32(s);
            let deep_px = deep.ceil() as i32;
            let low = rows.card.map(|c| (c.x + c.w, c.y + c.h));
            let low = low.filter(|(x, z)| x - right < deep_px && z - (y + rows.high) < deep_px);
            if let Some((x, z)) = low {
                let id = |sub| piece_id(name, band.row, PREVIEW_CORNER, sub);
                let (from_x, from_y) = (area.x - deep_px, y - deep_px);
                self.push_content(Prim::Clip {
                    id: id(0),
                    rect: area.intersect(&clip),
                });
                self.push_content(Prim::Quad {
                    id: piece_id(name, band.row, PREVIEW, 0),
                    rect: Rect::new(Px(from_x), Px(from_y), Px(x - from_x), Px(z - from_y)),
                    radius: deep,
                    fill: tint,
                });
                self.push_content(Prim::Unclip { id: id(1) });
            }
            let bar_at = quad(bar, y, wide);
            for (sub, rect, radius, fill) in [
                (0, area, round, tint),
                (2, square, 0.0, tint),
                (1, bar_at, 0.0, accent),
            ] {
                let rect = rect.intersect(&clip);
                if rect.w > 0 && rect.h > 0 && (sub != 0 || low.is_none()) {
                    self.push_content(Prim::Quad {
                        id: piece_id(name, band.row, PREVIEW, sub),
                        rect,
                        radius,
                        fill,
                    });
                }
            }
            let seen = quad(bar, y, right - bar).intersect(&clip);
            drawn.preview.push(self_lp(seen, s.effective()));
        }
    }

    /// The word on the first row of each preview of BANDS, over the text of the row.
    pub(super) fn preview_word(
        &mut self,
        b: &saman::Blocking,
        name: BlockName,
        bands: &[Band],
        rows: &Rows<'_>,
    ) -> villa::Result<()> {
        let s = self.scale;
        let px = |lp: f32| Lp(lp).to_px(s).0;
        let radius = Lp(CHIP_RADIUS).to_px_f32(s);
        for band in bands {
            let Some((text_end, number)) = band.first else {
                continue;
            };
            if let Some(words) = &band.offer {
                let run = self.cache.get(b, self.fonts, Role::Tag, words, None, s);
                let x = rows.x + text_end + px(CHIP_AFTER);
                let y = (rows.y_of)(band.row);
                let at = Rect::new(Px(x), Px(y), Px(run.width()), Px(rows.high));
                let id = piece_id(name, band.row, PREVIEW_CHIP, 2);
                self.place_role(b, id, (&run, Role::Tag), at, rows.clip, Token::Muted)?;
                continue;
            }
            let word = word_of(number);
            let run = self.cache.get(b, self.fonts, Role::Tag, &word, None, s);
            let (last, w) = word_at(rows.whole, run.width(), s);
            let after = rows.x + text_end + px(ROOM_AFTER + CHIP_AFTER);
            let x = if band.alone { last.min(after) } else { last };
            let y = (rows.y_of)(band.row) + px(CHIP_TOP);
            let chip = Rect::new(Px(x), Px(y), Px(w), Px(px(CHIP_HIGH)));
            let rect = chip.intersect(&rows.clip);
            self.push_content(Prim::Quad {
                id: piece_id(name, band.row, PREVIEW_CHIP, 0),
                rect,
                radius,
                fill: self.theme.colour(Token::Raised).to_argb(),
            });
            self.push_content(Prim::Ring {
                id: piece_id(name, band.row, PREVIEW_CHIP, 1),
                rect,
                radius,
                width: u32::try_from(HAIRLINE.to_px(s).0.max(1)).unwrap_or(1),
                argb: self.theme.colour(Token::Accent).to_argb(),
            });
            let at = Rect::new(
                Px(x + px(CHIP_PAD)),
                Px(chip.y),
                Px(run.width()),
                Px(chip.h),
            );
            let id = piece_id(name, band.row, PREVIEW_CHIP, 2);
            self.place_role(b, id, (&run, Role::Tag), at, rows.clip, Token::Fg)?;
        }
        Ok(())
    }
}

impl Documents {
    /// View V shows TEXT at the user's cursors as a paste of it would put it there, and changes nothing. PARTS: what went
    /// into it at each cursor, when it was copied from several. LANGUAGE says how it is coloured. With no text there is
    /// nothing to show.
    pub fn show_preview(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        (text, parts): (&str, Option<&[String]>),
        language: &str,
    ) -> villa::Result<()> {
        if text.is_empty() {
            self.end_preview(e, v);
            return Ok(());
        }
        let place = self.paste_place(v)?;
        let mut code = (String::new(), 0);
        let mut head = |t: &str| Head::of(t, (&mut code.0, &mut code.1));
        let heads = match self.split(text, parts, place.cursors()) {
            Some(parts) => parts.iter().map(|t| head(t)).collect(),
            None => vec![head(text)],
        };
        let code = Buffer::from_bytes(code.0.as_bytes());
        let colours = self
            .text
            .colour
            .as_ref()
            .filter(|_| language != "text")
            .map(|c| {
                let wake = Some(c.wake.clone());
                let (grammars, languages) = (&c.grammars, &c.languages);
                Highlighter::start_guarded(
                    &code, language, grammars, languages, &c.pool, c.limit, wake, None,
                )
            });
        let preview = Preview {
            place,
            heads,
            code,
            colours,
            touched: false,
            numbered: false,
            offer: None,
        };
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.preview = Some(preview);
        }
        e.write(Origin::User, |w| v.update(w, |m| m.cursors += 1));
        Ok(())
    }

    /// View V shows TEXT at the user's cursors as a text that they can take, and changes nothing: in the weak colour,
    /// with a dotted line under it and WORDS after it. [`Documents::end_preview`] ends it.
    pub fn show_offer(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        text: &str,
        words: &str,
    ) -> villa::Result<()> {
        self.show_preview(e, v, (text, None), "text")?;
        let pane = self.text.panes.get_mut(&v.key());
        if let Some(preview) = pane.and_then(|p| p.preview.as_mut()) {
            preview.offer = Some(words.to_owned());
        }
        Ok(())
    }

    /// The word on each text of the preview of view V says which one it is, from 1: the texts are several marked ones.
    pub fn number_preview(&mut self, v: Obj<ViewModel>) {
        let pane = self.text.panes.get_mut(&v.key());
        if let Some(preview) = pane.and_then(|p| p.preview.as_mut()) {
            preview.numbered = true;
        }
    }

    /// View V shows its text as it is.
    pub fn end_preview(&mut self, e: &mut Engine, v: Obj<ViewModel>) {
        let Some(p) = self.text.panes.get_mut(&v.key()) else {
            return;
        };
        p.through = None;
        if p.preview.take().is_some() {
            e.write(Origin::User, |w| v.update(w, |m| m.cursors += 1));
        }
    }

    /// Whether the text of view V changed at a place of its preview since the preview came, or since this was last asked:
    /// then the user has to look again. A change at another place moves the preview and is none of these.
    pub fn preview_touched(&mut self, v: Obj<ViewModel>) -> bool {
        let store = self.text.store.clone();
        let st = store.state();
        let Some(p) = self.text.panes.get_mut(&v.key()) else {
            return false;
        };
        let doc = st.view(p.n).and_then(|view| st.docs.get(view.doc));
        let (Some(preview), Ok(doc)) = (&mut p.preview, doc) else {
            return false;
        };
        preview.renew(doc.buffer());
        std::mem::take(&mut preview.touched)
    }

    /// The rows of the preview that view block B drew in the last frame, each from its bar on.
    pub fn preview_rows(&self, b: crate::block::BlockId) -> Vec<crate::layout::LpRect> {
        let drawn = self.text.drawn.get(&b);
        drawn.map(|d| d.preview.clone()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory).

    use super::*;

    fn head(text: &str) -> Head {
        Head::of(text, (&mut String::new(), &mut 0))
    }

    #[test]
    fn a_text_that_does_not_fit_ends_with_the_lines_left_out_and_its_last_line() {
        let ten: Vec<String> = (0..10).map(|i| format!("l{i}")).collect();
        let ten = head(&ten.join("\n"));
        assert_eq!(ten.cut(10, None).text.lines().count(), 10);
        let cut = ten.cut(5, None);
        assert_eq!(cut.text, "l0\nl1\nl2\n6 more lines\nl9");
        assert_eq!((cut.code, cut.more), (8, Some(9..21)));
        let long = head(&"x\n".repeat(2_000));
        assert_eq!(long.cut(4, None).text, "x\nx\n1,998 more lines\n");
        // a line of 25 chars takes three rows of 10 columns
        let wrapped = head(&format!("{}\nb\nc\nd", "a".repeat(25)));
        assert_eq!(wrapped.cut(6, Some(10)).more, None);
        assert!(wrapped.cut(5, Some(10)).text.contains("\n2 more lines\nd"));
    }

    // Proves: a text gets the rows that the shorter ones do not need, and all of them together have no more than there are.
    #[test]
    fn the_short_texts_leave_their_rows_to_the_long_one() {
        assert_eq!(rooms(&[9, 1, 1], 17), [9, 1, 1]);
        assert_eq!(rooms(&[40, 1, 40], 17), [8, 1, 8]);
        assert_eq!(rooms(&[40, 40], 17), [8, 9]);
        assert_eq!(head("a\nb").need(None), 2);
        assert_eq!(head(&"a".repeat(25)).need(Some(10)), 3);
        assert_eq!(head(&"x\n".repeat(2_000)).need(None), usize::MAX);
    }

    fn put(was: Range<usize>, now: Range<usize>, above: bool) -> Put {
        Put {
            cursor: 0,
            was,
            now,
            code: (0, 0),
            more: None,
            last: 0,
            above,
            number: None,
        }
    }

    /// What the lines of TEXT have as their numbers over BASE, with the text of one cursor in it.
    fn numbers(base: &str, text: &str, p: Put) -> Vec<Option<usize>> {
        let (base, buf) = (
            Buffer::from_bytes(base.as_bytes()),
            Buffer::from_bytes(text.as_bytes()),
        );
        let view = View::new(skra::DocId(1));
        let cfg = skuggsja::DisplayCfg {
            tab_width: 4,
            width: Lp(100.0),
            cell: Lp(10.0),
            last_empty: true,
            words: None,
            hang: false,
        };
        let map = DisplayMap::new(&buf, &view, cfg).expect("the map");
        let lines = buf.lines();
        let t = Through {
            buf,
            map,
            puts: vec![p],
            offer: None,
        };
        (0..lines).map(|l| t.number(&base, l)).collect()
    }

    #[test]
    fn the_lines_of_a_preview_have_no_number_and_the_others_keep_theirs() {
        let blank = numbers("a\n\nb", "a\nX\nY\nb", put(2..2, 2..5, false));
        assert_eq!(blank, [Some(1), Some(2), None, Some(3)]);
        // whole lines above a line: that line keeps its number
        let above = numbers("a\nb", "a\nX\nY\nb", put(2..2, 2..6, true));
        assert_eq!(above, [Some(1), None, None, Some(2)]);
        let inside = numbers("ab\nc", "aX\nYb\nc", put(1..1, 1..4, false));
        assert_eq!(inside, [Some(1), None, Some(2)]);
        // in place of two lines
        let over = numbers("a\nb\nc\nd", "a\nX\nd", put(2..5, 2..3, false));
        assert_eq!(over, [Some(1), Some(2), Some(4)]);
    }

    #[test]
    fn a_char_of_the_copy_is_the_char_of_the_text_below_it() {
        let t = Through {
            buf: Buffer::from_bytes(b""),
            map: DisplayMap::new(
                &Buffer::from_bytes(b""),
                &View::new(skra::DocId(1)),
                skuggsja::DisplayCfg {
                    tab_width: 4,
                    width: Lp(100.0),
                    cell: Lp(10.0),
                    last_empty: true,
                    words: None,
                    hang: false,
                },
            )
            .expect("the map"),
            puts: vec![put(2..4, 2..7, false), put(6..6, 9..10, false)],
            offer: None,
        };
        let at = [0, 2, 3, 6, 7, 8, 9, 10, 12].map(|c| t.base_of(c));
        assert_eq!(at, [0, 2, 2, 2, 4, 5, 6, 6, 8]);
    }
}
