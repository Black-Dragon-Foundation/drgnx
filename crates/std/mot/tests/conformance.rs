//! The ui-kit standard's conformance test: every token has a value in every theme, a theme file is checked, and the colour
//! as a number (docs/develop/standards/ui-kit.md). The live switch is tested in skipan.

use kvardi::Lp;
use mot::{Kind, Rgba, Theme, Token};

#[test]
fn every_token_has_a_value_in_every_theme() {
    let themes = Theme::builtin();
    let names: Vec<&str> = themes.iter().map(Theme::name).collect();
    assert_eq!(names, ["dark", "light", "high-contrast"]);
    assert!(Token::ALL.len() > 60);
    for t in &themes {
        for &tok in Token::ALL {
            assert!(t.has(tok), "{} has no value for {}", t.name(), tok.name());
            match tok.kind() {
                // a metric is a length: none is zero or negative
                Kind::Metric => assert!(t.metric(tok) > Lp(0.0), "{} {}", t.name(), tok.name()),
                // a colour has its own value (the theme's `has` above), read as an Rgba
                Kind::Colour => assert_eq!(t.colour(tok), t.colour(tok)),
            }
        }
    }
}

#[test]
fn only_high_contrast_has_rings_in_the_items_own_colour() {
    let themes = Theme::builtin();
    let rings: Vec<(&str, bool)> = themes
        .iter()
        .map(|t| (t.name(), t.current_rings()))
        .collect();
    assert_eq!(
        rings,
        [("dark", false), ("light", false), ("high-contrast", true)]
    );
    // the fact is a fixed word: another value is an error, not a silent "off"
    let theme = |rings: &str| {
        let text = include_str!("../themes/dark.toml").replacen(
            "name = \"dark\"",
            &format!("name = \"dark\"\nrings = \"{rings}\""),
            1,
        );
        Theme::parse(&text)
    };
    assert!(theme("current").expect("current").current_rings());
    assert!(!theme("none").expect("none").current_rings());
    assert!(theme("sometimes").is_err());
}

#[test]
fn the_look_is_in_the_themes() {
    let dark = &Theme::builtin()[0];
    assert_eq!(dark.colour(Token::Gap), Rgba::new(0x0a, 0x0b, 0x0d, 255));
    assert_eq!(dark.colour(Token::Accent), Rgba::new(0x7a, 0xa5, 0xff, 255));
    // the overlay is translucent: 0.90 of 255
    assert_eq!(dark.colour(Token::Overlay).a, 230);
    assert_eq!(dark.metric(Token::Row), Lp(26.0));
    assert_eq!(dark.metric(Token::RCard), Lp(10.0));
    // high contrast has no tints
    let hc = &Theme::builtin()[2];
    assert_eq!(hc.colour(Token::OkTint).a, 0);
    assert_eq!(Token::SelQuiet.name(), "sel-quiet");
}

#[test]
fn every_theme_has_the_three_shadows_of_the_look() {
    // look.css: --sh-card, --sh-pop, --sh-modal (a ring and a blurred drop each)
    let shadows = [
        (
            Token::ShCard,
            Token::ShCardRing,
            Token::ShCardY,
            Token::ShCardBlur,
        ),
        (
            Token::ShPop,
            Token::ShPopRing,
            Token::ShPopY,
            Token::ShPopBlur,
        ),
        (
            Token::ShModal,
            Token::ShModalRing,
            Token::ShModalY,
            Token::ShModalBlur,
        ),
    ];
    let themes = Theme::builtin();
    for t in &themes {
        for (drop, ring, y, blur) in shadows {
            for tok in [drop, ring, y, blur] {
                assert!(t.has(tok), "{} has no {}", t.name(), tok.name());
            }
        }
        assert!(
            t.has(Token::ShRingW) && t.has(Token::ShModalRingW),
            "{}",
            t.name()
        );
    }
    // dark: the card's drop is 0 1px 3px at 45 %, the modal's 0 16px 48px at 50 %
    let dark = &themes[0];
    assert_eq!(dark.colour(Token::ShCard).a, 115);
    assert_eq!(dark.metric(Token::ShCardY), Lp(1.0));
    assert_eq!(dark.metric(Token::ShCardBlur), Lp(3.0));
    assert_eq!(dark.colour(Token::ShModal).a, 128);
    assert_eq!(dark.metric(Token::ShModalY), Lp(16.0));
    assert_eq!(dark.metric(Token::ShModalBlur), Lp(48.0));
    // light: the same lengths, a blue-black at lower strength
    let light = &themes[1];
    assert_eq!(light.colour(Token::ShModal), Rgba::new(0, 0, 6, 0x38));
    assert!(light.colour(Token::ShModal).a < dark.colour(Token::ShModal).a);
    // high contrast: rings only, 1 px, and 2 px for a modal; the drops are clear
    let hc = &themes[2];
    assert_eq!(hc.colour(Token::ShModal).a, 0);
    assert_eq!(
        hc.colour(Token::ShCardRing),
        Rgba::new(0x8c, 0x90, 0x9a, 255)
    );
    assert_eq!(hc.metric(Token::ShModalRingW), Lp(2.0));
}

