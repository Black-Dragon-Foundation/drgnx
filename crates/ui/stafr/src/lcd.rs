//! Text quality (spec §14.5): grey or LCD (subpixel) masks, gamma and stem darkening, as settings.
//!
//! LCD masks only where they cannot be wrong: an opaque layer (the coverage per channel needs the colour beneath), an
//! output that reports its subpixel order and is not rotated, and a layer the GPU does not transform. macOS draws grey
//! with stem darkening, as the system does.

/// `text.antialias`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Antialias {
    /// LCD where it is safe, else grey.
    #[default]
    Auto,
    /// LCD where it is safe, also on macOS.
    Lcd,
    Grey,
}

/// The order of an LCD's subpixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Order {
    Rgb,
    Bgr,
    VRgb,
    VBgr,
}

/// What an output says of its subpixels (`wl_output.subpixel`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Subpixel {
    #[default]
    Unknown,
    None,
    HorizontalRgb,
    HorizontalBgr,
    VerticalRgb,
    VerticalBgr,
}

/// The text quality settings: `text.antialias`, `text.gamma`, `text.stem-darkening` and `text.lcd-order`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextQuality {
    pub antialias: Antialias,
    /// The gamma the coverage is blended with (1.0: linear coverage, as FreeType gives it).
    pub gamma: f32,
    pub stem_darkening: bool,
    /// The subpixel order; `None`: the output's.
    pub lcd_order: Option<Order>,
}

impl Default for TextQuality {
    fn default() -> TextQuality {
        TextQuality {
            antialias: Antialias::Auto,
            gamma: 1.0,
            stem_darkening: false,
            lcd_order: None,
        }
    }
}

/// Where a run is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Place {
    pub subpixel: Subpixel,
    /// The output is rotated or flipped (`wl_output.transform` other than normal).
    pub rotated: bool,
    /// The layer is opaque.
    pub opaque: bool,
    /// The GPU moves, scales or fades the layer.
    pub gpu_transformed: bool,
    pub macos: bool,
}

/// The masks a run gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Grey,
    Lcd(Order),
}

/// The mode of a run drawn at P with settings Q.
pub fn mode(q: &TextQuality, p: &Place) -> Mode {
    let asked = match q.antialias {
        Antialias::Grey => false,
        Antialias::Lcd => true,
        Antialias::Auto => !p.macos,
    };
    // the coverage per channel needs the colour beneath and subpixels that run along the text
    if !asked || !p.opaque || p.rotated || p.gpu_transformed {
        return Mode::Grey;
    }
    let order = q.lcd_order.or(match p.subpixel {
        Subpixel::HorizontalRgb => Some(Order::Rgb),
        Subpixel::HorizontalBgr => Some(Order::Bgr),
        Subpixel::VerticalRgb => Some(Order::VRgb),
        Subpixel::VerticalBgr => Some(Order::VBgr),
        Subpixel::None | Subpixel::Unknown => None,
    });
    order.map_or(Mode::Grey, Mode::Lcd)
}

/// A glyph key's bit (in `GlyphId::glyph`, above the glyph id and the subpixel bin) for an LCD mask.
pub(crate) const LCD: u32 = 1 << 18;
/// With [`LCD`]: the panel's subpixels run blue, green, red.
pub(crate) const BGR: u32 = 1 << 19;

/// Give RUN's coverage glyphs the masks of MODE: LCD masks in its order, or grey ones (a colour glyph stays as it is).
/// The masks run along x, so a vertical order (`VRgb`, `VBgr`) gets grey ones.
pub fn apply(run: &mut glitnir::text::TextRun, mode: Mode) {
    use glitnir::atlas::AtlasKind;
    let bits = match mode {
        Mode::Lcd(Order::Rgb) => LCD,
        Mode::Lcd(Order::Bgr) => LCD | BGR,
        Mode::Lcd(Order::VRgb | Order::VBgr) | Mode::Grey => 0,
    };
    let kind = if bits == 0 {
        AtlasKind::A8
    } else {
        AtlasKind::Lcd
    };
    let set = |key: &mut glitnir::atlas::GlyphId, k: &mut AtlasKind| {
        if *k != AtlasKind::Bgra {
            key.glyph = (key.glyph & !(LCD | BGR)) | bits;
            *k = kind;
        }
    };
    for g in &mut run.glyphs {
        set(&mut g.key, &mut g.kind);
    }
    if let Some(e) = &mut run.ellipsis {
        set(&mut e.key, &mut e.kind);
    }
}
