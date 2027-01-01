//! The menus (docs/guide/menus.md): the rows of the thing that was clicked, or that has the keys, over everything else in
//! its window. There is one at a time. [`App::lay_over`] is the way of each layer over a window: it ends the menu and the
//! layer that was there.
//!
//! [`Menus`] holds the open menu, and only this module writes it. What a menu is about is a [`Target`]: its rows are asked
//! for when it opens and once more when one runs, so a row never acts on another thing than the one it was opened on.

mod at;
mod place;
mod rows;

use kvardi::{Lp, WindowPos};
use lykill::{KeyCode, KeyEvent, Named};
use mynd::kit::{MENU_ROW, MenuRow, State, size};
use mynd::{InstanceId, LpRect, Obj};
use serde_json::json;
use tafl::{AnyObj, Engine, List, Origin};

use crate::chrome::LayerKind;
use crate::frame::{App, Changed};
use crate::models::{Keep, order};
use at::Found;
pub(crate) use place::At;
use place::MOVED;
pub(crate) use rows::{NOTHING_SELECTED, READ_ONLY, Row, Target, nothing_to_compare, takes_tab};

/// The document, the group of its rows, and the tag of its list.
pub(crate) const NAME: &str = "menu";

tafl::model! {
    /// A row of the open menu, and how it is marked.
    pub struct Item {
        pub row: Keep<MenuRow>,
        pub lit: Keep<Option<State>>,
    }
}

bod::command! {
    id: "menu.open",
    title: "Open the menu",
    doc: "Open the menu of the thing that has the keys: a text, a row, a tab. Up and Down to choose, Enter to run, Esc to close. A right click opens the menu of the thing under the pointer.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(json!({ "menu": "open" })),
}

bod::command! {
    id: "menu.choose",
    title: "Run a row of the menu",
    doc: "Run the row of the open menu that was clicked, on the thing that the menu was opened on.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(json!({ "menu": "choose" })),
}

/// What the pointer asks of the menus. It waits with the keys, as a menu needs the texts' measures.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Ask {
    /// The menu of the thing at this place.
    At((Lp, Lp)),
    /// The menu of what has the keys.
    Keys,
    /// The list of the views, under the title of the left panel.
    Views,
    /// The secondary button went up here.
    Up((Lp, Lp)),
    /// This row was clicked.
    Row(usize),
}

/// Why a menu ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Why {
    /// A row runs.
    Ran,
    /// Esc, the arrow back, Tab, or a click beside it.
    Left,
    /// Another menu, or a layer, takes its place.
    Replaced,
    /// The thing it is about, or the layer under it, is gone.
    Gone,
    /// Its window lost the keys, changed its size, or is closed.
    Window,
}

/// The menu that is open.
struct Open {
    os: u64,
    on: Target,
    rows: Vec<Row>,
    /// The one marked row.
    mark: Option<usize>,
    /// The keys marked it, and not the pointer.
    by_keys: bool,
    /// Where the button went down that opened the menu, until it goes up, and the row that lay there.
    press: Option<(Lp, Lp)>,
    under: Option<usize>,
    /// The layer it was opened over.
    over: Option<InstanceId>,
}

/// The menus' model: the objects of the rows, and the menu that is open.
pub struct Menus {
    list: List<Item>,
    /// The objects that were made so far; the first `shown` are in the list.
    items: Vec<Obj<Item>>,
    shown: usize,
    open: Option<Open>,
    /// The window where a press closed the menu: its release does nothing.
    swallow: Option<u64>,
    /// Where the list of [`App::show_list`] stands.
    listed: Option<(u64, LpRect)>,
}

impl Menus {
    pub fn new(e: &mut Engine) -> Menus {
        Menus {
            list: e.list::<Item>(),
            items: Vec::new(),
            shown: 0,
            open: None,
            swallow: None,
            listed: None,
        }
    }

    /// The documents are made again: no menu is open in the new ones.
    pub(crate) fn forget(&mut self) {
        self.open = None;
    }

    /// The document of the menu, in DOCS.
    pub fn install(&self, docs: &mut mynd::Documents) {
        let list = self.list;
        docs.register(NAME, move |ui, _| {
            ui.menu(list, ("Menu", NAME), |ui, it: Obj<Item>| {
                let does = ("menu.choose", it.erase());
                ui.menu_item(move |r| it.row(r).0, move |r| it.lit(r).0, does);
            })
            .shrink();
            Ok(())
        });
    }

