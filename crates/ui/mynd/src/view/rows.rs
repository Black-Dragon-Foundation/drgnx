//! A view's items: the visible rows (plus overscan) from the display map, each with its background decorations under
//! its text (inset and rounded, the look's highlight rule) in the content layer; the caret, the other writers' bars and
//! their name tags on the view's overlay layer, so a blink or a cursor move never re-rasters text.

use std::collections::HashMap;

use glitnir::decor::{self, Label};
use glitnir::frames::premultiplied;
use glitnir::geom::Rect;
use glitnir::prim::Prim;
use kvardi::{Lp, Px};
use mot::Token;
use skjal::{Docs, View};
use skra::WriterId;
use skuggsja::{DisplayCfg, DisplayMap, NoHighlights, Window, layout_visible};
use stafr::Role;
use tafl::AnyObj;
use vefr::Buffer;

use super::deco::Range;
use super::{Deco, Drawn, Pane, Source, Texts};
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
    (1 << 63)
        | ((u64::from(name.instance.0) & 0xffff) << 47)
        | ((u64::from(name.part) & 0xffff) << 31)
        | ((row & 0x1fff_ffff) << 2)
        | (sub & 3)
}

/// One background range of a view: what it is drawn as, its chars, its colour, and its object (a presented item's).
struct Back {
    deco: Deco,
    from: usize,
    to: usize,
    colour: Token,
    obj: Option<AnyObj>,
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
        let (name, src) = (n.key, vk.src);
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
            Source::View(v) => self.view_rows(b2, name, v.key(), Placed { r, clip }, vin, float)?,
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

