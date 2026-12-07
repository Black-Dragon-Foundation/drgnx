//! Text quality (`stafr::lcd`): where a run gets LCD masks and in which subpixel order.
//! test-pattern: pure.

use stafr::lcd::{Antialias, Mode, Order, Place, Subpixel, TextQuality, mode};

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
