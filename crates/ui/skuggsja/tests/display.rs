//! The display map and the visible layout: folds, tabs, wrap, a huge line, a sync after an edit, an inlay and the version
//! rule. The rows need the fonts the check image carries (DejaVu): a missing font fails them, as it must.
//!
//! test-pattern: pure (D) over a `vefr::Buffer` and a `skjal::View`; shaping counted by the one line cache's misses.

use kvardi::{Lp, Scale};
use proptest::prelude::*;
use skjal::{Scroll, View, Wrap};
use skra::DocId;
use skuggsja::{
    DisplayCfg, DisplayMap, DisplayPoint, NoHighlights, Window, layout_visible, tabs, wrap,
};
use stafr::{FontSettings, Fonts, LineCache, Role, RoleFont};
use vefr::{Buffer, Edit, Stamp, WriterKey};

fn fonts() -> Fonts {
    let mut s = FontSettings::default();
    s.set(
        Role::Code,
        RoleFont::new("DejaVu Sans Mono", 13.5, 400, 21.0),
    );
    Fonts::open(&s).expect("the fonts of the check image")
}

/// 80 columns of 8 lp.
fn cfg() -> DisplayCfg {
    DisplayCfg {
        tab_width: 4,
        width: Lp(640.0),
        cell: Lp(8.0),
        last_empty: false,
        words: None,
        hang: false,
    }
}

/// 40 rows of 21 lp.
fn window<'a>(scroll: &'a Scroll, scale: &'a Scale) -> Window<'a> {
    Window {
        scroll,
        height: Lp(840.0),
        scale,
    }
}

fn lines(n: usize) -> Buffer {
    let mut t = String::new();
    for i in 0..n {
        t.push_str(&format!("line {i}\n"));
    }
    Buffer::from_bytes(t.as_bytes())
}

fn edit(b: &mut Buffer, seq: u64, at: usize, ins: &str) {
    b.apply(
        Edit {
            at,
            del: 0,
            ins: ins.into(),
        },
        Stamp {
            writer: WriterKey([1; 16]),
            seq,
        },
    )
    .expect("an edit inside the text");
}

fn view() -> View {
    View::new(DocId(1))
}

/// In a text that takes typing, the place after a last newline is a line of its own.
#[test]
fn the_place_after_a_last_newline_is_a_line_when_text_can_go_there() {
    let open = DisplayCfg {
        last_empty: true,
        ..cfg()
    };
    let mut b = Buffer::from_bytes(b"ab\n");
    let v = view();
    assert_eq!(
        DisplayMap::new(&b, &v, cfg()).expect("map").display_lines(),
        1
    );
    let mut m = DisplayMap::new(&b, &v, open).expect("map");
    assert_eq!(m.display_lines(), 2);
    let end = DisplayPoint { row: 1, col: 0 };
    assert_eq!(m.to_display(&b, 3), end);
    assert_eq!(m.to_buffer(&b, end), 3);
    edit(&mut b, 0, 3, "c\n");
    m.sync(&b, &v).expect("sync");
    assert_eq!(m.display_lines(), 3);
    assert_eq!(m.to_display(&b, 5), DisplayPoint { row: 2, col: 0 });
}

#[test]
fn only_visible_lines_are_shaped() {
    saman::entry(|b2| {
        let b = lines(100_000);
        let v = view();
        let m = DisplayMap::new(&b, &v, cfg()).expect("map");
        let (f, scale, mut cache) = (fonts(), Scale::default(), LineCache::new(512));
        let scroll = Scroll {
            top_line: 50_000,
            left_col: 0,
            top_sub: 0,
        };
        let vis = layout_visible(
            b2,
            &m,
            &b,
            &window(&scroll, &scale),
            &f,
            &mut cache,
            &NoHighlights,
        )
        .expect("layout");
        assert_eq!(vis.first, 50_000 - u64::from(vis.overscan.min(50_000)));
        assert!(vis.lines.len() >= 40, "{} rows", vis.lines.len());
        assert!(vis.lines.len() < 100, "{} rows", vis.lines.len());
        assert_eq!(
            cache.misses(),
            vis.lines.len() as u64,
            "one shaping per row"
        );
    })
    .unwrap();
}

