//! What a talk is made of: words of several looks, the list that stands on its end, the field of words, and the kit's
//! parts for them.
//! test-pattern: open a document, run frames, read the boxes, what was drawn and the text of the field.

use crate::common;
use crate::view::{document, text_of};

use std::sync::Arc;

use common::{File, Win, at, content_prims, engine, files, frame, win};
use glitnir::prim::Prim;
use kvardi::Lp;
use mot::Token;
use mynd::kit::size;
use mynd::{Args, BoxFact, Documents, Ink, InstanceId, Pad, Size, Wheel};
use tafl::{Engine, List, Obj, Origin, Splice};

/// The first box that says WORDS.
fn box_of<'a>(all: &'a [BoxFact], words: &str) -> &'a BoxFact {
    let it = all.iter().find(|x| x.text == words);
    it.unwrap_or_else(|| panic!("nothing says {words}"))
}

fn drawn(
    theme: &str,
    build: impl Fn(&mut mynd::Ui) + 'static,
) -> (Vec<Prim>, Vec<BoxFact>, mot::Theme) {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win(theme);
        let mut docs = Documents::new();
        docs.register("one", move |ui, _| {
            build(ui);
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(300.0, 600.0))
            .expect("open");
        let prims = content_prims(&frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]));
        (prims, docs.boxes(docs.root(i).expect("a root")), w.theme)
    })
    .unwrap()
}

// Proves: words of several looks are one text in the lines of its width; code has its surface, and each look its colour.
#[test]
fn words_of_several_looks_break_as_one_text() {
    let runs = |n: usize| {
        vec![
            (Ink::Plain, "The count starts again ".repeat(n)),
            (Ink::Code, "Retry".to_owned()),
            (Ink::Plain, " and ".to_owned()),
            (Ink::Added, "+14".to_owned()),
            (Ink::Gone, " \u{2212}6".to_owned()),
        ]
    };
    let (short, long) = (runs(1), runs(6));
    let words = |r: &[(Ink, String)]| r.iter().map(|x| x.1.as_str()).collect::<String>();
    let (one, many) = (words(&short), words(&long));
    let (prims, all, t) = drawn("dark", move |ui| {
        ui.rich(&short).width(Size::Fill(1.0));
        ui.rich(&long).width(Size::Fill(1.0));
    });
    let (one, many) = (box_of(&all, &one), box_of(&all, &many));
    let lines = many.rect.h.0 / one.rect.h.0;
    assert!((3.0..=6.0).contains(&lines), "{lines} lines");
    assert!(many.rect.w.0 <= 300.0);
    let code = t.colour(Token::Control).to_argb();
    let quads = prims
        .iter()
        .filter(|p| matches!(p, Prim::Quad { fill, .. } if *fill == code));
    assert_eq!(quads.count(), 2, "one surface for each code");
    let colours: Vec<u32> = prims
        .iter()
        .filter_map(|p| match p {
            Prim::Text { run, .. } => Some(run.color),
            _ => None,
        })
        .collect();
    for token in [Token::Ok, Token::Error] {
        let argb = t.colour(token).to_argb();
        assert_eq!(
            colours.iter().filter(|c| **c == argb).count(),
            2,
            "{token:?}"
        );
    }
}

// Proves: what the user said is at the end edge, no wider than its limit; a parting line has its words in the middle.
#[test]
fn what_the_user_said_is_at_the_end_edge() {
    let long = "Explain why the retry test fails, then repair it. Do not change the public names.";
    let (_, all, _) = drawn("dark", move |ui| {
        ui.said_by_user(&[(Ink::Plain, "Go on".to_owned())]);
        ui.said_by_user(&[(Ink::Plain, long.repeat(3))]);
        ui.parting_line("You went back");
    });
    let end = 300.0 - size::CHOICE_PAD;
    let short = box_of(&all, "Go on");
    assert!(
        (short.rect.x.0 + short.rect.w.0 - end).abs() <= 1.0,
        "{:?}",
        short.rect
    );
    let wide = box_of(&all, &long.repeat(3));
    assert!(
        wide.rect.w.0 <= size::SAID && wide.rect.x.0 >= 0.0,
        "{:?}",
        wide.rect
    );
    let part = box_of(&all, "You went back").rect;
    assert!((part.x.0 + part.w.0 / 2.0 - 150.0).abs() <= 1.0, "{part:?}");
    // in a narrow place it is no wider than its row
    let (_, all, _) = drawn("dark", move |ui| {
        ui.column(|ui| {
            ui.said_by_user(&[(Ink::Plain, long.to_owned())]);
        })
        .width(Size::Fixed(Lp(200.0)));
    });
    let r = box_of(&all, long).rect;
    assert!(
        r.x.0 >= size::CHOICE_PAD - 1.0 && r.x.0 + r.w.0 <= 201.0 - size::CHOICE_PAD,
        "{r:?}"
    );
}

