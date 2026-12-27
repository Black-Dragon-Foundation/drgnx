//! A translucent token fills with its alpha (the tints of the look: `warn-tint`, `accent-tint`, the selection). test-pattern:
//! the real compose over a known opaque background, the colour from the dark theme's own token, one pixel read at the
//! middle of the quad; the expected pixel is worked out from the token's channels with the straight-alpha formula.
use glitnir::atlas::Atlases;
use glitnir::geom::Rect;
use glitnir::prim::{Prim, Target, compose};
use kvardi::Px;
use mot::{Theme, Token};

const W: i32 = 16;
const H: i32 = 16;

fn dark() -> Theme {
    Theme::builtin()
        .into_iter()
        .find(|t| t.name() == "dark")
        .expect("the dark theme")
}

/// The pixel at the middle of a quad of TINT over the opaque BG, composed as the live window composes it.
fn middle(tint: Token, bg: Token) -> u32 {
    let theme = dark();
    let mut px = vec![theme.colour(bg).to_argb(); (W * H) as usize];
    let prims = [Prim::Quad {
        id: 1,
        rect: Rect::new(Px(0), Px(0), Px(W), Px(H)),
        radius: 0.0,
        fill: theme.colour(tint).to_argb(),
    }];
    let mut t = Target {
        px: &mut px,
        w: W,
        h: H,
        stride: W as usize,
        origin: (0, 0),
    };
    let clip = Rect::new(Px(0), Px(0), Px(W), Px(H));
    compose(&prims, &mut Atlases::default(), clip, &mut t);
    px[(H / 2 * W + W / 2) as usize]
}

/// Each channel of TINT over BG with the straight-alpha rule: `c * a + bg * (1 - a)`, rounded.
fn blended(tint: Token, bg: Token) -> [u32; 3] {
    let theme = dark();
    let (c, b) = (theme.colour(tint), theme.colour(bg));
    let mix = |s: u8, d: u8| {
        let a = f64::from(c.a) / 255.0;
        (f64::from(s) * a + f64::from(d) * (1.0 - a)).round() as u32
    };
    [mix(c.r, b.r), mix(c.g, b.g), mix(c.b, b.b)]
}

#[test]
fn a_translucent_token_fill_is_blended_with_what_is_under_it() {
    for tint in [Token::WarnTint, Token::AccentTint, Token::InfoTint] {
        let got = middle(tint, Token::Editor);
        let (r, g, b) = ((got >> 16) & 0xff, (got >> 8) & 0xff, got & 0xff);
        let want = blended(tint, Token::Editor);
        for (name, have, expect) in [
            ("red", r, want[0]),
            ("green", g, want[1]),
            ("blue", b, want[2]),
        ] {
            assert!(
                have.abs_diff(expect) <= 1,
                "{tint:?}: the {name} channel is {have}, the blend is {expect}"
            );
        }
        assert_eq!(
            got >> 24,
            0xff,
            "{tint:?}: the pixel over an opaque background is opaque"
        );
    }
}