#[test]
fn a_fold_hides_its_lines_and_shows_the_summary() {
    let b = lines(10);
    let mut v = view();
    // from the end of line 2 to the end of line 5: lines 3, 4 and 5 are hidden
    let from = b.line_chars(2).expect("line").end;
    let to = b.line_chars(5).expect("line").end;
    v.folds.fold(&b, from, to);
    let m = DisplayMap::new(&b, &v, cfg()).expect("map");
    assert_eq!(m.display_lines(), 7);
    let head = m.line(&b, 2);
    assert_eq!(head.buffer_line, 2);
    assert_eq!(head.text, "line 2", "the mark is no text of the line");
    assert_eq!(head.words(), "line 2 ⋯ 3 lines");
    assert_eq!(head.fold.as_ref().map(|f| f.hidden), Some(3));
    assert_eq!(
        m.line(&b, 3).buffer_line,
        6,
        "the row after the fold is line 6"
    );
}

/// The end of a block that is folded shows after the mark; a cursor in the hidden lines has no row.
#[test]
fn a_fold_shows_what_closes_it_and_hides_the_places_in_it() {
    let b = Buffer::from_bytes(b"fn a() {\n    b();\n    }\nend\n");
    let mut v = view();
    let (from, to) = (8, b.line_chars(2).expect("line").end);
    v.folds.fold(&b, from, to);
    let m = DisplayMap::new(&b, &v, cfg()).expect("map");
    let head = m.line(&b, 0);
    assert_eq!(head.words(), "fn a() { ⋯ 2 lines }");
    let fold = head.fold.expect("a fold");
    assert_eq!(b.slice(fold.tail_from..fold.to), "}");
    assert_eq!(m.row_of_char(&b, 3), Some(0));
    assert_eq!(m.row_of_char(&b, 12), None);
    assert_eq!(m.row_of_char(&b, to + 1), Some(1));
}

#[test]
fn tabs_expand_to_the_next_stop() {
    assert_eq!(tabs::expand("a\tb", 4), "a   b");
    assert_eq!(tabs::expand("\tx", 4), "    x");
    assert_eq!(tabs::expand("abcd\te", 4), "abcd    e");
    assert_eq!(
        tabs::expand("日\tx", 4),
        "日  x",
        "a wide char is two columns"
    );
}

fn sample() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            Just('a'),
            Just(' '),
            Just('\n'),
            Just('\t'),
            Just('日'),
            Just('é'),
            Just('😀'),
        ],
        0..300,
    )
    .prop_map(|v| v.into_iter().collect())
}

proptest! {
    #[test]
    fn wrap_round_trips_char_and_display_points(t in sample()) {
        let b = Buffer::from_bytes(t.as_bytes());
        let mut v = view();
        v.wrap = Wrap::Soft;
        let m = DisplayMap::new(&b, &v, DisplayCfg { width: Lp(40.0), ..cfg() }).expect("map");
        for c in 0..=b.len_chars() {
            let p = m.to_display(&b, c);
            prop_assert!(p.row < m.display_lines().max(1), "row {} of {}", p.row, m.display_lines());
            prop_assert_eq!(m.to_buffer(&b, p), c, "char {} at {:?}", c, p);
        }
    }

    #[test]
    fn a_text_of_words_round_trips_char_and_display_points(t in sample()) {
        let b = Buffer::from_bytes(t.as_bytes());
        let mut v = view();
        v.wrap = Wrap::Soft;
        let cfg = DisplayCfg { width: Lp(40.0), words: Some(letters()), ..cfg() };
        let m = DisplayMap::new(&b, &v, cfg).expect("map");
        for c in 0..=b.len_chars() {
            let p = m.to_display(&b, c);
            prop_assert!(p.row < m.display_lines().max(1), "row {} of {}", p.row, m.display_lines());
            prop_assert_eq!(m.to_buffer(&b, p), c, "char {} at {:?}", c, p);
        }
    }
}

