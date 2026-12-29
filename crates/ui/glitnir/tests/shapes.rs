//! The shapes are drawn the cheap way (rows for the inside, a calculation only for corners and edges), and their pixels
//! are those of the way that calculates every pixel.
//! test-pattern: `judge` is that slow way, kept here; the same list is composed by both and every pixel is compared. The
//! cost is held with the compose's own counts (`Work`), never with a clock.

use glitnir::atlas::*;
use glitnir::frames;
use glitnir::geom::Rect;
use glitnir::prim::{Axis, Prim, Target, Work, compose};
use glitnir::text::{Ellipsis, PlacedGlyph, TextRun};
use kvardi::{Px, Scale};
use mot::{Theme, Token};

const W: i32 = 96;
const H: i32 = 72;
/// The rows are longer than the target is wide, and the target does not start at 0: a shape must respect both.
const STRIDE: usize = 104;
const ORIGIN: (i32, i32) = (-7, 13);

/// What is under the shapes: two opaque colours and a translucent one, pixel by pixel.
const UNDER: [u32; 3] = [0xff20_2428, 0xffd0_c8c0, 0x8040_2010];
const OPAQUE: u32 = 0xff30_6090;
const TRANSLUCENT: u32 = 0x9020_4060;
const CLEAR: u32 = 0;
const SHADE: u32 = 0x7000_0000;
const TINTED_SHADE: u32 = 0xc010_0820;
const INK: u32 = 0xffe0_e0e0;

const ALL: Rect = Rect::new(Px(0), Px(0), Px(W), Px(H));
const SCALES: [f32; 3] = [1.0, 1.5, 2.0];

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new(Px(x), Px(y), Px(w), Px(h))
}

/// The slow way: every pixel of a shape is calculated.
mod judge {
    use glitnir::atlas::{AtlasKind, Atlases};
    use glitnir::geom::Rect;
    use glitnir::prim::{Axis, Prim, Target, over, over_lcd};
    use glitnir::text::TextRun;
    use kvardi::Px;

    fn tint(argb: u32, a: u32) -> u32 {
        let c = |s: u32| (((argb >> s) & 0xff) * a / 255) << s;
        c(24) | c(16) | c(8) | c(0)
    }

