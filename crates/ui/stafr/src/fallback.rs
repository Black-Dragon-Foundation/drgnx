//! The faces: a font file opened for FreeType (the rasteriser) and harfrust (the shaper), one per file, face index and
//! weight, and the choice of face for each cluster of text from a fallback list.
//!
//! Every face gets a new id when it opens (a process-wide counter), so the ids of one generation of settings never occur
//! in another: a glyph key of an old generation finds no face and no atlas entry of the new one.

use crate::colr;
use crate::discover::Cand;
use freetype::Library;
use glitnir::atlas::AtlasKind;
use std::collections::HashMap;
use std::ffi::{c_long, c_uint};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT_FACE: AtomicU32 = AtomicU32::new(1);

#[repr(C)]
struct FtVarAxis {
    name: *const std::ffi::c_char,
    minimum: c_long,
    def: c_long,
    maximum: c_long,
    tag: std::ffi::c_ulong,
    strid: c_uint,
}

#[repr(C)]
struct FtMmVar {
    num_axis: c_uint,
    num_designs: c_uint,
    num_namedstyles: c_uint,
    axis: *const FtVarAxis,
    namedstyle: *const std::ffi::c_void,
}

unsafe extern "C" {
    fn FT_Get_MM_Var(face: freetype::ffi::FT_Face, amaster: *mut *mut FtMmVar) -> i32;
    fn FT_Done_MM_Var(library: freetype::ffi::FT_Library, amaster: *mut FtMmVar) -> i32;
    fn FT_Get_Var_Design_Coordinates(
        face: freetype::ffi::FT_Face,
        n: c_uint,
        coords: *mut c_long,
    ) -> i32;
    fn FT_Set_Var_Design_Coordinates(
        face: freetype::ffi::FT_Face,
        n: c_uint,
        coords: *const c_long,
    ) -> i32;
}

/// One open face.
pub(crate) struct Face {
    pub id: u32,
    pub family: String,
    pub ft: freetype::Face,
    pub hb: harfrust::Font,
    /// The file's bytes (skrifa reads the colour tables from them), and the face's index in the file.
    pub data: Arc<Vec<u8>>,
    pub index: u32,
    pub upem: f32,
    /// A bitmap-only face (a colour strike such as Noto Color Emoji): the strike's ppem.
    pub strike: Option<f32>,
    pub has_colr: bool,
    /// Its letters are drawn slanted: the role is italic, and the font has no italic letters.
    pub slant: bool,
}

impl Face {
    /// Which atlas glyph GID lives in.
    pub fn kind(&self, gid: u32) -> AtlasKind {
        if self.strike.is_some()
            || (self.has_colr && colr::has_color_glyph(&self.data, self.index, gid))
        {
            AtlasKind::Bgra
        } else {
            AtlasKind::A8
        }
    }
}

/// The open faces.
pub(crate) struct Faces {
    lib: Library,
    faces: Vec<Face>,
    by_file: HashMap<(String, i32, (u16, bool)), usize>,
    by_id: HashMap<u32, usize>,
}

impl Faces {
    pub fn new() -> villa::Result<Faces> {
        let lib = Library::init()
            .map_err(|e| villa::Error::io(format!("FreeType did not start: {e}")))?;
        Ok(Faces {
            lib,
            faces: Vec::new(),
            by_file: HashMap::new(),
            by_id: HashMap::new(),
        })
    }

    /// Close every face (a new generation opens its own, with new ids).
    pub fn reset(&mut self) {
        self.faces.clear();
        self.by_file.clear();
        self.by_id.clear();
    }

    pub fn get(&self, i: usize) -> &Face {
        &self.faces[i]
    }

    pub fn by_id(&self, id: u32) -> Option<&Face> {
        self.by_id.get(&id).map(|&i| &self.faces[i])
    }

