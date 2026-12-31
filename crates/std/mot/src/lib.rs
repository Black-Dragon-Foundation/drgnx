//! mot (*mót*, a mould): the UI kit's token table (docs/develop/standards/ui-kit.md).
//!
//! Every colour and metric the UI draws with is a [`Token`], generated from `themes/tokens.toml`. A [`Theme`] gives each
//! token a value, read from a theme file (`themes/dark.toml`, `light.toml`, `high-contrast.toml`: the approved look's
//! tokens). Nothing else makes a colour from numbers: the scan rule `no-colour-literal` rejects `Rgba::new(…)`, `rgb(…)`,
//! a hex number used as a colour and a `"#…"` string anywhere outside this crate and `themes/`.
//!
//! The live switch of theme, `skipan::ThemeSwitch`, follows the `ui.theme` setting; this crate knows no settings.

#[cfg(test)]
mod read_tests;
#[cfg(test)]
mod table;

use std::collections::BTreeMap;
use std::os::fd::AsFd;
use std::path::Path;

use kvardi::Lp;

/// What a token is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Colour,
    Metric,
}

include!(concat!(env!("OUT_DIR"), "/tokens.rs"));

/// A colour, 8 bits a channel, not premultiplied.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Rgba {
        Rgba { r, g, b, a }
    }

    /// A colour that a program chose for its own output, in a terminal. It is data, not a part of the look.
    pub const fn of_program([r, g, b]: [u8; 3]) -> Rgba {
        Rgba { r, g, b, a: 255 }
    }

    /// `0xAARRGGBB` premultiplied (each colour channel scaled by the alpha, rounded): the number Glitnir's `argb` fields
    /// hold. Glitnir composes premultiplied colours (`glitnir::prim`), so a translucent token drawn from a straight number
    /// would add its full colour and come out opaque; an opaque colour is the same either way.
    pub const fn to_argb(self) -> u32 {
        const fn scaled(c: u8, a: u32) -> u32 {
            (c as u32 * a + 127) / 255
        }
        let a = self.a as u32;
        a << 24 | scaled(self.r, a) << 16 | scaled(self.g, a) << 8 | scaled(self.b, a)
    }

    /// `#rrggbb` or `#rrggbbaa`.
    pub fn parse(text: &str) -> villa::Result<Rgba> {
        let bad =
            || villa::Error::invalid(format!("`{text}` is not a colour (#rrggbb or #rrggbbaa)."));
        let h = text.strip_prefix('#').ok_or_else(bad)?;
        if !h.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(bad());
        }
        let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).map_err(|_| bad());
        match h.len() {
            6 => Ok(Rgba::new(byte(0)?, byte(2)?, byte(4)?, 255)),
            8 => Ok(Rgba::new(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
            _ => Err(bad()),
        }
    }
}

/// A theme: a value for every token.
#[derive(Clone, PartialEq, Debug)]
pub struct Theme {
    name: String,
    colours: BTreeMap<Token, Rgba>,
    metrics: BTreeMap<Token, Lp>,
    /// The theme's fact `rings = "current"`: a tinted item has a hairline in its own colour (high contrast, where the
    /// tints are clear). Not a token: it is neither a colour nor a length.
    current_rings: bool,
}

fn token_named(name: &str) -> Option<Token> {
    Token::ALL.iter().copied().find(|t| t.name() == name)
}

/// The theme format this crate reads.
const SCHEMA: u32 = 1;

/// A theme file: `schema = 1`, the theme's `name` and its `[tokens]`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeFile {
    schema: u32,
    name: String,
    /// `"current"` or `"none"` (the default): [`Theme::current_rings`].
    #[serde(default)]
    rings: Option<String>,
    tokens: BTreeMap<String, ThemeValue>,
}

/// A token's value in a theme file: text for a colour, a number for a metric.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum ThemeValue {
    Text(String),
    Number(f64),
}

const BUILTIN: [(&str, &str); 3] = [
    ("dark", include_str!("../themes/dark.toml")),
    ("light", include_str!("../themes/light.toml")),
    (
        "high-contrast",
        include_str!("../themes/high-contrast.toml"),
    ),
];

impl Theme {
    /// The themes that come with the editor.
    pub fn builtin() -> Vec<Theme> {
        BUILTIN
            .iter()
            .filter_map(|(name, text)| {
                Theme::parse(text)
                    .inspect_err(|e| debug_assert!(false, "{name}: {e}"))
                    .ok()
            })
            .collect()
    }