// Proves: a line of code keeps the blanks that it starts with.
#[test]
fn a_line_keeps_its_indent() {
    let (_, all, _) = drawn("dark", |ui| {
        for words in ["+x", "+    x", "    y", "y"] {
            ui.row(|ui| {
                ui.rich(&[(Ink::Plain, words.to_owned())]);
            });
        }
    });
    let wide = |words: &str| box_of(&all, words).rect.w.0;
    assert!(wide("+    x") > wide("+x") + 8.0);
    assert!(wide("    y") > wide("y") + 8.0);
}

/// A row NAME after the row AFTER of L, or before all.
fn put(e: &mut Engine, l: List<File>, name: &str, after: Option<Obj<File>>) -> Obj<File> {
    e.write(Origin::Model, |w| {
        let f = w.insert(File {
            name: Arc::from(name),
            dir: Arc::from("src"),
        });
        let items = vec![f.model_ref()];
        let after = after.map(|a| a.key());
        l.splice(w, Splice::Insert { after, items });
        f
    })
}

/// A talk of the rows of L with the pill over its foot, in the group "talk".
fn talk(docs: &mut Documents, e: &mut Engine, l: List<File>) -> InstanceId {
    docs.register("talk", |ui, a| {
        let l = a.list::<File>(0)?;
        ui.stack(move |ui| {
            let (mut list, below) = ui.talk_list(l, |ui, f| {
                ui.row(move |ui| {
                    ui.text(move |r| f.name(r).to_string());
                })
                .height(Lp(30.0));
            });
            list.group("talk")
                .height(Size::Fill(1.0))
                .width(Size::Fill(1.0));
            ui.newer_pill(
                move |r| match below.get(r) {
                    (n, true) => format!("{n} below"),
                    _ => String::new(),
                },
                "a.end",
                None,
            );
        })
        .height(Size::Fill(1.0));
        Ok(())
    });
    docs.open(e, "talk", Args::new().with_list(l), at(300.0, 300.0))
        .expect("open")
}

// Proves: a talk stands on its end while more comes; away from it nothing moves, the pill says how many rows are below, and
// "to the end" goes there and follows again. Rows before what the user reads do not move it.
#[test]
fn a_talk_stands_on_its_end_until_the_user_scrolls_it() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, rows) = files(&mut e, 100);
        let mut docs = Documents::new();
        let i = talk(&mut docs, &mut e, l);
        let mut show = |docs: &mut Documents, e: &mut Engine| {
            frame(b, docs, e, &mut w, 1.0, &[i]);
            frame(b, docs, e, &mut w, 1.0, &[i]);
            // the rows just outside the view are built too
            let mut all = docs.boxes(docs.root(i).expect("a root"));
            all.retain(|x| x.rect.y.0 < 300.0 && x.rect.y.0 + x.rect.h.0 > 0.0);
            all
        };
        let says = |all: &[BoxFact], words: &str| all.iter().any(|x| x.text == words);
        let all = show(&mut docs, &mut e);
        assert!(says(&all, "file-99.rs") && !says(&all, "file-80.rs"));
        assert!(!all.iter().any(|x| x.text.ends_with("below")));
        let last = put(&mut e, l, "new-1", rows.last().copied());
        assert!(says(&show(&mut docs, &mut e), "new-1"), "it follows");
        assert!(docs.wheel(&mut e, 1, (Lp(10.0), Lp(10.0)), Wheel::Px(-600.0)));
        let all = show(&mut docs, &mut e);
        assert!(says(&all, "20 below"), "600 of 30 each");
        let pill = box_of(&all, "20 below").rect;
        assert!(
            pill.y.0 > 250.0 && (pill.x.0 - 150.0).abs() < 60.0,
            "{pill:?}"
        );
        let before = box_of(&all, "file-75.rs").rect.y;
        let last = put(&mut e, l, "new-2", Some(last));
        let last = put(&mut e, l, "new-3", Some(last));
        put(&mut e, l, "old-1", None);
        put(&mut e, l, "old-2", None);
        let all = show(&mut docs, &mut e);
        assert_eq!(box_of(&all, "file-75.rs").rect.y, before);
        assert!(says(&all, "22 below"));
        docs.go_to_end(1, "talk");
        let all = show(&mut docs, &mut e);
        assert!(says(&all, "new-3") && !says(&all, "0 below"));
        put(&mut e, l, "new-4", Some(last));
        assert!(says(&show(&mut docs, &mut e), "new-4"), "it follows again");
    })
    .unwrap();
}

