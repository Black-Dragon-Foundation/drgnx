//! The items of the controls that the kit draws whole, and of a button's words with its key.

use std::borrow::Cow;
use std::sync::Arc;

use glitnir::geom::Rect;
use glitnir::path::Path;
use glitnir::prim::Prim;
use kvardi::{Lp, Px};
use mot::Token;
use stafr::Role as TextRole;

use super::{Emit, Placed, hairline, weaker};
use crate::block::{BlockId, BlockName, Node};
use crate::control::{Control, Dot};
use crate::kit::{State, size};
use crate::layout::text::ellipsize;

/// How strong the key of a button is beside its words, of 255: the least part (0.9) with which the key of each button reads
/// on each ground of a button with 4.5:1.
const KEY_INK: u32 = 230;

/// The line of a key's cap at R, as item ID: LINE px wide, and twice that below.
pub(super) fn cap_line(id: u64, r: Rect, radius: f32, line: u32, argb: u32) -> Prim {
    let line = line as f32;
    Prim::Path {
        id,
        path: Arc::new(Path::frame(r, radius, line, 2.0 * line)),
        fill: argb,
    }
}

impl Emit<'_> {
    /// The control WHAT, block B named NAME, at R; OFF: it is disabled.
    pub(super) fn control(
        &mut self,
        b: BlockId,
        name: BlockName,
        what: Control,
        r: Rect,
        off: bool,
    ) {
        let s = self.scale;
        let line = hairline(s);
        let hovered = !off && self.hover == Some(b);
        match what {
            Control::Choice => {
                let round = Lp(size::CHOICE_ROUND).to_px_f32(s);
                self.surface(name.item(3), r, round, Token::Gap);
                self.edge(name.item(4), r, round, line, Token::BorderSubtle);
            }
            Control::Part(on) => {
                let round = Lp(size::CHOICE_PART_ROUND).to_px_f32(s);
                if on {
                    self.raised(name, r, round);
                } else if hovered {
                    self.surface(name.item(7), r, round, Token::Hover);
                }
                // the choice has the keys, and they are on its part that is on
                let focused = on
                    && self.above(b, |n, id| {
                        n.mods.control == Some(Control::Choice)
                            && (self.focus == Some(id) || n.mods.shows == Some(State::Focus))
                    });
                if focused {
                    self.edge(name.item(8), r, round, 2 * line, Token::Focus);
                } else if on && self.theme.current_rings() {
                    self.edge(name.item(4), r, round, line, Token::BorderStrong);
                }
            }
            Control::Switch(on) => {
                let round = r.h as f32 / 2.0;
                let ink = match (off, on) {
                    (true, _) => Token::Disabled,
                    (false, true) => Token::OnAccent,
                    (false, false) => Token::Subtle,
                };
                let filled = on && !off;
                if filled {
                    self.surface(name.item(3), r, round, Token::AccentFill);
                } else {
                    if hovered {
                        self.surface(name.item(7), r, round, Token::Hover);
                    }
                    let wide = Lp(size::SWITCH_RING).to_px(s).0.max(1);
                    let wide = u32::try_from(wide).unwrap_or(1);
                    self.edge(name.item(4), r, round, wide, ink);
                }
                let (knob, room) = (Lp(size::KNOB).to_px(s).0, Lp(size::KNOB_ROOM).to_px(s).0);
                let x = if on {
                    r.x + r.w - room - knob
                } else {
                    r.x + room
                };
                let at = Rect::new(Px(x), Px(r.y + (r.h - knob) / 2), Px(knob), Px(knob));
                self.surface(name.item(23), at, knob as f32 / 2.0, ink);
                let shown = self.tree.get(b).and_then(|n| n.mods.shows);
                if self.focus == Some(b) || shown == Some(State::Focus) {
                    self.edge(name.item(9), r, round, 3 * line, Token::Editor);
                    self.edge(name.item(10), r, round, 2 * line, Token::Focus);
                }
            }
            Control::Mark(on) | Control::Check(on) => {
                let round = Lp(size::MARK_ROUND).to_px_f32(s);
                if on {
                    // a mark is a little larger than its empty box, in the same place
                    let more = match what {
                        Control::Mark(_) => Lp(size::MARK_MORE).to_px(s).0,
                        _ => 0,
                    };
                    let (x, y) = (Px(r.x - more), Px(r.y - more));
                    let rect = Rect::new(x, y, Px(r.w + 2 * more), Px(r.h + 2 * more));
                    self.surface(name.item(3), rect, round, Token::AccentFill);
                    // the fill of a check is near the tint of the row with the keys: a line parts the two
                    if matches!(what, Control::Check(_)) && self.selected_under(b) {
                        self.edge(name.item(4), rect, round, line, Token::Fg);
                    }
                } else {
                    let ink = if self.selected_under(b) || hovered {
                        Token::Fg
                    } else {
                        Token::Subtle
                    };
                    let wide = Lp(size::SWITCH_RING).to_px(s).0.max(1);
                    let wide = u32::try_from(wide).unwrap_or(1);
                    self.edge(name.item(4), r, round, wide, ink);
                }
            }
            Control::Radio(on) => {
                let round = r.h as f32 / 2.0;
                let wide = Lp(size::SWITCH_RING).to_px(s).0.max(1);
                let wide = u32::try_from(wide).unwrap_or(1);
                if on {
                    self.surface(name.item(3), r, round, Token::AccentFill);
                    let dot = r.w / 3;
                    let (x, y) = (Px(r.x + (r.w - dot) / 2), Px(r.y + (r.h - dot) / 2));
                    let at = Rect::new(x, y, Px(dot), Px(dot));
                    self.surface(name.item(23), at, dot as f32 / 2.0, Token::OnAccent);
                } else {
                    let ink = if off { Token::Disabled } else { Token::Subtle };
                    self.edge(name.item(4), r, round, wide, ink);
                }
            }
            Control::Disc(colour) => {
                self.surface(name.item(3), r, r.h as f32 / 2.0, colour);
            }
            Control::Dot(dot) => {
                let round = r.h as f32 / 2.0;
                let fill = match dot {
                    Dot::Runs => Token::Accent,
                    Dot::Done => Token::Ok,
                    Dot::NeedsYou => Token::Attention,
                    Dot::Waits => Token::Subtle,
                    Dot::Failed => Token::Error,
                    Dot::Off => {
                        let wide = Lp(size::SWITCH_RING).to_px(s).0.max(1);
                        let wide = u32::try_from(wide).unwrap_or(1);
                        self.edge(name.item(4), r, round, wide, Token::Subtle);
                        return;
                    }
                };
                if dot == Dot::Runs {
                    let halo = Lp(size::HALO).to_px(s).0;
                    let out = Rect::new(
                        Px(r.x - halo),
                        Px(r.y - halo),
                        Px(r.w + 2 * halo),
                        Px(r.h + 2 * halo),
                    );
                    let wide = u32::try_from(halo).unwrap_or(1);
                    self.edge(
                        name.item(10),
                        out,
                        round + halo as f32,
                        wide,
                        Token::AccentTint,
                    );
                }
                self.surface(name.item(3), r, round, fill);
            }
        }
    }

    /// The number WORDS on the upper corner of the icon button named NAME at R.
    pub(super) fn badge(
        &mut self,
        b: &saman::Blocking,
        name: BlockName,
        words: &str,
        at: Placed,
    ) -> villa::Result<()> {
        let s = self.scale;
        let px = |lp: f32| Lp(lp).to_px(s).0;
        let text = self
            .cache
            .get(b, self.fonts, TextRole::Sign, words, None, s)
            .width();
        let (high, out) = (px(size::BADGE), px(size::BADGE_OUT));
        let wide = (text + 2 * px(size::BADGE_PAD)).max(high);
        let r = Rect::new(
            Px(at.r.x + at.r.w + out - wide),
            Px(at.r.y - out),
            Px(wide),
            Px(high),
        );
        self.surface(name.item(11), r, high as f32 / 2.0, Token::Attention);
        let place = Placed { r, clip: at.clip };
        let style = (TextRole::Sign, Token::Editor);
        self.text(b, name.item(17), style, words, place, (wide - text) / 2)
    }

    /// The surface of the part that is on: a small card in its choice.
    fn raised(&mut self, name: BlockName, r: Rect, radius: f32) {
        let (t, s) = (self.theme, self.scale);
        self.push(Prim::Shadow {
            id: name.item(0),
            rect: r,
            radius,
            blur: t.metric(Token::ShCardBlur).to_px_f32(s),
            offset: (0.0, t.metric(Token::ShCardY).to_px_f32(s)),
            spread: 0.0,
            argb: t.colour(Token::ShCard).to_argb(),
        });
        self.surface(name.item(3), r, radius, Token::Raised);
        // the card's hairline lies outside it; high contrast has a ring inside in its place
        if !t.current_rings() {
            let line = hairline(s) as i32;
            let out = Rect::new(
                Px(r.x - line),
                Px(r.y - line),
                Px(r.w + 2 * line),
                Px(r.h + 2 * line),
            );
            let round = radius + line as f32;
            self.edge(name.item(2), out, round, hairline(s), Token::ShCardRing);
        }
    }

    fn surface(&mut self, id: u64, rect: Rect, radius: f32, fill: Token) {
        let fill = self.theme.colour(fill).to_argb();
        self.push(Prim::Quad {
            id,
            rect,
            radius,
            fill,
        });
    }

    fn edge(&mut self, id: u64, rect: Rect, radius: f32, width: u32, colour: Token) {
        let argb = self.theme.colour(colour).to_argb();
        self.push(Prim::Ring {
            id,
            rect,
            radius,
            width,
            argb,
        });
    }

    /// The words TEXT of the button N in FG, and its key as a cap at its end. The words give way to the key.
    pub(super) fn button_words(
        &mut self,
        b: &saman::Blocking,
        n: &Node,
        fg: Token,
        text: &str,
        at: Placed,
    ) -> villa::Result<()> {
        let s = self.scale;
        let r = at.r;
        let (role, pad) = crate::kit::button_text(&n.mods);
        let pad = Lp(pad).to_px(s).0;
        let key = n.mods.keycap.as_deref().map(|key| {
            let words = self.cache.room(b, self.fonts, TextRole::Caption, key, s);
            (key, words + 2 * Lp(size::KEY_PAD).to_px(s).0)
        });
        let taken = key.map_or(0, |(_, wide)| wide + Lp(size::BUTTON_KEY_GAP).to_px(s).0);
        let lead = n
            .mods
            .lead
            .map_or(0, |_| Lp(size::CHEVRON + size::TREE_GAP).to_px(s).0);
        if let Some(icon) = n.mods.lead {
            let side = Lp(size::CHEVRON).to_px(s).0;
            let place = Rect::new(Px(r.x + pad), Px(r.y), Px(side), Px(r.h));
            self.icon(n.key.item(21), icon.0, size::CHEVRON, place, fg);
        }
        let room = r.w - 2 * pad - taken - lead;
        let wide = self.cache.get(b, self.fonts, role, text, None, s).width();
        let words = if n.mods.cut && wide > room + 1 {
            Cow::Owned(ellipsize(b, self.fonts, role, text, room, s))
        } else {
            Cow::Borrowed(text)
        };
        let start = pad + lead;
        self.text(b, n.key.item(1), (role, fg), &words, at, start)?;
        let Some((key, wide)) = key else {
            return Ok(());
        };
        let high = if n.mods.small {
            size::KEY_SMALL
        } else {
            size::KEY
        };
        let high = Lp(high).to_px(s).0;
        let cap = Rect::new(
            Px(r.x + r.w - pad - wide),
            Px(r.y + (r.h - high) / 2),
            Px(wide),
            Px(high),
        );
        // the look's key in a button is in the button's own ink: as strong as the words on a main button, whose surface
        // would take the contrast of a weak one, and weaker on another one; high contrast has no weak ink
        let ink = if n.mods.primary || self.theme.current_rings() {
            self.ink(fg)
        } else {
            weaker(self.ink(fg), KEY_INK)
        };
        let radius = self.theme.metric(Token::RChip).to_px_f32(s);
        self.push(cap_line(n.key.item(20), cap, radius, hairline(s), ink));
        let inset = Lp(size::KEY_PAD).to_px(s).0;
        let place = Placed {
            r: cap,
            clip: at.clip,
        };
        let style = (TextRole::Caption, fg);
        if let Some(Prim::Text { id, mut run }) =
            self.text_prim(b, n.key.item(22), style, key, place, inset)?
        {
            run.color = ink;
            self.push(Prim::Text { id, run });
        }
        Ok(())
    }
}
