//! Back and Forward (move-through-code design, "Back and forward"): one list of places for each tile, with a position
//! in it. Pure: the caller says where the cursor is now, what jumped, and how a change of a text moves a place.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// An edit nearer than this many rows to the present entry moves that entry.
const NEAR: usize = 10;
/// The most entries of one tile.
pub const ENTRIES_MOST: usize = 50;

/// A place in a file; a line and a column from 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct At {
    pub file: PathBuf,
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Debug)]
struct Entry {
    at: At,
    /// The user edited here: `go.last-edit` goes only through these.
    edited: bool,
    /// The tile that the place is of: another one only for the way back from a jump into another tile.
    tile: u64,
    /// When it was made, in the order of all entries.
    made: u64,
}

#[derive(Clone, Debug, Default)]
struct Tile {
    list: Vec<Entry>,
    /// The entry that the tile is at; none: at the present, past the newest one.
    at: Option<usize>,
    /// The kind of the last jump, while nothing else came after it: a run of one kind stores its first place only.
    run: Option<&'static str>,
}

/// Why nothing moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Earlier,
    Later,
}

impl End {
    /// What the status bar says.
    pub fn words(self) -> &'static str {
        match self {
            End::Earlier => "No earlier place",
            End::Later => "No later place",
        }
    }
}

/// The lists of the tiles of one project of a window.
#[derive(Clone, Debug, Default)]
pub struct Places {
    tiles: BTreeMap<u64, Tile>,
    made: u64,
}

impl Places {
    fn add(&mut self, tile: u64, at: &At, of: u64, edited: bool) {
        self.made += 1;
        let made = self.made;
        let list = &mut self.tiles.entry(tile).or_default().list;
        match list.last_mut() {
            Some(e) if e.at.file == at.file && e.at.line == at.line && e.tile == of => {
                e.edited |= edited;
            }
            _ => list.push(Entry {
                at: at.clone(),
                edited,
                tile: of,
                made,
            }),
        }
        self.cap(tile);
    }

    fn cap(&mut self, tile: u64) {
        let t = self.tiles.entry(tile).or_default();
        let over = t.list.len().saturating_sub(ENTRIES_MOST);
        t.list.drain(..over);
        t.at = t.at.map(|i| i.saturating_sub(over));
    }

    /// A new jump cuts off the forward part.
    fn cut(&mut self, tile: u64) {
        let t = self.tiles.entry(tile).or_default();
        if let Some(i) = t.at.take() {
            t.list.truncate(i + 1);
        }
    }

    /// A jump from HERE in TILE; RUN names its kind when more of it store nothing. INTO: it goes into another tile,
    /// whose cursor is at the place given.
    pub fn jump(
        &mut self,
        tile: u64,
        here: &At,
        run: Option<&'static str>,
        into: Option<(u64, &At)>,
    ) {
        let goes_on = run.is_some() && self.tiles.entry(tile).or_default().run == run;
        if !goes_on {
            self.cut(tile);
            self.add(tile, here, tile, false);
        }
        self.tiles.entry(tile).or_default().run = run;
        if let Some((other, there)) = into.filter(|(other, _)| *other != tile) {
            self.cut(other);
            self.add(other, there, other, false);
            self.add(other, here, tile, false);
            self.tiles.entry(other).or_default().run = None;
        }
    }

    /// The cursor of TILE walked: arrows, pages, words. No entry, and a run of jumps ends.
    pub fn walked(&mut self, tile: u64) {
        self.tiles.entry(tile).or_default().run = None;
    }

