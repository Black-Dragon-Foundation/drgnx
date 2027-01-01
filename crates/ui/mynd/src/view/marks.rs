//! The marks of a debugger in the gutter of a file (docs/develop/debugging.md, "Marks in the gutter"): a column left of
//! the change bar with a glyph for each breakpoint and stop, and a band over each stopped line. The app says the marks of
//! all its files at once ([`Documents::set_marks`]), so no mark of an earlier time stays.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use glitnir::geom::Rect;
use glitnir::path::Path;
use glitnir::prim::Prim;
use kvardi::{Lp, Px};
use mot::Token;
use skra::DocId;
use tafl::Obj;

use super::ViewModel;
use super::rows::piece_id;
use crate::block::BlockName;
use crate::host::Documents;
use crate::items::Emit;

/// How wide the column of the marks is, logical px (`debugging.html`, `.ln .bp`).
pub(super) const COLUMN: f32 = 18.0;

/// How much of its colour the dot under the pointer has (`debugging.html`, `.ln:hover .bp`: 38 %).
const PALE: u32 = 97;

/// The pieces of a row that are its marks: its glyph, the arrow of a stop, and the band.
const DOT: u64 = 0xef;
const ARROW: u64 = 0xee;
pub(super) const BAND: u64 = 0xed;

/// What a breakpoint looks like: filled means enabled, red means that the program stops there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dot {
    Bound,
    /// The program that runs has not taken it.
    Unbound,
    Disabled,
    /// It has a condition or a hit count.
    Condition,
    /// It prints and does not stop.
    Log,
    /// It waits for another breakpoint: the hands of a clock.
    Waiting,
    /// No breakpoint: the pointer is there, and a press sets one.
    Pale,
    /// A probe, which records and does not stop: a ring with its middle.
    Probe,
}

/// Where a program stands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stop {
    Here,
    /// The selected caller's line.
    Frame,
    Exception,
}

impl Stop {
    fn colour(self) -> Token {
        match self {
            Stop::Here => Token::Warn,
            Stop::Frame => Token::Ok,
            Stop::Exception => Token::Error,
        }
    }

    pub(super) fn band(self) -> Token {
        match self {
            Stop::Here => Token::WarnTint,
            Stop::Frame => Token::OkTint,
            Stop::Exception => Token::ErrorTint,
        }
    }
}

/// The marks of one file, by the line's number (from 1). A file with marks has the column, also with none in it.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Marks {
    pub dots: BTreeMap<usize, Dot>,
    pub stops: BTreeMap<usize, Stop>,
}

impl Documents {
    /// The marks of each file from the next frame on; a file that ALL does not name has no column. Whether they changed.
    pub fn set_marks(&mut self, all: HashMap<DocId, Marks>) -> bool {
        let changed = self.text.marks != all;
        self.text.marks = all;
        changed
    }

    /// The view and the line (from 1) whose column of marks is at AT in window WINDOW.
    pub fn mark_at(&mut self, window: u64, at: (Lp, Lp)) -> Option<(Obj<ViewModel>, usize)> {
        let (_, v) = self.view_under(window, at)?;
        let n = self.text.panes.get(&v.key())?.n;
        let store = self.text.store.clone();
        let first = {
            let st = store.state();
            let doc = st.view(n).ok()?.doc;
            self.text.marks.get(&doc)?;
            st.docs.get(doc).ok()?.begins().line
        };
        let seen = self.on_text(v, |t| t.seen)?;
        let left = seen.x - seen.left;
        if at.0.0 < left || at.0.0 >= left + COLUMN {
            return None;
        }
        let point = self.view_point(v, at)?;
        let line = self.on_text(v, |t| t.buf.line_of_char(t.map.to_buffer(t.buf, point)))?;
        Some((v, first + line + 1))
    }
}

