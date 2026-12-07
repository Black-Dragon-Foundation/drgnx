//! Display items: each placed block's `glitnir` prims, with stable ids `(instance, part, sub)`. A card is its shadow,
//! its surface and its ring; a text is one run; a button is its surface and its label or icon; a field is its ring and
//! its value (or its hint). Placing walks the laid-out blocks from each root, so the items come in drawing order; a
//! card and a list clip what is inside them.

use glitnir::atlas::Atlases;
use glitnir::frames::{HAIRLINE, premultiplied};
use glitnir::geom::Rect;
use glitnir::prim::Prim;
use kvardi::{Lp, Scale};
use mot::{Theme, Token};
use stafr::{Fonts, LineCache, Role as TextRole};

use crate::block::{BlockId, Kind, Tree};
use crate::form::Level;
use crate::layout::pass::{ICON, PAD, text_style};
use crate::layout::{Layout, LpRect, Placed};

/// One placing walk: it fills the layout's places and gives the items.
pub(crate) struct Emit<'a> {
    pub tree: &'a Tree,
    pub lay: &'a mut Layout,
    pub fonts: &'a Fonts,
    pub cache: &'a mut LineCache,
    pub atlases: &'a mut Atlases,
    pub theme: &'a Theme,
    pub scale: &'a Scale,
    /// The content layer's items.
    pub out: Vec<Prim>,
    /// Each overlay card's items, in drawing order: a floating layer each (`crate::layers`).
    pub floats: Vec<(BlockId, Vec<Prim>)>,
    /// The float the walk is inside, else `None` (the content layer).
    pub into: Option<usize>,
}