// Proves: while the pill shows, the list ends above it, so it covers no line; at the end the list has the whole height.
#[test]
fn the_pill_has_room_of_its_own_under_the_list() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, _) = files(&mut e, 100);
        let mut docs = Documents::new();
        docs.register("talk", |ui, a| {
            let l = a.list::<File>(0)?;
            ui.stack(move |ui| {
                let mut below = None;
                ui.column(|ui| {
                    let (mut list, now) = ui.talk_list(l, |ui, f| {
                        ui.row(move |ui| {
                            ui.text(move |r| f.name(r).to_string());
                        })
                        .height(Lp(30.0));
                    });
                    list.group("talk")
                        .height(Size::Fill(1.0))
                        .width(Size::Fill(1.0));
                    ui.pill_room(move |r| now.get(r).1);
                    below = Some(now);
                })
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
                let below = below.expect("the list");
                ui.newer_pill(
                    move |r| match below.get(r) {
                        (_, true) => "End".to_owned(),
                        _ => String::new(),
                    },
                    "a.end",
                    None,
                );
            })
            .height(Size::Fill(1.0));
            Ok(())
        });
        let args = Args::new().with_list(l);
        let i = docs
            .open(&mut e, "talk", args, at(300.0, 300.0))
            .expect("open");
        let mut show = |docs: &mut Documents, e: &mut Engine| {
            for _ in 0..3 {
                frame(b, docs, e, &mut w, 1.0, &[i]);
            }
            docs.boxes(docs.root(i).expect("a root"))
        };
        let list = |all: &[BoxFact]| {
            let list = all.iter().find(|x| x.kind == "list");
            let r = list.expect("the list").rect;
            r.y.0 + r.h.0
        };
        assert_eq!(list(&show(&mut docs, &mut e)), 300.0);
        assert!(docs.wheel(&mut e, 1, (Lp(10.0), Lp(10.0)), Wheel::Px(-600.0)));
        let all = show(&mut docs, &mut e);
        let pill = box_of(&all, "End").rect;
        assert!(list(&all) <= pill.y.0, "{} {pill:?}", list(&all));
        assert!(docs.wheel(&mut e, 1, (Lp(10.0), Lp(10.0)), Wheel::Px(9_000.0)));
        let all = show(&mut docs, &mut e);
        assert_eq!(list(&all), 300.0);
        assert!(!all.iter().any(|x| x.text == "End"), "it stays away");
    })
    .unwrap();
}

