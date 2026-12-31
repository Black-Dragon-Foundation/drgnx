//! The letters on the tiles (`Esc Esc`): one set for all windows. A letter goes to its tile, Shift swaps it with the
//! focused one, the arrows choose and Enter goes there.

use kvardi::Lp;
use lykill::{KeyCode, KeyEvent, Named};
use mot::Token as T;
use mynd::{Level, LpRect, Size, Style, Ui};
use smidja::{GroupId, Origin};

use crate::frame::{App, Changed, WindowAct};

/// The letters, the home row first.
const LETTERS: &str = "asdfjklghqweruiopzxcvnmty";
/// The look's letter card.
const CARD_W: f32 = 180.0;
const CARD_H: f32 = 84.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum To {
    Explorer,
    Agents,
    Group(GroupId),
}

#[derive(Clone, Debug)]
struct Card {
    letter: char,
    name: String,
    rect: LpRect,
    os: u64,
    to: To,
}

pub(super) struct Letters {
    cards: Vec<Card>,
    /// The card that Enter takes.
    at: usize,
}

fn document(os: u64) -> String {
    format!("tile-letters-{os}")
}

impl App {
    /// Put a letter on each tile of each window; window OS has the keys.
    pub(super) fn open_letters(&mut self, os: u64) -> villa::Result<Changed> {
        self.end_tiles();
        let mut cards = Vec::new();
        let mut letters = LETTERS.chars();
        let current = self.active_tile(os);
        let mut at = 0;
        for window in self.window_ids() {
            for (to, rect, name) in self.tiles_on(window) {
                let Some(letter) = letters.next() else {
                    break;
                };
                let here = window == os && current.is_some_and(|g| to == To::Group(g));
                let name = if here {
                    at = cards.len();
                    format!("{name} (current)")
                } else {
                    name
                };
                cards.push(Card {
                    letter,
                    name,
                    rect,
                    os: window,
                    to,
                });
            }
        }
        if cards.is_empty() {
            return Err(villa::Error::refused("There is no tile to go to."));
        }
        self.tiles.letters = Some(Letters { cards, at });
        self.show_letters();
        Ok(self.all_dirty())
    }

    /// The text of the letters over window OS, in reading order; empty: none show (a test reads it).
    pub fn letters_text(&mut self, os: u64) -> String {
        let root = self.docs.letters_root(os);
        let docs = self.docs.documents();
        root.and_then(|r| docs.root(r))
            .map(|b| docs.text(&mut self.engine, b))
            .unwrap_or_default()
    }

    /// Each tile that window OS shows, in reading order, with its place and its words.
    fn tiles_on(&mut self, os: u64) -> Vec<(To, LpRect, String)> {
        let left = self.place_of(os, "left");
        let right = self.place_of(os, "right");
        let centre: Vec<LpRect> = self
            .cards(os)
            .into_iter()
            .filter(|r| Some(*r) != left && Some(*r) != right)
            .collect();
        let groups = self.group_ids(os);
        let names = self.tile_names(&groups);
        let mut out = Vec::new();
        out.extend(left.map(|r| (To::Explorer, r, "Explorer".to_owned())));
        out.extend(
            groups
                .into_iter()
                .zip(centre)
                .zip(names)
                .map(|((g, r), name)| (To::Group(g), r, name)),
        );
        out.extend(right.map(|r| (To::Agents, r, "Agents".to_owned())));
        out
    }

    /// What the card of each group says: the title of its tab, and the stack.
    fn tile_names(&mut self, groups: &[GroupId]) -> Vec<String> {
        let snap = self.workbench.snapshot(&mut self.engine);
        let parts = snap.parts();
        groups
            .iter()
            .map(|g| {
                let group = parts.groups.get(g);
                let title = group
                    .and_then(|x| x.active)
                    .and_then(|t| parts.tabs.get(&t))
                    .map_or_else(|| "Empty".to_owned(), |t| t.title.clone());
                match group.map_or(0, |x| x.tabs.len()) {
                    0 | 1 => title,
                    n => format!("{title} \u{b7} a stack of {n}"),
                }
            })
            .collect()
    }

    /// The documents of the letters, one over each window.
    fn show_letters(&mut self) {
        let Some(letters) = &self.tiles.letters else {
            return;
        };
        let marked = letters.at;
        let all: Vec<(usize, Card)> = letters.cards.iter().cloned().enumerate().collect();
        for os in self.window_ids() {
            let here: Vec<(bool, Card)> = all
                .iter()
                .filter(|(_, c)| c.os == os)
                .map(|(i, c)| (*i == marked, c.clone()))
                .collect();
            let name = document(os);
            self.docs.documents().register(&name, move |ui, _| {
                page(ui, &here);
                Ok(())
            });
            self.lay_over(os, crate::chrome::LayerKind::Letters);
            let size = self.palette_area(os);
            self.docs.close_letters(&mut self.engine, os);
            if let Err(e) = self.docs.open_letters(&mut self.engine, os, &name, size) {
                tracing::warn!("the letters could not be shown: {e}");
            }
        }
        self.docs.documents().sync(&mut self.engine);
        self.sync_chrome();
    }