#[test]
fn the_rows_of_a_list_item_or_a_quote_start_under_its_text() {
    let cols = |n: f32| DisplayCfg {
        width: Lp(cfg().cell.0 * n),
        hang: true,
        ..cfg()
    };
    let mut v = view();
    v.wrap = Wrap::Soft;
    for (mark, pad) in [
        ("- ", 2),
        ("* ", 2),
        ("1. ", 3),
        ("10. ", 4),
        ("- [ ] ", 6),
        ("> ", 2),
        ("  - ", 4),
        ("> - ", 4),
    ] {
        let line = format!("{mark}one two three four five six seven");
        let b = Buffer::from_bytes(line.as_bytes());
        let m = DisplayMap::new(&b, &v, cols(20.0)).expect("map");
        assert!(m.display_lines() > 1, "{mark:?} wraps");
        for row in 1..m.display_lines() {
            let shown = m.line(&b, row);
            assert_eq!(shown.pad, pad, "{mark:?}: {:?}", shown.text);
        }
        for c in 0..=b.len_chars() {
            assert_eq!(m.to_buffer(&b, m.to_display(&b, c)), c, "{mark:?}");
        }
        assert_eq!(b.slice(0..b.len_chars()), line, "the text is as it was");
    }
    // a view too narrow for the mark and words gives the rows its whole width
    let b = Buffer::from_bytes(b"- [ ] one two three four");
    let m = DisplayMap::new(&b, &v, cols(10.0)).expect("map");
    assert_eq!(m.line(&b, 1).pad, 0);
    // a dash that starts no list, and a text of code, keep the indent alone
    let b = Buffer::from_bytes(b"-one two three four five six seven");
    let m = DisplayMap::new(&b, &v, cols(20.0)).expect("map");
    assert_eq!(m.line(&b, 1).pad, 0);
    let b = Buffer::from_bytes(b"- one two three four five six seven");
    let code = DisplayCfg {
        hang: false,
        ..cols(20.0)
    };
    let m = DisplayMap::new(&b, &v, code).expect("map");
    assert_eq!(m.line(&b, 1).pad, 0);
}

/// With a fold in a wrapped text each row is of one line, the rows of a line are one after the other, and the hidden
/// lines have none.
#[test]
fn a_fold_in_a_wrapped_text_takes_all_rows_of_its_lines() {
    let b = Buffer::from_bytes("one two three four five six\n".repeat(6).as_bytes());
    let mut v = view();
    v.wrap = Wrap::Soft;
    let narrow = DisplayCfg {
        width: Lp(cfg().cell.0 * 10.0),
        ..cfg()
    };
    let open = DisplayMap::new(&b, &v, narrow).expect("map");
    let each = open.row_of_line(1);
    assert!(each > 1, "a line wraps: {each}");
    let from = b.line_chars(1).expect("line").end;
    let to = b.line_chars(3).expect("line").end;
    v.folds.fold(&b, from, to);
    let m = DisplayMap::new(&b, &v, narrow).expect("map");
    // line 1 is the head of the fold, one row, and lines 2 and 3 are hidden
    assert_eq!(m.display_lines(), open.display_lines() - 3 * each + 1);
    assert_eq!(m.row_of_line(4), m.row_of_line(1) + 1);
    for row in 0..m.display_lines() {
        let (line, part) = m.line_of_row(row);
        assert!(!(2..=3).contains(&line), "row {row} is of a hidden line");
        assert_eq!(m.row_of_line(line) + part as u64, row);
    }
}

/// The widest line of a large file comes from the lines that are measured and those that show: no frame looks at each
/// line.
#[test]
fn the_widest_line_of_a_large_file_is_found_with_no_look_at_each_line() {
    let mut text = "short\n".repeat(100_000);
    text.insert_str(6 * 50_000, &"w".repeat(300));
    let b = Buffer::from_bytes(text.as_bytes());
    let mut m = DisplayMap::new(&b, &view(), cfg()).expect("map");
    assert_eq!(m.widest(&b, 0, 40), 5, "the lines at the top");
    m.ensure(&b, 50_000, 40);
    assert_eq!(m.widest(&b, 0, 40), 305);
    assert!(m.copied() < 2_000, "{} chars", m.copied());
}

/// With wrap on a text of 100,000 lines costs the lines that are looked at: to open it, to type in it, and to change the
/// width of its view.
#[test]
fn a_large_file_that_wraps_is_measured_where_it_is_looked_at() {
    let text = "some words of a line that is wider than the view\n".repeat(100_000);
    let mut b = Buffer::from_bytes(text.as_bytes());
    let mut v = view();
    v.wrap = Wrap::Soft;
    let narrow = DisplayCfg {
        width: Lp(80.0),
        ..cfg()
    };
    let mut m = DisplayMap::new(&b, &v, narrow).expect("map");
    assert_eq!(m.measured(), 0, "to open it");
    assert_eq!(m.display_lines(), 100_000);
    m.ensure(&b, 50_000, 40);
    let seen = m.measured();
    assert!(seen > 0 && seen <= 90, "{seen}");
    let rows = m.row_of_line(50_001) - m.row_of_line(50_000);
    assert!(rows > 1, "the line wraps: {rows}");
    assert_eq!(m.line_of_row(m.row_of_line(50_000) + 1), (50_000, 1));

    let at = b.line_chars(50_000).expect("the line").start;
    edit(&mut b, 1, at, "x");
    m.sync(&b, &v).expect("sync");
    assert_eq!(m.measured(), seen + 1, "one typed letter");

    // another width makes the map again: the window alone is measured
    let wide = DisplayCfg {
        width: Lp(200.0),
        ..cfg()
    };
    let mut m = DisplayMap::new(&b, &v, wide).expect("map");
    m.ensure(&b, 50_000, 40);
    assert!(m.measured() <= 90, "{}", m.measured());
}

