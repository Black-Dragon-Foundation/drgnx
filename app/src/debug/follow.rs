//! Breakpoints go with the text (docs/develop/debugging.md, "Breakpoints follow the text"). The hub's store has the line
//! of the saved file. While a text is open, an anchor at each breakpoint's line says where that line is now, and the view
//! shows that. When the file has the text, the store gets the lines that changed (`move`).

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};

use skra::DocId;
use vefr::{Anchor, Bias, Buffer};

use super::rows::Point;

/// What is followed of one file's breakpoints while its text is open.
pub(super) struct File {
    pub(super) doc: DocId,
    /// The text's version at the last look, and whether the file had it: a save changes no version.
    seen: Option<(u64, bool)>,
    /// Of the saved text that the file had at the last look at a saved one; none: no saved text was seen.
    saved_text: Option<u64>,
    points: HashMap<u64, Followed>,
    /// A breakpoint that is new from now on is set on the text as it is. The ones that the first look at an unsaved
    /// text finds were set on a text that nothing here has, so they stay where the hub says.
    looked: bool,
}

struct Followed {
    anchor: Option<Anchor>,
    /// The line that the hub's store has.
    saved: u32,
    /// The line that the view was given: another one in the point is a new value of the hub.
    shown: u32,
    /// The anchor was made on a saved text.
    of_saved: bool,
}

/// The anchor of line LINE (from 1) of BUFFER, whose first line is ABOVE + 1: before the first word of the line, so a new
/// line typed before it takes the breakpoint down with the words.
fn anchor_at(buffer: &Buffer, above: u32, line: u32) -> Option<Anchor> {
    let row = usize::try_from(line.checked_sub(above + 1)?).ok()?;
    let chars = buffer.line_chars(row)?;
    let text = buffer.slice(chars.clone());
    let blank = text.chars().take_while(|c| c.is_whitespace()).count();
    Some(buffer.anchor(chars.start + blank, Bias::Right))
}

fn line_of(buffer: &Buffer, above: u32, anchor: &Anchor) -> Option<u32> {
    let at = buffer.resolve(anchor).ok()?;
    Some(above + u32::try_from(buffer.line_of_char(at)).ok()? + 1)
}

fn hash(buffer: &Buffer) -> u64 {
    let mut hash = DefaultHasher::new();
    for chunk in buffer.rope().chunks() {
        hash.write(chunk);
    }
    hash.finish()
}

impl File {
    /// LOOKED: the file's breakpoints are known, so one that comes is new.
    pub(super) fn new(doc: DocId, looked: bool) -> File {
        File {
            doc,
            seen: None,
            saved_text: None,
            points: HashMap::new(),
            looked,
        }
    }

    /// Give each of POINTS the line of BUFFER that it stands at. SAVED: the file has this text. ABOVE: the lines of the
    /// file before the buffer's first. The answer: the breakpoints whose line in the store has to change, and to what.
    pub(super) fn follow(
        &mut self,
        buffer: &Buffer,
        saved: bool,
        above: u32,
        points: &mut [Point],
    ) -> Vec<(u64, u32)> {
        let mut moves = Vec::new();
        if saved && self.seen != Some((buffer.local_version(), true)) {
            let text = hash(buffer);
            // back at the text that was saved: each breakpoint is where the store has it
            let same = self.saved_text == Some(text);
            for point in points.iter_mut() {
                let Some(held) = self.points.get(&point.id) else {
                    continue;
                };
                let store = if point.line == held.shown {
                    held.saved
                } else {
                    point.line
                };
                let now = held.anchor.and_then(|a| line_of(buffer, above, &a));
                point.line = match now {
                    _ if same && held.of_saved => store,
                    Some(now) => {
                        if now != store {
                            moves.push((point.id, now));
                        }
                        now
                    }
                    None => store,
                };
            }
            self.saved_text = Some(text);
            self.points.clear();
        }
        for point in points.iter_mut() {
            let looked = self.looked;
            let held = self.points.entry(point.id).or_insert_with(|| Followed {
                anchor: (saved || looked)
                    .then(|| anchor_at(buffer, above, point.line))
                    .flatten(),
                saved: point.line,
                shown: point.line,
                of_saved: saved,
            });
            if point.line != held.shown {
                held.saved = point.line;
                if saved {
                    held.anchor = anchor_at(buffer, above, point.line);
                }
            }
            // the anchor is made again at each look, so that it is never older than the edits that the text remembers
            if let Some(at) = held.anchor.and_then(|a| buffer.resolve(&a).ok()) {
                held.anchor = Some(buffer.anchor(at, Bias::Right));
                if let Some(line) = held.anchor.and_then(|a| line_of(buffer, above, &a)) {
                    point.line = line;
                }
            }
            held.shown = point.line;
        }
        let there: HashSet<u64> = points.iter().map(|p| p.id).collect();
        self.points.retain(|id, _| there.contains(id));
        self.seen = Some((buffer.local_version(), saved));
        self.looked = true;
        moves
    }

