//! The window's base layer (`glitnir::frames`): cards with the look's radius, gap, hairline and shadow, at scale 1 and 2.
//! test-pattern: render a row of three cards on the gap and read the pixels the look's numbers name.

use glitnir::atlas::Atlases;
use glitnir::frames::{build, gap_px, tile_row};
use glitnir::geom::Rect;
use glitnir::prim::{Prim, Target, compose};
use kvardi::{Lp, Px, Scale};
use mot::{Theme, Token};

const BODY_LP: (i32, i32) = (600, 300);

fn theme(name: &str) -> Theme {
    Theme::builtin()
        .into_iter()
        .find(|t| t.name() == name)
        .unwrap()
}

fn scale(output: f32) -> Scale {
    Scale {
        output,
        ..Scale::default()
    }
}

/// Three cards in a body of 600 by 300 logical px: a fixed one, one that takes the rest, a fixed one.
fn cards(s: &Scale) -> (Rect, Vec<(u64, Rect)>) {
    let body = Rect::new(
        Px(0),
        Px(0),
        Lp(BODY_LP.0 as f32).to_px(s),
        Lp(BODY_LP.1 as f32).to_px(s),
    );
    let rects = tile_row(body, &[Some(Lp(100.0)), None, Some(Lp(150.0))], s);
    (body, (1..).zip(rects).collect())
}

fn render(prims: &[Prim], body: Rect, bg: u32) -> Vec<u32> {
    let mut px = vec![bg; (body.w * body.h) as usize];
    let mut t = Target {
        px: &mut px,
        w: body.w,
        h: body.h,
        stride: body.w as usize,
        origin: (0, 0),
    };
    compose(prims, &mut Atlases::default(), body, &mut t);
    px
}

fn at(px: &[u32], body: Rect, x: i32, y: i32) -> u32 {
    px[(y * body.w + x) as usize]
}

/// An unfocused card's edge pixel in T: the `sh-card-ring` colour (premultiplied) source-over the card's surface.
fn ring_on_panel(t: &Theme) -> u32 {
    let ring = t.colour(Token::ShCardRing).to_argb();
    let a = ring >> 24;
    let premul = |sh: u32| ((((ring >> sh) & 0xff) * a + 127) / 255) << sh;
    let ring = (a << 24) | premul(16) | premul(8) | premul(0);
    glitnir::prim::over(t.colour(Token::Panel).to_argb(), ring, 255)
}

#[test]
fn cards_have_radius_10_gap_6_and_a_hairline() {
    let dark = theme("dark");
    let argb = |t: Token| dark.colour(t).to_argb();
    for output in [1.0_f32, 2.0] {
        let s = scale(output);
        let k = output as i32;
        let (body, cards) = cards(&s);
        let rects: Vec<Rect> = cards.iter().map(|c| c.1).collect();
        // the gap: 6 logical px between cards and at both ends of the row
        assert_eq!(gap_px(&s), 6 * k);
        assert_eq!(rects[0].x, 6 * k);
        for pair in rects.windows(2) {
            assert_eq!(pair[1].x - (pair[0].x + pair[0].w), 6 * k, "{pair:?}");
        }
        let last = rects[2];
        assert_eq!(body.w - (last.x + last.w), 6 * k);
        assert_eq!(rects[0].w, 100 * k);
        assert_eq!(rects[2].w, 150 * k);
        let px = render(&build(&cards, None, &dark, &s), body, argb(Token::Gap));
        let c = rects[0];
        let (cx, cy) = (c.x + c.w / 2, c.y + 40 * k);
        // the surface is the panel colour; the hairline on its edge is the card ring's, one logical px wide
        assert_eq!(
            at(&px, body, cx, cy),
            argb(Token::Panel),
            "surface at {output}"
        );
        assert_eq!(
            at(&px, body, c.x, cy),
            ring_on_panel(&dark),
            "hairline at {output}"
        );
        assert_eq!(at(&px, body, c.x + k - 1, cy), ring_on_panel(&dark));
        assert_eq!(
            at(&px, body, c.x + k, cy),
            argb(Token::Panel),
            "wider than 1 lp at {output}"
        );
        // the gap between two cards shows the window's gap colour (the shadow's reach aside, it is darker or equal)
        let mid = c.x + c.w + 3 * k;
        let gap_px_colour = at(&px, body, mid, c.y + c.h / 2);
        assert_ne!(gap_px_colour, argb(Token::Panel));
        // the corner is rounded with the look's radius: outside the circle at the corner, inside it at 10 lp
        assert_ne!(at(&px, body, c.x, c.y), argb(Token::Panel));
        assert_ne!(
            at(&px, body, c.x + k, c.y + k),
            argb(Token::Panel),
            "corner pixel at {output}"
        );
        assert_eq!(
            at(&px, body, c.x + 10 * k, c.y + 10 * k),
            argb(Token::Panel)
        );
        // and the edge between the corners is straight: the surface starts one hairline in
        assert_eq!(at(&px, body, cx, c.y + k), argb(Token::Panel));
    }
}