impl Documents {
    /// The dots in the texts from the next frame on: ALL has, by document, the chars that a dot stands before, in
    /// order. A document that ALL does not name has none. Whether a view's dots changed.
    pub fn set_line_dots(&mut self, all: &HashMap<DocId, Vec<(usize, Dot)>>) -> bool {
        let store = self.text.store.clone();
        let st = store.state();
        let mut changed = false;
        for p in self.text.panes.values_mut() {
            let dots = st.view(p.n).ok().and_then(|v| all.get(&v.doc));
            let dots = dots.map_or(&[][..], Vec::as_slice);
            if p.line_dots != dots {
                p.line_dots = dots.to_vec();
                changed = true;
            }
        }
        changed
    }

    /// The view and the char of the dot in the text at AT in window WINDOW.
    pub fn line_dot_at(&mut self, window: u64, at: (Lp, Lp)) -> Option<(Obj<ViewModel>, usize)> {
        let (b, v) = self.view_under(window, at)?;
        let drawn = self.text.drawn.get(&b)?;
        let found = drawn.line_dots.iter().find(|(r, _)| r.contains(at));
        found.map(|(_, char)| (v, *char))
    }
}

impl Emit<'_> {
    /// A dot in a line, in the middle of CELL: filled for one that stops, grey for one not taken, a ring for one that
    /// is off and, grey, for a place that has none.
    pub(super) fn draw_line_dot(
        &mut self,
        name: BlockName,
        row: u64,
        i: u64,
        cell: Rect,
        dot: Dot,
    ) {
        let s = self.scale;
        let side = Lp(10.0).to_px_f32(s).min(cell.w as f32);
        let rect = Rect::new(
            Px((cell.x as f32 + (cell.w as f32 - side) / 2.0).round() as i32),
            Px((cell.y as f32 + (cell.h as f32 - side) / 2.0).round() as i32),
            Px(side.round() as i32),
            Px(side.round() as i32),
        );
        let colour = |t: Token| self.theme.colour(t).to_argb();
        let id = piece_id(name, row, DOT, 16 + i);
        let radius = side / 2.0;
        let ring = |argb| Prim::Ring {
            id,
            rect,
            radius,
            width: Lp(1.5).to_px_f32(s).round().max(1.0) as u32,
            argb,
        };
        let disc = |fill| Prim::Quad {
            id,
            rect,
            radius,
            fill,
        };
        let prim = match dot {
            Dot::Unbound => disc(colour(Token::Disabled)),
            Dot::Disabled => ring(colour(Token::Error)),
            Dot::Pale => ring(colour(Token::Disabled)),
            _ => disc(colour(Token::Error)),
        };
        self.push_content(prim);
    }

    /// The glyphs of one line: AT is its cell in the column.
    pub(super) fn draw_marks(
        &mut self,
        name: BlockName,
        row: u64,
        at: Rect,
        (dot, stop): (Option<Dot>, Option<Stop>),
    ) {
        let s = self.scale;
        let px = |x: f32| Lp(x).to_px_f32(s);
        let (cx, cy) = (
            at.x as f32 + at.w as f32 / 2.0,
            at.y as f32 + at.h as f32 / 2.0,
        );
        let colour = |t: Token| self.theme.colour(t).to_argb();
        let (ground, red) = (colour(Token::Editor), colour(Token::Error));
        let grey = colour(Token::Disabled);
        let square = |x: f32, y: f32, w: f32, h: f32| {
            Rect::new(
                Px((cx + px(x)).round() as i32),
                Px((cy + px(y)).round() as i32),
                Px(px(w).round().max(1.0) as i32),
                Px(px(h).round().max(1.0) as i32),
            )
        };
        let shape = |points: &[(f32, f32)]| {
            let of = points.iter().map(|(x, y)| (cx + px(*x), cy + px(*y)));
            Arc::new(Path {
                contours: vec![of.collect()],
            })
        };
        let mut out = Vec::new();
        if let Some(stop) = stop {
            let ink = colour(stop.colour());
            let arrow = [
                (-7.0, -5.0),
                (1.0, -5.0),
                (7.0, 0.0),
                (1.0, 5.0),
                (-7.0, 5.0),
            ];
            out.push(Prim::Path {
                id: piece_id(name, row, ARROW, 0),
                path: shape(&arrow),
                fill: ink,
            });
            // the caller's arrow is an outline: the ground of the line shows in it
            if stop == Stop::Frame {
                let inner = [
                    (-5.5, -3.5),
                    (0.5, -3.5),
                    (5.0, 0.0),
                    (0.5, 3.5),
                    (-5.5, 3.5),
                ];
                for (sub, fill) in [(1, ground), (2, colour(stop.band()))] {
                    out.push(Prim::Path {
                        id: piece_id(name, row, ARROW, sub),
                        path: shape(&inner),
                        fill,
                    });
                }
            }
            // an exception's arrow has a `!`
            if stop == Stop::Exception {
                for (sub, rect) in [
                    (1, square(-2.0, -3.5, 2.0, 4.0)),
                    (2, square(-2.0, 2.0, 2.0, 2.0)),
                ] {
                    out.push(Prim::Quad {
                        id: piece_id(name, row, ARROW, sub),
                        rect,
                        radius: 0.0,
                        fill: ground,
                    });
                }
            }
        }
        // on a stopped line the breakpoint stays seen: small, in the arrow
        let r = if stop.is_some() { 3.0 } else { 5.0 };
        let disc = |fill: u32| Prim::Quad {
            id: piece_id(name, row, DOT, 0),
            rect: square(-r, -r, 2.0 * r, 2.0 * r),
            radius: px(r),
            fill,
        };
        match dot {
            None => {}
            Some(Dot::Bound) => out.push(disc(red)),
            Some(Dot::Pale) => out.push(disc(red & 0x00ff_ffff | PALE << 24)),
            Some(Dot::Waiting) => {
                out.push(disc(red));
                let hands = [
                    square(-0.75, -r + 1.5, 1.5, r - 0.75),
                    square(-0.75, -0.75, r - 0.75, 1.5),
                ];
                for (sub, rect) in (1..).zip(hands) {
                    out.push(Prim::Quad {
                        id: piece_id(name, row, DOT, sub),
                        rect,
                        radius: 0.0,
                        fill: ground,
                    });
                }
            }
            Some(Dot::Unbound) => out.push(disc(grey)),
            Some(Dot::Disabled) => out.push(Prim::Ring {
                id: piece_id(name, row, DOT, 0),
                rect: square(-r, -r, 2.0 * r, 2.0 * r),
                radius: px(r),
                width: px(1.5).round().max(1.0) as u32,
                argb: red,
            }),
            Some(Dot::Probe) => {
                let ink = colour(Token::Info);
                out.push(Prim::Ring {
                    id: piece_id(name, row, DOT, 0),
                    rect: square(-r, -r, 2.0 * r, 2.0 * r),
                    radius: px(r),
                    width: px(1.5).round().max(1.0) as u32,
                    argb: ink,
                });
                out.push(Prim::Quad {
                    id: piece_id(name, row, DOT, 1),
                    rect: square(-r / 3.0, -r / 3.0, r / 1.5, r / 1.5),
                    radius: px(r / 3.0),
                    fill: ink,
                });
            }
            Some(Dot::Condition) => {
                out.push(disc(red));
                for (sub, y) in [(1, -2.0), (2, 1.0)] {
                    out.push(Prim::Quad {
                        id: piece_id(name, row, DOT, sub),
                        rect: square(-r + 2.0, y * r / 5.0, 2.0 * r - 4.0, 1.5),
                        radius: 0.0,
                        fill: ground,
                    });
                }
            }
            Some(Dot::Log) => out.push(Prim::Path {
                id: piece_id(name, row, DOT, 0),
                path: shape(&[
                    (0.0, -r - 1.0),
                    (r + 1.0, 0.0),
                    (0.0, r + 1.0),
                    (-r - 1.0, 0.0),
                ]),
                fill: red,
            }),
        }
        for p in out {
            self.push_content(p);
        }
    }
}
