//! The text stack: fallback, colour glyphs, language, live settings and the layer rule. The rows need the fonts the
//! check image carries (DejaVu, Noto CJK, Noto Color Emoji): a missing font fails them, as it must.
//! test-pattern: shape a string, read the glyph keys and the atlases.

use glitnir::atlas::{AtlasKind, Atlases};
use kvardi::{Px, Scale};
use stafr::{FontSettings, Fonts, LineCache, Role, RoleFont, advance, glyph_of, rasterise, shape};
use std::collections::BTreeSet;
use std::sync::Arc;

fn scale(output: f32) -> Scale {
    Scale {
        output,
        ..Scale::default()
    }
}

/// The settings the rows use: DejaVu for both the interface and code, sizes of the look.
fn dejavu() -> FontSettings {
    let mut s = FontSettings::default();
    s.set(Role::Ui, RoleFont::new("DejaVu Sans", 13.0, 400, 18.0));
    s.set(
        Role::Code,
        RoleFont::new("DejaVu Sans Mono", 13.5, 400, 21.0),
    );
    s
}

fn fonts() -> Fonts {
    Fonts::open(&dejavu()).unwrap()
}

/// The page-title role of the look (the page `h1`: 20 px, weight 650, a 28 px line) and its setting keys.
#[test]
fn the_display_role_is_the_looks_page_title() {
    let f = FontSettings::default();
    let d = f.get(Role::Display);
    assert_eq!((d.size.0, d.weight, d.line_height.0), (20.0, 650, 28.0));
    assert_eq!(Role::Display.name(), "display");
    // the other roles keep their places: the first eight are as before
    assert_eq!(f.get(Role::Heading).size.0, 15.0);
    assert_eq!(f.get(Role::Title).size.0, 13.0);
    assert!(Role::ALL.contains(&Role::Display));
}

// Proves: the sizes of the Clipboard's picture, each a setting of its own; and the italic of the code in a list follows its
// setting, as the one of the code in a file does.
#[test]
fn the_roles_of_the_clipboard_have_the_sizes_of_its_picture() {
    let mut f = FontSettings::default();
    for (role, name, want) in [
        (Role::Group, "group", (12.0, 600, 16.0)),
        (Role::Tag, "tag", (10.5, 600, 16.0)),
        (Role::State, "state", (14.0, 600, 20.0)),
        (Role::UiMedium, "ui-medium", (13.0, 500, 18.0)),
        (Role::Time, "time", (11.5, 400, 16.0)),
        (Role::Sign, "sign", (9.0, 700, 12.0)),
        (Role::Field, "field", (15.0, 400, 22.0)),
    ] {
        let got = f.get(role);
        let got = (got.size.0, got.weight, got.line_height.0);
        assert_eq!((role.name(), got), (name, want));
        assert!(Role::ALL.contains(&role), "{name} has no setting");
    }
    let code = f.get(Role::Code).clone();
    f.set(
        Role::ListCode,
        RoleFont::new("DejaVu Sans Mono", 11.0, 500, 17.0),
    );
    let want = RoleFont {
        italic: true,
        ..f.get(Role::ListCode).clone()
    };
    assert_eq!(f.get(Role::ListCodeItalic), &want);
    let want = RoleFont {
        weight: 600,
        ..code.clone()
    };
    assert_eq!(f.get(Role::CodeStrong), &want);
    let want = RoleFont {
        italic: true,
        ..code
    };
    assert_eq!(f.get(Role::CodeItalic), &want);
}

#[test]
fn no_notdef_over_the_2000_codepoint_set() {
    saman::entry(|b| {
        let f = fonts();
        let s = scale(1.0);
        // 900 CJK ideographs, 500 emoji and pictographs, 600 arrows, maths, technical and dingbat symbols: those some
        // installed font covers
        let set: Vec<char> = (0x4E00..0x4E00 + 900)
            .chain(0x1F300..0x1F300 + 500)
            .chain(0x2190..0x2190 + 600)
            .filter_map(char::from_u32)
            .filter(|c| f.covers(*c))
            .collect();
        assert!(
            set.len() > 1000,
            "only {} codepoints are covered",
            set.len()
        );
        let mut notdef = Vec::new();
        for c in set {
            let run = shape(b, &f, Role::Ui, &c.to_string(), None, &s);
            if run.glyphs.is_empty() || run.glyphs.iter().any(|g| glyph_of(&g.key) == 0) {
                notdef.push(format!("U+{:04X}", c as u32));
            }
        }
        assert!(
            notdef.is_empty(),
            "{} .notdef: {:?}",
            notdef.len(),
            &notdef[..notdef.len().min(10)]
        );
    })
    .unwrap();
}