// Proves: the words of a list are selected from one row to another one with the pointer, and by a second and a third press;
// a place whose row went is no selection.
#[test]
fn words_are_selected_over_several_rows() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, rows) = files(&mut e, 5);
        let mut docs = Documents::new();
        docs.register("words", |ui, a| {
            let l = a.list::<File>(0)?;
            let (mut list, _) = ui.talk_list(l, |ui, f| {
                ui.switch(
                    move |r| f.name(r).to_string(),
                    |ui, name| {
                        ui.rich(&[(Ink::Plain, name.clone())]).selectable(0);
                    },
                );
            });
            list.group("words")
                .height(Size::Fill(1.0))
                .width(Size::Fill(1.0));
            Ok(())
        });
        let args = Args::new().with_list(l);
        let i = docs
            .open(&mut e, "words", args, at(300.0, 300.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let all = docs.boxes(docs.root(i).expect("a root"));
        let edge = |words: &str, end: bool| {
            let r = box_of(&all, words).rect;
            let x = if end {
                r.x.0 + r.w.0 - 0.5
            } else {
                r.x.0 + 0.5
            };
            (Lp(x), Lp(r.y.0 + r.h.0 / 2.0))
        };
        let (first, last) = ("file-1.rs", "file-3.rs");
        let group = docs.press_words(1, edge(last, true), 1, false);
        assert_eq!(group.as_deref(), Some("words"));
        assert_eq!(
            docs.picked_words(&mut e, 1, "words"),
            None,
            "a press alone selects nothing"
        );
        assert!(docs.drag_words(1, "words", edge(first, false)));
        let (from, to) = docs.picked_words(&mut e, 1, "words").expect("a selection");
        assert_eq!(
            (from.row, from.at),
            (rows[1].key(), 0),
            "the upper end is first"
        );
        assert_eq!((to.row, to.at), (rows[3].key(), last.len()));
        // a third press takes the whole text, a second one a word of it
        docs.press_words(1, edge(first, false), 3, false);
        let (from, to) = docs.picked_words(&mut e, 1, "words").expect("a text");
        assert_eq!(
            (from.row, from.at, to.row, to.at),
            (rows[1].key(), 0, rows[1].key(), first.len())
        );
        docs.press_words(1, edge(first, false), 2, false);
        let (_, to) = docs.picked_words(&mut e, 1, "words").expect("a word");
        assert!(to.at < first.len(), "{to:?}");
        let gone = rows[1].key();
        e.write(Origin::Model, |w| {
            l.splice(w, Splice::Remove { keys: vec![gone] })
        });
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(docs.picked_words(&mut e, 1, "words"), None);
    })
    .unwrap();
}

// Proves: a list that is longer than its room has a thumb that goes down with it; a short one has none.
#[test]
fn a_long_list_has_a_thumb() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("rows", |ui, a| {
            let l = a.list::<File>(0)?;
            ui.list(l, |ui, f| {
                ui.row(move |ui| {
                    ui.text(move |r| f.name(r).to_string());
                })
                .height(Lp(30.0));
            })
            .group("rows")
            .thumb()
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
            Ok(())
        });
        // the same list with room beside it: its thumb stands in that room
        docs.register("padded", |ui, a| {
            let l = a.list::<File>(0)?;
            ui.row(move |ui| {
                ui.list(l, |ui, f| {
                    ui.row(move |ui| {
                        ui.text(move |r| f.name(r).to_string());
                    })
                    .height(Lp(30.0));
                })
                .group("padded")
                .thumb()
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
            })
            .pad(Pad {
                right: 8.0,
                ..Pad::default()
            })
            .width(Size::Fill(1.0))
            .height(Size::Fill(1.0));
            Ok(())
        });
        // the narrow quad at the end edge
        let quad = |prims: &[Prim]| {
            prims.iter().find_map(|p| match p {
                Prim::Quad { rect, .. } if rect.w < 10 && rect.x > 280 => Some(*rect),
                _ => None,
            })
        };
        let thumb = |prims: &[Prim]| quad(prims).map(|r| (r.y, r.h));
        let (short, _) = files(&mut e, 3);
        let args = Args::new().with_list(short);
        let i = docs
            .open(&mut e, "rows", args, at(300.0, 300.0))
            .expect("open");
        // a frame that changes nothing has no content: the last one that has some is on the screen
        let shown = |docs: &mut Documents, e: &mut Engine, w: &mut Win, i| {
            let one = content_prims(&frame(b, docs, e, w, 1.0, &[i]));
            let two = content_prims(&frame(b, docs, e, w, 1.0, &[i]));
            let prims = if two.is_empty() { one } else { two };
            assert!(!prims.is_empty(), "nothing is drawn");
            prims
        };
        let prims = shown(&mut docs, &mut e, &mut w, i);
        assert_eq!(thumb(&prims), None);
        docs.close(&mut e, i);
        let (long, _) = files(&mut e, 40);
        let args = Args::new().with_list(long);
        let i = docs
            .open(&mut e, "rows", args, at(300.0, 300.0))
            .expect("open");
        let prims = shown(&mut docs, &mut e, &mut w, i);
        let (top, high) = thumb(&prims).expect("a thumb");
        // 4 px wide, 2 px from the edge
        let across = quad(&prims).map(|r| (r.x, r.w));
        assert_eq!(across, Some((294, 4)));
        // a quarter of the rows is in view
        assert!(top <= 1 && (70..=80).contains(&high), "{top} {high}");
        assert!(docs.wheel(&mut e, 1, (Lp(10.0), Lp(10.0)), Wheel::Px(9_000.0)));
        let prims = shown(&mut docs, &mut e, &mut w, i);
        let (end, _) = thumb(&prims).expect("a thumb");
        assert!((end + high - 300).abs() <= 1, "{end}");
        docs.close(&mut e, i);
        let (long, _) = files(&mut e, 40);
        let args = Args::new().with_list(long);
        let i = docs
            .open(&mut e, "padded", args, at(300.0, 300.0))
            .expect("open");
        let prims = shown(&mut docs, &mut e, &mut w, i);
        assert_eq!(quad(&prims).map(|r| (r.x, r.w)), Some((294, 4)));
    })
    .unwrap();
}