    /// The user edited at HERE in TILE. An edit does not cut the forward part.
    pub fn edited(&mut self, tile: u64, here: &At) {
        let t = self.tiles.entry(tile).or_default();
        t.run = None;
        let present = t.at.or_else(|| t.list.len().checked_sub(1));
        let near = |e: &Entry| {
            e.at.file == here.file && e.tile == tile && e.at.line.abs_diff(here.line) <= NEAR
        };
        if let Some(e) = present.and_then(|k| t.list.get_mut(k)).filter(|e| near(e)) {
            (e.at.line, e.at.column, e.edited) = (here.line, here.column, true);
            return;
        }
        match t.at {
            None => self.add(tile, here, tile, true),
            Some(i) => {
                self.made += 1;
                let entry = Entry {
                    at: here.clone(),
                    edited: true,
                    tile,
                    made: self.made,
                };
                t.list.insert(i + 1, entry);
                t.at = Some(i + 1);
                self.cap(tile);
            }
        }
    }

    /// A change of a text, by anybody: MOVED gives the new place of each entry of FILE.
    pub fn changed(&mut self, file: &Path, moved: impl Fn(usize, usize) -> (usize, usize)) {
        for e in self.tiles.values_mut().flat_map(|t| t.list.iter_mut()) {
            if e.at.file == file {
                (e.at.line, e.at.column) = moved(e.at.line, e.at.column);
            }
        }
    }

    /// Back (or Forward, when not BACK) from HERE in TILE: the tile and the place to go to. A file that is GONE is
    /// passed over. EDITS: only through the places of edits.
    pub fn go(
        &mut self,
        tile: u64,
        here: &At,
        back: bool,
        edits: bool,
        gone: impl Fn(&Path) -> bool,
    ) -> Result<(u64, At), End> {
        let end = if back { End::Earlier } else { End::Later };
        let same = |e: &Entry| e.at.file == here.file && e.at.line == here.line && e.tile == tile;
        let t = self.tiles.entry(tile).or_default();
        t.run = None;
        let present = match t.at {
            Some(i) => i,
            None if back => {
                // Forward returns to the present place
                if !t.list.last().is_some_and(same) {
                    self.add(tile, here, tile, false);
                }
                let len = self.tiles.entry(tile).or_default().list.len();
                len.saturating_sub(1)
            }
            None => return Err(End::Later),
        };
        let t = self.tiles.entry(tile).or_default();
        let passed = |e: &Entry| gone(&e.at.file) || same(e) || (edits && !e.edited);
        let found = if back {
            (0..present).rev().find(|j| !passed(&t.list[*j]))
        } else {
            (present + 1..t.list.len()).find(|j| !passed(&t.list[*j]))
        };
        let Some(j) = found else {
            t.at = Some(present);
            return Err(end);
        };
        t.at = Some(j);
        let entry = t.list[j].clone();
        let other = entry.tile;
        if other == tile || !self.tiles.contains_key(&other) {
            return Ok((tile, entry.at));
        }
        if back {
            // the way back is in the other tile's forward part from now
            let o = self.tiles.entry(other).or_default();
            let found = o.list.iter().rposition(|e| {
                e.at.file == entry.at.file && e.at.line == entry.at.line && e.tile == other
            });
            match found {
                Some(k) => o.list.truncate(k + 1),
                None => self.add(other, &entry.at, other, false),
            }
            let o = self.tiles.entry(other).or_default();
            o.at = o.list.len().checked_sub(1);
            self.made += 1;
            o.list.push(Entry {
                at: here.clone(),
                edited: false,
                tile,
                made: self.made,
            });
            let t = self.tiles.entry(tile).or_default();
            t.at = None;
            t.list.truncate(j);
        } else {
            // Forward into a tile is the jump again
            self.tiles.entry(tile).or_default().at = Some(present);
            self.cut(other);
            self.add(other, &entry.at, other, false);
            self.add(other, here, tile, false);
        }
        Ok((other, entry.at))
    }

    /// The tile NEW was split off FROM: it has a copy of the list.
    pub fn split(&mut self, from: u64, new: u64) {
        let mut copy = self.tiles.get(&from).cloned().unwrap_or_default();
        for e in copy.list.iter_mut().filter(|e| e.tile == from) {
            e.tile = new;
        }
        self.tiles.insert(new, copy);
    }