#[test]
fn colour_emoji_paints_colr_v1_layers() {
    saman::entry(|b2| {
        let f = fonts();
        let run = shape(b2, &f, Role::Ui, "\u{1F600}", None, &scale(2.0));
        assert_eq!(run.glyphs.len(), 1, "{run:?}");
        let g = run.glyphs[0];
        assert_eq!(
            g.kind,
            AtlasKind::Bgra,
            "a colour glyph goes to the colour atlas"
        );
        let mut at = Atlases::default();
        rasterise(&f, g.key, &mut at).unwrap();
        let slot = at
            .bgra
            .get(&g.key)
            .expect("the glyph is in the colour atlas");
        assert!(slot.w > 8 && slot.h > 8, "{slot:?}");
        // the opaque colours, each channel in 8 steps: a face has its skin, its eyes and its mouth; one flat colour (a
        // monochrome glyph) has one
        let (mut colours, mut saturated) = (BTreeSet::new(), 0);
        for y in 0..slot.h {
            for x in 0..slot.w {
                let p = at.bgra.texel(&slot, x, y);
                let a = (p >> 24) & 0xff;
                if a < 200 {
                    continue;
                }
                // un-premultiplied channels
                let c = |s: u32| ((p >> s) & 0xff) * 255 / a;
                let (r, gr, b) = (c(16), c(8), c(0));
                colours.insert((r >> 5, gr >> 5, b >> 5));
                if r.max(gr).max(b) - r.min(gr).min(b) >= 60 {
                    saturated += 1;
                }
            }
        }
        assert!(colours.len() >= 4, "{} colours: {colours:?}", colours.len());
        assert!(saturated > 20, "only {saturated} saturated pixels");
    })
    .unwrap();
}

#[test]
fn han_follows_the_language_tag() {
    saman::entry(|b| {
        let f = fonts();
        let s = scale(1.0);
        let face = |lang: &str| {
            let run = shape(b, &f, Role::Ui, "\u{76F4}", Some(lang), &s);
            assert_eq!(run.glyphs.len(), 1);
            f.family_of(run.glyphs[0].key.font).unwrap_or_default()
        };
        let (ja, sc) = (face("ja"), face("zh-Hans"));
        assert!(ja.contains("JP"), "ja drew with {ja}");
        assert!(sc.contains("SC"), "zh-Hans drew with {sc}");
    })
    .unwrap();
}

/// A comment is italic, and a Chinese font has no italic letters: they are drawn slanted, in the room of the upright ones.
#[test]
fn a_letter_whose_font_has_no_italic_is_slanted() {
    saman::entry(|b| {
        let f = fonts();
        let s = scale(2.0);
        let mut at = Atlases::default();
        let mut drawn = |role| {
            let run = shape(b, &f, role, "\u{4E2D}", Some("zh-Hans"), &s);
            let g = run.glyphs[0];
            rasterise(&f, g.key, &mut at).unwrap();
            let slot = at.a8.get(&g.key).expect("the letter is in the atlas");
            (glyph_of(&g.key), g.adv, slot.w, slot.h)
        };
        let (upright, slanted) = (drawn(Role::Code), drawn(Role::CodeItalic));
        assert_eq!((upright.0, upright.1), (slanted.0, slanted.1));
        // a letter leans by a fifth of its height
        assert!(slanted.2 >= upright.2 + 3, "{upright:?} {slanted:?}");
        assert!(
            slanted.3.abs_diff(upright.3) <= 1,
            "{upright:?} {slanted:?}"
        );
    })
    .unwrap();
}

