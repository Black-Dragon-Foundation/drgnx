//! The fonts as settings: `font.<role>.family`, `.size` (logical px), `.weight`, `.italic` and `.line-height` for each
//! text role of the look. This is the one place that reads them; it maps them into `stafr`'s plain [`FontSettings`] and
//! the app calls [`stafr::Fonts::apply`] when one changes (`docs/develop/text-stack.md`).

use serde_json::json;
use skipan::{Kind, Settings};
use stafr::{FontSettings, Role, RoleFont};

/// The prefix of every font setting.
pub const PREFIX: &str = "font.";

/// The key of ROLE's FIELD (`font.code.size`).
pub fn key(role: Role, field: &str) -> String {
    format!("{PREFIX}{}.{field}", role.name())
}

/// Define every font setting on SETTINGS, with the look's fonts as defaults.
pub fn define(settings: &Settings) -> villa::Result<()> {
    let defaults = FontSettings::default();
    for role in Role::ALL {
        let f = defaults.get(role);
        settings.define(&key(role, "family"), Kind::Str, json!(f.family))?;
        settings.define(&key(role, "size"), Kind::Float, json!(f.size.0))?;
        settings.define(&key(role, "weight"), Kind::Int, json!(f.weight))?;
        settings.define(&key(role, "italic"), Kind::Bool, json!(f.italic))?;
        settings.define(
            &key(role, "line-height"),
            Kind::Float,
            json!(f.line_height.0),
        )?;
    }
    Ok(())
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
    Ok(out)
}