    /// The tile CLOSED gave its room to INTO: its places go there, by time, before the present place.
    pub fn closed(&mut self, closed: u64, into: u64) {
        let Some(gone) = self.tiles.remove(&closed) else {
            return;
        };
        let t = self.tiles.entry(into).or_default();
        let before = t.at.unwrap_or(t.list.len());
        let after = t.list.split_off(before);
        t.list.extend(gone.list);
        for e in &mut t.list {
            if e.tile == closed {
                e.tile = into;
            }
        }
        t.list.sort_by_key(|e| e.made);
        t.at = t.at.map(|_| t.list.len());
        t.list.extend(after);
        self.cap(into);
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure; the sequences of the design's table.

    use super::*;

    const T: u64 = 1;
    const U: u64 = 2;

    /// The window of the design's model: where each tile's cursor is.
    struct Win {
        places: Places,
        cursor: BTreeMap<u64, At>,
        focus: u64,
        gone: Vec<PathBuf>,
    }

    fn at(file: &str, line: usize) -> At {
        At {
            file: file.into(),
            line,
            column: 0,
        }
    }

    impl Win {
        fn new(line: usize) -> Win {
            Win {
                places: Places::default(),
                cursor: BTreeMap::from([(T, at("a", line))]),
                focus: T,
                gone: Vec::new(),
            }
        }

        fn here(&self) -> At {
            self.cursor[&self.focus].clone()
        }

        fn jump(&mut self, file: &str, line: usize, run: Option<&'static str>) {
            let here = self.here();
            self.places.jump(self.focus, &here, run, None);
            self.cursor.insert(self.focus, at(file, line));
        }

        fn cross(&mut self, other: u64, file: &str, line: usize) {
            let (here, there) = (self.here(), self.cursor[&other].clone());
            self.places
                .jump(self.focus, &here, None, Some((other, &there)));
            self.focus = other;
            self.cursor.insert(other, at(file, line));
        }

        fn walk(&mut self, line: usize) {
            self.places.walked(self.focus);
            self.cursor.get_mut(&self.focus).unwrap().line = line;
        }

        /// An edit at the cursor that adds ADDED lines above the places below it.
        fn edit(&mut self, added: usize) {
            let here = self.here();
            self.places.edited(self.focus, &here);
            self.shift("a", here.line, added);
        }

        fn shift(&mut self, file: &str, above: usize, added: usize) {
            let moved = |line: usize| if line > above { line + added } else { line };
            self.places.changed(Path::new(file), |l, c| (moved(l), c));
            for c in self
                .cursor
                .values_mut()
                .filter(|c| c.file == Path::new(file))
            {
                c.line = moved(c.line);
            }
        }

        fn go(&mut self, back: bool) -> Result<(u64, usize), End> {
            let here = self.here();
            let gone = self.gone.clone();
            let (tile, to) = self.places.go(self.focus, &here, back, false, |f| {
                gone.iter().any(|g| g == f)
            })?;
            self.focus = tile;
            let line = to.line;
            self.cursor.insert(tile, to);
            Ok((tile, line))
        }

        fn back(&mut self) -> Result<(u64, usize), End> {
            self.go(true)
        }

        fn forward(&mut self) -> Result<(u64, usize), End> {
            self.go(false)
        }
    }

    #[test]
    fn a_jump_an_edit_back_and_forward() {
        let mut w = Win::new(10);
        w.jump("a", 500, None);
        w.edit(0);
        assert_eq!(w.back(), Ok((T, 10)));
        assert_eq!(w.forward(), Ok((T, 500)));

        w.walk(1500);
        w.edit(0);
        assert_eq!(w.back(), Ok((T, 500)));
        assert_eq!(w.back(), Ok((T, 10)));
        assert_eq!((w.forward(), w.forward()), (Ok((T, 500)), Ok((T, 1500))));
    }

    #[test]
    fn a_run_stores_its_first_place_only() {
        let mut w = Win::new(10);
        for line in [100, 300, 500, 700, 900] {
            w.jump("a", line, Some("match"));
        }
        assert_eq!(w.back(), Ok((T, 10)));
        assert_eq!(w.forward(), Ok((T, 900)));
    }

    #[test]
    fn a_new_jump_cuts_the_forward_part() {
        let mut w = Win::new(10);
        w.jump("a", 500, None);
        w.jump("a", 900, None);
        w.back().unwrap();
        w.back().unwrap();
        w.jump("a", 1200, None);
        assert_eq!(w.forward(), Err(End::Later));
        assert_eq!(w.back(), Ok((T, 10)));
    }

    #[test]
    fn an_entry_moves_with_the_text() {
        let mut w = Win::new(10);
        w.jump("a", 500, None);
        w.shift("a", 2, 40);
        assert_eq!(w.back(), Ok((T, 50)));
        assert_eq!(w.forward(), Ok((T, 540)));

        let mut w = Win::new(300);
        w.jump("a", 20, None);
        for _ in 0..5000 {
            w.edit(1);
        }
        assert_eq!(w.back(), Ok((T, 5300)));
    }

    #[test]
    fn an_edit_after_back_keeps_forward() {
        let mut w = Win::new(10);
        w.jump("a", 500, None);
        w.back().unwrap();
        w.edit(0);
        w.edit(0);
        assert_eq!(w.forward(), Ok((T, 500)));

        let mut w = Win::new(10);
        w.jump("a", 500, None);
        w.back().unwrap();
        w.walk(200);
        w.edit(0);
        assert_eq!(w.back(), Ok((T, 10)));
        assert_eq!((w.forward(), w.forward()), (Ok((T, 200)), Ok((T, 500))));
    }

    #[test]
    fn a_few_rows_after_a_jump_and_nothing_yet() {
        let mut w = Win::new(10);
        w.jump("a", 500, None);
        w.walk(505);
        assert_eq!((w.back(), w.forward()), (Ok((T, 10)), Ok((T, 505))));

        let mut w = Win::new(10);
        assert_eq!(w.back(), Err(End::Earlier));
    }

    #[test]
    fn a_file_that_is_gone_is_passed_over_and_counts_again() {
        let mut w = Win::new(10);
        w.jump("b", 5, None);
        w.jump("a", 400, None);
        w.gone = vec!["b".into()];
        assert_eq!(w.back(), Ok((T, 10)));
        w.gone.clear();
        assert_eq!(w.forward(), Ok((T, 5)));
    }

    #[test]
    fn into_another_tile_and_back() {
        let two = || {
            let mut w = Win::new(50);
            w.cursor.insert(U, at("b", 1));
            w
        };
        let mut w = two();
        w.places.jump(U, &at("b", 900), None, None);
        w.cross(U, "b", 200);
        assert_eq!(w.back(), Ok((T, 50)));
        assert_eq!(w.forward(), Ok((U, 200)));
        w.back().unwrap();
        w.jump("a", 700, None);
        assert_eq!(w.back(), Ok((T, 50)));

        let mut w = two();
        w.cross(U, "b", 200);
        w.back().unwrap();
        w.forward().unwrap();
        w.back().unwrap();
        assert_eq!((w.forward(), w.back()), (Ok((U, 200)), Ok((T, 50))));

        let mut w = two();
        w.cross(U, "b", 200);
        w.jump("b", 400, None);
        assert_eq!((w.back(), w.back()), (Ok((U, 200)), Ok((T, 50))));
    }

    #[test]
    fn a_split_copies_and_a_closed_tile_gives_its_places() {
        let mut w = Win::new(10);
        w.jump("a", 500, None);
        w.places.split(T, U);
        w.cursor.insert(U, at("a", 500));
        w.focus = U;
        assert_eq!(w.back(), Ok((U, 10)));
        w.forward().unwrap();
        w.jump("a", 900, None);
        w.places.closed(U, T);
        w.focus = T;
        assert_eq!(w.back(), Ok((T, 10)));
    }
}