    /// The list holds ROWS.
    fn write(&mut self, e: &mut Engine, rows: &[MenuRow]) {
        let (list, items, shown) = (self.list, &mut self.items, self.shown);
        e.write(Origin::Model, |w| {
            for (i, row) in rows.iter().enumerate() {
                let item = Item {
                    row: Keep(row.clone()),
                    lit: Keep(None),
                };
                match items.get(i) {
                    Some(o) => o.update(w, |m| *m = item),
                    None => items.push(w.insert(item)),
                }
            }
            let of = |n: usize| -> Vec<(u64, Obj<Item>)> {
                (0..).zip(items.iter().take(n).copied()).collect()
            };
            order(w, list, &of(shown), &of(rows.len()));
        });
        self.shown = rows.len();
    }

    /// Row MARK of a list that takes no key is lit, strongly when the user chose it.
    fn light_at(&self, e: &mut Engine, mark: Option<usize>, chosen: bool) {
        let lit = if chosen {
            State::MenuOn
        } else {
            State::MenuHover
        };
        e.write(Origin::Model, |w| {
            for (i, o) in self.items.iter().take(self.shown).enumerate() {
                let now = Keep((mark == Some(i)).then_some(lit));
                o.update(w, |m| m.lit = now);
            }
        });
    }

    /// The marked row is drawn so.
    fn light(&self, e: &mut Engine) {
        let Some(open) = &self.open else { return };
        let lit = if open.by_keys {
            State::MenuOn
        } else {
            State::MenuHover
        };
        e.write(Origin::Model, |w| {
            for (i, o) in self.items.iter().take(self.shown).enumerate() {
                let now = Keep((open.mark == Some(i)).then_some(lit));
                o.update(w, |m| m.lit = now);
            }
        });
    }

    /// The row whose object is O.
    fn row_of(&self, o: AnyObj) -> Option<usize> {
        let mut items = self.items.iter().take(self.shown);
        items.position(|x| x.erase() == o)
    }
}

/// ROWS as they are drawn, with the key that KEY names for a command. The reason stands under the last row of a part that
/// cannot run because of it.
fn drawn(rows: &[Row], key: impl Fn(&str) -> String) -> Vec<MenuRow> {
    let last = |i: usize, why: &str| {
        let mut rest = rows[i + 1..].iter().take_while(|r| !r.part);
        !rest.any(|r| r.off == Some(why))
    };
    let rows = rows.iter().enumerate().map(|(i, r)| MenuRow {
        words: r.words.clone(),
        key: r.key.clone().unwrap_or_else(|| key(r.id)),
        part: r.part && i > 0,
        off: r.off.is_some(),
        why: r.off.filter(|why| last(i, why)).unwrap_or_default().into(),
        danger: r.danger,
        on: r.on,
        sign: r.sign.as_ref().map(|(sign, number)| {
            let colour = crate::agents::identity(sign, *number);
            (crate::agents::mark(sign, *number), colour)
        }),
        icon: r.icon.clone(),
        read: false,
    });
    rows.collect()
}

/// The place from the top of the menu of each of ROWS, without the line over it and the reason under it.
fn spans(rows: &[MenuRow]) -> Vec<(f32, f32)> {
    let mut y = size::S1;
    let spans = rows.iter().map(|r| {
        let top = y + if r.part { size::MENU_RULE } else { 0.0 };
        y += r.height();
        (top, top + size::TREE_ROW)
    });
    spans.collect()
}

/// The row after AT of N rows; UP: the one before it. After the last one comes the first one.
fn step(at: Option<usize>, n: usize, up: bool) -> usize {
    match (at, up) {
        (None, false) => 0,
        (None, true) => n - 1,
        (Some(i), false) => (i + 1) % n,
        (Some(i), true) => (i + n - 1) % n,
    }
}