impl Emit<'_> {
    /// Item P into the layer the walk is in.
    fn push(&mut self, p: Prim) {
        match self.into.and_then(|i| self.floats.get_mut(i)) {
            Some((_, f)) => f.push(p),
            None => self.out.push(p),
        }
    }
    /// Place B at (X, Y) (logical px) and its children under it; CLIP is what an item of it may show in (device px).
    pub fn place(&mut self, b: BlockId, x: f32, y: f32, clip: Rect) -> villa::Result<()> {
        let Some(en) = self.lay.cache.get(&b) else {
            return Ok(());
        };
        let (size, kids, baseline, content) =
            (en.size, en.kids.clone(), en.baseline, en.content.clone());
        let rect = LpRect::new(Lp(x), Lp(y), Lp(size.0), Lp(size.1));
        self.lay.placed.insert(
            b,
            Placed {
                rect,
                baseline: baseline.map(|v| Lp(y + v)),
            },
        );
        let px = rect.to_px(self.scale);
        let tree = self.tree;
        let kind = tree.get(b).map(|n| &n.kind);
        // an overlay card and what is inside it are a floating layer of their own (one inside it stays in it)
        let outer = self.into;
        if outer.is_none() && matches!(kind, Some(Kind::Card(Level::Overlay))) {
            self.floats.push((b, Vec::new()));
            self.into = Some(self.floats.len() - 1);
        }
        if !px.intersect(&clip).is_empty() {
            self.items(b, px, clip, content.as_deref().unwrap_or(""))?;
        }
        let inner = match kind {
            Some(Kind::Card(_) | Kind::Each { windowed: true, .. }) => px.intersect(&clip),
            _ => clip,
        };
        for (k, off) in kids {
            if let Some((dx, dy)) = off {
                self.place(k, x + dx, y + dy, inner)?;
            }
        }
        self.into = outer;
        Ok(())
    }

    /// Block B's items at R (device px), inside CLIP; TEXT is what it shows.
    fn items(&mut self, b: BlockId, r: Rect, clip: Rect, text: &str) -> villa::Result<()> {
        let tree = self.tree;
        let Some(n) = tree.get(b) else {
            return Ok(());
        };
        let (t, s) = (self.theme, self.scale);
        let name = n.key;
        match &n.kind {
            Kind::Card(level) => {
                let (radius, shadow, blur, fall, ring) = match level {
                    Level::Overlay => (
                        Token::RPop,
                        Token::ShPop,
                        Token::ShPopBlur,
                        Token::ShPopY,
                        Token::ShPopRing,
                    ),
                    _ => (
                        Token::RCard,
                        Token::ShCard,
                        Token::ShCardBlur,
                        Token::ShCardY,
                        Token::ShCardRing,
                    ),
                };
                let radius = t.metric(radius).to_px_f32(s);
                let raised = *level != Level::InBuffer;
                if raised {
                    self.push(Prim::Shadow {
                        id: name.item(0),
                        rect: r,
                        radius,
                        blur: t.metric(blur).to_px_f32(s),
                        offset: (0.0, t.metric(fall).to_px_f32(s)),
                        spread: 0.0,
                        argb: premultiplied(t.colour(shadow)),
                    });
                }
                self.push(Prim::Quad {
                    id: name.item(1),
                    rect: r,
                    radius,
                    fill: t.colour(level.surface()).to_argb(),
                });
                if raised {
                    self.push(Prim::Ring {
                        id: name.item(2),
                        rect: r,
                        radius,
                        width: hairline(s),
                        argb: premultiplied(t.colour(ring)),
                    });
                }
            }
            Kind::Text { heading, .. } => {
                let style = text_style(n.mods.style, *heading);
                self.text(name.item(0), style, text, r, clip, 0)?;
            }
            Kind::Icon(_) => self.icon(name.item(0), text, r, Token::Subtle),
            Kind::Button { icon, .. } => {
                self.push(Prim::Quad {
                    id: name.item(0),
                    rect: r,
                    radius: t.metric(Token::RBtn).to_px_f32(s),
                    fill: t.colour(Token::Raised).to_argb(),
                });
                match icon {
                    Some(i) => self.icon(name.item(1), i.0, r, Token::Fg),
                    None => {
                        let pad = Lp(PAD).to_px(s).0;
                        self.text(name.item(1), (TextRole::Ui, Token::Fg), text, r, clip, pad)?;
                    }
                }
            }
            Kind::Input { .. } => {
                self.push(Prim::Ring {
                    id: name.item(0),
                    rect: r,
                    radius: t.metric(Token::RBtn).to_px_f32(s),
                    width: hairline(s),
                    argb: t.colour(Token::Border).to_argb(),
                });
                let pad = Lp(PAD / 2.0).to_px(s).0;
                match n.mods.hint.as_deref() {
                    Some(hint) if text.is_empty() => {
                        let muted = (TextRole::Ui, Token::Muted);
                        self.text(name.item(1), muted, hint, r, clip, pad)?;
                    }
                    _ => self.text(name.item(1), (TextRole::Ui, Token::Fg), text, r, clip, pad)?,
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// TEXT in ROLE and COLOUR as item ID: from INSET past R's left edge, centred in R's height by the font's ascent
    /// and descent, clipped to R inside CLIP. Its glyphs go into the atlases.
    fn text(
        &mut self,
        id: u64,
        (role, colour): (TextRole, Token),
        text: &str,
        r: Rect,
        clip: Rect,
        inset: i32,
    ) -> villa::Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let run = self.cache.get(self.fonts, role, text, None, self.scale);
        for g in &run.glyphs {
            stafr::rasterise(self.fonts, g.key, self.atlases)?;
        }
        if let Some(e) = run.ellipsis {
            stafr::rasterise(self.fonts, e.key, self.atlases)?;
        }
        let m = self.fonts.metrics(role, self.scale);
        let mut run = (*run).clone();
        run.x = r.x + inset;
        run.baseline = r.y + (r.h + m.ascent.0 - m.descent.0) / 2;
        run.color = premultiplied(self.theme.colour(colour));
        run.clip = r.intersect(&clip);
        self.push(Prim::Text { id, run });
        Ok(())
    }

    /// Icon NAME as item ID, centred in R, tinted with COLOUR.
    fn icon(&mut self, id: u64, name: &str, r: Rect, colour: Token) {
        let size = Lp(ICON).to_px(self.scale).0.max(1);
        let key = glitnir::icon::key(
            name,
            u32::try_from(size).unwrap_or(1),
            self.scale.effective(),
        );
        if !glitnir::icon::ensure(self.atlases, &key) {
            return;
        }
        self.push(Prim::Sprite {
            id,
            at: (r.x + (r.w - size) / 2, r.y + (r.h - size) / 2),
            key,
            tint: premultiplied(self.theme.colour(colour)),
        });
    }
}

/// A hairline at S: one logical px, at least one device px.
fn hairline(s: &Scale) -> u32 {
    u32::try_from(HAIRLINE.to_px(s).0.max(1)).unwrap_or(1)
}