    fn rrect_dist(r: Rect, rad: f32, grow: f32, px: f32, py: f32) -> f32 {
        let (cx, cy) = (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0);
        let (hw, hh) = (r.w as f32 / 2.0 + grow, r.h as f32 / 2.0 + grow);
        let rad = (rad + grow).clamp(0.0, hw.min(hh).max(0.0));
        let qx = (px - cx).abs() - (hw - rad);
        let qy = (py - cy).abs() - (hh - rad);
        (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rad
    }

    fn rrect_cov(r: Rect, rad: f32, grow: f32, px: f32, py: f32) -> f32 {
        (0.5 - rrect_dist(r, rad, grow, px, py)).clamp(0.0, 1.0)
    }

    pub fn compose(prims: &[Prim], atlases: &mut Atlases, clip: Rect, t: &mut Target) {
        let view = Rect::new(Px(t.origin.0), Px(t.origin.1), Px(t.w), Px(t.h));
        let base = clip.intersect(&view);
        let mut stack: Vec<Rect> = Vec::new();
        let mut clip = base;
        for p in prims {
            match p {
                Prim::Clip { rect, .. } => {
                    stack.push(clip);
                    clip = clip.intersect(rect);
                }
                Prim::Unclip { .. } => clip = stack.pop().unwrap_or(base),
                Prim::Quad {
                    rect, radius, fill, ..
                } => fill_shape(t, clip, *rect, |x, y| {
                    let c = rrect_cov(*rect, *radius, 0.0, x, y);
                    tint(*fill, (c * 255.0).round() as u32)
                }),
                Prim::GradQuad {
                    rect,
                    radius,
                    axis,
                    stops,
                    ..
                } => fill_shape(t, clip, *rect, |x, y| {
                    let c = rrect_cov(*rect, *radius, 0.0, x, y);
                    let f = match axis {
                        Axis::H => (x - rect.x as f32) / rect.w.max(1) as f32,
                        Axis::V => (y - rect.y as f32) / rect.h.max(1) as f32,
                    };
                    let (p0, c0) = stops[0];
                    let (p1, c1) = stops[1];
                    let k = ((f - p0) / (p1 - p0).max(1e-6)).clamp(0.0, 1.0);
                    let lerp = |s: u32| {
                        let a = ((c0 >> s) & 0xff) as f32;
                        let b = ((c1 >> s) & 0xff) as f32;
                        ((a + (b - a) * k).round() as u32) << s
                    };
                    tint(
                        lerp(24) | lerp(16) | lerp(8) | lerp(0),
                        (c * 255.0).round() as u32,
                    )
                }),
                Prim::Ring {
                    rect,
                    radius,
                    width,
                    argb,
                    ..
                } => fill_shape(t, clip, *rect, |x, y| {
                    let outer = rrect_cov(*rect, *radius, 0.0, x, y);
                    let inner = rrect_cov(*rect, *radius, -(*width as f32), x, y);
                    tint(*argb, ((outer - inner).max(0.0) * 255.0).round() as u32)
                }),
                Prim::Shadow {
                    rect,
                    radius,
                    blur,
                    offset,
                    spread,
                    argb,
                    ..
                } => {
                    let sigma = (blur / 2.0).max(0.5);
                    let reach = (3.0 * sigma).ceil() as i32 + spread.ceil() as i32;
                    let r =
                        rect.translate(Px(offset.0.round() as i32), Px(offset.1.round() as i32));
                    let grown = Rect::new(
                        Px(r.x - reach),
                        Px(r.y - reach),
                        Px(r.w + 2 * reach),
                        Px(r.h + 2 * reach),
                    );
                    fill_shape(t, clip, grown, |x, y| {
                        let d = rrect_dist(r, *radius, *spread, x, y);
                        let v = 1.0 / (1.0 + (1.702 * d / sigma).exp());
                        tint(*argb, (v * 255.0).round() as u32)
                    })
                }
                Prim::Sprite {
                    at, key, tint: c, ..
                } => {
                    glitnir::icon::ensure(atlases, key);
                    if let Some(s) = atlases.a8.get(key) {
                        let r = Rect::new(Px(at.0), Px(at.1), Px(s.w as i32), Px(s.h as i32));
                        each_px(t, clip, r, |t, i, x, y| {
                            let cov = atlases.a8.texel(&s, (x - at.0) as u32, (y - at.1) as u32);
                            t.px[i] = over(t.px[i], *c, u32::from(cov));
                        });
                    }
                }
                Prim::Text { run, .. } => draw_run(run, atlases, clip, t),
                Prim::Path { path, fill, .. } => {
                    let r = glitnir::path::bounds(path).intersect(&clip);
                    if r.is_empty() {
                        continue;
                    }
                    let cov = glitnir::path::fill_coverage(path, r);
                    each_px(t, clip, r, |t, i, x, y| {
                        let c = cov[((y - r.y) * r.w + (x - r.x)) as usize];
                        t.px[i] = over(t.px[i], *fill, u32::from(c));
                    });
                }
            }
        }
    }

    fn each_px(
        t: &mut Target,
        clip: Rect,
        r: Rect,
        mut f: impl FnMut(&mut Target, usize, i32, i32),
    ) {
        let r = r.intersect(&clip);
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                let i = (y - t.origin.1) as usize * t.stride + (x - t.origin.0) as usize;
                f(t, i, x, y);
            }
        }
    }

    fn fill_shape(t: &mut Target, clip: Rect, r: Rect, shade: impl Fn(f32, f32) -> u32) {
        each_px(t, clip, r, |t, i, x, y| {
            let c = shade(x as f32 + 0.5, y as f32 + 0.5);
            t.px[i] = over(t.px[i], c, 255);
        });
    }

    fn draw_run(run: &TextRun, atlases: &mut Atlases, clip: Rect, t: &mut Target) {
        let clip = clip.intersect(&run.clip);
        for g in run.visible().iter() {
            let slot = match g.kind {
                AtlasKind::A8 => atlases.a8.get(&g.key),
                AtlasKind::Bgra => atlases.bgra.get(&g.key),
                AtlasKind::Lcd => atlases.lcd.get(&g.key),
            };
            let Some(s) = slot else { continue };
            let (gx, gy) = (run.x + g.x + s.bearing_x, run.baseline - s.bearing_y);
            let r = Rect::new(Px(gx), Px(gy), Px(s.w as i32), Px(s.h as i32));
            each_px(t, clip, r, |t, i, x, y| {
                let (u, v) = ((x - gx) as u32, (y - gy) as u32);
                t.px[i] = match g.kind {
                    AtlasKind::A8 => {
                        over(t.px[i], run.color, u32::from(atlases.a8.texel(&s, u, v)))
                    }
                    AtlasKind::Bgra => over(t.px[i], atlases.bgra.texel(&s, u, v), 255),
                    AtlasKind::Lcd => over_lcd(t.px[i], run.color, atlases.lcd.texel(&s, u, v).0),
                };
            });
        }
    }
}

