//! stafr (*stafr*, a letter): the text stack.
//!
//! STUB: every function compiles and gives a wrong value, for the batch's red run.

mod cache;
mod settings;

pub use cache::LineCache;
pub use settings::{FontSettings, Role, RoleFont};

use glitnir::atlas::{Atlases, GlyphId};
use glitnir::text::TextRun;
use kvardi::{Px, Scale};

/// A role's ascent, descent and line height, in device pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineMetrics {
    pub ascent: Px,
    pub descent: Px,
    pub line_height: Px,
}

/// The fonts of one generation of settings.
pub struct Fonts {
    settings: FontSettings,
    generation: u64,
}

impl Fonts {
    pub fn open(s: &FontSettings) -> villa::Result<Fonts> {
        Ok(Fonts {
            settings: s.clone(),
            generation: 0,
        })
    }

    pub fn apply(&mut self, s: &FontSettings) -> u64 {
        self.settings = s.clone();
        self.generation
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn metrics(&self, _r: Role, _scale: &Scale) -> LineMetrics {
        LineMetrics {
            ascent: Px(0),
            descent: Px(0),
            line_height: Px(0),
        }
    }

    /// Whether any installed font has a glyph for C.
    pub fn covers(&self, _c: char) -> bool {
        false
    }

    /// The family name of the face with font id FONT (a glyph key's `font`).
    pub fn family_of(&self, _font: u32) -> Option<String> {
        None
    }
}

/// TEXT shaped in role R: the glyphs on a pen line from x 0 and baseline 0, with no colour and no clip yet.
pub fn shape(_f: &Fonts, _r: Role, _text: &str, _lang: Option<&str>, _scale: &Scale) -> TextRun {
    TextRun {
        x: 0,
        baseline: 0,
        glyphs: Vec::new(),
        color: 0,
        clip: glitnir::geom::Rect::default(),
        ellipsis: None,
    }
}

/// The width of TEXT in device pixels, as the sum of the fractional advances.
pub fn advance(_f: &Fonts, _r: Role, _text: &str, _lang: Option<&str>, _scale: &Scale) -> f32 {
    0.0
}

/// The font's glyph id inside glyph key G (the key also carries the subpixel bin).
pub fn glyph_of(g: &GlyphId) -> u32 {
    g.glyph
}

/// Put glyph G's mask into the atlases AT (once: a glyph that is there stays).
pub fn rasterise(_f: &Fonts, _g: GlyphId, _at: &mut Atlases) -> villa::Result<()> {
    Ok(())
}
