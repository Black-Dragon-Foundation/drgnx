//! Declarations (§4.4): what features say instead of where, and the defaults of §4.2.
//!
//! Kinds, places and their homes are data the hub and Lisp declare; the crate names none of them.

use crate::model::{Draft, Ref, Version};

/// What a view keeps for the next start, or why it keeps nothing. Each declaration of a view has one, with no default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keeps {
    State(KeptKind),
    /// Why the user loses nothing.
    Nothing(&'static str),
}

/// The name of a kind of place in a view. The app has the names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeptKind(pub &'static str);

/// One declaration. Declaring the same thing again changes nothing; a changed one replaces the old in its place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decl {
    TabKind {
        kind: String,
    },
    /// `keyed`: the key of a page is a part of what it is, so a window can have a tab for each key. Without it a window has
    /// one tab of the kind, and an open with another key changes that one.
    PageKind {
        kind: String,
        keyed: bool,
        title: String,
        icon: String,
        place: Option<String>,
        selects: Option<String>,
        view: Option<String>,
        keeps: Keeps,
    },
    /// A left place: a view of the left panel; `foot` places come after the others.
    Place {
        place: String,
        icon: String,
        /// The words of the place in the list of the views.
        title: &'static str,
        /// The command that shows the place and gives it the keys.
        command: &'static str,
        view: Option<String>,
        sections: Vec<String>,
        home: Option<String>,
        foot: bool,
        keeps: Keeps,
    },
    SelectionKind {
        kind: String,
        detail: Option<String>,
    },
    BottomKind {
        kind: String,
    },
    /// A layout preset (§8.2): Next Layout cycles them in declaration order.
    Preset(crate::preset::Preset),
    /// A tab of the side panel (the right region), in declaration order; the first one is the window's first tab.
    Panel(PanelDecl),
}

/// A tab of the side panel. `inspector`: it shows the window's selection (at most one panel is the inspector). `urgent`:
/// a count of attention items of this panel's name asks the user to look (the strip's "needs you" dot).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelDecl {
    pub name: String,
    pub icon: String,
    pub inspector: bool,
    pub urgent: bool,
    pub keeps: Keeps,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageKind {
    pub kind: String,
    pub keyed: bool,
    pub title: String,
    pub icon: String,
    pub place: Option<String>,
    pub selects: Option<String>,
    pub view: Option<String>,
    pub keeps: Keeps,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub place: String,
    pub icon: String,
    pub title: &'static str,
    pub command: &'static str,
    pub view: Option<String>,
    pub sections: Vec<String>,
    pub home: Option<String>,
    pub foot: bool,
    pub keeps: Keeps,
}

/// The declared kinds, in declaration order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KindTable {
    pub tab_kinds: Vec<String>,
    pub pages: Vec<PageKind>,
    pub places: Vec<Place>,
    pub selections: Vec<(String, Option<String>)>,
    pub bottom: Vec<String>,
    pub presets: Vec<crate::preset::Preset>,
    pub panels: Vec<PanelDecl>,
}

impl KindTable {
    /// The declared panel NAME.
    pub fn panel(&self, name: &str) -> Option<&PanelDecl> {
        self.panels.iter().find(|p| p.name == name)
    }

    /// The panel that shows the selection, when one is declared.
    pub fn inspector(&self) -> Option<&PanelDecl> {
        self.panels.iter().find(|p| p.inspector)
    }

    /// The panel a window starts on: the first declared one (none: the empty name).
    pub fn first_panel(&self) -> String {
        self.panels
            .first()
            .map(|p| p.name.clone())
            .unwrap_or_default()
    }

    pub fn page(&self, kind: &str) -> Option<&PageKind> {
        self.pages.iter().find(|p| p.kind == kind)
    }