    /// Row text TEXT as item ID in its row ROW_R (device px), clipped to CLIP.
    fn row_text(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        text: &str,
        row_r: Rect,
        clip: Rect,
    ) -> villa::Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let run = self
            .cache
            .get(b, self.fonts, Role::Code, text, None, self.scale);
        for g in &run.glyphs {
            stafr::rasterise(self.fonts, g.key, self.atlases)?;
        }
        let m = self.fonts.metrics(b, Role::Code, self.scale);
        let mut run = (*run).clone();
        run.x = row_r.x;
        run.baseline = row_r.y + (row_r.h + m.ascent.0 - m.descent.0) / 2;
        run.color = premultiplied(self.theme.colour(Token::Fg));
        run.clip = row_r.intersect(&clip);
        self.push_content(Prim::Text { id, run });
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
        name: BlockName,
        pane: tafl::Key,
        Placed { r, clip }: Placed,
        vin: &ViewIn,
        float: usize,
    ) -> villa::Result<Drawn> {
        let s = self.scale;
        let eff = s.effective();
        let lh = self.code_lh(b);
        let cell_px = self
            .cache
            .get(b, self.fonts, Role::Code, "0", None, s)
            .width() as f32;
        let cfg = DisplayCfg {
            tab_width: TAB,
            width: Lp(r.w as f32 / eff),
            cell: Lp(cell_px / eff),
        };
        // one read of the store for the whole view: its buffer and its cursors (no IO, nothing waits under it)
        let store = self.text.store.clone();
        let st = store.state();
        let Texts { panes, names, .. } = &mut *self.text;
        let (me, names) = (st.me, &*names);
        let Some(p) = panes.get_mut(&pane) else {
            return Ok(Drawn::default());
        };
        let view = st.view(p.n)?;
        let buf = st.docs.get(view.doc)?.buffer();
        let caret = view
            .cursors
            .get(me, buf)
            .ok()
            .and_then(|v| v.first().map(|s| s.head));
        sync_map(p, buf, view, cfg, caret)?;
        let p = &*p;
        let Some(map) = p.map.as_ref() else {
            return Ok(Drawn::default());
        };
        let win = Window {
            scroll: &view.scroll,
            height: Lp(r.h as f32 / eff),
            scale: s,
        };
        let vis = layout_visible(b, map, buf, &win, self.fonts, self.cache, &NoHighlights)?;
        let top = map.row_of_line(view.scroll.top_line);
        let y_of = |row: u64| r.y + (row as i64 - top as i64) as i32 * lh;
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
        let cell = |col: u32| (col as f32 * cell_px).round() as i32;
        let inset = Lp(1.0).to_px(s).0;
        let radius = self.theme.metric(Token::RChip).to_px_f32(s);
        let mut drawn = Drawn::default();
        let mut quads: Vec<Prim> = Vec::new();
        for bk in &backs {
            let (a, z) = (map.to_display(buf, bk.from), map.to_display(buf, bk.to));
            for row in a.row..=z.row {
                if !shown(row) {
                    continue;
                }
                let x0 = if row == a.row { cell(a.col) } else { 0 };
                let x1 = if row == z.row { cell(z.col) } else { r.w };
                if x1 <= x0 && bk.deco != Deco::CurrentLine && bk.deco != Deco::Link {
                    continue;
                }
                let (x0, x1) = if bk.deco == Deco::CurrentLine
                    || bk.deco == Deco::Link
                    || bk.deco == Deco::Added
                    || bk.deco == Deco::Removed
                {
                    (0, r.w)
                } else {
                    (x0, x1)
                };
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
                quads.push(q);
            }
        }
        // the caret and the others' bars, with their tags (layer-local anchors over the view's rectangle)
        let mut overlay: Vec<Prim> = Vec::new();
        let mut anchors: Vec<decor::Anchor> = Vec::new();
        let mut tag_of: HashMap<u64, (String, Token)> = HashMap::new();
        let others: Vec<WriterId> = writers.iter().copied().filter(|w| *w != me).collect();
        let bar_w = Lp(2.0).to_px(s).0.max(1);
        for (w, head) in &carets {
            let at = map.to_display(buf, *head);
            if !shown(at.row) {
                continue;
            }
            let bar = Rect::new(Px(r.x + cell(at.col)), Px(y_of(at.row)), Px(bar_w), Px(lh));
            if *w == me {
                if vin.focused && vin.blink {
                    overlay.push(Prim::Quad {
                        id: row_id(name, at.row, 2),
                        rect: bar.intersect(&clip),
                        radius: 0.0,
                        fill: self.theme.colour(Token::Accent).to_argb(),
                    });
                    drawn.caret = Some(self_lp(bar, eff));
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
                    anchors.push(decor::Anchor {
                        glyph: Rect::new(Px(bar.x - r.x), Px(bar.y - r.y), Px(cell(1)), Px(lh)),
                        clip: Rect::new(Px(0), Px(0), Px(r.w), Px(r.h)),
                        sprite: key,
                        row_top: 0,
                    });
                }
            }
        }
        // the rows' text (only the rows in the view are kept as drawn)
        let mut texts: Vec<(u64, String, Rect)> = Vec::new();
        for (line, _) in &vis.lines {
            if !shown(line.row) {
                continue;
            }
            let row_r = Rect::new(Px(r.x), Px(y_of(line.row)), Px(r.w), Px(lh));
            texts.push((line.row, line.text.clone(), row_r));
        }
        for q in quads {
            self.push_content(q);
        }
        for (row, text, row_r) in &texts {
            self.row_text(b, row_id(name, *row, 1), text, *row_r, r.intersect(&clip))?;
            drawn.rows.push((*row, text.clone(), self_lp(*row_r, eff)));
        }
        for p in overlay {
            self.push_float(float, p);
        }
        let tags = TagSet {
            anchors: &anchors,
            tag_of: &tag_of,
        };
        self.tags(b, name, r, tags, float, &mut drawn)?;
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
            run.color = premultiplied(self.theme.colour(Token::OnAccent));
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
                let text = buf.slice(chars);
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
                fill: self.theme.colour(Token::SelQuiet).to_argb(),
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
fn sync_map(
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
