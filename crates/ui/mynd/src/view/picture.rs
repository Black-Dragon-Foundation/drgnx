//! A view whose text is two texts in one (docs/develop/history.md, "The picture"): a line that goes, that comes or that
//! waits for a choice has a ground, a sign beside its number, and a mark on the scroll bar.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use glitnir::geom::Rect;
use glitnir::prim::Prim;
use kvardi::{Lp, Px};
use mot::Token;
use skjal::history::{Kind, Line, Picture};
use stafr::Role;
use tafl::{Engine, Obj, Origin};

use super::columns;
use super::rows::{PICTURE, PICTURE_WORD, TAB, piece_id};
use super::{Drawn, ViewModel};
use crate::block::{BlockId, BlockName};
use crate::host::Documents;
use crate::items::Emit;
use crate::layout::LpRect;

/// Where the sign stands, logical px (`history.css`, `.ln .sn`).
const SIGN_AT: f32 = 40.0;
/// The bar of a place that waits, the line under what differs in it with the room below that, and the room before the word
/// that says which text it is.
const BAR: f32 = 3.0;
const UNDER: f32 = 2.0;
const UNDER_ROOM: f32 = 1.0;
const WORD_ROOM: f32 = 28.0;
/// A mark on the scroll bar: its height, and the room at its two sides.
pub(super) const MARK_HIGH: f32 = 4.0;
pub(super) const MARK_SIDE: f32 = 2.0;

/// How the lines of the text are drawn.
pub(crate) struct Looks {
    lines: Vec<Line>,
    /// The word beside a place as it was.
    before: String,
    /// The columns that differ in a line that waits.
    differ: HashMap<usize, Range<u32>>,
    /// The places, each with its colour on the scroll bar.
    pub(super) marks: Vec<(Range<usize>, Token)>,
}

/// The characters of `a` and of `b` that are between what both start with and what both end with. A word that differs in a
/// part of it differs as a whole.
fn between(a: &str, b: &str) -> [Range<usize>; 2] {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let least = a.len().min(b.len());
    let mut head = (0..least).take_while(|i| a[*i] == b[*i]).count();
    let mut tail = (0..least - head)
        .take_while(|i| a[a.len() - 1 - i] == b[b.len() - 1 - i])
        .count();
    let word = |c: &char| c.is_alphanumeric() || *c == '_';
    let parts = [&a[head..a.len() - tail], &b[head..b.len() - tail]];
    let starts = parts.iter().any(|p| p.first().is_some_and(word));
    let ends = parts.iter().any(|p| p.last().is_some_and(word));
    if starts {
        head -= a[..head].iter().rev().take_while(|c| word(c)).count();
    }
    if ends {
        tail -= a[a.len() - tail..].iter().take_while(|c| word(c)).count();
    }
    [head..a.len() - tail, head..b.len() - tail]
}

/// The columns of the characters `chars` of a line.
fn columns_of(line: &str, chars: &Range<usize>) -> Range<u32> {
    let upto = |n: usize| {
        let part: String = line.chars().take(n).collect();
        skuggsja::tabs::cols(&part, TAB)
    };
    upto(chars.start)..upto(chars.end)
}

impl Looks {
    fn of(picture: &Picture, before: &str) -> Looks {
        let texts: Vec<&str> = picture.text.lines().collect();
        let mut differ = HashMap::new();
        let mut marks = Vec::with_capacity(picture.spots.len());
        for spot in &picture.spots {
            let of = |kind: Kind| {
                let lines = spot.lines.clone();
                lines.filter(move |l| picture.lines[*l].kind == kind)
            };
            let colour = if spot.ask.is_some() {
                Token::Warn
            } else if of(Kind::Out).next().is_some() {
                Token::Error
            } else {
                Token::Ok
            };
            marks.push((spot.lines.clone(), colour));
            let (now, was): (Vec<usize>, Vec<usize>) =
                (of(Kind::Now).collect(), of(Kind::Before).collect());
            // with another number of lines nobody knows which one became which
            if now.len() == was.len() {
                for (n, w) in now.into_iter().zip(was) {
                    let [a, b] = between(texts[n], texts[w]);
                    differ.insert(n, columns_of(texts[n], &a));
                    differ.insert(w, columns_of(texts[w], &b));
                }
            }
        }
        Looks {
            lines: picture.lines.clone(),
            before: before.to_owned(),
            differ,
            marks,
        }
    }