// Proves: the place of a talk can be taken away and given back, also before the list is built.
#[test]
fn a_place_waits_for_a_list_that_is_not_built_yet() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, _) = files(&mut e, 100);
        let mut docs = Documents::new();
        let i = talk(&mut docs, &mut e, l);
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(docs.place_in_list(1, "talk"), None, "it is at its end");
        assert!(docs.wheel(&mut e, 1, (Lp(10.0), Lp(10.0)), Wheel::Px(-900.0)));
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let place = docs.place_in_list(1, "talk").expect("a place");
        docs.close(&mut e, i);
        docs.put_list_at(1, "talk", place);
        let i = talk(&mut docs, &mut e, l);
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(docs.place_in_list(1, "talk"), Some(place));
    })
    .unwrap();
}

// Proves: the field of words says its hint while it is empty, is as high as its rows up to the limit, breaks between words,
// and an undo takes back a text that was put into it.
#[test]
fn a_field_of_words_grows_with_its_text() {
    saman::entry(|b| {
        let (sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let doc = docs.open_text(document(b, &sb, "draft.txt", ""));
        let v = docs.open_words(&mut e, doc).expect("a view");
        docs.register("field", move |ui, _| {
            ui.column(move |ui| {
                ui.composer(
                    v,
                    ("Message", "Tell it\u{2026}", "field"),
                    |_| {},
                    |ui| {
                        ui.label("bar");
                    },
                );
            });
            Ok(())
        });
        let i = docs
            .open(&mut e, "field", Args::new(), at(300.0, 600.0))
            .expect("open");
        let mut high = |docs: &mut Documents, e: &mut Engine| {
            let prims = content_prims(&frame(b, docs, e, &mut w, 1.0, &[i]));
            let all = docs.boxes(docs.root(i).expect("a root"));
            let view = all.iter().find(|x| x.kind == "view").expect("the view");
            (view.rect.h.0, prims.len())
        };
        let (row, with_hint) = high(&mut docs, &mut e);
        docs.type_text(b, &mut e, v, "a", false).unwrap();
        let (one, without) = high(&mut docs, &mut e);
        assert_eq!(one, row);
        assert!(without <= with_hint, "the hint goes with the first letter");
        docs.put_words(b, &mut e, doc, &"word ".repeat(20)).unwrap();
        let (some, _) = high(&mut docs, &mut e);
        assert!(some >= 2.0 * row && some <= 6.0 * row, "{some}");
        assert_eq!(docs.view_cursor(v), Some((0, 100)), "at the end");
        docs.put_words(b, &mut e, doc, &"word ".repeat(400))
            .unwrap();
        let (most, _) = high(&mut docs, &mut e);
        assert_eq!(most, size::COMPOSER_ROWS as f32 * row);
        docs.undo_text(b, &mut e, v, false).unwrap();
        assert_eq!(text_of(&docs, doc), "word ".repeat(20));
    })
    .unwrap();
}