fn canvas() -> Vec<u32> {
    (0..STRIDE * H as usize)
        .map(|i| UNDER[i % UNDER.len()])
        .collect()
}

fn target(px: &mut [u32]) -> Target<'_> {
    Target {
        px,
        w: W,
        h: H,
        stride: STRIDE,
        origin: ORIGIN,
    }
}

/// PRIMS (in the canvas's coordinates) composed inside CLIP: what it cost.
fn cost(prims: &[Prim], atlases: &mut Atlases, clip: Rect) -> Work {
    let mut px = canvas();
    compose(&placed(prims), atlases, moved(clip), &mut target(&mut px))
}

fn placed(prims: &[Prim]) -> Vec<Prim> {
    prims
        .iter()
        .map(|p| p.translated(ORIGIN.0, ORIGIN.1))
        .collect()
}

fn moved(r: Rect) -> Rect {
    r.translate(Px(ORIGIN.0), Px(ORIGIN.1))
}

/// PRIMS inside CLIP have the judge's pixels, all of the buffer compared.
fn same_in(prims: &[Prim], atlases: &mut Atlases, clip: Rect) {
    let (mut got, mut want) = (canvas(), canvas());
    let list = placed(prims);
    compose(&list, atlases, moved(clip), &mut target(&mut got));
    judge::compose(&list, atlases, moved(clip), &mut target(&mut want));
    if let Some(i) = (0..got.len()).find(|&i| got[i] != want[i]) {
        panic!(
            "pixel {}, {} is {:08x}, not {:08x}, inside {clip:?} of {prims:#?}",
            i % STRIDE,
            i / STRIDE,
            got[i],
            want[i]
        );
    }
}

/// [`same_in`] for the damage a frame can have: all, a part that cuts the corner, one row, one column, a block inside.
fn same(prims: &[Prim], atlases: &mut Atlases) {
    for clip in [
        ALL,
        rect(12, 10, 7, 6),
        rect(0, 30, W, 1),
        rect(33, 0, 1, H),
        rect(28, 22, 20, 20),
    ] {
        same_in(prims, atlases, clip);
    }
}

/// The rectangles a shape can have: large, odd, one pixel, smaller than two radii, past the canvas, thin, empty, and so
/// wide that a float's step is no longer small.
fn rects() -> [Rect; 9] {
    [
        rect(10, 8, 70, 50),
        rect(11, 9, 63, 47),
        rect(20, 20, 1, 1),
        rect(20, 20, 9, 5),
        rect(-15, -12, 60, 44),
        rect(30, -5, 3, 90),
        rect(40, 30, 0, 10),
        rect(-7_000, 3, 14_000, 40),
        rect(-10_000, 3, 20_000, 40),
    ]
}

/// F for each rectangle with each radius at each scale: none, a fraction, the card's, more than half of any side.
fn each_shape(mut f: impl FnMut(Rect, f32, f32)) {
    for s in SCALES {
        for radius in [0.0, 3.3 * s, 10.0 * s, 999.0] {
            for r in rects() {
                f(r, radius, s);
            }
        }
    }
}

#[test]
fn a_quad_has_the_same_pixels_as_before() {
    let mut a = Atlases::default();
    each_shape(|rect, radius, _| {
        for fill in [OPAQUE, TRANSLUCENT, CLEAR] {
            let quad = Prim::Quad {
                id: 1,
                rect,
                radius,
                fill,
            };
            same(&[quad], &mut a);
        }
    });
}

#[test]
fn a_gradient_has_the_same_pixels_as_before() {
    let mut a = Atlases::default();
    each_shape(|rect, radius, _| {
        for axis in [Axis::H, Axis::V] {
            for stops in [
                [(0.0, OPAQUE), (1.0, CLEAR)],
                [(0.2, OPAQUE), (0.7, INK)],
                [(0.5, TRANSLUCENT), (0.5, OPAQUE)],
            ] {
                let quad = Prim::GradQuad {
                    id: 1,
                    rect,
                    radius,
                    axis,
                    stops,
                };
                same(&[quad], &mut a);
            }
        }
    });
}

#[test]
fn a_ring_has_the_same_pixels_as_before() {
    let mut a = Atlases::default();
    each_shape(|rect, radius, s| {
        // none, the hairline, wider than a small corner, and so wide that nothing is left inside
        for width in [0, s.ceil() as u32, 5, 12, 40] {
            for argb in [OPAQUE, TRANSLUCENT] {
                let ring = Prim::Ring {
                    id: 1,
                    rect,
                    radius,
                    width,
                    argb,
                };
                same(&[ring], &mut a);
            }
        }
    });
}