    /// Whether A and B show the same thing: what an open, the one tab of a page and a layout that comes back match on. A
    /// file's `at` and a buffer's name are not part of it. The key of a page is, when its kind is declared `keyed`.
    pub fn same(&self, a: &Ref, b: &Ref) -> bool {
        match (a, b) {
            (Ref::File { path: a, .. }, Ref::File { path: b, .. }) => a == b,
            (Ref::Buffer { id: a, .. }, Ref::Buffer { id: b, .. }) => a == b,
            (
                Ref::Page { page_kind, key },
                Ref::Page {
                    page_kind: other,
                    key: with,
                },
            ) => {
                page_kind == other
                    && (key == with || !self.page(page_kind).is_some_and(|p| p.keyed))
            }
            (Ref::Session { id: a }, Ref::Session { id: b }) => a == b,
            (Ref::Output { channel: a }, Ref::Output { channel: b }) => a == b,
            _ => false,
        }
    }

    pub fn place(&self, place: &str) -> Option<&Place> {
        self.places.iter().find(|p| p.place == place)
    }

    /// The places in the order of the list of views: declaration order, the foot places last.
    pub fn in_order(&self) -> Vec<&Place> {
        let mut v: Vec<&Place> = self.places.iter().filter(|p| !p.foot).collect();
        v.extend(self.places.iter().filter(|p| p.foot));
        v
    }

    /// The place a window's left starts on: the first place without a home page (layout A: Files).
    pub fn default_place(&self) -> Option<String> {
        self.in_order()
            .into_iter()
            .find(|p| p.home.is_none())
            .map(|p| p.place.clone())
    }

    pub fn is_bottom(&self, kind: &str) -> bool {
        self.bottom.iter().any(|k| k == kind)
    }
}

/// Terminal sizes in columns and lines (§6.6): the builder's numbers where the spec names none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TtyDefaults {
    pub left: u32,
    pub left_min: u32,
    pub left_max: u32,
    pub right: u32,
    pub right_min: u32,
    pub right_max: u32,
    pub bottom: u32,
    pub bottom_min: u32,
    pub title_row: u32,
    pub status_bar: u32,
    pub split_min_w: u32,
    pub split_min_h: u32,
}

/// §4.2's sizes (logical px) and the limits of the Global Constraints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Defaults {
    pub title_row: u32,
    pub left: u32,
    pub left_min: u32,
    pub left_max: u32,
    pub right: u32,
    pub right_min: u32,
    pub right_max: u32,
    pub bottom: u32,
    pub bottom_min: u32,
    pub status_bar: u32,
    pub tab_strip: u32,
    pub breadcrumb: u32,
    pub region_header: u32,
    pub section_header: u32,
    pub folded_strip: u32,
    pub gap: u32,
    pub card_radius: u32,
    pub max_groups: usize,
    pub split_min_w: u32,
    pub split_min_h: u32,
    pub undo_cap: usize,
    pub closed_cap: usize,
    /// Logical px the pointer moves from the press before a tab drag starts.
    pub drag_px: u32,
    /// The left folds when the center of a graphical window would be under this with it open.
    pub fold_below: u32,
    /// Whether a click that only looks shows the file in the group's preview tab; else each file has a tab of its own.
    pub preview_tabs: bool,
    pub tty: TtyDefaults,
}

impl Default for Defaults {
    fn default() -> Self {
        Defaults {
            title_row: 38,
            left: 272,
            left_min: 200,
            left_max: 480,
            right: 392,
            right_min: 320,
            right_max: 560,
            bottom: 240,
            bottom_min: 120,
            status_bar: 24,
            tab_strip: 34,
            breadcrumb: 22,
            region_header: 34,
            section_header: 26,
            folded_strip: 44,
            gap: 6,
            card_radius: 10,
            max_groups: 8,
            split_min_w: 320,
            split_min_h: 160,
            undo_cap: 50,
            closed_cap: 20,
            drag_px: 4,
            fold_below: crate::fold::FOLD_PX.left_center_min,
            preview_tabs: true,
            tty: TtyDefaults {
                left: 24,
                left_min: 16,
                left_max: 48,
                right: 32,
                right_min: 24,
                right_max: 64,
                bottom: 10,
                bottom_min: 5,
                title_row: 1,
                status_bar: 1,
                split_min_w: 20,
                split_min_h: 5,
            },
        }
    }
}