/// Letters of many widths: an `i` is 3 wide, any other 6.
fn letters() -> wrap::Words {
    let mut ascii = [6.0; 95];
    ascii[usize::from(b'i' - b' ')] = 3.0;
    wrap::Words { ascii, other: 12.0 }
}

/// A text of words breaks after a blank, by how wide its letters are; a word with no room in a row breaks inside.
#[test]
fn a_text_of_words_breaks_between_two_words() {
    let at = |text: &str, width: f32| letters().breaks(text, width);
    assert_eq!(at("go on now", 36.0), [6]);
    assert_eq!(at("iiii iiii", 36.0), Vec::<usize>::new(), "thin letters");
    assert_eq!(at("go abcdefghij", 36.0), [3, 9]);
    // the blank after a word goes past the edge, and starts no row
    assert_eq!(at("abcdef ghi", 36.0), [7]);
}

#[test]
fn a_10mb_line_shapes_only_its_visible_slice() {
    saman::entry(|b2| {
        let b = Buffer::from_bytes(&vec![b'x'; 10 * 1024 * 1024]);
        let v = view();
        let m = DisplayMap::new(&b, &v, cfg()).expect("map");
        let (f, scale, mut cache) = (fonts(), Scale::default(), LineCache::new(16));
        let scroll = Scroll {
            top_line: 0,
            left_col: 5_000_000,
            top_sub: 0,
        };
        let vis = layout_visible(
            b2,
            &m,
            &b,
            &window(&scroll, &scale),
            &f,
            &mut cache,
            &NoHighlights,
        )
        .expect("layout");
        assert_eq!(vis.lines.len(), 1);
        let (line, _) = &vis.lines[0];
        assert!(
            line.text.chars().count() < 1000,
            "{} chars",
            line.text.chars().count()
        );
        assert!(
            line.chars.start >= 4_999_000 && line.chars.end <= 5_001_000,
            "{:?}",
            line.chars
        );
    })
    .unwrap();
}

#[test]
fn cjk_and_emoji_wrap_on_clusters() {
    assert_eq!(wrap::breaks("日本語日本語", 4, 8), vec![2, 4]);
    let family = "ab👨\u{200d}👩\u{200d}👧cd";
    let at = wrap::breaks(family, 3, 8);
    assert!(!at.is_empty(), "the line is wider than 3 columns");
    assert!(
        at.iter().all(|i| !(3..=6).contains(i)),
        "no break inside the family cluster: {at:?}"
    );
}

#[test]
fn sync_after_a_reload_touches_only_changed_chunks() {
    let mut b = lines(100_000);
    let v = view();
    let mut m = DisplayMap::new(&b, &v, cfg()).expect("map");
    let before = m.measured();
    let at = b.line_chars(50_000).expect("line").start;
    edit(&mut b, 0, at, "changed ");
    m.sync(&b, &v).expect("sync");
    let touched = m.measured() - before;
    assert!((1..=3).contains(&touched), "{touched} lines measured");
    assert_eq!(m.version(), b.local_version());
}

// Catches: a dot that becomes part of the line, and a column after two dots that is not the file's
#[test]
fn dots_take_two_blank_cells_each_and_map_no_buffer_chars() {
    let b = Buffer::from_bytes(b"a(b(c))\nnext\n");
    let v = view();
    let mut m = DisplayMap::new(&b, &v, cfg()).expect("map");
    m.set_dots(vec![0, 2, 4]);
    let l = m.line(&b, 0);
    assert_eq!(l.text, "  a(  b(  c))");
    assert_eq!(l.chars, 0..7, "a dot is no buffer char");
    assert_eq!(m.to_display(&b, 4), DisplayPoint { row: 0, col: 10 });
    assert_eq!(m.to_buffer(&b, DisplayPoint { row: 0, col: 10 }), 4);
    // a press in the cells of a dot puts the cursor before its char
    assert_eq!(m.to_buffer(&b, DisplayPoint { row: 0, col: 4 }), 2);
    assert_eq!(m.line(&b, 1).text, "next");
}

