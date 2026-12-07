//! Font discovery: fontconfig's ordered fallback list for a family, a weight, a slant and a language, and the coverage of
//! every installed font. The list is Pango's and Emacs's: `FcFontSort` (trimmed to fonts that add coverage), and each
//! cluster of text takes the first font in it that has a glyph for it.

use fontconfig_sys as fc;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int};
use std::rc::Rc;

/// One font of a fallback list: its file and face index, and its coverage (fontconfig's charset, so the face opens only
/// when some text needs it).
pub(crate) struct Cand {
    pub file: String,
    pub index: i32,
    cs: *mut fc::FcCharSet,
}

impl Cand {
    pub fn covers(&self, c: char) -> bool {
        // SAFETY: `cs` is a charset this struct owns until it drops; the call only reads it.
        unsafe { fc::FcCharSetHasChar(self.cs, c as u32) != 0 }
    }
}

impl Drop for Cand {
    fn drop(&mut self) {
        // SAFETY: `cs` came from `FcCharSetCopy`, which this struct alone owns.
        unsafe { fc::FcCharSetDestroy(self.cs) }
    }
}

/// What a list is for.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct ChainKey {
    pub family: String,
    pub weight: u16,
    pub italic: bool,
    pub lang: Option<String>,
}

/// fontconfig, initialised, with the lists asked for so far and the charsets of every font.
pub(crate) struct Discovery {
    chains: HashMap<ChainKey, Rc<Vec<Cand>>>,
    all: Option<Vec<*mut fc::FcCharSet>>,
}

/// CSS weight to fontconfig's weight scale.
fn fc_weight(css: u16) -> c_int {
    match css {
        0..=150 => 0,
        151..=250 => 40,
        251..=350 => 50,
        351..=450 => 80,
        451..=550 => 100,
        551..=650 => 180,
        651..=750 => 200,
        751..=850 => 205,
        _ => 210,
    }
}

/// A language tag as fontconfig names it: `zh-Hans` is `zh-cn`, `zh-Hant` is `zh-tw`, the rest lower case.
fn fc_lang(tag: &str) -> String {
    let t = tag.replace('_', "-").to_ascii_lowercase();
    match t.as_str() {
        "zh-hans" | "zh-hans-cn" => "zh-cn".into(),
        "zh-hant" | "zh-hant-tw" => "zh-tw".into(),
        "zh-hant-hk" => "zh-hk".into(),
        _ => t,
    }
}

impl Discovery {
    pub fn new() -> villa::Result<Discovery> {
        // SAFETY: FcInit loads the configuration and the font caches; it is safe to call more than once.
        if unsafe { fc::FcInit() } == 0 {
            return Err(villa::Error::io("fontconfig did not start"));
        }
        Ok(Discovery {
            chains: HashMap::new(),
            all: None,
        })
    }

    /// Forget the lists (a new generation of settings asks again).
    pub fn reset(&mut self) {
        self.chains.clear();
    }

    /// The list for KEY: fonts in the order fontconfig ranks them for it.
    pub fn chain(&mut self, key: &ChainKey) -> Rc<Vec<Cand>> {
        if let Some(c) = self.chains.get(key) {
            return c.clone();
        }
        let list = Rc::new(sort(key));
        self.chains.insert(key.clone(), list.clone());
        list
    }

    /// Whether any installed font covers C (the charsets of every font, `FcFontList`).
    pub fn covers(&mut self, c: char) -> bool {
        let all = self.all.get_or_insert_with(all_charsets);
        // SAFETY: every charset in `all` is a copy this struct owns.
        all.iter()
            .any(|&cs| unsafe { fc::FcCharSetHasChar(cs, c as u32) } != 0)
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        if let Some(all) = self.all.take() {
            for cs in all {
                // SAFETY: each charset is a copy owned here and dropped once.
                unsafe { fc::FcCharSetDestroy(cs) }
            }
        }
    }
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

fn all_charsets() -> Vec<*mut fc::FcCharSet> {
    let mut out = Vec::new();
    // SAFETY: the pattern and the object set are made and destroyed here; the font set's patterns are read while it lives
    // and each charset is copied before it dies.
    unsafe {
        let pat = fc::FcPatternCreate();
        let os = fc::FcObjectSetCreate();
        fc::FcObjectSetAdd(os, c"charset".as_ptr());
        let set = fc::FcFontList(std::ptr::null_mut(), pat, os);
        if !set.is_null() {
            let fonts = std::slice::from_raw_parts((*set).fonts, (*set).nfont as usize);
            for &p in fonts {
                let mut cs: *mut fc::FcCharSet = std::ptr::null_mut();
                if fc::FcPatternGetCharSet(p, c"charset".as_ptr(), 0, &mut cs) == fc::FcResultMatch
                    && !cs.is_null()
                {
                    out.push(fc::FcCharSetCopy(cs));
                }
            }
            fc::FcFontSetDestroy(set);
        }
        fc::FcObjectSetDestroy(os);
        fc::FcPatternDestroy(pat);
    }
    out
}

fn sort(key: &ChainKey) -> Vec<Cand> {
    let mut out = Vec::new();
    let family = cstr(&key.family);
    let lang = key.lang.as_deref().map(|l| cstr(&fc_lang(l)));
    // SAFETY: the pattern is made and destroyed here; the sorted set's patterns are read while it lives, and each
    // charset is copied before it dies. Strings from `FcPatternGetString` are read at once and copied.
    unsafe {
        let pat = fc::FcPatternCreate();
        fc::FcPatternAddString(pat, c"family".as_ptr(), family.as_ptr().cast());
        fc::FcPatternAddInteger(pat, c"weight".as_ptr(), fc_weight(key.weight));
        if key.italic {
            fc::FcPatternAddInteger(pat, c"slant".as_ptr(), 100);
        }
        if let Some(l) = &lang {
            fc::FcPatternAddString(pat, c"lang".as_ptr(), l.as_ptr().cast());
        }
        fc::FcConfigSubstitute(std::ptr::null_mut(), pat, fc::FcMatchPattern);
        fc::FcDefaultSubstitute(pat);
        let mut result = fc::FcResultMatch;
        let set = fc::FcFontSort(
            std::ptr::null_mut(),
            pat,
            1,
            std::ptr::null_mut(),
            &mut result,
        );
        if !set.is_null() {
            let fonts = std::slice::from_raw_parts((*set).fonts, (*set).nfont as usize);
            for &p in fonts {
                let (mut cs, mut file, mut index): (*mut fc::FcCharSet, *mut u8, c_int) =
                    (std::ptr::null_mut(), std::ptr::null_mut(), 0);
                if fc::FcPatternGetCharSet(p, c"charset".as_ptr(), 0, &mut cs) != fc::FcResultMatch
                    || cs.is_null()
                    || fc::FcPatternGetString(p, c"file".as_ptr() as *const c_char, 0, &mut file)
                        != fc::FcResultMatch
                    || file.is_null()
                {
                    continue;
                }
                fc::FcPatternGetInteger(p, c"index".as_ptr(), 0, &mut index);
                let file = CStr::from_ptr(file.cast()).to_string_lossy().into_owned();
                out.push(Cand {
                    file,
                    index,
                    cs: fc::FcCharSetCopy(cs),
                });
            }
            fc::FcFontSetDestroy(set);
        }
        fc::FcPatternDestroy(pat);
    }
    out
}
