//! The controls that the kit draws whole: a choice of several, a switch, a button with its key; and the letters that a
//! list gives to the field of its group.
//! test-pattern: open a document of controls, run a frame, read the boxes and the items, then feed keys and clicks.

use std::cell::Cell;
use std::rc::Rc;

use crate::common;

use common::{File, at, engine, files, frame, win};
use glitnir::prim::Prim;
use kvardi::Lp;
use lykill::{KeyCode, KeyEvent, Named};
use mot::Token;
use mynd::kit::{State, size};
use mynd::{Args, BlockId, BoxFact, Documents, Handled, TextEv};
use tafl::{Engine, Origin};

const FILTERS: [(&str, &str); 3] = [
    ("clip.all", "All"),
    ("clip.copied", "Copied"),
    ("clip.deleted", "Deleted"),
];

/// What one frame drew of BUILD's parts in THEME at scale OUTPUT.
fn drawn(
    theme: &str,
    output: f32,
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
            .open(&mut e, "one", Args::new(), at(600.0, 400.0))
            .expect("open");
        let prims = frame(b, &mut docs, &mut e, &mut w, output, &[i])
            .iter()
            .filter_map(|c| c.scene.as_ref())
            .flat_map(|s| s.layers.iter().flat_map(|l| l.prims.iter().cloned()))
            .collect();
        let boxes = docs.boxes(docs.root(i).expect("a root"));
        (prims, boxes, w.theme)
    })
    .unwrap()
}

/// The box of the row that holds the text T.
fn around<'a>(all: &'a [BoxFact], t: &str) -> &'a BoxFact {
    let at = all.iter().position(|x| x.kind == "text" && x.text == t);
    let at = at.unwrap_or_else(|| panic!("no text {t}"));
    all[..at]
        .iter()
        .rev()
        .find(|x| x.kind == "row")
        .unwrap_or_else(|| panic!("no row around {t}"))
}

fn has_fill(prims: &[Prim], argb: u32, round: f32) -> bool {
    prims
        .iter()
        .any(|p| matches!(p, Prim::Quad { fill, radius, .. } if *fill == argb && *radius == round))
}

fn has_ring(prims: &[Prim], colour: u32, wide: u32) -> bool {
    prims
        .iter()
        .any(|p| matches!(p, Prim::Ring { argb, width, .. } if *argb == colour && *width == wide))
}

fn texts(prims: &[Prim]) -> Vec<usize> {
    prims
        .iter()
        .filter_map(|p| match p {
            Prim::Text { run, .. } => Some(run.glyphs.len()),
            _ => None,
        })
        .collect()
}

// Proves: a choice has the look's sizes and colours: 28 high, each part 24 high, the part that is on raised; high
// contrast gives that part a ring; the keys on the choice are a ring of 2 px on the part that is on.
#[test]
fn a_choice_draws_the_part_that_is_on_raised_and_the_keys_on_it() {
    for theme in ["dark", "light", "high-contrast"] {
        for focus in [false, true] {
            let (prims, all, t) = drawn(theme, 1.0, move |ui| {
                let mut b = ui.choice("Show", &FILTERS, |_| 1);
                if focus {
                    b.shows(State::Focus);
                }
            });
            let c = |x: Token| t.colour(x).to_argb();
            assert!(has_fill(&prims, c(Token::Gap), 7.0), "{theme}: no ground");
            assert!(has_ring(&prims, c(Token::BorderSubtle), 1), "{theme}");
            assert!(
                has_fill(&prims, c(Token::Raised), 5.0),
                "{theme}: none is on"
            );
            assert_eq!(has_ring(&prims, c(Token::Focus), 2), focus, "{theme}");
            if theme == "high-contrast" {
                assert_eq!(has_ring(&prims, c(Token::BorderStrong), 1), !focus);
            }
            let (one, two) = (around(&all, "All"), around(&all, "Copied"));
            assert_eq!((one.rect.x.0, one.rect.y.0, one.rect.h.0), (2.0, 2.0, 24.0));
            assert_eq!(two.rect.x.0, one.rect.x.0 + one.rect.w.0 + 2.0);
        }
    }
}