    /// The text is not open any more: each of POINTS has the line of the store again.
    pub(super) fn release(&self, points: &mut [Point]) {
        for point in points {
            if let Some(held) = self.points.get(&point.id)
                && point.line == held.shown
            {
                point.line = held.saved;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use vefr::{Edit, Stamp, WriterKey};

    use super::*;

    const TEXT: &[u8] = b"fn a() {\n    let x = 1;\n    let y = 2;\n}\n";

    fn point(id: u64, line: u32) -> Point {
        Point {
            id,
            line,
            column: None,
            enabled: true,
            condition: String::new(),
            log: String::new(),
            hit: String::new(),
            after: None,
            waiting: false,
        }
    }

    fn put(b: &mut Buffer, at: usize, del: usize, ins: &str) {
        let edit = Edit {
            at,
            del,
            ins: ins.to_owned(),
        };
        let stamp = Stamp {
            writer: WriterKey::default(),
            seq: b.local_version(),
        };
        b.apply(edit, stamp).expect("inside the text");
    }

    fn file() -> File {
        File::new(DocId(1), false)
    }

    // Proves: lines typed above a breakpoint move it at once, and the store gets the new line only when the file has
    // the text.
    #[test]
    fn a_breakpoint_moves_with_its_line_and_the_save_tells_the_hub() {
        let (mut b, mut f) = (Buffer::from_bytes(TEXT), file());
        let mut points = [point(1, 3)];
        assert!(f.follow(&b, true, 0, &mut points).is_empty());
        put(&mut b, 0, 0, "// one\n// two\n");
        assert!(f.follow(&b, false, 0, &mut points).is_empty());
        assert_eq!(points[0].line, 5);
        assert_eq!(f.follow(&b, true, 0, &mut points), [(1, 5)]);
        assert!(f.follow(&b, true, 0, &mut points).is_empty(), "told twice");
    }

    // Proves: a new line typed at the start of the breakpoint's line takes the breakpoint down with the words.
    #[test]
    fn a_line_typed_before_the_words_keeps_the_breakpoint_on_them() {
        let (mut b, mut f) = (Buffer::from_bytes(TEXT), file());
        let mut points = [point(1, 2)];
        f.follow(&b, true, 0, &mut points);
        put(&mut b, 9, 0, "\n");
        f.follow(&b, false, 0, &mut points);
        assert_eq!(points[0].line, 3);
    }

    // Proves: a text that is back at what was saved (an undo, a discard) sends nothing and shows the store's lines,
    // also when the breakpoint's line was deleted in between.
    #[test]
    fn an_undo_back_to_the_saved_text_moves_nothing() {
        let (mut b, mut f) = (Buffer::from_bytes(TEXT), file());
        let mut points = [point(1, 2)];
        f.follow(&b, true, 0, &mut points);
        put(&mut b, 9, 15, "");
        f.follow(&b, false, 0, &mut points);
        put(&mut b, 9, 0, "    let x = 1;\n");
        assert!(f.follow(&b, true, 0, &mut points).is_empty());
        assert_eq!(points[0].line, 2);
    }

    // Proves: a new value of the hub for a breakpoint takes the place of what was held.
    #[test]
    fn a_line_that_the_hub_sends_is_followed_from_there() {
        let (mut b, mut f) = (Buffer::from_bytes(TEXT), file());
        let mut points = [point(1, 2)];
        f.follow(&b, true, 0, &mut points);
        points[0].line = 3;
        f.follow(&b, true, 0, &mut points);
        put(&mut b, 0, 0, "\n");
        f.follow(&b, false, 0, &mut points);
        assert_eq!(points[0].line, 4);
    }

    // Proves: a breakpoint set in an unsaved text is followed; one that was there when an unsaved text was first seen
    // is not moved by a guess.
    #[test]
    fn only_a_breakpoint_whose_text_is_known_is_moved() {
        let (mut b, mut f) = (Buffer::from_bytes(TEXT), file());
        let mut points = vec![point(1, 2)];
        put(&mut b, 0, 0, "\n");
        f.follow(&b, false, 0, &mut points);
        points.push(point(2, 4));
        f.follow(&b, false, 0, &mut points);
        put(&mut b, 0, 0, "\n");
        f.follow(&b, false, 0, &mut points);
        assert_eq!([points[0].line, points[1].line], [2, 5]);
        assert_eq!(f.follow(&b, true, 0, &mut points), [(2, 5)]);
    }

    // Proves: a file that is closed with unsaved words has the store's lines again.
    #[test]
    fn a_closed_text_gives_the_store_lines_back() {
        let (mut b, mut f) = (Buffer::from_bytes(TEXT), file());
        let mut points = [point(1, 2)];
        f.follow(&b, true, 0, &mut points);
        put(&mut b, 0, 0, "\n");
        f.follow(&b, false, 0, &mut points);
        f.release(&mut points);
        assert_eq!(points[0].line, 2);
    }
}