    /// The letters are gone; whether they showed.
    pub(super) fn end_letters(&mut self) -> bool {
        if self.tiles.letters.take().is_none() {
            return false;
        }
        for os in self.window_ids() {
            self.docs.close_letters(&mut self.engine, os);
            self.docs.documents().unregister(&document(os));
        }
        self.sync_chrome();
        true
    }

    /// The key EV while the letters show.
    pub(super) fn letter_key(&mut self, os: u64, ev: KeyEvent) -> Changed {
        match ev.key {
            KeyCode::Named(Named::Escape) => {
                self.end_letters();
                self.all_dirty()
            }
            KeyCode::Named(Named::Left | Named::Up) => self.step_letters(-1),
            KeyCode::Named(Named::Right | Named::Down) => self.step_letters(1),
            KeyCode::Named(Named::Enter) => {
                let card = self
                    .tiles
                    .letters
                    .as_ref()
                    .and_then(|l| l.cards.get(l.at).cloned());
                match card {
                    Some(c) => self.pick_tile(os, &c, false),
                    None => Changed::Nothing,
                }
            }
            KeyCode::Char(c) if !ev.ctrl && !ev.alt && !ev.sup => {
                let swap = ev.shift || c.is_uppercase();
                let letter = c.to_ascii_lowercase();
                let card = self
                    .tiles
                    .letters
                    .as_ref()
                    .and_then(|l| l.cards.iter().find(|c| c.letter == letter).cloned());
                match card {
                    Some(card) => self.pick_tile(os, &card, swap),
                    None => Changed::Nothing,
                }
            }
            _ => Changed::Nothing,
        }
    }

    /// Enter's card moves BY places.
    fn step_letters(&mut self, by: isize) -> Changed {
        if let Some(l) = &mut self.tiles.letters {
            l.at =
                l.at.saturating_add_signed(by)
                    .min(l.cards.len().saturating_sub(1));
        }
        self.show_letters();
        self.all_dirty()
    }

    /// Go to the tile of CARD, from window OS; SWAP: the focused tile and that one change places.
    fn pick_tile(&mut self, os: u64, card: &Card, swap: bool) -> Changed {
        let from = self.active_tile(os);
        self.end_letters();
        let done = match card.to {
            To::Group(g) if swap && card.os == os => match from {
                Some(from) => {
                    self.intent(os, |d, _| d.swap_groups(from, g, Origin::User).map(drop))
                }
                None => Ok(()),
            },
            To::Group(_) if swap => Err(smidja::Refusal::new(
                "Tiles of two windows do not change places.",
            )),
            To::Group(g) => self.intent(card.os, |d, w| {
                d.focus(w, smidja::FocusTarget::Group(g), Origin::User)
                    .map(drop)
            }),
            To::Explorer | To::Agents if swap => Err(smidja::Refusal::new(
                "A side does not change places with a tile.",
            )),
            To::Explorer => {
                if let Err(e) = self.explorer_focus(card.os) {
                    return self.command_failed_in(os, "tile.switcher", &e);
                }
                Ok(())
            }
            To::Agents => {
                if let Err(e) = self.agents_command(card.os, "agent.focus", None) {
                    return self.command_failed_in(os, "tile.switcher", &e);
                }
                Ok(())
            }
        };
        if let Err(r) = done {
            let e = villa::Error::refused(r.to_string());
            return self.command_failed_in(os, "tile.switcher", &e);
        }
        if matches!(card.to, To::Group(_)) {
            self.keys_follow_tile(card.os);
        }
        if card.os != os {
            self.shell_act(card.os, WindowAct::Activate(None));
        }
        self.all_dirty()
    }
}

/// The cards of one window, each in the middle of its tile. The first field marks the one that Enter takes.
fn page(ui: &mut Ui, cards: &[(bool, Card)]) {
    let cards = cards.to_vec();
    ui.stack(move |ui| {
        for (marked, card) in cards {
            let at = (
                Lp(card.rect.x.0 + (card.rect.w.0 - CARD_W) / 2.0),
                Lp(card.rect.y.0 + (card.rect.h.0 - CARD_H) / 2.0),
            );
            ui.place(
                move |_| at,
                move |ui| {
                    let (letter, name) = (card.letter.to_string(), card.name.clone());
                    let says = format!("{letter}: {name}");
                    let mut block = ui.card(Level::Overlay, move |ui| {
                        ui.column(move |ui| {
                            ui.text(move |_| letter.clone()).style(Style::Display);
                            ui.text(move |_| name.clone()).style(Style::Small).cut();
                        })
                        .centre()
                        .width(Size::Fill(1.0));
                    });
                    block
                        .width(Lp(CARD_W))
                        .height(Lp(CARD_H))
                        .label(says.as_str());
                    if marked {
                        block.ring(T::Accent);
                    }
                },
            );
        }
    })
    .width(Size::Fill(1.0))
    .height(Size::Fill(1.0));
}
