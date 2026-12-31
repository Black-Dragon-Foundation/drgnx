//! The glyph atlases (design §6.2–6.3; Task 15's approved case): the one host raster chrome uses.
//!
//! Two atlases, as GPUI's monochrome and polychrome sprites: `Atlas<A8>` holds coverage masks, tinted by a run's
//! colour at compose; `Atlas<Bgra>` holds colour glyphs (an emoji), premultiplied, composed as they are and
//! never tinted. Each atlas is up to [`PAGES`] pages of [`PAGE`]² texels (a texture array); a page is packed in
//! shelves. When a mask fits on no page and all pages exist, the least recently used page is cleared and reused:
//! eviction is per page, LRU across pages. A key is (font, glyph, size in device px, scale × 120); a miss counter per
//! atlas says how often the host rasterised.
//!
//! Lucide icons are masks too ([`ICON_FONT`] as their font id), so a sprite is an A8 entry tinted like text.
//!
//! **A page that a picture reads is never changed.** A page's texels are counted ([`Atlas::hold`]). A mask that is put on a
//! page that somebody holds goes into a copy of it, and a page that is cleared then gets new memory; the old texels go with
//! their last holder. With no holder both are done in place. So an atlas has [`PAGES`] pages at most, and beside them there
//! are only those that a picture is painted from now.
//!
//! One pair serves a process ([`with_shared`]): the shell's chrome text puts its glyphs there, and a scene's chrome
//! primitives on window layers are composed from it.

use crate::masks::Place;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

static SHARED: Mutex<Option<Atlases>> = Mutex::new(None);

/// F over the process's atlases.  Never call it from inside F (the lock is not re-entrant).
pub fn with_shared<R>(f: impl FnOnce(&mut Atlases) -> R) -> R {
    let mut g = saman::lock(&SHARED);
    f(g.get_or_insert_with(Atlases::default))
}

/// A page's side, texels.
pub const PAGE: u32 = 1024;
/// The most pages an atlas grows to before it evicts.
pub const PAGES: usize = 4;
/// The font id of the icon masks (Lucide, rasterised once per size and scale).
pub const ICON_FONT: u32 = u32::MAX;
/// The font id of the tiles of a picture. They go to pages of their own, so a picture takes no page from a glyph.
pub const PICTURE_FONT: u32 = u32::MAX - 1;
/// The most pages an atlas holds for the tiles of pictures, beside its [`PAGES`] for glyphs: 4 MiB texels each.
pub const PICTURE_PAGES: usize = 4;
/// The side of a tile of a picture: four fit a page, with the texel of padding.
pub const PICTURE_TILE: u32 = PAGE / 2 - 1;

/// One mask's key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GlyphId {
    pub font: u32,
    pub glyph: u32,
    /// The run's size, device px.
    pub size_px: u32,
    /// The scale × 120 (1.0 → 120).
    pub scale120: u32,
}

/// Which atlas a glyph lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AtlasKind {
    A8,
    Bgra,
    /// Coverage per subpixel (LCD text, `stafr::lcd`).
    Lcd,
}

/// A rasterised mask as the host hands it over: `w` × `h`, its top-left `bearing_x` right of the pen and `bearing_y`
/// above the baseline. A8: one coverage byte per texel; BGRA: one premultiplied ARGB word (Cairo order) per texel; LCD:
/// one coverage byte per channel of the pixel (`0x00RRGGBB`), in the order of the screen's pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Mask {
    pub w: u32,
    pub h: u32,
    pub bearing_x: i32,
    pub bearing_y: i32,
    pub data: MaskData,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MaskData {
    A8(Vec<u8>),
    Bgra(Vec<u32>),
    Lcd(Vec<Lcd>),
}

impl Mask {
    pub fn kind(&self) -> AtlasKind {
        match self.data {
            MaskData::A8(_) => AtlasKind::A8,
            MaskData::Bgra(_) => AtlasKind::Bgra,
            MaskData::Lcd(_) => AtlasKind::Lcd,
        }
    }
}

/// Where a mask sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasSlot {
    pub kind: AtlasKind,
    pub page: usize,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub bearing_x: i32,
    pub bearing_y: i32,
}

/// A page's texels.
pub trait Texel: Copy + Default {
    const KIND: AtlasKind;
    fn of(d: &MaskData) -> Option<&[Self]>;
}

