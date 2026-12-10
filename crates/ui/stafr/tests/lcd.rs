//! Text quality (`stafr::lcd`): where a run gets LCD masks and in which subpixel order, and the LCD masks themselves.
//! test-pattern: pure (the check image's fonts for the masks).

use glitnir::atlas::{AtlasKind, Atlases};
use kvardi::Scale;
use stafr::lcd::{Antialias, Mode, Order, Place, Subpixel, TextQuality, apply, mode};
use stafr::{FontSettings, Fonts, LineCache, Role};

/// The LCD masks of "Wm" in ORDER: each glyph's texels (`0x00RRGGBB`), the run's glyphs of the LCD atlas only.
fn lcd_masks(b: &saman::Blocking, order: Order) -> Vec<Vec<(u32, u32, u32)>> {
    let fonts = Fonts::open(&FontSettings::default()).expect("the fonts");
    let mut cache = LineCache::new(64);
    let mut run = (*cache.get(b, &fonts, Role::Ui, "Wm", None, &Scale::default())).clone();
    apply(&mut run, Mode::Lcd(order));
    let mut at = Atlases::default();
    let mut out = Vec::new();
    for g in run.glyphs.iter().filter(|g| g.kind == AtlasKind::Lcd) {
        stafr::rasterise(&fonts, g.key, &mut at).expect("rasterised");
        let s = at.lcd.get(&g.key).expect("an LCD mask in the LCD atlas");
        let mut texels = Vec::new();
        for y in 0..s.h {
            for x in 0..s.w {
                texels.push(at.lcd.texel(&s, x, y).rgb());
            }
        }
        out.push(texels);
    }
    out
}

#[test]
fn an_lcd_run_rasterises_per_channel_masks() {
    saman::entry(|b2| {
        let rgb = lcd_masks(b2, Order::Rgb);
        assert_eq!(rgb.len(), 2, "both glyphs get LCD masks");
        // an edge of a stem covers its subpixels unequally: the channels differ there
        assert!(
            rgb.iter().flatten().any(|(r, g, b)| r != g || g != b),
            "no texel covers its subpixels unequally"
        );
        // BGR is the same coverage with red and blue swapped
        let bgr = lcd_masks(b2, Order::Bgr);
        let swapped: Vec<Vec<(u32, u32, u32)>> = rgb
            .iter()
            .map(|m| m.iter().map(|&(r, g, b)| (b, g, r)).collect())
            .collect();
        assert_eq!(bgr, swapped);
    })
    .unwrap();
}

fn rgb_panel() -> Place {
    Place {
        subpixel: Subpixel::HorizontalRgb,
        rotated: false,
        opaque: true,
        gpu_transformed: false,
        macos: false,
    }
}

#[test]
fn lcd_only_on_opaque_layers() {
    let q = TextQuality::default();
    assert_eq!(mode(&q, &rgb_panel()), Mode::Lcd(Order::Rgb));
    let translucent = Place {
        opaque: false,
        ..rgb_panel()
    };
    assert_eq!(mode(&q, &translucent), Mode::Grey);
    // asked for, LCD still needs the colour beneath
    let lcd = TextQuality {
        antialias: Antialias::Lcd,
        ..q
    };
    assert_eq!(mode(&lcd, &translucent), Mode::Grey);
    let moved = Place {
        gpu_transformed: true,
        ..rgb_panel()
    };
    assert_eq!(mode(&q, &moved), Mode::Grey, "a layer the GPU transforms");
    let grey = TextQuality {
        antialias: Antialias::Grey,
        ..q
    };
    assert_eq!(mode(&grey, &rgb_panel()), Mode::Grey);
}

#[test]
fn a_rotated_output_turns_lcd_off() {
    let q = TextQuality::default();
    let rotated = Place {
        rotated: true,
        ..rgb_panel()
    };
    assert_eq!(mode(&q, &rotated), Mode::Grey);
    // even an order set by hand: the panel's subpixels no longer run along the text
    let set = TextQuality {
        lcd_order: Some(Order::Rgb),
        ..q
    };
    assert_eq!(mode(&set, &rotated), Mode::Grey);
}

#[test]
fn subpixel_order_follows_the_output() {
    let q = TextQuality::default();
    for (s, want) in [
        (Subpixel::HorizontalRgb, Mode::Lcd(Order::Rgb)),
        (Subpixel::HorizontalBgr, Mode::Lcd(Order::Bgr)),
        (Subpixel::VerticalRgb, Mode::Lcd(Order::VRgb)),
        (Subpixel::VerticalBgr, Mode::Lcd(Order::VBgr)),
        (Subpixel::None, Mode::Grey),
        (Subpixel::Unknown, Mode::Grey),
    ] {
        let p = Place {
            subpixel: s,
            ..rgb_panel()
        };
        assert_eq!(mode(&q, &p), want, "{s:?}");
    }
    // `text.lcd-order` names it for an output that says nothing
    let set = TextQuality {
        lcd_order: Some(Order::Bgr),
        ..q
    };
    let unknown = Place {
        subpixel: Subpixel::Unknown,
        ..rgb_panel()
    };
    assert_eq!(mode(&set, &unknown), Mode::Lcd(Order::Bgr));
    // macOS: grey unless asked for
    let mac = Place {
        macos: true,
        ..rgb_panel()
    };
    assert_eq!(mode(&q, &mac), Mode::Grey);
}