impl Draft {
    /// Declare a kind, place or selection kind. Returns the version, bumped only when the table changed.
    pub fn declare(&mut self, d: Decl) -> Version {
        let changed = match d {
            Decl::TabKind { kind } => push_new(&mut self.kinds.tab_kinds, kind),
            Decl::BottomKind { kind } => push_new(&mut self.kinds.bottom, kind),
            Decl::Preset(p) => upsert(&mut self.kinds.presets, p, |a, b| a.name == b.name),
            Decl::Panel(p) => upsert(&mut self.kinds.panels, p, |a, b| a.name == b.name),
            Decl::SelectionKind { kind, detail } => {
                upsert(&mut self.kinds.selections, (kind, detail), |a, b| {
                    a.0 == b.0
                })
            }
            Decl::PageKind {
                kind,
                keyed,
                title,
                icon,
                place,
                selects,
                view,
                keeps,
            } => {
                let p = PageKind {
                    kind,
                    keyed,
                    title,
                    icon,
                    place,
                    selects,
                    view,
                    keeps,
                };
                upsert(&mut self.kinds.pages, p, |a, b| a.kind == b.kind)
            }
            Decl::Place {
                place,
                icon,
                title,
                command,
                view,
                sections,
                home,
                foot,
                keeps,
            } => {
                let p = Place {
                    place,
                    icon,
                    title,
                    command,
                    view,
                    sections,
                    home,
                    foot,
                    keeps,
                };
                upsert(&mut self.kinds.places, p, |a, b| a.place == b.place)
            }
        };
        if changed {
            // a window made before any place was declared starts on the default place now
            let dp = self.kinds.default_place();
            let first = self.kinds.first_panel();
            for w in &mut self.windows {
                if w.left.place.is_none() {
                    w.left.place = dp.clone();
                }
                if w.right.tab.is_empty() {
                    w.right.tab = first.clone();
                }
            }
            self.bump()
        } else {
            self.version
        }
    }

    pub fn kinds(&self) -> &KindTable {
        &self.kinds
    }

    pub fn defaults(&self) -> &Defaults {
        &self.defaults
    }

    /// What the settings say of closed tabs, the drag distance and the fold of the left. A lower count drops the oldest
    /// closed tabs at once, and each window folds as the new width says.
    pub fn set_limits(
        &mut self,
        closed_cap: usize,
        drag_px: u32,
        fold_below: u32,
        preview_tabs: bool,
    ) -> Result<Version, crate::model::Refusal> {
        let d = &mut self.defaults;
        let now = (closed_cap, drag_px, fold_below, preview_tabs);
        if (d.closed_cap, d.drag_px, d.fold_below, d.preview_tabs) == now {
            return Ok(self.version);
        }
        (d.closed_cap, d.drag_px, d.fold_below, d.preview_tabs) = now;
        for wi in 0..self.windows.len() {
            let closed = &mut self.windows[wi].closed_tabs;
            let more = closed.len().saturating_sub(closed_cap);
            closed.drain(..more);
            self.refold(wi);
        }
        Ok(self.bump())
    }
}

fn push_new(v: &mut Vec<String>, k: String) -> bool {
    if v.contains(&k) {
        false
    } else {
        v.push(k);
        true
    }
}

fn upsert<T: PartialEq>(v: &mut Vec<T>, x: T, key: impl Fn(&T, &T) -> bool) -> bool {
    match v.iter().position(|y| key(y, &x)) {
        Some(i) if v[i] == x => false,
        Some(i) => {
            v[i] = x;
            true
        }
        None => {
            v.push(x);
            true
        }
    }
}