/// A compare view shows two slashes as two, as the text pane does.
#[test]
fn the_lines_of_a_compare_view_join_no_signs() {
    saman::entry(|b| {
        let f = Fonts::open(&FontSettings::default()).unwrap();
        let ids = |role, text: &str| -> Vec<u32> {
            let run = shape(b, &f, role, text, None, &scale(1.0));
            run.glyphs.iter().map(|g| glyph_of(&g.key)).collect()
        };
        let one = ids(Role::Compare, "/")[0];
        assert_eq!(ids(Role::Compare, "//"), [one, one]);
        let role = f.settings().get(Role::Compare);
        assert_eq!((role.size.0, role.line_height.0), (12.5, 21.0));
    })
    .unwrap();
}

#[test]
fn code_draws_the_two_characters_of_an_arrow() {
    saman::entry(|b| {
        let mut set = FontSettings::default();
        // the code font in a role that joins letters: the test sees that the font has the arrow
        set.set(Role::Ui, set.get(Role::ListCode).clone());
        let f = Fonts::open(&set).unwrap();
        let ids = |r: Role, text: &str| -> Vec<u32> {
            let run = shape(b, &f, r, text, None, &scale(1.0));
            run.glyphs.iter().map(|g| glyph_of(&g.key)).collect()
        };
        let two = [ids(Role::Ui, "-"), ids(Role::Ui, ">")].concat();
        assert_ne!(ids(Role::Ui, "->"), two, "the font joins no arrow");
        for r in [Role::Code, Role::ListCode] {
            assert_eq!(ids(r, "->"), two, "{r:?}");
        }
    })
    .unwrap();
}

// Proves: times below one another are as wide as each other, in the font of the small text, which has other digits.
#[test]
fn the_digits_of_a_column_have_one_width() {
    saman::entry(|b| {
        let mut set = FontSettings::default();
        let f = Fonts::open(&set).unwrap();
        let wide = |r: Role, text: &str| advance(b, &f, r, text, None, &scale(1.0));
        assert_ne!(wide(Role::Small, "14:11"), wide(Role::Small, "20:08"));
        assert_eq!(wide(Role::Digits, "14:11"), wide(Role::Digits, "20:08"));
        // it follows the setting of the small text
        let font = RoleFont::new("DejaVu Sans", 9.0, 400, 12.0);
        set.set(Role::Small, font.clone());
        assert_eq!(set.get(Role::Digits), &font);
    })
    .unwrap();
}

#[test]
fn a_font_setting_change_reshapes_at_once() {
    saman::entry(|b2| {
        let mut f = fonts();
        let s = scale(1.0);
        let mut cache = LineCache::new(64);
        let a = cache.get(b2, &f, Role::Code, "hello world", None, &s);
        let b = cache.get(b2, &f, Role::Code, "hello world", None, &s);
        assert!(Arc::ptr_eq(&a, &b), "the second ask was shaped again");
        assert_eq!(cache.misses(), 1);
        assert!(!a.glyphs.is_empty());
        let mut changed = dejavu();
        changed.set(Role::Code, RoleFont::new("DejaVu Sans", 13.5, 400, 21.0));
        assert_eq!(f.apply(&changed), 1, "a change is a new generation");
        let c = cache.get(b2, &f, Role::Code, "hello world", None, &s);
        assert!(!Arc::ptr_eq(&a, &c), "an old generation's line was served");
        assert_eq!(cache.misses(), 2);
        assert_ne!(
            a.width(),
            c.width(),
            "the proportional face has other advances"
        );
        // the same settings again are no change
        assert_eq!(f.apply(&changed), 1);
    })
    .unwrap();
}

#[test]
fn advances_are_fractional_and_sum_like_the_spike() {
    saman::entry(|b| {
        let f = fonts();
        // DejaVu Sans Mono's advance is 1233 of 2048 units: 24 characters at 13.5 px (scale 1) and at 27 px (scale 2)
        let em = 1233.0_f32 / 2048.0;
        for (output, size) in [(1.0_f32, 13.5_f32), (2.0, 27.0)] {
            let w = advance(
                b,
                &f,
                Role::Code,
                "Extensions drgnx-area.el",
                None,
                &scale(output),
            );
            let want = 24.0 * em * size;
            assert!((w - want).abs() < 0.05, "{w} against {want} at {output}");
            // and it is no whole number of pixels: the run keeps the fraction
            assert!((w - w.round()).abs() > 0.01 || output > 1.5);
        }
    })
    .unwrap();
}