    fn kind(&self, line: usize) -> Kind {
        self.lines.get(line).map_or(Kind::Same, |l| l.kind)
    }

    /// The number that stands at the line.
    pub(super) fn number(&self, line: usize) -> Option<usize> {
        self.lines.get(line)?.number.map(|n| n as usize)
    }

    /// The line has a ground: its number and its comments are a step brighter there.
    pub(super) fn is_tinted(&self, line: usize) -> bool {
        self.kind(line) != Kind::Same
    }

    /// The word at the end of the line, when it is the first one of its text in a place that waits.
    fn word(&self, line: usize) -> Option<&str> {
        let kind = self.kind(line);
        let first = line.checked_sub(1).is_none_or(|l| self.kind(l) != kind);
        match kind {
            Kind::Now if first => Some("now"),
            Kind::Before if first => Some(&self.before),
            _ => None,
        }
    }
}

/// A row of the view that is drawn.
pub(super) struct Row<'a> {
    pub row: u64,
    pub line: usize,
    /// It is the first row of its line.
    pub first: bool,
    pub rect: Rect,
    pub columns: Option<&'a columns::Row>,
    /// The column at the left edge.
    pub left: u32,
}

impl Emit<'_> {
    /// The ground of the line `line` in the row `row`, which is `band`.
    pub(super) fn picture_ground(
        &mut self,
        name: BlockName,
        looks: &Looks,
        (row, line): (u64, usize),
        band: Rect,
        drawn: &mut Drawn,
    ) {
        let kind = looks.kind(line);
        let strong = self.theme.current_rings();
        let ground = match kind {
            Kind::Same => return,
            Kind::Out if strong => Token::DelBg,
            Kind::Out => Token::ErrorTint,
            Kind::In if strong => Token::AddBg,
            Kind::In => Token::OkTint,
            Kind::Now | Kind::Before | Kind::Room => Token::WarnTint,
        };
        self.push_content(Prim::Quad {
            id: piece_id(name, row, PICTURE, 0),
            rect: band,
            radius: 0.0,
            fill: self.theme.colour(ground).to_argb(),
        });
        if ground == Token::WarnTint {
            let wide = Lp(BAR).to_px(self.scale).0.max(1).min(band.w);
            self.push_content(Prim::Quad {
                id: piece_id(name, row, PICTURE, 1),
                rect: Rect::new(Px(band.x), Px(band.y), Px(wide), Px(band.h)),
                radius: 0.0,
                fill: self.theme.colour(Token::Warn).to_argb(),
            });
        }
        let eff = self.scale.effective();
        let lp = |px: i32| Lp(px as f32 / eff);
        let rect = LpRect::new(lp(band.x), lp(band.y), lp(band.w), lp(band.h));
        drawn.looks.push((line, kind, rect));
    }

    /// The sign of a row, the line under what differs in it, and the word at its end. WHOLE is the view with its gutter.
    pub(super) fn picture_words(
        &mut self,
        b: &saman::Blocking,
        name: BlockName,
        looks: &Looks,
        of: &Row<'_>,
        (whole, clip): (Rect, Rect),
    ) -> villa::Result<()> {
        let s = self.scale;
        let px = |lp: f32| Lp(lp).to_px(s).0;
        let sign = match looks.kind(of.line) {
            Kind::Out => Some(("\u{2212}", Token::Error)),
            Kind::In => Some(("+", Token::Ok)),
            _ => None,
        };
        if let Some((sign, colour)) = sign.filter(|_| of.first) {
            // the minus of the code font is as short as a hyphen: the signs are of the interface font
            let run = self.cache.get(b, self.fonts, Role::Ui, sign, None, s);
            let x = whole.x + px(SIGN_AT);
            let at = Rect::new(Px(x), Px(of.rect.y), Px(run.width()), Px(of.rect.h));
            let id = piece_id(name, of.row, PICTURE_WORD, 0);
            self.place_role(b, id, (&run, Role::Ui), at, whole.intersect(&clip), colour)?;
        }
        let Some(edges) = of.columns.filter(|_| of.first) else {
            return Ok(());
        };
        let (cut, inside) = (edges.edge_of(of.left), of.rect.intersect(&clip));
        if let Some(d) = looks.differ.get(&of.line).filter(|d| !d.is_empty()) {
            let high = px(UNDER).max(1);
            let y = of.rect.y + of.rect.h - high - px(UNDER_ROOM);
            for (from, to) in edges.parts(d.start, d.end) {
                let x = of.rect.x + (from - cut).max(0);
                let wide = (of.rect.x + to - cut - x).max(0);
                self.push_content(Prim::Quad {
                    id: piece_id(name, of.row, PICTURE, 2),
                    rect: Rect::new(Px(x), Px(y), Px(wide), Px(high)).intersect(&inside),
                    radius: 0.0,
                    fill: self.theme.colour(Token::Warn).to_argb(),
                });
            }
        }
        if let Some(word) = looks.word(of.line) {
            let run = self.cache.get(b, self.fonts, Role::Group, word, None, s);
            let x = of.rect.x + (edges.end().1 - cut).max(0) + px(WORD_ROOM);
            let at = Rect::new(Px(x), Px(of.rect.y), Px(run.width()), Px(of.rect.h));
            let id = piece_id(name, of.row, PICTURE_WORD, 1);
            self.place_role(b, id, (&run, Role::Group), at, inside, Token::Fg)?;
        }
        Ok(())
    }
}