/// The coverage atlas's texel.
pub type A8 = u8;
/// The colour atlas's texel: premultiplied ARGB, Cairo's order.
pub type Bgra = u32;

/// The LCD atlas's texel: the coverage of the pixel's red, green and blue subpixels (`0x00RRGGBB`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lcd(pub u32);

impl Lcd {
    /// The coverage of the red, green and blue subpixels.
    pub fn rgb(self) -> (u32, u32, u32) {
        (self.0 >> 16 & 0xff, self.0 >> 8 & 0xff, self.0 & 0xff)
    }
}

impl Texel for A8 {
    const KIND: AtlasKind = AtlasKind::A8;
    fn of(d: &MaskData) -> Option<&[Self]> {
        match d {
            MaskData::A8(v) => Some(v.as_slice()),
            _ => None,
        }
    }
}

impl Texel for Bgra {
    const KIND: AtlasKind = AtlasKind::Bgra;
    fn of(d: &MaskData) -> Option<&[Self]> {
        match d {
            MaskData::Bgra(v) => Some(v.as_slice()),
            _ => None,
        }
    }
}

impl Texel for Lcd {
    const KIND: AtlasKind = AtlasKind::Lcd;
    fn of(d: &MaskData) -> Option<&[Self]> {
        match d {
            MaskData::Lcd(v) => Some(v.as_slice()),
            _ => None,
        }
    }
}

/// The texels of one page, [`PAGE`]² of them, by rows.
pub type PageMemory<T> = Arc<Vec<T>>;

fn blank_page<T: Texel>() -> PageMemory<T> {
    Arc::new(vec![T::default(); (PAGE * PAGE) as usize])
}

/// A number that no atlas of the process had before.
fn new_epoch() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

struct Page<T> {
    texels: PageMemory<T>,
    /// Shelves: (top, height, next free x).
    shelves: Vec<(u32, u32, u32)>,
    /// The next shelf's top.
    top: u32,
    /// The newest use of any entry on the page.
    used: u64,
    /// The page holds the tiles of pictures.
    picture: bool,
}

impl<T: Texel> Page<T> {
    fn new() -> Self {
        Page {
            texels: blank_page(),
            shelves: Vec::new(),
            top: 0,
            used: 0,
            picture: false,
        }
    }

    /// Room for a W × H mask (one texel of padding right and below): its top-left, or None.
    fn place(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let (pw, ph) = (w + 1, h + 1);
        if pw > PAGE || ph > PAGE {
            return None;
        }
        for s in &mut self.shelves {
            if ph <= s.1 && s.2 + pw <= PAGE {
                let at = (s.2, s.0);
                s.2 += pw;
                return Some(at);
            }
        }
        if self.top + ph > PAGE {
            return None;
        }
        let at = (0, self.top);
        self.shelves.push((self.top, ph, pw));
        self.top += ph;
        Some(at)
    }

    fn clear(&mut self) {
        match Arc::get_mut(&mut self.texels) {
            Some(texels) => texels.fill(T::default()),
            None => self.texels = blank_page(),
        }
        self.shelves.clear();
        self.top = 0;
    }
}

/// One atlas.
pub struct Atlas<T> {
    pages: Vec<Page<T>>,
    slots: HashMap<GlyphId, AtlasSlot>,
    /// The keys that have no mask to hold (a space, a mask larger than a page): a run that asks for one lacks nothing.
    /// They stay when a page goes, as they have no room on one.
    blank: HashSet<GlyphId>,
    tick: u64,
    misses: u64,
    evictions: u64,
    epoch: u64,
}

impl<T: Texel> Default for Atlas<T> {
    fn default() -> Self {
        Atlas {
            pages: Vec::new(),
            slots: HashMap::new(),
            blank: HashSet::new(),
            tick: 0,
            misses: 0,
            evictions: 0,
            epoch: new_epoch(),
        }
    }
}

impl<T: Texel> Atlas<T> {
    /// KEY's slot, a use (the page's LRU tick).
    pub fn get(&mut self, key: &GlyphId) -> Option<AtlasSlot> {
        let s = *self.slots.get(key)?;
        self.tick += 1;
        self.pages[s.page].used = self.tick;
        Some(s)
    }

    /// Whether KEY is held (not a use).
    pub fn contains(&self, key: &GlyphId) -> bool {
        self.slots.contains_key(key)
    }

    /// Whether KEY was asked for and has no mask to hold.
    pub fn is_blank(&self, key: &GlyphId) -> bool {
        self.blank.contains(key)
    }

