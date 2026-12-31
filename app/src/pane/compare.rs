//! The compare view (docs/develop/text-pane.md, "The strip"): the lines of two texts that are different, in the place of
//! a tab's text. It shows the file and the unsaved text while the strip asks, or the file and a kept text. The rows are
//! made off the UI thread and are those of the texts of now: [`App::sync_compares`] runs after each change and asks again
//! when a text is another one.

use std::ops::Range;

use hlidskjalf::compare::{Hunk, compare};
use kvardi::Lp;
use mot::Token;
use skjal::Conflict;
use skra::Version;
use smidja::TabId;
use tafl::{Engine, List, Obj, Origin};
use vefr::Rope;

use super::Shows;
use crate::frame::App;
use crate::strip::{Ask, ask_of, new_branch};

tafl::model! {
    /// One row of a compare view.
    #[derive(Default, Debug)]
    pub struct CompareRow {
        /// [`HEAD`], [`SAME`], [`FILE`] or [`MINE`].
        pub kind: u64,
        /// The number of the line in its text; a heading has none.
        pub number: u64,
        pub text: String,
    }
}

/// What is compared, over a group of lines.
const HEAD: u64 = 0;
/// A line that both texts have.
const SAME: u64 = 1;
/// A line that only the file has.
const FILE: u64 = 2;
/// A line that only the user's text has.
const MINE: u64 = 3;

/// How a comparison shows the lines round a change.
#[derive(Clone, Copy)]
struct Round {
    /// The lines that both have, shown before and after a change.
    before: usize,
    after: usize,
    /// The columns of a tab, as in the text's own view.
    tab: usize,
}

/// The most rows of a view, and the most characters of a row.
const ROWS: usize = 5_000;
const CHARS: usize = 2_000;

/// The columns of a row (`typing.css`, `.dvw .l`): the number and the sign; and the row's height.
const NUMBER: f32 = 44.0;
const SIGN: f32 = 18.0;
const ROW: f32 = 21.0;

impl mynd::Present for CompareRow {
    fn present(ui: &mut mynd::Ui, it: Obj<Self>) {
        ui.switch(
            move |r| it.kind(r),
            move |ui, kind| match *kind {
                HEAD => heading(ui, it),
                kind => line(ui, it, kind),
            },
        );
    }
}

fn heading(ui: &mut mynd::Ui, it: Obj<CompareRow>) {
    ui.row(move |ui| {
        ui.text(move |r| it.text(r))
            .style(mynd::Style::Small)
            .colour(Token::Muted)
            .cut();
    })
    .centre()
    .height(Lp(ROW))
    .width(mynd::Size::Fill(1.0))
    .pad(mynd::Pad {
        left: NUMBER + SIGN,
        top: 0.0,
        right: 12.0,
        bottom: 0.0,
    })
    .fill(Token::SelQuiet);
}

fn line(ui: &mut mynd::Ui, it: Obj<CompareRow>, kind: u64) {
    let side = match kind {
        FILE => Some(("\u{2212}", Token::Error, Token::ErrorTint, Token::DelBg)),
        MINE => Some(("+", Token::Ok, Token::OkTint, Token::AddBg)),
        _ => None,
    };
    // a number on a red or a green ground is a step brighter, so that it is as easy to read
    let number = if side.is_some() {
        Token::Muted
    } else {
        Token::Subtle
    };
    let mut row = ui.row(move |ui| {
        ui.row(move |ui| {
            ui.spacer();
            ui.text(move |r| it.number(r).to_string())
                .style(mynd::Style::Compare)
                .colour(number);
        })
        .width(Lp(NUMBER))
        .pad(mynd::Pad {
            left: 0.0,
            top: 0.0,
            right: 8.0,
            bottom: 0.0,
        });
        ui.row(move |ui| {
            // the minus of the code font is as short as a hyphen: the signs are of the interface font
            if let Some((sign, colour, ..)) = side {
                ui.label(sign).colour(colour);
            }
        })
        .width(Lp(SIGN));
        ui.text(move |r| it.text(r))
            .style(mynd::Style::Compare)
            .cut();
    });
    row.centre()
        .height(Lp(ROW))
        .width(mynd::Size::Fill(1.0))
        .pad(mynd::Pad {
            left: 0.0,
            top: 0.0,
            right: 12.0,
            bottom: 0.0,
        });
    if let Some((_, _, tint, solid)) = side {
        row.fill(tint).fill_current(solid);
    }
}