impl Documents {
    /// The text of view V, which is that of PICTURE, is drawn as two texts in one from now on. BEFORE is the word beside a
    /// text that waits for a choice, as it was.
    pub fn show_picture(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        picture: &Picture,
        before: &str,
    ) {
        if let Some(p) = self.text.panes.get_mut(&v.key()) {
            p.looks = Some(Arc::new(Looks::of(picture, before)));
        }
        e.write(Origin::User, |w| v.update(w, |m| m.cursors += 1));
    }

    /// Where the lines LINES of view V are as it is scrolled now, from the corner of the view: none while a part of them is
    /// out of it, and before the first frame of the view.
    pub fn lines_place(&mut self, v: Obj<ViewModel>, lines: &Range<usize>) -> Option<LpRect> {
        self.on_text(v, |t| {
            let top = t.top_row();
            let first = t.map.row_of_line(lines.start).checked_sub(top)?;
            let end = t.map.row_of_line(lines.end.max(1) - 1) + 1 - top;
            let seen = t.seen;
            let (y, z) = (first as f32 * seen.line_h, end as f32 * seen.line_h);
            (z <= seen.height + 0.5)
                .then(|| LpRect::new(Lp(seen.left), Lp(y), Lp(seen.width), Lp(z - y)))
        })?
    }

    /// The lines that view block B drew with a ground in the last frame, and their marks on its scroll bar.
    pub fn picture_lines(&self, b: BlockId) -> (Vec<(usize, Kind, LpRect)>, Vec<LpRect>) {
        let drawn = self.text.drawn.get(&b);
        drawn
            .map(|d| (d.looks.clone(), d.look_marks.clone()))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D).

    use super::*;

    // Proves: only the words between the same start and the same end differ, each as a whole, and nothing is counted two
    // times.
    #[test]
    fn what_differs_is_between_the_same_start_and_the_same_end() {
        assert_eq!(between("min(60);", "min(300);"), [4..6, 4..7]);
        assert_eq!(between("aa", "aaa"), [0..2, 0..3]);
        assert_eq!(between("a;", "a = 5;"), [1..1, 1..5]);
        assert_eq!(between("a", "a"), [1..1, 1..1]);
    }
}