#[test]
fn frame_ids_are_stable_across_rebuilds() {
    let dark = theme("dark");
    let ids = |s: &Scale, focused| -> Vec<u64> {
        let (_, cards) = cards(s);
        build(&cards, focused, &dark, s)
            .iter()
            .map(Prim::id)
            .collect()
    };
    let a = ids(&scale(1.0), None);
    assert_eq!(a.len(), 9);
    assert_eq!(a, ids(&scale(2.0), None), "a scale changed the ids");
    assert_eq!(a, ids(&scale(1.0), Some(2)), "the focus changed the ids");
    let mut sorted = a.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), a.len(), "two parts share an id");
}

#[test]
fn the_focused_card_has_the_focus_hairline() {
    let dark = theme("dark");
    let s = scale(1.0);
    let (body, cards) = cards(&s);
    let px = render(
        &build(&cards, Some(2), &dark, &s),
        body,
        dark.colour(Token::Gap).to_argb(),
    );
    let (a, b) = (cards[0].1, cards[1].1);
    let y = a.y + 40;
    assert_eq!(at(&px, body, a.x, y), ring_on_panel(&dark));
    assert_eq!(at(&px, body, b.x, y), dark.colour(Token::Focus).to_argb());
}

#[test]
fn theme_switch_redraws_the_frames_at_once() {
    let (dark, light) = (theme("dark"), theme("light"));
    let s = scale(1.0);
    let (body, cards) = cards(&s);
    let before = render(
        &build(&cards, None, &dark, &s),
        body,
        dark.colour(Token::Gap).to_argb(),
    );
    // the same prims, the other theme: no state carries over, so the next build is the whole change
    let after = render(
        &build(&cards, None, &light, &s),
        body,
        light.colour(Token::Gap).to_argb(),
    );
    let changed = before.iter().zip(&after).filter(|(a, b)| a != b).count();
    assert!(
        changed > (body.w * body.h) as usize / 2,
        "{changed} pixels changed"
    );
    let c = cards[0].1;
    assert_eq!(
        at(&after, body, c.x + c.w / 2, c.y + 40),
        light.colour(Token::Panel).to_argb()
    );
}

/// The look's card edge (`--sh-card`'s ring layer, `0 0 0 1px`) is the `sh-card-ring` token in every theme: in high
/// contrast a clear #8c909a, not the quiet divider. The ring is drawn source-over the card's surface.
#[test]
fn an_unfocused_cards_edge_is_the_looks_card_ring_in_every_theme() {
    let s = scale(1.0);
    let (body, cards) = cards(&s);
    for name in ["dark", "light", "high-contrast"] {
        let t = theme(name);
        let px = render(
            &build(&cards, None, &t, &s),
            body,
            t.colour(Token::Gap).to_argb(),
        );
        let c = cards[0].1;
        assert_eq!(
            at(&px, body, c.x, c.y + 40),
            ring_on_panel(&t),
            "{name}: the unfocused card's edge"
        );
    }
    let hc = theme("high-contrast");
    let px = render(
        &build(&cards, None, &hc, &s),
        body,
        hc.colour(Token::Gap).to_argb(),
    );
    assert_eq!(at(&px, body, cards[0].1.x, cards[0].1.y + 40), 0xff8c909a);
}

#[test]
fn the_window_frame_shadow_is_the_looks_modal_shadow_in_every_theme() {
    let rect = Rect::new(Px(8), Px(8), Px(400), Px(300));
    for output in [1.0_f32, 2.0] {
        let s = scale(output);
        let shadow = |name: &str| match glitnir::frames::window_shadow(9, rect, &theme(name), &s) {
            Prim::Shadow {
                blur, offset, argb, ..
            } => (blur, offset.1, argb >> 24),
            other => panic!("not a shadow: {other:?}"),
        };
        // dark: 0 16px 48px at 50 %, in device px; light: lighter; high contrast: clear
        assert_eq!(shadow("dark"), (48.0 * output, 16.0 * output, 128));
        assert_eq!(shadow("light").2, 0x38);
        assert_eq!(shadow("high-contrast").2, 0);
    }
}