// Proves: the parts of a choice over the whole width share it, and the sign of a writer is its large first letter on its
// colour.
#[test]
fn a_wide_choice_shares_its_width_and_a_writer_has_its_letter() {
    let (prims, all, t) = drawn("dark", 1.0, |ui| {
        ui.column(|ui| {
            ui.wide_choice("Show", &FILTERS, |_| 1);
        })
        .width(Lp(308.0));
        ui.initial("claude", Token::A2);
    });
    let wide = FILTERS.map(|(_, word)| around(&all, word).rect.w.0);
    assert_eq!(wide, [100.0; 3]);
    let sign = around(&all, "C").rect;
    assert_eq!((sign.w.0, sign.h.0), (size::INITIAL, size::INITIAL));
    let orange = t.colour(Token::A2).to_argb();
    let filled = |p: &Prim| matches!(p, Prim::Quad { fill, .. } if *fill == orange);
    assert!(prims.iter().any(filled));
}

// Proves: a found part of a text has the tint and the accent's ring under exactly its letters; a text that is cut before
// it draws no mark; high contrast draws a line under the letters and no tint.
#[test]
fn the_found_parts_of_a_text_are_marked_under_their_letters() {
    for theme in ["dark", "high-contrast"] {
        for (wide, seen) in [(400.0, true), (40.0, false)] {
            let (prims, _, t) = drawn(theme, 1.0, move |ui| {
                let mut b = ui.label("fn retry_after(headers)");
                b.style(mynd::Style::Code).cut().width(Lp(wide));
                b.marks(&[(9, 14)]);
            });
            let run = prims.iter().find_map(|p| match p {
                Prim::Text { run, .. } => Some(run.clone()),
                _ => None,
            });
            let run = run.expect("no text");
            let hc = theme == "high-contrast";
            let colour = if hc { Token::Fg } else { Token::AccentTint };
            let colour = t.colour(colour).to_argb();
            let marks: Vec<_> = prims
                .iter()
                .filter_map(|p| match p {
                    Prim::Quad { rect, fill, .. } if *fill == colour => Some((rect.x, rect.w)),
                    _ => None,
                })
                .collect();
            if !seen {
                assert_eq!(marks, [], "{theme}: a mark of letters that are not there");
                continue;
            }
            let at = |i: usize| run.x + run.glyphs[i].x;
            assert_eq!(marks, [(at(9), at(14) - at(9))], "{theme}");
            let accent = t.colour(Token::Accent).to_argb();
            assert_eq!(has_ring(&prims, accent, 1), !hc, "{theme}");
        }
    }
}

// Proves: in a row that is off the words are grey, and those that say why keep their colour.
#[test]
fn the_reason_in_a_row_that_is_off_stays_readable() {
    for theme in ["dark", "light", "high-contrast"] {
        let (prims, _, t) = drawn(theme, 1.0, |ui| {
            ui.row(|ui| {
                ui.label("Undo");
                ui.label("Nothing to undo").colour(Token::Subtle).why();
            })
            .disabled();
        });
        let inks: Vec<u32> = prims
            .iter()
            .filter_map(|p| match p {
                Prim::Text { run, .. } => Some(run.color),
                _ => None,
            })
            .collect();
        let want = [Token::Disabled, Token::Subtle].map(|c| t.colour(c).to_argb());
        assert_eq!(inks, want, "{theme}");
    }
}