// Proves: the room of a text holds all of its last letter, whose pen stands between two pixels.
#[test]
fn the_room_of_a_text_holds_its_last_letter() {
    saman::entry(|b| {
        let f = fonts();
        let mut cache = LineCache::new(64);
        let mut short = 0;
        for output in [1.0, 1.25, 2.0] {
            let s = scale(output);
            for text in ["git keeps it", "Back to the list", "gateway.rs", "All"] {
                let wide = advance(b, &f, Role::Ui, text, None, &s);
                let run = cache.get(b, &f, Role::Ui, text, None, &s);
                let room = cache.room(b, &f, Role::Ui, text, &s);
                assert!(room as f32 >= wide - 0.02, "{text}: {room} for {wide}");
                assert!((room as f32) < wide + 1.5, "{text}: {room} for {wide}");
                short += i32::from(run.width() < room);
            }
        }
        assert!(short > 0, "no text shows the fault");
        assert_eq!(cache.room(b, &f, Role::Ui, "", &scale(1.0)), 0);
    })
    .unwrap();
}
#[test]
fn a_new_generation_gives_new_font_ids() {
    saman::entry(|b| {
        let mut f = fonts();
        let s = scale(1.0);
        let ids = |f: &Fonts| -> BTreeSet<u32> {
            shape(b, f, Role::Ui, "Ab \u{76F4}", Some("ja"), &s)
                .glyphs
                .iter()
                .map(|g| g.key.font)
                .collect()
        };
        let before = ids(&f);
        assert!(!before.is_empty());
        // even a change of size only makes every face a new one
        let mut bigger = dejavu();
        bigger.set(Role::Ui, RoleFont::new("DejaVu Sans", 14.0, 400, 18.0));
        f.apply(&bigger);
        let after = ids(&f);
        assert!(!after.is_empty());
        assert!(
            before.is_disjoint(&after),
            "{before:?} and {after:?} share a font id"
        );
    })
    .unwrap();
}

#[test]
fn metrics_are_in_device_pixels() {
    saman::entry(|b| {
        let f = fonts();
        let one = f.metrics(b, Role::Code, &scale(1.0));
        let two = f.metrics(b, Role::Code, &scale(2.0));
        assert_eq!(one.line_height, Px(21));
        assert_eq!(two.line_height, Px(42));
        assert!(one.ascent > Px(8) && one.ascent < Px(21), "{one:?}");
        assert!(one.descent > Px(0), "{one:?}");
        assert!(two.ascent.0 >= 2 * one.ascent.0 - 1);
    })
    .unwrap();
}

/// The names under `[dependencies]` and `[dev-dependencies]` of the manifest at PATH.
fn deps_of(b: &saman::Blocking, path: &std::path::Path) -> BTreeSet<String> {
    let text = eitri::read_string(b, path, 1 << 20).unwrap();
    let v: toml::Value = toml::from_str(&text).unwrap();
    ["dependencies", "dev-dependencies", "build-dependencies"]
        .iter()
        .filter_map(|k| v.get(*k).and_then(toml::Value::as_table))
        .flat_map(|t| t.keys().cloned())
        .collect()
}

#[test]
fn stafr_takes_no_editor_dependency() {
    saman::entry(|b2| {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let banned = ["skipan", "runstav", "smidja", "toml_edit"];
        let deps = deps_of(b2, &root.join("Cargo.toml"));
        for b in banned {
            assert!(!deps.contains(b), "stafr depends on {b}");
        }
        // and the standards table says so, so that `cargo xtask standards` fails the build that adds one
        let table = eitri::read_string(b2, &root.join("../../../standards.toml"), 1 << 22).unwrap();
        let v: toml::Value = toml::from_str(&table).unwrap();
        let layers = v["layer"].as_array().unwrap();
        let rows: Vec<&toml::Value> = layers
            .iter()
            .filter(|l| l["crate"].as_str() == Some("stafr"))
            .collect();
        let forbidden: BTreeSet<&str> = rows
            .iter()
            .filter_map(|l| l["may_not_depend"].as_array())
            .flatten()
            .filter_map(toml::Value::as_str)
            .collect();
        for b in banned {
            assert!(forbidden.contains(b), "no layer row keeps stafr off {b}");
        }
        assert!(
            v["crates"]["stafr"]["clean"].as_bool() == Some(true),
            "stafr is not marked clean"
        );
    })
    .unwrap();
}