impl App {
    /// The one way to put WHAT over window OS: the menu ends, and so does another layer that was there.
    pub(crate) fn lay_over(&mut self, os: u64, what: LayerKind) {
        self.complete_close(os);
        self.close_menu_of(os, Why::Replaced);
        if what != LayerKind::Letters {
            self.end_tiles();
        }
        if what != LayerKind::Palette {
            self.palette_close(os);
        }
        if what != LayerKind::Small {
            self.close_small(os);
        }
        if what != LayerKind::Projects {
            self.close_projects(os);
        }
        // something else takes the place of the question: that is a "no"
        if what != LayerKind::Folder && self.folders.at == Some(os) {
            self.folder_press("window.folder-cancel");
            self.close_folder_ask();
        }
        if what != LayerKind::Drawer && self.docs.drawer_root(os).is_some() {
            self.close_agents_drawer(os);
        }
        if what != LayerKind::LeftDrawer {
            self.close_left_drawer(os);
        }
    }

    /// ASK of window OS waits for the run loop, with the keys.
    pub(crate) fn queue_menu(&mut self, os: u64, ask: Ask) {
        self.keys_in.push((os, crate::keys::Input::Menu(ask)));
    }

    /// ASK of window OS is done.
    pub(crate) fn run_menu(&mut self, b: &saman::Blocking, os: u64, ask: Ask) -> Changed {
        match ask {
            Ask::Keys => self
                .menu_by_keys(b, os)
                .unwrap_or_else(|e| self.command_failed_in(os, "menu.open", &e)),
            Ask::At(at) => {
                let closed = self.close_menu(Why::Replaced);
                match self.thing_at(os, at) {
                    Some(found) => self.open_menu(b, os, found, At::Pointer(at)),
                    None => closed,
                }
            }
            Ask::Row(i) => self.menu_run(b, os, i),
            Ask::Views => {
                self.close_menu(Why::Replaced);
                match self.place_of(os, "panel-title") {
                    Some(title) => self.open_menu(
                        b,
                        os,
                        Found {
                            on: Target::Views,
                            ring: None,
                        },
                        At::Thing(title),
                    ),
                    None => self.all_dirty(),
                }
            }
            Ask::Up(at) => {
                let on = self.menu_row_at(os, at);
                let Some(open) = self.menus.open.as_mut().filter(|o| o.os == os) else {
                    return Changed::Nothing;
                };
                let Some(from) = open.press.take() else {
                    return Changed::Nothing;
                };
                let far = (at.0.0 - from.0.0).hypot(at.1.0 - from.1.0) >= MOVED;
                let runs = on.filter(|i| far && Some(*i) != open.under && !open.rows[*i].danger);
                runs.map_or(Changed::Nothing, |i| self.menu_run(b, os, i))
            }
        }
    }

    /// `menu.open` in window OS.
    pub(crate) fn menu_by_keys(&mut self, b: &saman::Blocking, os: u64) -> villa::Result<Changed> {
        self.close_menu(Why::Replaced);
        let none = || villa::Error::invalid("There is no menu at this place.");
        let (found, at) = self.thing_with_keys(os).ok_or_else(none)?;
        Ok(self.open_menu(b, os, found, at))
    }

    /// The menu of FOUND opens at AT over window OS.
    fn open_menu(&mut self, b: &saman::Blocking, os: u64, found: Found, at: At) -> Changed {
        self.complete_close(os);
        let rows = self.rows_on(os, &found.on);
        let rows = rows::with_acts(found.on.place(), rows);
        if rows.is_empty() {
            return self.all_dirty();
        }
        let drawn = drawn(&rows, |id| self.chord_of(id));
        let spans = spans(&drawn);
        let reds = rows.iter().zip(&spans).filter(|(r, _)| r.danger);
        let reds: Vec<(f32, f32)> = reds.map(|(_, s)| *s).collect();
        let mut size = self.menu_size(b, os, &drawn);
        // the choices under a field are as wide as it
        if let (Target::Start(_), At::Thing(field)) = (&found.on, at) {
            size.0 = size.0.max(field.w.0);
        }
        let rect = place::place(at, size, self.palette_area(os), &reds);
        let press = match at {
            At::Pointer(at) => Some(at),
            At::Row(_) | At::Thing(_) | At::Over(_) => None,
        };
        let under = press.filter(|p| rect.contains(*p)).and_then(|p| {
            let y = p.1.0 - rect.y.0;
            spans.iter().position(|(from, to)| *from <= y && y < *to)
        });
        self.menus.write(&mut self.engine, &drawn);
        let over = self.docs.layer(os).map(|(_, i)| i);
        if let Err(e) = self.docs.open_menu(&mut self.engine, os, rect) {
            tracing::warn!("the menu could not be opened: {e}");
            return Changed::Nothing;
        }
        let by_keys = press.is_none();
        self.menus.open = Some(Open {
            os,
            on: found.on,
            rows,
            mark: by_keys.then_some(0),
            by_keys,
            press,
            under,
            over,
        });
        self.menus.light(&mut self.engine);
        let docs = self.docs.documents();
        docs.mark_menu(os, found.ring);
        docs.hover(os, None);
        // it is there from now, not from the next frame: the next key is for it
        docs.sync(&mut self.engine);
        self.all_dirty()
    }