#[test]
fn a_theme_that_is_wrong_is_refused_with_the_reason() {
    let ok = include_str!("../themes/dark.toml");
    let refused = |text: &str, why: &str| {
        let e = Theme::parse(text).expect_err(why);
        assert_eq!(e.kind(), villa::Kind::Invalid, "{why}");
        let said = format!("{} {}", e.message(), e.detail().unwrap_or(""));
        assert!(said.contains(why), "{said}");
    };
    // a token the table does not have
    refused(&ok.replace("\ngap = ", "\ngapp = "), "gapp");
    // a token left out: it is named
    refused(&ok.replace("row = 26\n", ""), "row");
    // a colour token twice, a metric token twice
    refused(
        &ok.replace(
            "gap = \"#0a0b0d\"\n",
            "gap = \"#0a0b0d\"\ngap = \"#000000\"\n",
        ),
        "duplicate",
    );
    refused(
        &ok.replace("row = 26\n", "row = 26\nrow = 27\n"),
        "duplicate",
    );
    // a colour that is a number, a metric that is a colour
    refused(
        &ok.replace("gap = \"#0a0b0d\"", "gap = 5"),
        "must give it as",
    );
    refused(
        &ok.replace("row = 26", "row = \"#000000\""),
        "must give it as a number",
    );
    // a bad colour
    refused(&ok.replace("#0a0b0d", "#0a0b0"), "not a colour");
    refused(&ok.replace("#0a0b0d", "red"), "not a colour");
    // no name, unreadable text
    refused(&ok.replace("name = \"dark\"\n", ""), "name");
    refused(
        "schema = 1\nname = \"x\"\n[tokens]\ngap = ",
        "could not be read",
    );
}

#[test]
fn a_theme_of_another_schema_or_with_a_key_of_its_own_is_refused() {
    let ok = include_str!("../themes/dark.toml");
    for (text, why) in [
        (ok.replace("schema = 1", "schema = 2"), "schema"),
        (ok.replace("schema = 1", "schema = 1\nextra = 1"), "extra"),
    ] {
        let e = Theme::parse(&text).expect_err(why);
        assert_eq!(e.kind(), villa::Kind::Invalid, "{why}");
        let said = format!("{} {}", e.message(), e.detail().unwrap_or(""));
        assert!(said.contains(why), "{said}");
    }
}

#[test]
fn a_theme_file_loads_from_disk() {
    saman::entry(|b| {
        let sb = raun::Sandbox::new();
        let path = sb.home().join("mine.toml");
        eitri::replace_file(b, &path, include_str!("../themes/light.toml").as_bytes())
            .expect("written");
        let t = Theme::load(b, &path).expect("loads");
        assert_eq!(t.name(), "light");
        assert_eq!(t.colour(Token::Editor), Rgba::new(255, 255, 255, 255));
        let e = Theme::load(b, &sb.home().join("none.toml")).expect_err("missing");
        assert_eq!(e.kind(), villa::Kind::Io);
    })
    .unwrap();
}

#[test]
fn a_colour_as_the_argb_number_glitnir_takes() {
    // Glitnir's colours are premultiplied (its `Prim` doc): each channel is scaled by the alpha, rounded
    assert_eq!(
        mot::Rgba::new(0x12, 0x34, 0x56, 0x78).to_argb(),
        0x7808_1828
    );
    // an opaque colour is as it is, a clear one is nothing
    assert_eq!(mot::Rgba::new(0x12, 0x34, 0x56, 255).to_argb(), 0xff12_3456);
    assert_eq!(mot::Rgba::new(0, 0, 0, 255).to_argb(), 0xff00_0000);
    assert_eq!(mot::Rgba::new(0xff, 0xff, 0xff, 0).to_argb(), 0);
    assert_eq!(
        mot::Rgba::parse("#80ff0010").unwrap().to_argb(),
        0x1008_1000
    );
}