#[test]
fn an_inlay_shows_in_its_line_and_maps_no_buffer_chars() {
    let b = Buffer::from_bytes(b"hello\nworld\n");
    let v = view();
    let mut m = DisplayMap::new(&b, &v, cfg()).expect("map");
    m.set_inlay(2, "XY");
    let l = m.line(&b, 0);
    assert_eq!(l.text, "heXYllo");
    assert_eq!(l.chars, 0..5, "the inlay is no buffer char");
    assert_eq!(m.to_display(&b, 2), DisplayPoint { row: 0, col: 4 });
    assert_eq!(m.to_buffer(&b, DisplayPoint { row: 0, col: 3 }), 2);
    m.clear_inlay();
    assert_eq!(m.line(&b, 0).text, "hello");
}

#[test]
fn a_map_older_than_its_buffer_refuses_to_lay_out() {
    saman::entry(|b2| {
        let mut b = lines(10);
        let v = view();
        let m = DisplayMap::new(&b, &v, cfg()).expect("map");
        edit(&mut b, 0, 0, "x");
        let (f, scale, mut cache) = (fonts(), Scale::default(), LineCache::new(16));
        let scroll = Scroll::default();
        let r = layout_visible(
            b2,
            &m,
            &b,
            &window(&scroll, &scale),
            &f,
            &mut cache,
            &NoHighlights,
        );
        assert!(r.is_err(), "an older map must not lay out");
        assert_eq!(cache.misses(), 0, "nothing was shaped");
    })
    .unwrap();
}

/// The rows of a column selection: the short row has none, half a wide character is in, and no width is a place.
#[test]
fn the_columns_of_a_row_are_cells_in_the_order_of_the_text() {
    let b = Buffer::from_bytes("abcdef\nab\n\na日本b\n\tx\r\n".as_bytes());
    let m = DisplayMap::new(&b, &view(), cfg()).expect("map");
    let of = |row: u64, lo: u32, hi: u32| {
        let start = b.line_chars(row as usize).expect("a line").start;
        m.chars_in(&b, row, lo, hi)
            .map(|r| (r.start - start, r.end - start))
    };
    assert_eq!(of(0, 2, 4), Some((2, 4)));
    assert_eq!(of(0, 4, 40), Some((4, 6)));
    assert_eq!(of(1, 2, 4), None, "the text ends at the left column");
    assert_eq!(of(2, 0, 4), None);
    // a, then two characters of two cells: 1..3 and 3..5
    assert_eq!(of(3, 2, 4), Some((1, 3)), "half of each is in");
    assert_eq!(of(3, 3, 4), Some((2, 3)));
    assert_eq!(of(4, 3, 5), Some((1, 2)), "a quarter of the tab is not in");
    assert_eq!(of(4, 4, 9), Some((1, 2)), "the line ending is never in");
    assert_eq!(of(1, 2, 2), Some((2, 2)), "the text comes to the column");
    assert_eq!(of(1, 3, 3), None);
    assert_eq!(of(3, 2, 2), Some((2, 2)), "the nearer side of a wide one");
}

/// A place in a very long line is found with a copy of the part that shows, not of the line.
#[test]
fn a_place_in_a_long_line_copies_no_whole_line() {
    let text = "x".repeat(1_000_000);
    let buf = Buffer::from_bytes(text.as_bytes());
    let view = View::new(DocId(1));
    let map = DisplayMap::new(&buf, &view, cfg()).expect("a map");
    assert_eq!(map.to_display(&buf, 10), DisplayPoint { row: 0, col: 10 });
    assert_eq!(
        map.to_display(&buf, 999_999),
        DisplayPoint {
            row: 0,
            col: 999_999
        }
    );
    assert_eq!(map.to_buffer(&buf, DisplayPoint { row: 0, col: 80 }), 80);
    assert!(map.copied() < 10_000, "{} chars", map.copied());
}

#[test]
fn a_wrapped_line_of_code_keeps_its_indent_and_breaks_after_a_blank() {
    let b = Buffer::from_bytes(b"    let alpha = beta + gamma;");
    let mut v = view();
    v.wrap = Wrap::Soft;
    let width = Lp(cfg().cell.0 * 16.0);
    let m = DisplayMap::new(&b, &v, DisplayCfg { width, ..cfg() }).expect("map");
    let rows: Vec<String> = (0..m.display_lines()).map(|r| m.line(&b, r).text).collect();
    assert_eq!(rows, ["    let alpha = ", "    beta + ", "    gamma;"]);
    for c in 0..=b.len_chars() {
        assert_eq!(m.to_buffer(&b, m.to_display(&b, c)), c);
    }
}