    /// ROWS stand under CARET in window OS as a list that takes no key (`app::complete`), MARK of them lit. False when
    /// a menu is there, or it cannot be drawn.
    pub(crate) fn show_list(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        rows: &[MenuRow],
        at: At,
        mark: Option<usize>,
        chosen: bool,
    ) -> bool {
        if self.menus.open.is_some() {
            return false;
        }
        let size = self.menu_size(b, os, rows);
        let rect = place::place(at, size, self.palette_area(os), &[]);
        self.menus.write(&mut self.engine, rows);
        self.menus.light_at(&mut self.engine, mark, chosen);
        self.docs.close_menu(&mut self.engine, os);
        if let Err(e) = self.docs.open_list(&mut self.engine, os, rect) {
            tracing::warn!("the list could not be opened: {e}");
            return false;
        }
        self.docs.documents().sync(&mut self.engine);
        self.menus.listed = Some((os, rect));
        true
    }

    /// Whether AT of window OS is on the list that [`App::show_list`] shows.
    pub(crate) fn on_list(&self, os: u64, at: (Lp, Lp)) -> bool {
        let listed = self.menus.listed.as_ref();
        listed.is_some_and(|(w, rect)| *w == os && rect.contains(at))
    }

    /// The list of [`App::show_list`] goes away.
    pub(crate) fn hide_list(&mut self, os: u64) -> Changed {
        if self.menus.open.is_some() {
            return Changed::Nothing;
        }
        self.menus.listed = None;
        self.docs.close_menu(&mut self.engine, os);
        self.docs.documents().sync(&mut self.engine);
        self.all_dirty()
    }

    /// The width and the height that a menu of ROWS needs in window OS.
    fn menu_size(&mut self, b: &saman::Blocking, os: u64, rows: &[MenuRow]) -> (f32, f32) {
        let scale = self.scale_of(os);
        let (lines, fonts) = (&mut self.lines, &self.fonts);
        let mut wide =
            |role, text: &str| lines.room(b, fonts, role, text, &scale) as f32 / scale.effective();
        let mut most = size::MENU_LEAST;
        for r in rows {
            let words = wide(stafr::Role::Ui, &r.words);
            let key = wide(stafr::Role::Small, &r.key);
            let why = wide(stafr::Role::Small, &r.why);
            most = most.max(r.width(words, key, why).ceil());
        }
        let high: f32 = rows.iter().map(MenuRow::height).sum();
        (most.min(size::MENU_MOST), high + 2.0 * size::S1)
    }

    /// The open menu ends because of WHY, and the keys go back to where they were.
    pub(crate) fn close_menu(&mut self, why: Why) -> Changed {
        let Some(open) = self.menus.open.take() else {
            return Changed::Nothing;
        };
        tracing::debug!("the menu ends: {why:?}");
        self.docs.close_menu(&mut self.engine, open.os);
        let docs = self.docs.documents();
        docs.mark_menu(open.os, None);
        docs.forget_selection(NAME);
        docs.sync(&mut self.engine);
        self.all_dirty()
    }

    /// [`App::close_menu`] of the one of window OS.
    pub(crate) fn close_menu_of(&mut self, os: u64, why: Why) -> Changed {
        if self.menu_over(os) {
            self.close_menu(why)
        } else {
            Changed::Nothing
        }
    }

    /// Whether a menu is open over window OS.
    pub(crate) fn menu_over(&self, os: u64) -> bool {
        self.menus.open.as_ref().is_some_and(|o| o.os == os)
    }

