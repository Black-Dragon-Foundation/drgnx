//! stafr (*stafr*, a letter): the text stack.
//!
//! - fontconfig finds the fonts and orders the fallback list for a family, a weight, a slant and a language (`discover`);
//!   It starts fontconfig with its own configuration: the system's, with drgnx's cache folder (`fontconfig/` in stig's
//!   cache folder) first in the list of cache folders, made current before any font call. The editor never writes a
//!   font cache outside its folders, whatever state the system's cache is in;
//! - each grapheme cluster takes the first font of the list that has glyphs for it, and an emoji cluster the emoji
//!   font first (`fallback`);
//! - harfrust shapes each run of one font, with fractional advances (`shape`);
//! - FreeType rasterises outlines and colour strikes, skrifa walks a COLRv1 paint graph (`raster`, `colr`);
//! - a line cache keyed by the text, role, scale, language and the fonts' generation (`cache`);
//! - the fonts are a plain value, [`FontSettings`]: a change is a new generation, every face a new id (`settings`).
//!
//! The crate knows no settings store and no editor crate; `app/src/fonts.rs` maps the editor's settings into
//! [`FontSettings`] and calls [`Fonts::apply`] when they change (`docs/develop/text-stack.md`).

mod cache;
mod colr;
mod discover;
mod fallback;
pub mod lcd;
mod raster;
mod settings;
mod shape;

pub use cache::LineCache;
pub use settings::{FontSettings, Role, RoleFont};

use glitnir::atlas::{Atlases, GlyphId};
use glitnir::geom::Rect;
use glitnir::masks::{Masks, Place};
use glitnir::text::{PlacedGlyph, TextRun};
use harfrust::{Feature, Tag};
use kvardi::{Px, Scale};
use shape::Inner;
use std::cell::RefCell;

/// A role's ascent, descent and line height, in device pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineMetrics {
    pub ascent: Px,
    pub descent: Px,
    pub line_height: Px,
}

/// The fonts of one generation of settings. Faces open on first use; the lists and faces live in a `RefCell`, so the
/// shaping functions take `&Fonts` (one thread).
pub struct Fonts {
    settings: FontSettings,
    generation: u64,
    inner: RefCell<Inner>,
}

impl Fonts {
    pub fn open(s: &FontSettings) -> villa::Result<Fonts> {
        Ok(Fonts {
            settings: s.clone(),
            generation: 0,
            inner: RefCell::new(Inner::new()?),
        })
    }