#[test]
fn a_shadow_has_the_same_pixels_as_before() {
    let mut a = Atlases::default();
    each_shape(|rect, radius, s| {
        for (blur, spread, offset) in [
            (0.0, 0.0, (0.0, 0.0)),
            (12.0 * s, 0.0, (0.0, 3.4 * s)),
            (18.0 * s, -6.0, (-2.6, 5.0)),
            (6.0 * s, 4.0, (1.0, -2.0)),
        ] {
            let shadow = Prim::Shadow {
                id: 1,
                rect,
                radius,
                blur,
                offset,
                spread,
                argb: TINTED_SHADE,
            };
            // alone, below a card that hides it, and below one that it shines through
            same(std::slice::from_ref(&shadow), &mut a);
            for fill in [OPAQUE, TRANSLUCENT] {
                let card = Prim::Quad {
                    id: 2,
                    rect,
                    radius,
                    fill,
                };
                same(&[shadow.clone(), card], &mut a);
            }
        }
    });
}

#[test]
fn a_shadow_is_hidden_only_by_the_opaque_card_that_covers_it() {
    let mut a = Atlases::default();
    let r = rect(10, 8, 70, 50);
    let shadow = Prim::Shadow {
        id: 1,
        rect: r,
        radius: 10.0,
        blur: 12.0,
        offset: (0.0, 4.0),
        spread: 0.0,
        argb: SHADE,
    };
    let quad = |rect: Rect, radius: f32| Prim::Quad {
        id: 2,
        rect,
        radius,
        fill: OPAQUE,
    };
    // a smaller card, a rounder one, one elsewhere
    for card in [
        quad(rect(30, 25, 20, 9), 0.0),
        quad(r, 25.0),
        quad(rect(70, 50, 40, 40), 6.0),
    ] {
        same(&[shadow.clone(), card.clone()], &mut a);
        // the clip between the two lets the card cover a part only
        let cut = Prim::Clip {
            id: 3,
            rect: rect(0, 0, W, 30),
        };
        same(
            &[
                shadow.clone(),
                cut.clone(),
                card.clone(),
                Prim::Unclip { id: 4 },
            ],
            &mut a,
        );
        same(&[cut, shadow.clone(), card, Prim::Unclip { id: 4 }], &mut a);
    }
}

fn key(glyph: u32) -> GlyphId {
    GlyphId {
        font: 1,
        glyph,
        size_px: 13,
        scale120: 120,
    }
}

/// The atlases with one glyph of each kind that text has: 1 is grey, 2 has subpixels.
fn atlases() -> Atlases {
    let mut a = Atlases::default();
    let mask = |data: MaskData| Mask {
        w: 6,
        h: 9,
        bearing_x: 0,
        bearing_y: 7,
        data,
    };
    a.a8.get_or_insert(key(1), || {
        Some(mask(MaskData::A8((0..54).map(|i| i * 4).collect())))
    })
    .unwrap();
    a.lcd
        .get_or_insert(key(2), || {
            let texel = |i: u32| Lcd((i * 4) << 16 | (255 - i * 4) << 8 | (i * 2));
            Some(mask(MaskData::Lcd((0..54).map(texel).collect())))
        })
        .unwrap();
    a
}

/// N glyphs in a row whose line box is `CLIP`, the baseline 9 px down.
fn text(id: u64, clip: Rect, n: i32, kind: AtlasKind) -> Prim {
    let glyph = if kind == AtlasKind::Lcd { 2 } else { 1 };
    Prim::Text {
        id,
        run: TextRun {
            x: clip.x,
            baseline: clip.y + 9,
            glyphs: (0..n)
                .map(|i| PlacedGlyph {
                    key: key(glyph),
                    x: i * 7,
                    adv: 7,
                    kind,
                    cluster: 0,
                })
                .collect(),
            color: INK,
            clip,
            ellipsis: Some(Ellipsis {
                key: key(1),
                adv: 7,
                kind: AtlasKind::A8,
            }),
            masks: Default::default(),
        },
    }
}

