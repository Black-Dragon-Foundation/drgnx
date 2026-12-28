//! Shaping: text split into grapheme clusters, each cluster given a face from the role's fallback list, and each run of
//! one face shaped by harfrust. Advances stay fractional: the pen is a float and a glyph's key carries its subpixel bin.

use crate::discover::{ChainKey, Discovery};
use crate::fallback::{Faces, is_emoji, pick};
use crate::settings::RoleFont;
use glitnir::atlas::AtlasKind;
use harfrust::{Buffer, Feature, ShapeOptions, ShaperFont, Tag};
use unicode_segmentation::UnicodeSegmentation;

/// One shaped glyph.
pub(crate) struct G {
    pub face: u32,
    pub gid: u32,
    /// The pen x, device px, with the glyph's own offset.
    pub x: f32,
    pub adv: f32,
    pub kind: AtlasKind,
    /// The byte of the shaped text where the glyph's cluster starts.
    pub cluster: u32,
}

/// The open state: fontconfig's lists, the open faces and one shaping buffer.
pub(crate) struct Inner {
    pub disc: Discovery,
    pub faces: Faces,
    buf: Option<Buffer>,
}

impl Inner {
    pub fn new() -> villa::Result<Inner> {
        Ok(Inner {
            disc: Discovery::new()?,
            faces: Faces::new()?,
            buf: Some(Buffer::new()),
        })
    }

    pub fn reset(&mut self) {
        self.disc.reset();
        self.faces.reset();
    }

    /// TEXT in font RF at SIZE device px: the glyphs and the total advance.
    pub fn line(
        &mut self,
        b2: &saman::Blocking,
        rf: &RoleFont,
        text: &str,
        lang: Option<&str>,
        size: f32,
        ligatures: bool,
    ) -> (Vec<G>, f32) {
        let off = [
            Feature::new(Tag::new(b"liga"), 0, ..),
            Feature::new(Tag::new(b"calt"), 0, ..),
        ];
        let features: &[Feature] = if ligatures { &[] } else { &off };
        let key = ChainKey {
            family: rf.family.clone(),
            weight: rf.weight,
            italic: rf.italic,
            lang: lang.map(str::to_string),
        };
        let main = self.disc.chain(&key);
        let emoji = self.disc.chain(&ChainKey {
            family: "emoji".into(),
            weight: 400,
            italic: false,
            lang: None,
        });
        // the face of each cluster: (face index, byte range), runs of one face merged
        let mut runs: Vec<(usize, usize, usize)> = Vec::new();
        for (at, cluster) in text.grapheme_indices(true) {
            let end = at + cluster.len();
            let cand = if is_emoji(cluster) {
                pick(&emoji, cluster)
                    .map(|i| (&emoji[i], 400))
                    .or_else(|| pick(&main, cluster).map(|i| (&main[i], rf.weight)))
            } else {
                pick(&main, cluster).map(|i| (&main[i], rf.weight))
            }
            .or_else(|| main.first().map(|c| (c, rf.weight)));
            let Some((cand, weight)) = cand else {
                continue;
            };
            // a font with no italic letters of its own is slanted; an emoji stays as it is
            let slant = rf.italic && cand.upright && !is_emoji(cluster);
            let Some(face) = self.faces.open(b2, cand, (weight, slant)) else {
                continue;
            };
            match runs.last_mut() {
                Some(r) if r.0 == face && r.2 == at => r.2 = end,
                _ => runs.push((face, at, end)),
            }
        }
        let mut out = Vec::with_capacity(text.len());
        let mut pen = 0.0f32;
        let mut buf = self.buf.take().unwrap_or_default();
        for (fi, a, b) in runs {
            let face = self.faces.get(fi);
            buf.clear();
            buf.push_str(&text[a..b]);
            buf.set_pre_context(&text[..a]);
            buf.set_post_context(&text[b..]);
            buf.guess_segment_properties();
            harfrust::shape(
                &ShaperFont::new(&face.hb),
                &mut buf,
                ShapeOptions::new()
                    .point_size(Some(size))
                    .features(features),
            )
            .expect("harfrust shapes a buffer it was given");
            let k = size / face.upem;
            for (gi, gp) in buf.glyph_infos().iter().zip(buf.glyph_positions()) {
                let adv = gp.x_advance as f32 * k;
                out.push(G {
                    face: face.id,
                    gid: gi.glyph_id,
                    x: pen + gp.x_offset as f32 * k,
                    adv,
                    kind: face.kind(gi.glyph_id),
                    cluster: u32::try_from(a + gi.cluster as usize).unwrap_or(u32::MAX),
                });
                pen += adv;
            }
        }
        self.buf = Some(buf);
        (out, pen)
    }
}