    /// Take new settings. When they differ the generation goes up by one and every list and face is dropped: the next
    /// shaping opens new faces with new ids, so no old mask or line is ever found again. The same settings change nothing.
    pub fn apply(&mut self, s: &FontSettings) -> u64 {
        if *s != self.settings {
            self.settings = s.clone();
            self.generation += 1;
            self.inner.borrow_mut().reset();
        }
        self.generation
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn settings(&self) -> &FontSettings {
        &self.settings
    }

    /// Role R's ascent and descent (its first font's, at its size) and its line height, at scale S.
    pub fn metrics(&self, b: &saman::Blocking, r: Role, scale: &Scale) -> LineMetrics {
        let rf = self.settings.get(r);
        let size = rf.size.to_px_f32(scale);
        let mut inner = self.inner.borrow_mut();
        let key = discover::ChainKey {
            family: rf.family.clone(),
            weight: rf.weight,
            italic: rf.italic,
            lang: None,
        };
        let chain = inner.disc.chain(&key);
        let (mut ascent, mut descent) = (0, 0);
        if let Some(c) = chain.first()
            && let Some(i) = inner.faces.open(b, c, (rf.weight, rf.italic && c.upright))
        {
            let face = inner.faces.get(i);
            let k = size / face.upem;
            ascent = (f32::from(face.ft.ascender()) * k).round() as i32;
            descent = (-f32::from(face.ft.descender()) * k).round() as i32;
        }
        LineMetrics {
            ascent: Px(ascent),
            descent: Px(descent),
            line_height: rf.line_height.to_px(scale),
        }
    }

    /// Whether any installed font has a glyph for C.
    pub fn covers(&self, c: char) -> bool {
        self.inner.borrow_mut().disc.covers(c)
    }

    /// The family name of the face with font id FONT (a glyph key's `font`), while that face is open.
    pub fn family_of(&self, font: u32) -> Option<String> {
        self.inner
            .borrow()
            .faces
            .by_id(font)
            .map(|f| f.family.clone())
    }
}

/// TEXT shaped in role R: the glyphs on a pen line from x 0 and baseline 0, with no colour and no clip yet. Each glyph's
/// `x` is the whole pixel under its pen and its key carries the pen's quarter pixel (the rasteriser's subpixel bin); `adv`
/// is the advance rounded.
pub fn shape(
    b: &saman::Blocking,
    f: &Fonts,
    r: Role,
    text: &str,
    lang: Option<&str>,
    scale: &Scale,
) -> TextRun {
    shape_wide(b, f, r, text, lang, scale).0
}

/// [`shape`], and the sum of the fractional advances.
pub(crate) fn shape_wide(
    b: &saman::Blocking,
    f: &Fonts,
    r: Role,
    text: &str,
    lang: Option<&str>,
    scale: &Scale,
) -> (TextRun, f32) {
    let rf = f.settings.get(r);
    let size = rf.size.to_px_f32(scale);
    let (gs, wide) = f
        .inner
        .borrow_mut()
        .line(b, rf, text, lang, size, &features(r));
    let scale120 = (scale.effective() * 120.0).round() as u32;
    let size_px = (size * 64.0).round() as u32;
    let glyphs = gs
        .iter()
        .map(|g| {
            let at = g.x.floor();
            let bin = (((g.x - at) * 4.0).floor() as u32).min(3);
            PlacedGlyph {
                key: GlyphId {
                    font: g.face,
                    glyph: g.gid & 0xFFFF | bin << 16,
                    size_px,
                    scale120,
                },
                x: at as i32,
                adv: g.adv.round() as i32,
                kind: g.kind,
                cluster: g.cluster,
            }
        })
        .collect();
    let run = TextRun {
        x: 0,
        baseline: 0,
        glyphs,
        color: 0,
        clip: Rect::default(),
        ellipsis: None,
        masks: Masks::default(),
    };
    (run, wide)
}

/// The width of TEXT in device pixels, as the sum of the fractional advances.
pub fn advance(
    b: &saman::Blocking,
    f: &Fonts,
    r: Role,
    text: &str,
    lang: Option<&str>,
    scale: &Scale,
) -> f32 {
    let rf = f.settings.get(r);
    let size = rf.size.to_px_f32(scale);
    f.inner
        .borrow_mut()
        .line(b, rf, text, lang, size, &features(r))
        .1
}

/// The features of a font that text of role R turns off or on. Code joins no letters into ligatures, in a file and in the
/// row of a list (the look's `.code`); the digits of a column have one width (its `tabular-nums`).
fn features(r: Role) -> Vec<Feature> {
    let set: &[(&[u8; 4], u32)] = match r {
        Role::Code
        | Role::CodeItalic
        | Role::CodeStrong
        | Role::ListCode
        | Role::ListCodeItalic
        | Role::Compare => &[(b"liga", 0), (b"calt", 0)],
        Role::Digits | Role::Time => &[(b"tnum", 1)],
        _ => &[],
    };
    let set = set.iter();
    set.map(|(tag, on)| Feature::new(Tag::new(tag), *on, ..))
        .collect()
}

/// The font's glyph id inside glyph key G (the key also carries the subpixel bin).
pub fn glyph_of(g: &GlyphId) -> u32 {
    raster::split(g.glyph).0
}

/// Put glyph G's mask into the atlases AT (once: a glyph that is there stays), and say where it is. A glyph of a closed
/// generation is [`Place::Missing`], one with no picture (a space) [`Place::Blank`]: both are no error and add nothing.
pub fn rasterise(f: &Fonts, g: GlyphId, at: &mut Atlases) -> villa::Result<Place> {
    let inner = f.inner.borrow();
    let Some(face) = inner.faces.by_id(g.font) else {
        return Ok(Place::Missing);
    };
    let kind = match face.kind(raster::split(g.glyph).0) {
        glitnir::atlas::AtlasKind::A8 if g.glyph & lcd::LCD != 0 => glitnir::atlas::AtlasKind::Lcd,
        k => k,
    };
    let slot = at.get_or_insert(kind, g, || raster::mask(&inner.faces, &g));
    Ok(slot.map_or(Place::Blank, Place::At))
}

/// The masks of all glyphs of RUN, and of its ellipsis, into the atlases AT ([`rasterise`]). The run knows their places
/// then, so its paint looks for none of them.
pub fn place_masks(f: &Fonts, run: &mut TextRun, at: &mut Atlases) -> villa::Result<()> {
    let mut masks = Masks::new(at);
    for (_, key) in run.keys() {
        masks.push(rasterise(f, key, at)?);
    }
    run.masks = masks;
    Ok(())
}
