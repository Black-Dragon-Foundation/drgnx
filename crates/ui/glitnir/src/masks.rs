//! The glyph masks of one picture: where they are, and a hold on their memory (docs/develop/render-plan.md, "Bands").
//!
//! - **The places** ([`Masks`]) are found when the text is laid out, where each glyph is looked up anyway, and go with the
//!   run. They are good while the atlas has cleared no page since then ([`crate::atlas::Atlas::epoch`]).
//! - **The hold** ([`Held`]) is made once for a picture, with the atlases locked for that moment. It takes the pages that the
//!   picture reads, and looks up the masks of a run whose places are not good any more. After that the picture is painted
//!   with no lock, by any number of threads: a page that is held is never changed.

use crate::atlas::{A8, AtlasKind, AtlasSlot, Atlases, Bgra, GlyphId, Lcd, PageMemory};
use crate::prim::{Item, Prim};

/// Where the mask of one glyph is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Place {
    At(AtlasSlot),
    /// It has no mask (a space): nothing is drawn, and nothing is missing.
    Blank,
    /// Its mask is not in the atlas.
    #[default]
    Missing,
}

/// Where the masks of a run are: one place for each of its glyphs, then one for its ellipsis.
///
/// Two of these are always equal. They say where the masks are, not what the text shows, so a run whose masks went to
/// another page is the same picture and damages nothing.
#[derive(Clone, Debug, Default)]
pub struct Masks {
    /// The epoch of each atlas when the first place was found, by [`AtlasKind`].
    epochs: [u64; 3],
    /// The pages of each atlas that the places are on, one bit for each.
    pages: [u8; 3],
    places: Vec<Place>,
}

impl PartialEq for Masks {
    fn eq(&self, _: &Masks) -> bool {
        true
    }
}

impl Masks {
    /// No places yet, of glyphs that are looked up in A from now on. A page that A clears before the last one is found makes
    /// all of them old.
    pub fn new(a: &Atlases) -> Masks {
        Masks {
            epochs: a.epochs(),
            ..Masks::default()
        }
    }

    /// The place of the next glyph.
    pub fn push(&mut self, place: Place) {
        if let Place::At(s) = place {
            self.pages[s.kind as usize] |= 1 << s.page;
        }
        self.places.push(place);
    }

    /// They are the places of N glyphs, and still good in atlases of these EPOCHS.
    fn good(&self, n: usize, epochs: &[u64; 3]) -> bool {
        let kinds = self.epochs.iter().zip(epochs).zip(self.pages);
        self.places.len() == n
            && kinds
                .into_iter()
                .all(|((was, now), pages)| pages == 0 || was == now)
    }
}

/// The pages that a picture reads, until its paint ends.
#[derive(Default)]
pub(crate) struct Held {
    a8: Vec<Option<PageMemory<A8>>>,
    bgra: Vec<Option<PageMemory<Bgra>>>,
    lcd: Vec<Option<PageMemory<Lcd>>>,
    /// The places that were looked up again ([`Item::found`]).
    found: Vec<Vec<Place>>,
    /// How many of them are of text.
    pub(crate) looked_up: u64,
}

/// The texels of a page.
pub(crate) enum Texels<'a> {
    A8(&'a [A8]),
    Bgra(&'a [Bgra]),
    Lcd(&'a [Lcd]),
}

impl Held {
    /// What the items of LISTS read, from ATLASES. Icons whose mask was never made get it here. Each page counts as used
    /// once.
    pub(crate) fn of(atlases: &mut Atlases, lists: &mut [(&[Prim], &mut [Item])]) -> Held {
        // the icons first: a mask that is made can clear a page
        for (prims, items) in lists.iter() {
            for item in items.iter() {
                if let Prim::Sprite { key, .. } = &prims[item.at] {
                    crate::icon::ensure(atlases, key);
                }
            }
        }
        let epochs = atlases.epochs();
        let mut pages = [0u8; 3];
        let (mut found, mut looked_up) = (Vec::new(), 0);
        for (prims, items) in lists {
            for item in items.iter_mut() {
                let run = match &prims[item.at] {
                    Prim::Text { run, .. } => Some(run),
                    Prim::Sprite { .. } => None,
                    _ => continue,
                };
                if let Some(run) = run
                    && run.masks.good(run.keys().count(), &epochs)
                {
                    for (all, of_run) in pages.iter_mut().zip(run.masks.pages) {
                        *all |= of_run;
                    }
                    continue;
                }
                let mut again = Masks::default();
                match &prims[item.at] {
                    Prim::Sprite { key, .. } => again.push(atlases.place(AtlasKind::A8, key)),
                    Prim::Text { run, .. } => {
                        for (kind, key) in run.keys() {
                            again.push(atlases.place(kind, &key));
                        }
                        looked_up += again.places.len() as u64;
                    }
                    _ => {}
                }
                for (all, of_run) in pages.iter_mut().zip(again.pages) {
                    *all |= of_run;
                }
                item.found = Some(found.len());
                found.push(again.places);
            }
        }
        Held {
            a8: atlases.a8.hold(pages[AtlasKind::A8 as usize]),
            bgra: atlases.bgra.hold(pages[AtlasKind::Bgra as usize]),
            lcd: atlases.lcd.hold(pages[AtlasKind::Lcd as usize]),
            found,
            looked_up,
        }
    }

    /// The places of the masks of ITEM; OWN are those that its run carries.
    pub(crate) fn places<'a>(&'a self, item: &Item, own: Option<&'a Masks>) -> &'a [Place] {
        match (item.found, own) {
            (Some(n), _) => &self.found[n],
            (None, Some(own)) => &own.places,
            (None, None) => &[],
        }
    }

    /// The texels of the page that S is on.
    pub(crate) fn page(&self, s: &AtlasSlot) -> Option<Texels<'_>> {
        Some(match s.kind {
            AtlasKind::A8 => Texels::A8(self.a8.get(s.page)?.as_ref()?),
            AtlasKind::Bgra => Texels::Bgra(self.bgra.get(s.page)?.as_ref()?),
            AtlasKind::Lcd => Texels::Lcd(self.lcd.get(s.page)?.as_ref()?),
        })
    }
}

impl Atlases {
    /// The epoch of each atlas, by [`AtlasKind`].
    pub fn epochs(&self) -> [u64; 3] {
        [self.a8.epoch(), self.bgra.epoch(), self.lcd.epoch()]
    }

    /// Where the mask of KEY is in KIND's atlas (not a use).
    pub fn place(&self, kind: AtlasKind, key: &GlyphId) -> Place {
        match kind {
            AtlasKind::A8 => self.a8.place(key),
            AtlasKind::Bgra => self.bgra.place(key),
            AtlasKind::Lcd => self.lcd.place(key),
        }
    }
}