    /// Row I of the menu of window OS runs on what the menu is about. One that cannot run does nothing, and the menu stays.
    fn menu_run(&mut self, b: &saman::Blocking, os: u64, i: usize) -> Changed {
        if self.completing(os) {
            return self.complete_take(b, os, Some(i));
        }
        let open = self.menus.open.as_ref().filter(|o| o.os == os);
        let row = open.and_then(|o| Some((o.on.clone(), o.rows.get(i)?.clone())));
        let Some((on, row)) = row.filter(|(_, r)| r.off.is_none()) else {
            return Changed::Nothing;
        };
        let now = self.rows_on(os, &on);
        let on = row.to.clone().unwrap_or(on);
        let closed = self.close_menu(Why::Ran);
        if rows::says_another(&now, &row) {
            return self.command_failed_in(os, row.id, &rows::other_words());
        }
        match self.run_on(b, os, row.id, &on) {
            Changed::Nothing => closed,
            did => did,
        }
    }

    /// The row of the menu at AT in window OS.
    fn menu_row_at(&self, os: u64, at: (Lp, Lp)) -> Option<usize> {
        if !self.menu_over(os) {
            return None;
        }
        let docs = self.docs.docs();
        let hit = docs.hit(os, at)?;
        let row = hit.blocks.iter().find(|b| docs.tag(**b) == Some(MENU_ROW));
        self.menus.row_of(docs.object(*row?)?)
    }

    /// The object O of a row of the menu was clicked in window OS.
    pub(crate) fn menu_choose(&mut self, os: u64, o: Option<AnyObj>) {
        if let Some(i) = o.and_then(|o| self.menus.row_of(o)) {
            self.queue_menu(os, Ask::Row(i));
        }
    }

    /// The pointer is at AT in window OS: it marks the row under it. None when no menu is there.
    pub(crate) fn menu_moved(&mut self, os: u64, at: (Lp, Lp)) -> Option<Changed> {
        if !self.menu_over(os) {
            return None;
        }
        let on = self.menu_row_at(os, at);
        let open = self.menus.open.as_mut()?;
        // beside the rows the keys keep their mark
        if (on.is_none() && open.by_keys) || (on == open.mark && !open.by_keys) {
            return Some(Changed::Nothing);
        }
        (open.mark, open.by_keys) = (on, false);
        self.menus.light(&mut self.engine);
        Some(self.all_dirty())
    }

    /// The primary button went down at AT in window OS: beside the menu that ends it, and the click does nothing else. None
    /// when no menu takes the press.
    pub(crate) fn menu_pressed(&mut self, os: u64, at: WindowPos) -> Option<Changed> {
        self.menus.swallow = None;
        self.complete_pressed(os, at);
        self.code_pressed(os, at);
        if !self.menu_over(os) {
            // a press in another window does there what it always does
            self.close_menu(Why::Left);
            return None;
        }
        let at = self.lp_at(os, at);
        if self.docs.docs().hit(os, at).is_some() {
            return Some(Changed::Nothing);
        }
        self.menus.swallow = Some(os);
        Some(self.close_menu(Why::Left))
    }

    /// The primary button went up at AT in window OS: the row there runs. None when no menu takes the release.
    pub(crate) fn menu_released(&mut self, os: u64, at: WindowPos) -> Option<Changed> {
        if self.menus.swallow.take() == Some(os) {
            return Some(Changed::Nothing);
        }
        if !self.menu_over(os) {
            return None;
        }
        let at = self.lp_at(os, at);
        if let Some(i) = self.menu_row_at(os, at) {
            self.queue_menu(os, Ask::Row(i));
        }
        Some(self.all_dirty())
    }

    /// The secondary button went down at AT in window OS: the menu of the thing there opens. On an open menu it does nothing.
    pub(crate) fn menu_wanted(&mut self, os: u64, at: WindowPos) {
        let at = self.lp_at(os, at);
        if self.menu_over(os) && self.docs.docs().hit(os, at).is_some() {
            return;
        }
        self.queue_menu(os, Ask::At(at));
    }