/// A line as a row shows it: no line end, a tab as the room to its next stop, and no more than a pane can show.
pub(crate) fn shown(line: &str, tab: usize) -> String {
    let line = line.strip_suffix('\n').unwrap_or(line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    let mut out = String::new();
    let mut column = 0;
    for c in line.chars().take(CHARS) {
        if c == '\t' {
            let room = tab - column % tab;
            out.extend(std::iter::repeat_n(' ', room));
            column += room;
        } else {
            out.push(c);
            column += 1;
        }
    }
    if line.chars().nth(CHARS).is_some() {
        out.push('\u{2026}');
    }
    out
}

/// The lines of T, as a diff counts them.
fn lines(t: &str) -> Vec<&str> {
    t.split_inclusive('\n').collect()
}

/// The changes of HUNKS that stand so near that the lines around them meet, each group with the lines of the user's text
/// (END lines) that it shows.
fn groups(hunks: Vec<Hunk>, end: usize, round: Round) -> Vec<(Range<usize>, Vec<Hunk>)> {
    let mut out: Vec<(Range<usize>, Vec<Hunk>)> = Vec::new();
    for h in hunks {
        let rows = h.b.start.saturating_sub(round.before)..(h.b.end + round.after).min(end);
        match out.last_mut() {
            Some((is, held)) if rows.start <= is.end => {
                is.end = rows.end;
                held.push(h);
            }
            _ => out.push((rows, vec![h])),
        }
    }
    out
}

/// What the view says when "Keep all of mine" would take away the lines that only the file has.
const WHOLE_NOTE: &str =
    "\u{201c}Keep all of mine\u{201d} removes the red lines from the file when you save.";

/// The row that says TEXT over the lines.
fn heading_row(text: String) -> CompareRow {
    CompareRow {
        text,
        ..CompareRow::default()
    }
}
/// The rows that say how the text THEIRS became OURS, under headings that say TITLE.
fn rows(theirs: &str, ours: &str, title: &str, round: Round) -> Vec<CompareRow> {
    // the diff ends a line at a lone carriage return, and an editor does not
    let plain = |t: &str| t.replace("\r\n", "\n").replace('\r', "\u{240d}");
    let (a_text, b_text) = (plain(theirs), plain(ours));
    let (a, b) = (lines(&a_text), lines(&b_text));
    let head = heading_row;
    let of = |all: &[&str], at: usize, kind: u64| CompareRow {
        kind,
        number: at as u64 + 1,
        text: all.get(at).map(|l| shown(l, round.tab)).unwrap_or_default(),
    };
    let hunks = compare(&a_text, &b_text);
    if hunks.is_empty() {
        let what = if theirs == ours {
            "The texts are the same."
        } else {
            "Only the line ends are different."
        };
        return vec![head(what.to_owned())];
    }
    let mut out = Vec::new();
    for (shows, hunks) in groups(hunks, b.len(), round) {
        out.push(head(format!("@@ {} \u{b7} {title}", shows.start + 1)));
        let mut at = shows.start;
        for h in hunks {
            out.extend((at..h.b.start).map(|i| of(&b, i, SAME)));
            out.extend(h.a.clone().take(ROWS).map(|i| of(&a, i, FILE)));
            out.extend(h.b.clone().take(ROWS).map(|i| of(&b, i, MINE)));
            at = h.b.end;
        }
        out.extend((at..shows.end).map(|i| of(&b, i, SAME)));
        if out.len() > ROWS {
            out.truncate(ROWS);
            out.push(head(
                "There are more changes than this view shows.".to_owned(),
            ));
            break;
        }
    }
    out
}

/// The rows of a tab's compare view: its list, and the objects in it.
pub(super) struct Rows {
    pub list: List<CompareRow>,
    held: Vec<Obj<CompareRow>>,
}

impl Rows {
    pub(super) fn new(e: &mut Engine) -> Rows {
        Rows {
            list: e.list::<CompareRow>(),
            held: Vec::new(),
        }
    }

    /// The view shows ALL now. A row stays the row of its place, so the view does not move when a text changes.
    fn set(&mut self, e: &mut Engine, all: Vec<CompareRow>) {
        let list = self.list;
        let held = std::mem::take(&mut self.held);
        self.held = e.write(Origin::Model, |w| {
            let mut want = Vec::with_capacity(all.len());
            for (i, row) in all.into_iter().enumerate() {
                want.push(match held.get(i) {
                    Some(o) => {
                        o.update(w, |m| *m = row);
                        *o
                    }
                    None => w.insert(row),
                });
            }
            let with_place = |all: &[Obj<CompareRow>]| -> Vec<(u64, Obj<CompareRow>)> {
                (0u64..).zip(all.iter().copied()).collect()
            };
            crate::models::order(w, list, &with_place(&held), &with_place(&want));
            want
        });
    }
}

/// What a compare view compares with the file.
#[derive(Clone)]
enum Of {
    /// The unsaved text, while the strip asks.
    Unsaved,
    /// A text that was kept.
    Kept(Rope),
}

/// The compare view of a tab.
pub(super) struct Comparing {
    of: Of,
    /// Which one: the answer for an earlier view of the tab is dropped.
    ask: u64,
    /// The texts that the rows were asked for, and whether the answer is still to come.
    asked: Option<(Version, Option<Conflict>)>,
    runs: bool,
    /// It has rows: until then the tab shows its text.
    pub shown: bool,
}

/// The two texts of a view now.
struct Texts {
    key: (Version, Option<Conflict>),
    theirs: Rope,
    ours: Rope,
    title: String,
    /// What the user must know before a choice, above the rows.
    note: Option<&'static str>,
}

/// What a view can compare now.
enum Now {
    /// The file is still read.
    Later,
    Texts(Box<Texts>),
    /// There is nothing to compare any more.
    Nothing,
}

fn conflict_of(d: &skjal::Document) -> Option<Conflict> {
    match d.state() {
        skjal::DocState::Conflicted { why, .. } => Some(why.clone()),
        _ => None,
    }
}

fn none() -> Rope {
    Rope::from_bytes(b"")
}

/// The unsaved text of D, and the file's.
fn unsaved(d: &skjal::Document) -> Now {
    let (theirs, title) = match ask_of(d.state()) {
        Some(Ask::Branch) => {
            let on = new_branch(d.state()).map_or_else(String::new, |b| format!(" on {b}"));
            (d.other_text(), format!("the file{on}"))
        }
        Some(Ask::Disk) => (d.other_text(), "the file".to_owned()),
        // what the file has now cannot be shown: what the user changed in it can
        Some(Ask::Text | Ask::Read) => (d.file_text(), "the file before".to_owned()),
        Some(Ask::Absent | Ask::Gone | Ask::Save) | None => return Now::Nothing,
    };
    let whole = d.keeps_whole() && ask_of(d.state()) == Some(Ask::Disk);
    Now::Texts(Box::new(Texts {
        key: (d.version().clone(), conflict_of(d)),
        theirs: theirs.cloned().unwrap_or_else(none),
        ours: d.buffer().rope().clone(),
        title: format!("{title} \u{2192} your text"),
        note: whole.then_some(WHOLE_NOTE),
    }))
}

impl App {
    /// Tab TAB shows a compare view, or will.
    pub(crate) fn is_compared(&self, tab: TabId) -> bool {
        let of = self.panes.tabs.get(&tab.0);
        of.is_some_and(|t| t.compare.is_some())
    }

    /// Tab TAB compares its file with the unsaved text, or with KEPT.
    pub(crate) fn start_compare(&mut self, tab: TabId, kept: Option<Vec<u8>>) {
        self.panes.compares += 1;
        let ask = self.panes.compares;
        if let Some(t) = self.panes.tabs.get_mut(&tab.0) {
            t.compare = Some(Comparing {
                of: kept.map_or(Of::Unsaved, |text| Of::Kept(Rope::from_bytes(&text))),
                ask,
                asked: None,
                runs: false,
                shown: false,
            });
        }
        self.sync_compares();
    }

    /// Tab TAB shows its text again.
    pub(crate) fn end_compare(&mut self, tab: TabId) {
        let Some(t) = self.panes.tabs.get_mut(&tab.0) else {
            return;
        };
        if t.compare.take().is_some() {
            t.rows.set(&mut self.engine, Vec::new());
            self.show_tab(tab.0);
        }
    }

    fn texts_of(&self, tab: u64, of: &Of) -> Now {
        let file = self.panes.tabs.get(&tab).and_then(|t| t.path.as_ref());
        let file = file.and_then(|p| self.panes.files.get(p));
        let doc = match file.map(|f| &f.shows) {
            Some(Shows::Text(doc)) => Some(*doc),
            Some(Shows::Why(_)) => None,
            Some(Shows::Nothing) | None => return Now::Later,
        };
        let docs = self.docs.docs();
        let text = match (of, doc) {
            (Of::Unsaved, Some(doc)) => return docs.text_doc(doc, unsaved).unwrap_or(Now::Nothing),
            (Of::Unsaved, None) => return Now::Nothing,
            (Of::Kept(text), _) => text.clone(),
        };
        let file = doc.and_then(|doc| {
            let of = |d: &skjal::Document| {
                let text = d.other_text().or_else(|| d.file_text());
                let text = text.unwrap_or_else(|| d.buffer().rope()).clone();
                ((d.version().clone(), conflict_of(d)), text)
            };
            docs.text_doc(doc, of).ok()
        });
        // a file that is gone, or is no text, has no line
        let (key, theirs) = file.unwrap_or_else(|| ((Version(Vec::new()), None), none()));
        Now::Texts(Box::new(Texts {
            key,
            theirs,
            ours: text,
            title: "the file \u{2192} your kept text".to_owned(),
            note: None,
        }))
    }

    /// Each compare view is of the texts of now: its rows are asked for again when one changed, and it ends when there is
    /// nothing to compare any more.
    pub(crate) fn sync_compares(&mut self) {
        let views = self.panes.tabs.iter();
        let views: Vec<(u64, Of)> = views
            .filter_map(|(id, t)| Some((*id, t.compare.as_ref()?.of.clone())))
            .collect();
        for (id, of) in views {
            match self.texts_of(id, &of) {
                Now::Later => {}
                Now::Nothing => self.end_compare(TabId(id)),
                Now::Texts(texts) => self.ask_rows(id, *texts),
            }
        }
    }

    /// Each compare view's rows are made again: the settings that shape them changed.
    pub(crate) fn remake_compares(&mut self) {
        for t in self.panes.tabs.values_mut() {
            if let Some(c) = t.compare.as_mut() {
                c.asked = None;
            }
        }
        self.sync_compares();
    }

    /// Whether a compare view has no rows yet: a picture waits for them.
    pub(crate) fn compare_waits(&self) -> bool {
        let mut views = self.panes.tabs.values().filter_map(|t| t.compare.as_ref());
        views.any(|c| !c.shown)
    }
    fn ask_rows(&mut self, tab: u64, texts: Texts) {
        let Some(c) = self
            .panes
            .tabs
            .get_mut(&tab)
            .and_then(|t| t.compare.as_mut())
        else {
            return;
        };
        if c.runs || c.asked.as_ref() == Some(&texts.key) {
            return;
        }
        let ask = c.ask;
        let round = Round {
            before: self.fixed.lines_before,
            after: self.fixed.lines_after,
            tab: self.fixed.tab_size as usize,
        };
        c.runs = true;
        c.asked = Some(texts.key);
        let (theirs, ours, title, note) = (texts.theirs, texts.ours, texts.title, texts.note);
        let work = move |_: &saman::Blocking| {
            let (theirs, ours) = (theirs.to_vec()?, ours.to_vec()?);
            let text = String::from_utf8_lossy;
            let mut all = rows(&text(&theirs), &text(&ours), &title, round);
            if let Some(note) = note {
                all.insert(0, heading_row(note.to_owned()));
            }
            Ok(all)
        };
        self.work_then("app:compare", work, move |app, got| {
            app.take_rows(TabId(tab), ask, got);
        });
    }

    fn take_rows(&mut self, tab: TabId, ask: u64, got: villa::Result<Vec<CompareRow>>) {
        let Some(t) = self.panes.tabs.get_mut(&tab.0) else {
            return;
        };
        let Some(c) = t.compare.as_mut().filter(|c| c.ask == ask) else {
            return;
        };
        c.runs = false;
        match got {
            Ok(all) => {
                c.shown = true;
                t.rows.set(&mut self.engine, all);
                self.show_tab(tab.0);
            }
            Err(e) => {
                self.end_compare(tab);
                self.command_failed("file.compare", &e);
            }
        }
        // the text may be another one by now
        self.sync_compares();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The values that ship.
    const USUAL: Round = Round {
        before: 1,
        after: 2,
        tab: 4,
    };

    /// The rows of the two texts as words: the sign, the number and the text.
    fn said(theirs: &str, ours: &str) -> Vec<String> {
        let row = |r: CompareRow| match r.kind {
            HEAD => r.text,
            SAME => format!("  {} {}", r.number, r.text),
            FILE => format!("- {} {}", r.number, r.text),
            _ => format!("+ {} {}", r.number, r.text),
        };
        rows(theirs, ours, "a \u{2192} b", USUAL)
            .into_iter()
            .map(row)
            .collect()
    }

    #[test]
    fn a_change_shows_with_the_line_before_it_and_two_after() {
        let theirs = "one\ntwo\nold\nfour\nfive\nsix\n";
        let ours = "one\ntwo\nnew\nfour\nfive\nsix\n";
        assert_eq!(
            said(theirs, ours),
            [
                "@@ 2 \u{b7} a \u{2192} b",
                "  2 two",
                "- 3 old",
                "+ 3 new",
                "  4 four",
                "  5 five"
            ]
        );
    }

    #[test]
    fn changes_whose_lines_meet_are_one_group_and_others_have_their_own_heading() {
        let theirs: String = (1..=20).map(|n| format!("{n}\n")).collect();
        let ours = theirs.replace("\n3\n", "\nx\n").replace("\n6\n", "\n");
        let ours = ours.replace("\n15\n", "\n15\nnew\n");
        assert_eq!(
            said(&theirs, &ours),
            [
                "@@ 2 \u{b7} a \u{2192} b",
                "  2 2",
                "- 3 3",
                "+ 3 x",
                "  4 4",
                "  5 5",
                "- 6 6",
                "  6 7",
                "  7 8",
                "@@ 14 \u{b7} a \u{2192} b",
                "  14 15",
                "+ 15 new",
                "  16 16",
                "  17 17"
            ]
        );
        // the lines after the first change end where the line before the second one starts
        let ours = theirs.replace("\n3\n", "\nx\n").replace("\n7\n", "\n");
        assert_eq!(
            said(&theirs, &ours),
            [
                "@@ 2 \u{b7} a \u{2192} b",
                "  2 2",
                "- 3 3",
                "+ 3 x",
                "  4 4",
                "  5 5",
                "  6 6",
                "- 7 7",
                "  7 8",
                "  8 9"
            ]
        );
    }

    #[test]
    fn texts_with_no_different_line_say_so_and_an_empty_one_has_no_line() {
        assert_eq!(said("a\n", "a\n"), ["The texts are the same."]);
        assert_eq!(said("a\r\n", "a\n"), ["Only the line ends are different."]);
        assert_eq!(said("", "a"), ["@@ 1 \u{b7} a \u{2192} b", "+ 1 a"]);
        assert_eq!(said("a", ""), ["@@ 1 \u{b7} a \u{2192} b", "- 1 a"]);
    }

    #[test]
    fn a_row_has_the_room_of_its_tabs_and_ends_where_no_pane_shows_more() {
        assert_eq!(shown("\ta\tb\r\n", 4), "    a   b");
        assert_eq!(shown("\ta", 2), "  a");
        let long = shown(&"x".repeat(CHARS + 1), 4);
        assert_eq!(long.chars().count(), CHARS + 1);
        assert!(long.ends_with('\u{2026}'));
    }

    #[test]
    fn a_file_that_is_another_one_has_an_end_in_the_view() {
        let theirs = "a\n".repeat(3 * ROWS);
        let ours = "b\n".repeat(3 * ROWS);
        let all = rows(&theirs, &ours, "t", USUAL);
        assert_eq!(all.len(), ROWS + 1);
        assert_eq!(all[ROWS].kind, HEAD);
    }
}
