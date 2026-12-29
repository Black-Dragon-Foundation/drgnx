//! Font discovery: fontconfig's ordered fallback list for a family, a weight, a slant and a language, and the coverage of
//! every installed font. The list is Pango's and the host's: `FcFontSort` (trimmed to fonts that add coverage), and each
//! cluster of text takes the first font in it that has a glyph for it.

use fontconfig_sys as fc;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int};
use std::path::Path;
use std::rc::Rc;

/// One font of a fallback list: its file and face index, and its coverage (fontconfig's charset, so the face opens only
/// when some text needs it).
pub(crate) struct Cand {
    pub file: String,
    pub index: i32,
    /// Its letters are upright, as fontconfig says it.
    pub upright: bool,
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

unsafe extern "C" {
    /// fontconfig's loader of a configuration from text, which `fontconfig_sys` does not bind; the library is the one it
    /// links.
    fn FcConfigParseAndLoadFromMemory(
        config: *mut fc::FcConfig,
        s: *const u8,
        complain: fc::FcBool,
    ) -> fc::FcBool;

    /// The file that URL names in CONFIG's search path (NULL: the main configuration file), in a string the caller frees;
    /// not bound by `fontconfig_sys`, which binds only `FcConfigFilename` (it starts the default configuration).
    fn FcConfigGetFilename(config: *mut fc::FcConfig, url: *const u8) -> *mut fc::FcChar8;
}

/// The text of fontconfig's own configuration for the cache folder CACHE: its `<cachedir>` first, so the first folder
/// fontconfig can write is drgnx's own, then the system's configuration (SYSTEM: its file, when fontconfig names one),
/// whose fonts and rules are loaded as ever. Without this a font folder whose system cache looks stale (a job's copy of
/// the image) makes fontconfig write a cache under `$XDG_CACHE_HOME/fontconfig`, outside the editor's folders.
fn config_xml(cache: &Path, system: Option<&str>) -> String {
    fn esc(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }
    let include = system
        .map(|s| format!("<include ignore_missing=\"yes\">{}</include>\n", esc(s)))
        .unwrap_or_default();
    format!(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n<fontconfig>\n<cachedir>{}</cachedir>\n{include}</fontconfig>\n",
        esc(&cache.to_string_lossy())
    )
}

/// The system's configuration file, as CFG names it. Never `FcConfigFilename`: with no configuration given, it starts
/// fontconfig's default one, which scans every font folder and, where a system cache looks stale, writes the cache under
/// `$XDG_CACHE_HOME/fontconfig` before the editor's own configuration is made.
fn system_file(cfg: *mut fc::FcConfig) -> Option<String> {
    // SAFETY: the name is in a string that the caller frees; it is read, copied and freed here. CFG is a live configuration.
    unsafe {
        let p = FcConfigGetFilename(cfg, std::ptr::null());
        if p.is_null() {
            return None;
        }
        let s = CStr::from_ptr(p.cast::<c_char>())
            .to_string_lossy()
            .into_owned();
        fc::FcStrFree(p);
        Some(s)
    }
}

/// A fontconfig configuration made from [`config_xml`] for CACHE (the caller owns the one reference it gives).
fn own_config(cache: &Path) -> villa::Result<*mut fc::FcConfig> {
    // SAFETY: a new configuration, loaded from a NUL-ended text that outlives the call; destroyed here when it fails.
    unsafe {
        let cfg = fc::FcConfigCreate();
        if cfg.is_null() {
            return Err(villa::Error::io("fontconfig made no configuration"));
        }
        let xml = cstr(&config_xml(cache, system_file(cfg).as_deref()));
        if FcConfigParseAndLoadFromMemory(cfg, xml.as_ptr().cast(), 1) == 0 {
            fc::FcConfigDestroy(cfg);
            return Err(villa::Error::io(
                "fontconfig did not read its configuration",
            ));
        }
        Ok(cfg)
    }
}

impl Discovery {
    pub fn new() -> villa::Result<Discovery> {
        // fontconfig's own configuration, made current before any font call: its cache folder is drgnx's own
        let cfg = own_config(&stig::cache().join("fontconfig"))?;
        // SAFETY: SetCurrent builds the fonts of the configuration and takes its own reference; ours is dropped after.
        let set = unsafe {
            let set = fc::FcConfigSetCurrent(cfg);
            fc::FcConfigDestroy(cfg);
            set
        };
        if set == 0 {
            return Err(villa::Error::io(
                "fontconfig did not take its configuration",
            ));
        }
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
                // a pattern that names no slant leaves the upright one
                let mut slant: c_int = 0;
                fc::FcPatternGetInteger(p, c"slant".as_ptr(), 0, &mut slant);
                let file = CStr::from_ptr(file.cast()).to_string_lossy().into_owned();
                out.push(Cand {
                    file,
                    index,
                    upright: slant == 0,
                    cs: fc::FcCharSetCopy(cs),
                });
            }
            fc::FcFontSetDestroy(set);
        }
        fc::FcPatternDestroy(pat);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] (proof runs 10e and 10i: `window::a_gpu_run_writes_nothing_outside_its_own_cache` found fontconfig's user cache
    /// under `$XDG_CACHE_HOME/fontconfig`) The text of the configuration names drgnx's cache folder before it includes the
    /// system's: the first `<cachedir>` is ours, and the system file comes after it.
    #[test]
    fn the_configuration_names_the_editors_cache_folder_before_the_systems() {
        let xml = config_xml(
            Path::new("/c/drgnx/fontconfig"),
            Some("/sys-conf/fonts.conf"),
        );
        let ours = xml
            .find("<cachedir>/c/drgnx/fontconfig</cachedir>")
            .unwrap();
        let system = xml
            .find("<include ignore_missing=\"yes\">/sys-conf/fonts.conf")
            .unwrap();
        assert!(ours < system, "{xml}");
        assert_eq!(xml.matches("<cachedir>").count(), 1, "{xml}");
        // a path with markup in it stays text
        let odd = config_xml(Path::new("/c/a&b<c>"), None);
        assert!(
            odd.contains("<cachedir>/c/a&amp;b&lt;c&gt;</cachedir>"),
            "{odd}"
        );
    }

    /// [D] (proof runs pf8 and rn5: `FcConfigFilename(NULL)` started fontconfig's default configuration, which scanned the
    /// font folders and, in a job image whose folders look newer than the system's cache, wrote a cache under
    /// `$XDG_CACHE_HOME/fontconfig`, before the editor's own configuration existed) The system's file is named through
    /// the new configuration, and the editor's text includes it.
    #[test]
    fn the_system_file_is_named_through_the_new_configuration() {
        // SAFETY: a new configuration, destroyed at the end; its name string is read, not kept.
        let (file, xml) = unsafe {
            let cfg = fc::FcConfigCreate();
            assert!(!cfg.is_null());
            let file = system_file(cfg);
            fc::FcConfigDestroy(cfg);
            let xml = config_xml(Path::new("/c"), file.as_deref());
            (file, xml)
        };
        let file = file.expect("fontconfig names its main file");
        assert!(file.ends_with("fonts.conf"), "{file}");
        assert!(xml.contains(&format!(">{file}</include>")), "{xml}");
    }

    /// A role's weight chooses the font: the code font at 600 is another file than at 400.
    #[test]
    fn a_weight_of_the_code_font_has_a_file_of_its_own() {
        let first = |weight| {
            let key = ChainKey {
                family: "JetBrains Mono".into(),
                weight,
                italic: false,
                lang: None,
            };
            let list = sort(&key);
            list.iter()
                .take(4)
                .map(|c| format!("{} {}", c.file, c.index))
                .collect::<Vec<_>>()
        };
        let (regular, strong) = (first(400), first(600));
        assert!(regular[0].contains("JetBrains"), "{regular:?}");
        assert!(strong[0].contains("JetBrains"), "{strong:?}");
        assert_ne!(regular[0], strong[0], "{regular:?} {strong:?}");
    }
    /// [D] The configuration fontconfig reads from it lists drgnx's cache folder first, whatever the system's file says:
    /// the first folder fontconfig can write a cache in is under stig's cache folder.
    #[test]
    fn fontconfigs_first_cache_folder_is_under_the_editors_cache_folder() {
        let t = tempfile::tempdir().unwrap();
        stig::init_for_test(t.path());
        let ours = stig::cache().join("fontconfig");
        let cfg = own_config(&ours).unwrap();
        // SAFETY: the list belongs to CFG, which lives until the end of this block; its strings are read, not kept.
        let first = unsafe {
            let list = fc::FcConfigGetCacheDirs(cfg);
            let first = fc::FcStrListNext(list);
            let first = (!first.is_null()).then(|| {
                CStr::from_ptr(first.cast::<c_char>())
                    .to_string_lossy()
                    .into_owned()
            });
            fc::FcStrListDone(list);
            fc::FcConfigDestroy(cfg);
            first
        };
        stig::reset_for_test();
        assert_eq!(first.as_deref(), ours.to_str(), "its first cache folder");
        assert!(ours.starts_with(t.path()));
    }
}