/// The window as it is drawn, in every theme and scale: the gap, two cards, text on them, a menu's card over them, a
/// dialog's shadow, an icon.
#[test]
fn cards_with_text_have_the_same_pixels_as_before() {
    let mut a = atlases();
    for theme in Theme::builtin() {
        for output in SCALES {
            let s = Scale {
                output,
                ..Scale::default()
            };
            let mut prims = vec![frames::background(1, (W, H), &theme)];
            let cards = [(1, rect(4, 6, 38, 60)), (2, rect(48, 6, 60, 60))];
            prims.extend(frames::build(&cards, Some(2), &theme, &s));
            prims.push(text(20, rect(8, 12, 30, 12), 3, AtlasKind::Lcd));
            prims.push(text(21, rect(8, 26, 30, 12), 12, AtlasKind::Lcd));
            prims.push(text(22, rect(52, 12, 40, 12), 4, AtlasKind::A8));
            let menu = rect(24, 30, 50, 34);
            let radius = theme.metric(Token::RPop).to_px_f32(&s);
            prims.push(frames::window_shadow(30, menu, &theme, &s));
            prims.push(Prim::Shadow {
                id: 31,
                rect: menu,
                radius,
                blur: theme.metric(Token::ShPopBlur).to_px_f32(&s),
                offset: (0.0, theme.metric(Token::ShPopY).to_px_f32(&s)),
                spread: 0.0,
                argb: theme.colour(Token::ShPop).to_argb(),
            });
            prims.push(Prim::Quad {
                id: 32,
                rect: menu,
                radius,
                fill: theme.colour(Token::Panel).to_argb(),
            });
            prims.push(Prim::Ring {
                id: 33,
                rect: menu,
                radius,
                width: output.round() as u32,
                argb: theme.colour(Token::ShPopRing).to_argb(),
            });
            prims.push(Prim::Sprite {
                id: 34,
                at: (30, 40),
                key: glitnir::icon::key("minus", 16, 1.0),
                tint: INK,
            });
            same(&prims, &mut a);
        }
    }
}

/// A card of the look at scale 1, large enough to have an inside: its surface and its hairline.
fn card() -> (Rect, [Prim; 2]) {
    let r = rect(8, 8, 80, 56);
    let quad = Prim::Quad {
        id: 2,
        rect: r,
        radius: 10.0,
        fill: OPAQUE,
    };
    let ring = Prim::Ring {
        id: 3,
        rect: r,
        radius: 10.0,
        width: 1,
        argb: TRANSLUCENT,
    };
    (r, [quad, ring])
}

#[test]
fn a_card_calculates_only_its_corners_and_edges() {
    let (r, prims) = card();
    let work = cost(&prims, &mut Atlases::default(), ALL);
    // four corners of the radius and a pixel, for the surface and for the hairline
    let corners = 2 * 4 * 11 * 11;
    assert!(
        work.shape_px <= corners,
        "{} colours for a card of {} pixels, not {corners} at most",
        work.shape_px,
        r.area()
    );
}

#[test]
fn a_shadow_below_an_opaque_card_costs_nothing() {
    let (r, [quad, _]) = card();
    let shadow = Prim::Shadow {
        id: 1,
        rect: r,
        radius: 10.0,
        blur: 12.0,
        offset: (0.0, 4.0),
        spread: 0.0,
        argb: SHADE,
    };
    let prims = [shadow, quad];
    let mut a = Atlases::default();
    let below = cost(&prims, &mut a, rect(30, 30, 20, 20));
    assert_eq!(
        below.shape_px, 0,
        "the shadow was calculated under the card"
    );
    // beside the card the shadow has one value for each distance: a column's here
    let beside = cost(&prims, &mut a, rect(88, 30, 8, 20));
    assert!(
        beside.shape_px <= 8 + 20,
        "{} colours for 8 columns of a shadow's straight edge",
        beside.shape_px
    );
}

#[test]
fn an_item_outside_the_damage_is_not_visited() {
    let rows: Vec<Prim> = (0..12)
        .map(|i| Prim::Quad {
            id: i as u64,
            rect: rect(0, i * 6, W, 6),
            radius: 0.0,
            fill: OPAQUE,
        })
        .collect();
    let work = cost(&rows, &mut Atlases::default(), rect(0, 24, W, 6));
    assert_eq!(work.items, 1, "one row is damaged");
}

#[test]
fn a_run_outside_the_damage_asks_for_no_glyph() {
    let rows: Vec<Prim> = (0..5)
        .map(|i| text(i as u64, rect(0, i * 14, W, 14), 9, AtlasKind::Lcd))
        .collect();
    let mut a = atlases();
    assert_eq!(cost(&rows, &mut a, ALL).glyphs, 5 * 9);
    assert_eq!(cost(&rows, &mut a, rect(0, 28, W, 14)).glyphs, 9);
}