    /// The face of CAND at WEIGHT, its letters slanted when SLANT says so, opened on first use.
    pub fn open(
        &mut self,
        b: &saman::Blocking,
        cand: &Cand,
        (weight, slant): (u16, bool),
    ) -> Option<usize> {
        let (file, index) = (cand.file.as_str(), cand.index);
        let key = (file.to_string(), index, (weight, slant));
        if let Some(&i) = self.by_file.get(&key) {
            return Some(i);
        }
        let ft = self.lib.new_face(file, index as isize).ok()?;
        let data = Arc::new(eitri::fs::read(b, file).ok()?);
        let face_index = (index & 0xFFFF) as u32;
        let mut hb = harfrust::Font::new(data.to_vec(), face_index)?;
        let family = ft.family_name().unwrap_or_default();
        let upem = ft.em_size() as f32;
        let strike = if !ft.is_scalable() && ft.has_fixed_sizes() {
            // SAFETY: `available_sizes` points at `num_fixed_sizes` entries (at least one, checked above).
            let s = unsafe { *ft.raw().available_sizes };
            Some(s.y_ppem as f32 / 64.0)
        } else {
            None
        };
        if let Some(variation) = self.set_weight(&ft, weight) {
            hb = hb.instance_builder().variations([variation]).build();
        }
        let has_colr = colr::has_colr(&data, face_index);
        let id = NEXT_FACE.fetch_add(1, Ordering::Relaxed);
        self.faces.push(Face {
            id,
            family,
            ft,
            hb,
            data,
            index: face_index,
            upem,
            strike,
            has_colr,
            slant,
        });
        let i = self.faces.len() - 1;
        self.by_file.insert(key, i);
        self.by_id.insert(id, i);
        Some(i)
    }

    /// For a variable face with a weight axis: set FreeType's coordinates (every axis passed, `wght` replaced) and give
    /// harfrust's variation for it.
    fn set_weight(&self, ft: &freetype::Face, weight: u16) -> Option<harfrust::font::Variation> {
        // SAFETY: the face is open; the MM_Var record is read before it is freed; the coordinate arrays have `n` entries.
        unsafe {
            let raw = ft.raw() as *const _ as freetype::ffi::FT_Face;
            let mut mm: *mut FtMmVar = std::ptr::null_mut();
            if FT_Get_MM_Var(raw, &mut mm) != 0 || mm.is_null() {
                return None;
            }
            let axes = std::slice::from_raw_parts((*mm).axis, (*mm).num_axis as usize);
            let found = axes.iter().position(|a| a.tag == 0x7767_6874).map(|i| {
                (
                    i,
                    axes[i].minimum as f32 / 65536.0,
                    axes[i].maximum as f32 / 65536.0,
                    axes.len(),
                )
            });
            FT_Done_MM_Var(self.lib.raw(), mm);
            let (axis, lo, hi, n) = found?;
            let v = f32::from(weight).clamp(lo, hi);
            let mut c = vec![0 as c_long; n];
            FT_Get_Var_Design_Coordinates(raw, n as c_uint, c.as_mut_ptr());
            c[axis] = (v * 65536.0) as c_long;
            FT_Set_Var_Design_Coordinates(raw, n as c_uint, c.as_ptr());
            Some(harfrust::font::Variation {
                tag: harfrust::Tag::new(b"wght"),
                value: v,
            })
        }
    }
}

/// Characters that take no glyph of their own in a cluster: joiners, variation selectors and the keycap.
fn ignorable(c: char) -> bool {
    matches!(c as u32, 0x200C | 0x200D | 0xFE00..=0xFE0F | 0x20E3 | 0xE0020..=0xE007F)
}

/// Whether CLUSTER is an emoji: a variation selector 16, a joiner sequence or a pictograph.
pub(crate) fn is_emoji(cluster: &str) -> bool {
    cluster
        .chars()
        .any(|c| matches!(c as u32, 0xFE0F | 0x200D | 0x1F000..=0x1FAFF))
}

/// The first of LIST that covers every glyph-bearing character of CLUSTER; else the first that covers its first one.
pub(crate) fn pick(list: &[Cand], cluster: &str) -> Option<usize> {
    let chars: Vec<char> = cluster.chars().filter(|c| !ignorable(*c)).collect();
    let first = chars.first().copied().or_else(|| cluster.chars().next())?;
    list.iter()
        .position(|k| chars.iter().all(|c| k.covers(*c)))
        .or_else(|| list.iter().position(|k| k.covers(first)))
}