// Proves: with `marks_ink` the found letters have the accent's colour at the places that they had, the others keep theirs,
// and there is no box; high contrast keeps the line under them.
#[test]
fn the_found_letters_have_the_accents_colour_and_no_box() {
    for theme in ["dark", "light", "high-contrast"] {
        let (prims, _, t) = drawn(theme, 1.0, |ui| {
            let mut b = ui.label("fn retry_after(headers)");
            b.style(mynd::Style::Code).marks(&[(9, 14)]).marks_ink();
        });
        let runs: Vec<_> = prims
            .iter()
            .filter_map(|p| match p {
                Prim::Text { run, .. } => Some(run),
                _ => None,
            })
            .collect();
        let marks = [Token::AccentTint, Token::Fg].map(|c| t.colour(c).to_argb());
        let mark = |p: &&Prim| matches!(p, Prim::Quad { fill, .. } if marks.contains(fill));
        let quads = prims.iter().filter(mark).count();
        if theme == "high-contrast" {
            assert_eq!((runs.len(), quads), (1, 1));
            continue;
        }
        assert_eq!((runs.len(), quads), (2, 0), "{theme}");
        let accent = t.colour(Token::Accent).to_argb();
        let place = |g: &glitnir::text::PlacedGlyph| (i32::try_from(g.cluster).unwrap(), g.x);
        let places = |found: bool| -> Vec<(i32, i32)> {
            let run = runs.iter().find(|r| (r.color == accent) == found);
            let run = run.expect("the letters");
            run.glyphs.iter().map(place).collect()
        };
        let (found, rest) = (places(true), places(false));
        let at: Vec<i32> = found.iter().map(|g| g.0).collect();
        assert_eq!(at, [9, 10, 11, 12, 13], "{theme}");
        assert_eq!(found.len() + rest.len(), 23, "{theme}");
        let (whole, ..) = drawn(theme, 1.0, |ui| {
            ui.label("fn retry_after(headers)").style(mynd::Style::Code);
        });
        let whole = whole.iter().find_map(|p| match p {
            Prim::Text { run, .. } => Some(run.glyphs.iter().map(place).collect::<Vec<_>>()),
            _ => None,
        });
        let mut all: Vec<_> = found.iter().chain(&rest).copied().collect();
        all.sort_unstable();
        assert_eq!(Some(all), whole, "{theme}");
        assert!(!has_ring(&prims, accent, 1), "{theme}");
    }
}

// Proves: a choice is one stop of Tab; Left and Right give the command of the part beside the one that is on and stop
// at the ends; a click on a part runs that part's command and puts the keys on the choice.
#[test]
fn a_choice_is_one_stop_and_left_and_right_go_through_it() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let slab = e.slab(tafl::InstanceKey {
            doc: "one".into(),
            path: std::sync::Arc::from(&[][..]),
        });
        let cell = e.state(slab, 0usize);
        let choice = Rc::new(Cell::new(None::<BlockId>));
        let out = choice.clone();
        let mut docs = Documents::new();
        docs.register("one", move |ui, _| {
            ui.command_button("a.before");
            out.set(Some(ui.choice("Show", &FILTERS, move |r| cell.get(r)).id()));
            ui.command_button("a.after");
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(600.0, 400.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let choice = choice.get().expect("the choice");
        let step = |docs: &Documents, back: bool| {
            docs.choice_step(1, back).map(|(cmd, _)| cmd.to_string())
        };
        docs.walk_focus(1, false);
        assert_eq!(step(&docs, false), None, "a button is no choice");
        docs.walk_focus(1, false);
        assert_eq!(docs.focused(1), Some(choice));
        assert_eq!(step(&docs, true), None);
        assert_eq!(step(&docs, false).as_deref(), Some("clip.copied"));
        e.write(Origin::User, |w| cell.set(w, 2));
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(docs.focused(1), Some(choice), "the keys left the choice");
        assert_eq!(step(&docs, false), None);
        assert_eq!(step(&docs, true).as_deref(), Some("clip.copied"));
        docs.walk_focus(1, false);
        assert_ne!(docs.focused(1), Some(choice), "a part is a stop");
        // a click on the first part
        let all = docs.boxes(docs.root(i).expect("a root"));
        let r = around(&all, "All").rect;
        let on = (Lp(r.x.0 + 4.0), Lp(r.y.0 + 4.0));
        assert_eq!(
            docs.press_at(1, on).map(|(cmd, _)| cmd.to_string()),
            Some("clip.all".to_owned())
        );
        docs.click_focus(&mut e, 1, on);
        assert_eq!(docs.focused(1), Some(choice));
    })
    .unwrap();
}