    /// Another number after each page that was cleared, and one of its own for each atlas: while it is the same, each mask is
    /// where it was.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Where KEY's mask is (not a use).
    pub fn place(&self, key: &GlyphId) -> Place {
        match self.slots.get(key) {
            Some(s) => Place::At(*s),
            None if self.is_blank(key) => Place::Blank,
            None => Place::Missing,
        }
    }

    /// The texels of the pages in PAGES (a bit for each), for a picture that reads them: they stay as they are now for as
    /// long as it holds them. A use of each of these pages.
    pub fn hold(&mut self, pages: u8) -> Vec<Option<PageMemory<T>>> {
        self.tick += 1;
        let tick = self.tick;
        let held = self.pages.iter_mut().enumerate().map(|(n, p)| {
            (pages >> n & 1 == 1).then(|| {
                p.used = tick;
                Arc::clone(&p.texels)
            })
        });
        held.collect()
    }

    /// The memory of the pages, to see when it goes.
    pub fn memory(&self) -> Vec<Weak<Vec<T>>> {
        self.pages
            .iter()
            .map(|p| Arc::downgrade(&p.texels))
            .collect()
    }

    /// KEY's slot; on a miss MASK makes it (counted). None when MASK is of the other atlas's kind or larger than a
    /// page.
    pub fn get_or_insert(
        &mut self,
        key: GlyphId,
        mask: impl FnOnce() -> Option<Mask>,
    ) -> Option<AtlasSlot> {
        if let Some(s) = self.get(&key) {
            return Some(s);
        }
        let slot = mask().and_then(|m| {
            self.misses += 1;
            self.insert(key, &m)
        });
        if slot.is_none() {
            self.blank.insert(key);
        }
        slot
    }

    fn insert(&mut self, key: GlyphId, m: &Mask) -> Option<AtlasSlot> {
        let src = T::of(&m.data)?;
        if src.len() != (m.w * m.h) as usize {
            return None;
        }
        self.tick += 1;
        // glyphs and the tiles of pictures have pages of their own, and each kind evicts only its own
        let picture = key.font == PICTURE_FONT;
        let most = if picture { PICTURE_PAGES } else { PAGES };
        let mut at = None;
        for (i, p) in self.pages.iter_mut().enumerate() {
            if p.picture != picture {
                continue;
            }
            // a page that was given back gets memory again
            if p.texels.is_empty() {
                p.texels = blank_page();
            }
            if let Some(xy) = p.place(m.w, m.h) {
                at = Some((i, xy));
                break;
            }
        }
        if at.is_none() && self.pages.iter().filter(|p| p.picture == picture).count() < most {
            let mut p = Page::new();
            p.picture = picture;
            let xy = p.place(m.w, m.h)?;
            self.pages.push(p);
            at = Some((self.pages.len() - 1, xy));
        }
        if at.is_none() {
            // every page full: the least recently used page of the kind goes
            let lru = (0..self.pages.len())
                .filter(|i| self.pages[*i].picture == picture)
                .min_by_key(|i| self.pages[*i].used)?;
            self.pages[lru].clear();
            self.slots.retain(|_, s| s.page != lru);
            self.evictions += 1;
            self.epoch = new_epoch();
            let xy = self.pages[lru].place(m.w, m.h)?;
            at = Some((lru, xy));
        }
        let (page, (x, y)) = at?;
        let p = &mut self.pages[page];
        // a copy of the page when a picture holds it
        let texels = Arc::make_mut(&mut p.texels);
        for row in 0..m.h {
            let d = ((y + row) * PAGE + x) as usize;
            let s = (row * m.w) as usize;
            texels[d..d + m.w as usize].copy_from_slice(&src[s..s + m.w as usize]);
        }
        p.used = self.tick;
        let slot = AtlasSlot {
            kind: T::KIND,
            page,
            x,
            y,
            w: m.w,
            h: m.h,
            bearing_x: m.bearing_x,
            bearing_y: m.bearing_y,
        };
        self.slots.insert(key, slot);
        Some(slot)
    }

    /// The tiles of pictures go and their pages give their memory back: no picture is in view. A picture that shows again
    /// puts its tiles in anew.
    pub fn release_pictures(&mut self) {
        let mut gone = 0u8;
        for (n, p) in self.pages.iter_mut().enumerate() {
            if p.picture && !p.texels.is_empty() {
                gone |= 1 << n;
                p.texels = Arc::new(Vec::new());
                p.shelves.clear();
                p.top = 0;
            }
        }
        if gone != 0 {
            self.slots.retain(|_, s| gone >> s.page & 1 == 0);
            self.epoch = new_epoch();
        }
    }