    /// The key EV in window OS, when its menu is open: the menu takes them all.
    pub(crate) fn menu_key(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        ev: KeyEvent,
    ) -> Option<Changed> {
        let open = self.menus.open.as_mut().filter(|o| o.os == os)?;
        if ev.ctrl || ev.alt || ev.sup {
            return Some(Changed::Nothing);
        }
        let n = open.rows.len();
        let to = match ev.key {
            KeyCode::Named(Named::Escape | Named::Left | Named::Tab) => {
                return Some(self.close_menu(Why::Left));
            }
            KeyCode::Named(Named::Enter) | KeyCode::Char(' ') => {
                let row = open.mark;
                return Some(row.map_or(Changed::Nothing, |i| self.menu_run(b, os, i)));
            }
            KeyCode::Named(Named::Down) => step(open.mark, n, false),
            KeyCode::Named(Named::Up) => step(open.mark, n, true),
            KeyCode::Named(Named::Home) => 0,
            KeyCode::Named(Named::End) => n - 1,
            KeyCode::Char(c) => {
                let starts = |i: &usize| {
                    let first = open.rows[*i].words.chars().next();
                    first.is_some_and(|f| f.to_lowercase().eq(c.to_lowercase()))
                };
                let from = open.mark.map_or(0, |i| i + 1);
                let Some(to) = (0..n).map(|i| (from + i) % n).find(starts) else {
                    return Some(Changed::Nothing);
                };
                to
            }
            KeyCode::Named(_) => return Some(Changed::Nothing),
        };
        (open.mark, open.by_keys) = (Some(to), true);
        self.menus.light(&mut self.engine);
        // a menu that is higher than its window scrolls to the row
        let key = self.menus.items[to].key();
        let docs = self.docs.documents();
        docs.select_in_group(os, NAME, key);
        docs.reveal_selection(&mut self.engine, os, NAME);
        Some(self.all_dirty())
    }

    /// The menu ends when what it is about, or the layer under it, is gone.
    pub(crate) fn sync_menu(&mut self) -> Changed {
        let Some(open) = &self.menus.open else {
            return Changed::Nothing;
        };
        let (os, on, over) = (open.os, open.on.clone(), open.over);
        let layer = self.docs.layer(os).map(|(_, i)| i);
        if layer != over || self.rows_on(os, &on).is_empty() {
            return self.close_menu(Why::Gone);
        }
        Changed::Nothing
    }

    /// The rows of the menu of window OS, each with whether it can run and whether it is marked (a test reads them).
    pub fn menu_rows(&self, os: u64) -> Vec<(String, bool, bool)> {
        let Some(open) = self.menus.open.as_ref().filter(|o| o.os == os) else {
            return Vec::new();
        };
        let rows = open.rows.iter().enumerate();
        rows.map(|(i, r)| (r.words.clone(), r.off.is_none(), open.mark == Some(i)))
            .collect()
    }

    /// The boxes of the menu over window OS (a test reads them).
    pub fn menu_boxes(&self, os: u64) -> Vec<mynd::BoxFact> {
        let docs = self.docs.docs();
        let root = self.docs.menu(os).and_then(|(i, _)| docs.root(i));
        root.map_or_else(Vec::new, |b| docs.boxes(b))
    }

    /// Where the menu over window OS is (a test reads it).
    pub fn menu_place(&self, os: u64) -> Option<LpRect> {
        self.docs.menu(os).map(|(_, rect)| rect)
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: table

    use super::*;

    fn row(words: &str, part: bool, off: Option<&'static str>) -> Row {
        Row {
            id: "edit.copy",
            words: words.to_owned(),
            part,
            off,
            danger: false,
            on: false,
            key: None,
            to: None,
            sign: None,
            icon: String::new(),
        }
    }

    /// Proves: a reason stands once in each part, under the last row that has it.
    #[test]
    fn a_reason_stands_once_under_the_last_row_that_has_it() {
        let (fixed, nothing) = (Some("read only"), Some("nothing"));
        let rows = [
            row("Cut", false, fixed),
            row("Copy", false, nothing),
            row("Paste", false, fixed),
            row("Older", false, fixed),
            row("Fill", true, fixed),
        ];
        let why: Vec<String> = drawn(&rows, |_| String::new())
            .into_iter()
            .map(|r| r.why)
            .collect();
        assert_eq!(why, ["", "nothing", "", "read only", "read only"]);
    }

    /// Proves: the arrows go round, and begin at the end that they come from.
    #[test]
    fn the_arrows_go_round() {
        assert_eq!((step(None, 3, false), step(None, 3, true)), (0, 2));
        assert_eq!((step(Some(2), 3, false), step(Some(0), 3, true)), (0, 2));
    }
}