// Proves: a switch is 30 by 18; off it is a ring of 1.5 px and a knob at the left, on it is filled and the knob is at
// the right, so that the colour is not its only sign.
#[test]
fn a_switch_shows_its_state_by_the_place_of_its_knob() {
    for theme in ["dark", "light", "high-contrast"] {
        for on in [false, true] {
            let (prims, all, t) = drawn(theme, 2.0, move |ui| {
                ui.toggle("Keep", "clip.keep", move |_| on);
            });
            let c = |x: Token| t.colour(x).to_argb();
            let sizes: Vec<(f32, f32)> = all
                .iter()
                .filter(|x| x.kind == "row")
                .map(|x| (x.rect.w.0, x.rect.h.0))
                .collect();
            assert_eq!(sizes, [size::SWITCH]);
            let ink = if on { Token::OnAccent } else { Token::Subtle };
            let knob = prims.iter().find_map(|p| match p {
                Prim::Quad {
                    rect, fill, radius, ..
                } if *fill == c(ink) && *radius == 10.0 => Some((rect.x, rect.y, rect.w, rect.h)),
                _ => None,
            });
            let x = if on { 32 } else { 8 };
            assert_eq!(knob, Some((x, 8, 20, 20)), "{theme}, on {on}");
            assert_eq!(has_ring(&prims, c(Token::Subtle), 3), !on, "{theme}");
            assert_eq!(has_fill(&prims, c(Token::AccentFill), 18.0), on, "{theme}");
        }
    }
}

// Proves: the key of a button is a cap after its words; the words give up their room first, never the key.
#[test]
fn a_button_shows_its_key_and_a_long_name_gives_way_to_it() {
    let width = |key: &'static str, room: Option<f32>| {
        let (prims, all, _) = drawn("dark", 1.0, move |ui| {
            ui.row(move |ui| {
                let mut b = ui.command_button("a.run");
                b.words("Paste into a_very_long_name_of_a_file.rs")
                    .primary()
                    .cut();
                if !key.is_empty() {
                    b.key_hint(key);
                }
            })
            .width(room.map_or(mynd::Size::Fill(1.0), |w| Lp(w).into()));
        });
        let b = all.iter().find(|x| x.kind == "button").expect("a button");
        (b.rect.w.0, texts(&prims))
    };
    let (plain, without) = width("", None);
    let (keyed, with) = width("Del", None);
    assert!(keyed > plain + 20.0, "no room for the key: {plain} {keyed}");
    assert_eq!(without.len(), 1);
    assert_eq!(with, [without[0], 3], "the words, then the key");
    let (narrow, cut) = width("Del", Some(120.0));
    assert_eq!(narrow, 120.0);
    assert_eq!(cut.len(), 2);
    assert!(cut[0] < without[0], "the words are whole: {cut:?}");
    assert_eq!(cut[1], 3, "the key is cut");
}

/// A field and a list of five files in one group; the list gives its letters when GIVES.
struct Bench {
    docs: Documents,
    e: Engine,
    field: BlockId,
    list: BlockId,
    _sb: raun::Sandbox,
}

fn bench(b: &saman::Blocking, gives: bool) -> Bench {
    let (sb, mut e) = engine();
    let mut w = win("dark");
    let (l, _) = files(&mut e, 5);
    let got = Rc::new(Cell::new(None::<(BlockId, BlockId)>));
    let out = got.clone();
    let mut docs = Documents::new();
    docs.register("one", move |ui, a| {
        let l = a.list::<File>(0)?;
        let q = ui.state("q", String::new());
        let field = ui.input(q).group("clip").label("Search").id();
        let mut list = ui.list(l, |ui, f| {
            ui.text(move |r| f.name(r).to_string());
        });
        list.group("clip").label("Pieces");
        if gives {
            list.letters_to_field();
        }
        out.set(Some((field, list.id())));
        Ok(())
    });
    let i = docs
        .open(&mut e, "one", Args::new().with_list(l), at(400.0, 300.0))
        .expect("open");
    frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
    let (field, list) = got.get().expect("built");
    assert!(docs.set_focus(1, list), "the list takes no focus");
    Bench {
        docs,
        e,
        field,
        list,
        _sb: sb,
    }
}

impl Bench {
    fn types(&mut self, b: &saman::Blocking, t: &str) -> Handled {
        let ev = TextEv::Commit(t.to_owned());
        self.docs.text_input(b, &mut self.e, 1, ev)
    }
    fn value(&self) -> Option<String> {
        let (b, text) = self.docs.focused_field(&self.e, 1)?;
        assert_eq!(b, self.field);
        Some(text)
    }
    fn backspace(&mut self, b: &saman::Blocking) -> Handled {
        let ev = KeyEvent::plain(KeyCode::Named(Named::Backspace));
        self.docs.key(b, &mut self.e, 1, ev)
    }
}