    /// The bytes that the pages hold now.
    pub fn bytes(&self) -> usize {
        self.pages
            .iter()
            .map(|p| p.texels.len() * size_of::<T>())
            .sum()
    }

    /// The texel at (X, Y) of SLOT's mask.
    pub fn texel(&self, slot: &AtlasSlot, x: u32, y: u32) -> T {
        let p = &self.pages[slot.page];
        p.texels[((slot.y + y) * PAGE + slot.x + x) as usize]
    }

    /// How many masks were rasterised (misses), and how many pages were evicted.
    pub fn misses(&self) -> u64 {
        self.misses
    }

    pub fn evictions(&self) -> u64 {
        self.evictions
    }

    pub fn pages(&self) -> usize {
        self.pages.len()
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// The three atlases.
#[derive(Default)]
pub struct Atlases {
    pub a8: Atlas<A8>,
    pub bgra: Atlas<Bgra>,
    pub lcd: Atlas<Lcd>,
}

impl Atlases {
    /// KEY's slot in KIND's atlas; on a miss MASK makes it.
    pub fn get_or_insert(
        &mut self,
        kind: AtlasKind,
        key: GlyphId,
        mask: impl FnOnce() -> Option<Mask>,
    ) -> Option<AtlasSlot> {
        match kind {
            AtlasKind::A8 => self.a8.get_or_insert(key, mask),
            AtlasKind::Bgra => self.bgra.get_or_insert(key, mask),
            AtlasKind::Lcd => self.lcd.get_or_insert(key, mask),
        }
    }
}

/// A colour strike (a fixed bitmap size, e.g. Noto Color Emoji's 109 px) scaled to the run's size once, before it
/// goes into the atlas: a box filter over premultiplied texels (bilinear when enlarging). `strike_px` is the strike's
/// em size, `size_px` the run's; the bearings scale with it.
pub fn scale_strike(m: &Mask, strike_px: u32, size_px: u32) -> Mask {
    let MaskData::Bgra(src) = &m.data else {
        return m.clone();
    };
    if strike_px == 0 || strike_px == size_px || m.w == 0 || m.h == 0 {
        return m.clone();
    }
    let f = f64::from(size_px) / f64::from(strike_px);
    let w = ((f64::from(m.w) * f).round() as u32).max(1);
    let h = ((f64::from(m.h) * f).round() as u32).max(1);
    let mut out = vec![0u32; (w * h) as usize];
    let (sx, sy) = (f64::from(m.w) / f64::from(w), f64::from(m.h) / f64::from(h));
    for y in 0..h {
        for x in 0..w {
            // the source box under this texel
            let (x0, x1) = (f64::from(x) * sx, f64::from(x + 1) * sx);
            let (y0, y1) = (f64::from(y) * sy, f64::from(y + 1) * sy);
            let mut acc = [0f64; 4];
            let mut area = 0f64;
            let mut yy = y0.floor() as u32;
            while f64::from(yy) < y1 && yy < m.h {
                let wy = (y1.min(f64::from(yy + 1)) - y0.max(f64::from(yy))).max(0.0);
                let mut xx = x0.floor() as u32;
                while f64::from(xx) < x1 && xx < m.w {
                    let wx = (x1.min(f64::from(xx + 1)) - x0.max(f64::from(xx))).max(0.0);
                    let a = wx * wy;
                    let p = src[(yy * m.w + xx) as usize];
                    for (c, v) in acc.iter_mut().enumerate() {
                        *v += a * f64::from((p >> (24 - 8 * c)) & 0xff);
                    }
                    area += a;
                    xx += 1;
                }
                yy += 1;
            }
            let px = acc.iter().enumerate().fold(0u32, |o, (c, v)| {
                o | ((((v / area.max(1e-9)).round() as u32).min(255)) << (24 - 8 * c))
            });
            out[(y * w + x) as usize] = px;
        }
    }
    Mask {
        w,
        h,
        bearing_x: (f64::from(m.bearing_x) * f).round() as i32,
        bearing_y: (f64::from(m.bearing_y) * f).round() as i32,
        data: MaskData::Bgra(out),
    }
}