    /// Read the theme file at PATH.
    pub fn load(b: &saman::Blocking, path: &Path) -> villa::Result<Theme> {
        let io = |e: eitri::FsError| {
            villa::Error::io(format!("The theme {} could not be read.", path.display()))
                .with_detail(e.to_string())
        };
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(villa::Error::invalid("A theme path names no file."));
        };
        let dir = eitri::open_path(b, parent, eitri::Kind::Dir).map_err(io)?;
        let bytes = eitri::read_regular(b, dir.fd.as_fd(), Path::new(name), 1 << 20).map_err(io)?;
        Theme::parse(&String::from_utf8_lossy(&bytes))
    }

    /// A theme from the text of a file: `schema = 1`, `name = "dark"` and a `[tokens]` table of `token = value`. Another
    /// schema, a key the file does not know, a token the table does not have, a value of the wrong kind, a token twice
    /// (refused with its line) and a token left without a value are errors.
    pub fn parse(text: &str) -> villa::Result<Theme> {
        let file: ThemeFile = toml::from_str(text).map_err(|e| {
            villa::Error::invalid("A theme could not be read.").with_detail(e.to_string())
        })?;
        if file.schema != SCHEMA {
            return Err(villa::Error::invalid(format!(
                "A theme file has schema {}: this editor reads schema {SCHEMA}.",
                file.schema
            )));
        }
        let name = file.name;
        if name.is_empty() {
            return Err(villa::Error::invalid("A theme needs a `name`."));
        }
        let current_rings = match file.rings.as_deref() {
            None | Some("none") => false,
            Some("current") => true,
            Some(other) => {
                return Err(villa::Error::invalid(format!(
                    "The theme `{name}` has `rings = \"{other}\"`: give \"current\" or \"none\"."
                )));
            }
        };
        let mut colours = BTreeMap::new();
        let mut metrics = BTreeMap::new();
        for (tok, value) in &file.tokens {
            let token = token_named(tok).ok_or_else(|| {
                villa::Error::invalid(format!(
                    "The theme `{name}` has the token `{tok}`, which the table does not."
                ))
            })?;
            match (token.kind(), value) {
                (Kind::Colour, ThemeValue::Text(c)) => {
                    colours.insert(token, Rgba::parse(c)?);
                }
                (Kind::Metric, ThemeValue::Number(n)) => {
                    metrics.insert(token, Lp(*n as f32));
                }
                (Kind::Colour, _) => {
                    return Err(villa::Error::invalid(format!(
                        "`{tok}` is a colour: the theme `{name}` must give it as \"#rrggbb\"."
                    )));
                }
                (Kind::Metric, _) => {
                    return Err(villa::Error::invalid(format!(
                        "`{tok}` is a metric: the theme `{name}` must give it as a number."
                    )));
                }
            }
        }
        let missing: Vec<&str> = Token::ALL
            .iter()
            .filter(|t| !colours.contains_key(t) && !metrics.contains_key(t))
            .map(|t| t.name())
            .collect();
        if !missing.is_empty() {
            return Err(villa::Error::invalid(format!(
                "The theme `{name}` has no value for: {}.",
                missing.join(", ")
            )));
        }
        Ok(Theme {
            name,
            colours,
            metrics,
            current_rings,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether a tinted item has a hairline in its own colour (the theme's `rings = "current"`; high contrast).
    pub fn current_rings(&self) -> bool {
        self.current_rings
    }

    /// Whether the theme gives TOKEN a value of its kind.
    pub fn has(&self, token: Token) -> bool {
        self.colours.contains_key(&token) || self.metrics.contains_key(&token)
    }

    /// The colour of TOKEN. A metric token has none: it is a programming mistake the table's kinds make visible, so it
    /// answers a transparent colour rather than panic in a draw path.
    pub fn colour(&self, token: Token) -> Rgba {
        self.colours
            .get(&token)
            .copied()
            .unwrap_or(Rgba::new(0, 0, 0, 0))
    }

    /// The metric of TOKEN, in logical px (zero for a colour token).
    pub fn metric(&self, token: Token) -> Lp {
        self.metrics.get(&token).copied().unwrap_or(Lp(0.0))
    }
}