// Proves: what is typed in a list that gives its letters goes to the end of the field of its group, with the keys; a
// blank does nothing there; Backspace takes the last character off; and a list that does not say so gives nothing.
#[test]
fn letters_typed_in_a_list_go_to_its_field() {
    saman::entry(|b| {
        let mut t = bench(b, true);
        assert_eq!(t.docs.text_target(1), Some(t.field));
        assert_eq!(t.types(b, " "), Handled::No);
        assert_eq!(t.docs.focused(1), Some(t.list), "a blank moved the keys");
        assert_eq!(t.backspace(b), Handled::No);
        assert_eq!(t.docs.focused(1), Some(t.list));
        assert_eq!(t.types(b, "l"), Handled::Yes);
        assert_eq!(t.docs.focused(1), Some(t.field));
        t.types(b, " ");
        t.types(b, "e");
        assert_eq!(t.value().as_deref(), Some("l e"), "two words");
        assert!(t.docs.set_focus(1, t.list));
        assert_eq!(t.backspace(b), Handled::Yes);
        assert_eq!(t.docs.focused(1), Some(t.field));
        assert_eq!(t.value().as_deref(), Some("l "));
        // a process has one sandbox at a time
        drop(t);
        let mut off = bench(b, false);
        assert_eq!(off.docs.text_target(1), None);
        assert_eq!(off.types(b, "l"), Handled::No);
        assert_eq!(off.docs.focused(1), Some(off.list));
    })
    .unwrap();
}

// Proves: a letter that an input method composes starts in the list too: the field shows it and has the keys; the end of
// no composition moves nothing.
#[test]
fn a_composed_letter_in_a_list_goes_to_its_field() {
    saman::entry(|b| {
        let mut t = bench(b, true);
        let ev = |text: &str| TextEv::Preedit {
            text: text.to_owned(),
            cursor: (0, 0),
        };
        t.docs.text_input(b, &mut t.e, 1, ev(""));
        assert_eq!(t.docs.focused(1), Some(t.list));
        t.docs.text_input(b, &mut t.e, 1, ev("\u{304b}"));
        assert_eq!(t.docs.focused(1), Some(t.field));
        assert_eq!(t.docs.preedit(t.field), Some("\u{304b}"));
        assert_eq!(t.value().as_deref(), Some(""));
    })
    .unwrap();
}

// Proves: a screen reader hears a choice as one of a group with its state, a switch as a switch with its state, the key
// of a button, and a row that is a button as one.
#[test]
fn the_controls_say_what_they_are() {
    use greidi::accesskit::{Role, Toggled};
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("one", |ui, _| {
            ui.choice("Show", &FILTERS, |_| 1);
            ui.toggle("Keep the newest copy", "clip.keep", |_| false);
            ui.command_button("a.run").words("Paste").key_hint("Enter");
            ui.row(|ui| {
                ui.label("aurora");
            })
            .press("a.run", None)
            .role(mynd::Role::Button)
            .label("Project aurora")
            .key_hint("Ctrl P");
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(600.0, 400.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let mut heard = Vec::new();
        for _ in 0..4 {
            docs.walk_focus(1, false);
            let mut t = greidi::Tree::detached(1, true);
            docs.meaning(&mut e, &mut t);
            let n = t.focused_node().expect("a node has the focus");
            heard.push((
                n.role(),
                n.label().unwrap_or_default().to_owned(),
                n.toggled(),
                n.keyboard_shortcut().map(str::to_owned),
            ));
        }
        assert_eq!(
            heard,
            [
                (
                    Role::RadioButton,
                    "Copied".to_owned(),
                    Some(Toggled::True),
                    None
                ),
                (
                    Role::Switch,
                    "Keep the newest copy".to_owned(),
                    Some(Toggled::False),
                    None
                ),
                (
                    Role::Button,
                    "Paste".to_owned(),
                    None,
                    Some("Enter".to_owned())
                ),
                (
                    Role::Button,
                    "Project aurora".to_owned(),
                    None,
                    Some("Ctrl P".to_owned())
                ),
            ]
        );
    })
    .unwrap();
}
