//! The fonts as settings: `font.<role>.family`, `.size` (logical px), `.weight`, `.italic` and `.line-height` for each
//! text role of the look, and the text quality (`text.*`). They are defined by the shipped file's `[[setting]]` tables (`settings/defaults.toml`, read by
//! `crate::settings`); this is the one place that reads them: it maps them into `stafr`'s plain [`FontSettings`] and
//! the app calls [`stafr::Fonts::apply`] when one changes (`docs/develop/text-stack.md`).

use skipan::Settings;
use stafr::lcd::{Antialias, Order, TextQuality};
use stafr::{FontSettings, Role, RoleFont};

/// The prefix of every font setting.
pub const PREFIX: &str = "font.";

/// The prefix of the text quality settings (`text.antialias`, `text.gamma`, `text.stem-darkening`, `text.lcd-order`):
/// part of the fonts, so a change is a new generation too.
pub const TEXT_PREFIX: &str = "text.";

/// The key of ROLE's FIELD (`font.code.size`).
pub fn key(role: Role, field: &str) -> String {
    format!("{PREFIX}{}.{field}", role.name())
}

/// The fonts SETTINGS name now.
pub fn read(settings: &Settings) -> villa::Result<FontSettings> {
    let mut out = FontSettings::default();
    for role in Role::ALL {
        let family: String = settings.get(&key(role, "family"))?;
        let size: f64 = settings.get(&key(role, "size"))?;
        let weight: i64 = settings.get(&key(role, "weight"))?;
        let italic: bool = settings.get(&key(role, "italic"))?;
        let line_height: f64 = settings.get(&key(role, "line-height"))?;
        let mut f = RoleFont::new(
            &family,
            size as f32,
            u16::try_from(weight.clamp(100, 900)).unwrap_or(400),
            line_height as f32,
        );
        f.italic = italic;
        out.set(role, f);
    }
    out.set_quality(quality(settings)?);
    Ok(out)
}

/// The text quality SETTINGS name now (`text.*`). A name the setting does not know is its default, and the log says so.
fn quality(settings: &Settings) -> villa::Result<TextQuality> {
    let antialias: String = settings.get("text.antialias")?;
    let order: String = settings.get("text.lcd-order")?;
    let gamma: f64 = settings.get("text.gamma")?;
    let stem_darkening: bool = settings.get("text.stem-darkening")?;
    let antialias = match antialias.as_str() {
        "lcd" => Antialias::Lcd,
        "grey" => Antialias::Grey,
        "auto" => Antialias::Auto,
        other => {
            tracing::warn!("text.antialias: `{other}` is not auto, lcd or grey");
            Antialias::Auto
        }
    };
    let lcd_order = match order.as_str() {
        "rgb" => Some(Order::Rgb),
        "bgr" => Some(Order::Bgr),
        "vrgb" => Some(Order::VRgb),
        "vbgr" => Some(Order::VBgr),
        "auto" => None,
        other => {
            tracing::warn!("text.lcd-order: `{other}` is not auto, rgb, bgr, vrgb or vbgr");
            None
        }
    };
    Ok(TextQuality {
        antialias,
        gamma: gamma as f32,
        stem_darkening,
        lcd_order,
    })
}
