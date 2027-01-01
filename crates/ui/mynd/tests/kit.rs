//! The kit's parts: their sizes, what the pointer does to them and what a disabled one does.
//! test-pattern: open a document of kit parts, run a frame, read the boxes.

use crate::common;

use common::{File, at, content_prims, engine, files, frame, win};
use glitnir::prim::Prim;
use kvardi::Lp;
use mot::Token;
use mynd::kit::{State, Tone, size};
use mynd::{Args, BoxFact, Documents, Dot, Size, Style, Under};

/// The boxes of a document that shows BUILD's parts.
fn boxes(build: impl Fn(&mut mynd::Ui) + 'static) -> Vec<BoxFact> {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("one", move |ui, _| {
            build(ui);
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(400.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        docs.boxes(docs.root(i).expect("a root"))
    })
    .unwrap()
}

fn text<'a>(all: &'a [BoxFact], t: &str) -> &'a BoxFact {
    all.iter()
        .find(|x| x.text == t)
        .unwrap_or_else(|| panic!("no {t}"))
}

/// The heights of the boxes of kind "row", in order.
fn rows(all: &[BoxFact]) -> Vec<f32> {
    all.iter()
        .filter(|x| x.kind == "row")
        .map(|x| x.rect.h.0)
        .collect()
}

#[test]
fn the_rows_and_heads_of_the_kit_have_the_sizes_of_the_table() {
    let all = boxes(|ui| {
        ui.tree_row(|ui| {
            ui.label("t");
        });
        ui.list_row(|ui| {
            ui.label("l");
        });
        ui.menu_row(|ui| {
            ui.label("m");
        });
        ui.pane_head(|ui| {
            ui.label("h");
        });
        ui.section_title("s");
    });
    assert_eq!(
        rows(&all),
        [
            size::TREE_ROW,
            size::LIST_ROW,
            size::MENU_ROW,
            size::HEAD,
            size::SECTION
        ]
    );
}

#[test]
fn a_tree_row_indents_its_depth_and_keeps_the_chevrons_column_of_a_file() {
    let all = boxes(|ui| {
        for (depth, open, name) in [(0, 1, "dir"), (0, 0, "file"), (1, 0, "deep")] {
            ui.tree_row(move |ui| {
                ui.tree_lead(move |_| depth, move |_| open);
                ui.label(name);
            });
        }
    });
    let x = |t: &str| text(&all, t).rect.x.0;
    assert_eq!(x("dir"), x("file"));
    assert_eq!(x("deep") - x("file"), size::INDENT);
    assert_eq!(x("dir"), size::TREE_PAD + size::CHEVRON + size::TREE_GAP);
}

#[test]
fn a_notice_wraps_its_text_and_grows() {
    let all = boxes(|ui| {
        ui.notice("info", Tone::Info, |_| "a long reason ".repeat(12));
    });
    let t = text(&all, &"a long reason ".repeat(12));
    assert!(t.rect.h.0 > 20.0, "one line: {:?}", t.rect);
}

#[test]
fn a_word_wider_than_its_notice_goes_on_in_the_next_line() {
    let high = |words: &'static str| {
        let all = boxes(move |ui| {
            ui.notice("info", Tone::Info, move |_| words.to_owned());
        });
        text(&all, words).rect.h.0
    };
    let path =
        "/people/dev/.local/state/drgnx/hub/streams/journals/files/5d0e61c2a94b7f38.damaged-1";
    assert!(high(path) > high("short"), "a long path has one line");
    let no_slash =
        "a_name_with_no_place_to_break_it_that_is_a_good_deal_wider_than_the_notice_that_shows_it";
    assert!(high(no_slash) > high("short"), "a long name has one line");
}

#[test]
fn the_pointer_over_a_row_marks_it_and_a_disabled_one_runs_nothing() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("one", |ui, _| {
            ui.list_row(|ui| {
                ui.label("on");
            })
            .press("a.run", None);
            ui.list_row(|ui| {
                ui.label("off");
            })
            .press("a.run", None)
            .disabled();
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(400.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let on = (Lp(50.0), Lp(size::LIST_ROW / 2.0));
        let off = (Lp(50.0), Lp(size::LIST_ROW * 1.5));
        assert!(docs.hover(1, Some(on)), "the pointer came onto a row");
        assert!(!docs.hover(1, Some(on)), "nothing changed");
        assert!(docs.hover(1, None), "the pointer left");
        assert!(!docs.hover(1, Some(off)), "a disabled row is marked");
        assert!(docs.press_at(1, on).is_some());
        // Enter runs what a click runs, so nothing on a disabled row that has the focus
        docs.click_focus(&mut e, 1, on);
        assert!(docs.focus_press(1).is_some());
        docs.click_focus(&mut e, 1, off);
        assert!(docs.focused(1).is_some());
        assert_eq!(docs.focus_press(1), None);
    })
    .unwrap();
}

// Proves: in a pane's head with too little room the title gives up its room first, then a chip that may be cut; the buttons
// stay whole and inside the head.
#[test]
fn the_title_of_a_head_is_cut_before_a_chip_or_a_button_leaves_it() {
    const LONG: &str = "a project with a name far too long for the head of its dock";
    let head = |title: &'static str, wide: f32| {
        boxes(move |ui| {
            ui.column(move |ui| {
                ui.pane_head(move |ui| {
                    ui.label(title);
                    ui.chip(None, None, "Changed").cut();
                    ui.chip(Some(Tone::Warn), Some("unplug"), "Hub away").cut();
                    ui.spacer();
                    for _ in 0..2 {
                        ui.icon_button(mynd::Icon("ellipsis"), "More", "a.run");
                    }
                });
            })
            .width(Lp(wide));
        })
    };
    // the ends of the buttons, the width of the title, and the widths of the words of the chips
    let parts = |title: &'static str, wide: f32| {
        let all = head(title, wide);
        let ends: Vec<f32> = all
            .iter()
            .filter(|x| x.kind == "button")
            .map(|x| x.rect.x.0 + x.rect.w.0)
            .collect();
        let w = |t: &str| text(&all, t).rect.w.0;
        (ends, w(title), (w("Changed"), w("Hub away")))
    };
    let (_, _, whole) = parts("T", 400.0);
    let (ends, title, chips) = parts(LONG, 300.0);
    assert_eq!(ends.last(), Some(&(300.0 - size::S2)), "{ends:?}");
    assert!(title > 0.0, "the title is gone");
    assert_eq!(chips, whole, "a chip is cut while the title has room");
    // the smallest width of a dock
    let (ends, _, chips) = parts(LONG, 200.0);
    assert!(
        ends.iter().all(|e| *e <= 200.0 - size::S2 + 0.01),
        "{ends:?}"
    );
    assert!(chips.0 < whole.0, "{chips:?}");
}

// Proves: in a tree's row with too little room what stands beside the name is cut first, and the name stays whole.
#[test]
fn a_tree_row_cuts_what_stands_beside_the_name_before_the_name() {
    const NAME: &str = "solver.rs";
    const FOLDER: &str = "src/a/folder/that/is/far/below";
    let widths = |wide: f32| {
        let all = boxes(move |ui| {
            ui.column(move |ui| {
                ui.tree_row(|ui| {
                    ui.label(NAME).cut();
                    ui.label(FOLDER).cut();
                });
            })
            .width(Lp(wide));
        });
        let w = |t: &str| text(&all, t).rect.w.0;
        (w(NAME), w(FOLDER))
    };
    let (name, folder) = widths(600.0);
    let narrow = widths(140.0);
    assert_eq!(narrow.0, name, "the name is cut before the folder");
    assert!(narrow.1 < folder, "{narrow:?}");
}

#[test]
fn only_a_link_that_can_be_pressed_is_a_link_to_the_pointer() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("one", |ui, _| {
            ui.list_row(|ui| {
                ui.label("name");
                ui.label("link").style(Style::Link).press("a.run", None);
                ui.label("words").style(Style::Link);
            })
            .press("a.run", None);
            ui.list_row(|ui| {
                ui.label("off").style(Style::Link).press("a.run", None);
            })
            .disabled();
            ui.label("shown");
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(400.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let all = docs.boxes(docs.root(i).expect("a root"));
        for (word, under) in [
            ("name", Under::Other),
            ("link", Under::Link),
            ("words", Under::Other),
            ("off", Under::Other),
            ("shown", Under::Other),
        ] {
            let r = text(&all, word).rect;
            let middle = (Lp(r.x.0 + r.w.0 / 2.0), Lp(r.y.0 + r.h.0 / 2.0));
            assert_eq!(docs.under(1, middle), under, "{word}");
        }
        assert_eq!(docs.under(1, (Lp(399.0), Lp(599.0))), Under::Other);
        assert_eq!(docs.under(2, (Lp(1.0), Lp(1.0))), Under::Other);
    })
    .unwrap();
}

#[test]
fn a_cut_text_ends_in_an_ellipsis_only_when_it_does_not_fit() {
    const LONG: &str = "a_name_far_too_long_for_a_row_of_a_hundred_pixels.rs";
    const SHORT: [&str; 6] = ["assets", "docs", "src", "lib.rs", "main.rs", "README.md"];
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("one", |ui, _| {
            ui.row(|ui| {
                ui.label(LONG).cut();
            })
            .width(Lp(100.0));
            for name in SHORT {
                ui.row(|ui| {
                    ui.label(name).cut();
                });
            }
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(400.0, 600.0))
            .expect("open");
        let prims = content_prims(&frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]));
        let drawn: Vec<usize> = prims
            .iter()
            .filter_map(|p| match p {
                Prim::Text { run, .. } => Some(run.glyphs.len()),
                _ => None,
            })
            .collect();
        assert!(drawn[0] < LONG.len(), "cut by the clip: {drawn:?}");
        // a short name is whole: one glyph for each of its letters
        assert_eq!(drawn[1..], SHORT.map(str::len), "a name that fits is cut");
    })
    .unwrap();
}

/// What one frame drew of BUILD's parts in the dark theme, at scale 1, with the placed boxes and the theme.
fn drawn(build: impl Fn(&mut mynd::Ui) + 'static) -> (Vec<Prim>, Vec<BoxFact>, mot::Theme) {
    drawn_in("dark", build)
}

/// [`drawn`] in THEME.
fn drawn_in(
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
            .open(&mut e, "one", Args::new(), at(400.0, 600.0))
            .expect("open");
        // every layer: a popup or a modal card floats, in a layer of its own
        let prims = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i])
            .iter()
            .filter_map(|c| c.scene.as_ref())
            .flat_map(|s| s.layers.iter().flat_map(|l| l.prims.iter().cloned()))
            .collect();
        let boxes = docs.boxes(docs.root(i).expect("a root"));
        (prims, boxes, w.theme)
    })
    .unwrap()
}

/// A colour and a corner radius (a fill), or a colour and a width (a ring).
type Fills = Vec<(u32, f32)>;
type Rings = Vec<(u32, u32)>;

/// The fills and the rings that were drawn.
fn surfaces(prims: &[Prim]) -> (Fills, Rings) {
    let mut fills = Vec::new();
    let mut rings = Vec::new();
    for p in prims {
        match p {
            Prim::Quad { fill, radius, .. } => fills.push((*fill, *radius)),
            Prim::Ring { argb, width, .. } => rings.push((*argb, *width)),
            _ => {}
        }
    }
    (fills, rings)
}

#[test]
fn a_button_draws_its_surface_ring_and_focus_in_the_looks_tokens() {
    let button = |state: Option<State>, primary: bool| {
        drawn(move |ui| {
            let mut b = ui.command_button("a.run");
            if primary {
                b.primary();
            }
            if let Some(s) = state {
                b.shows(s);
            }
        })
    };
    let (prims, all, t) = button(None, false);
    let c = |x: Token| t.colour(x).to_argb();
    let radius = t.metric(Token::RBtn).0;
    let (fills, rings) = surfaces(&prims);
    assert_eq!(fills, [(c(Token::Control), radius)]);
    assert_eq!(rings, [(c(Token::Border), 1)]);
    assert_eq!(rows(&all), Vec::<f32>::new());
    let (_, rings) = surfaces(&button(Some(State::Focus), false).0);
    assert!(
        rings.contains(&(c(Token::Focus), 2)),
        "no focus ring: {rings:?}"
    );
    let (fills, _) = surfaces(&button(Some(State::Hover), false).0);
    assert_eq!(fills, [(c(Token::Hover), radius)]);
    let (fills, rings) = surfaces(&button(None, true).0);
    assert_eq!(fills, [(c(Token::AccentFill), radius)]);
    assert!(rings.is_empty(), "a primary button has no ring: {rings:?}");
}

#[test]
fn a_quiet_button_has_no_surface_and_a_cap_makes_its_button_wider() {
    let (prims, _, _) = drawn(|ui| {
        ui.command_button("a.run").small().quiet();
    });
    let (fills, rings) = surfaces(&prims);
    assert!(fills.is_empty() && rings.is_empty(), "{fills:?} {rings:?}");
    // high contrast draws its edge, a stronger one under the pointer
    for (state, ring) in [
        (None, Token::Border),
        (Some(State::Hover), Token::BorderStrong),
    ] {
        let (prims, _, t) = drawn_in("high-contrast", move |ui| {
            let mut b = ui.command_button("a.run");
            b.small().quiet();
            if let Some(s) = state {
                b.shows(s);
            }
        });
        let (_, rings) = surfaces(&prims);
        assert_eq!(rings, [(t.colour(ring).to_argb(), 1)], "{state:?}");
    }
    let (prims, _, t) = drawn(|ui| {
        ui.command_button("a.run")
            .small()
            .quiet()
            .shows(State::Hover);
    });
    assert_eq!(
        surfaces(&prims).0.first().map(|f| f.0),
        Some(t.colour(Token::Hover).to_argb())
    );
    let all = boxes(|ui| {
        ui.row(|ui| {
            ui.command_button("a.run").small();
            ui.command_button("a.run").small().key_hint("\u{21b5}");
        });
    });
    let buttons = all.iter().filter(|x| x.kind == "button");
    let sizes: Vec<(f32, f32)> = buttons.map(|x| (x.rect.w.0, x.rect.h.0)).collect();
    let [(plain, _), (capped, _)] = sizes[..] else {
        panic!("two buttons: {sizes:?}");
    };
    assert!(sizes.iter().all(|s| s.1 == 22.0), "{sizes:?}");
    assert!(
        capped >= plain + 20.0,
        "10 to the cap, and the cap: {sizes:?}"
    );
}

/// The cap in a small button leaves the focus ring (2 px, and a line of 1) and a px of ground free on each side.
#[test]
fn the_cap_in_a_button_that_has_the_focus_does_not_touch_the_ring() {
    let (prims, _, t) = drawn(|ui| {
        ui.command_button("a.run")
            .small()
            .key_hint("\u{21b5}")
            .shows(State::Focus);
    });
    let focus = t.colour(Token::Focus).to_argb();
    let around = prims.iter().find_map(|p| match p {
        Prim::Ring { rect, argb, .. } if *argb == focus => Some(*rect),
        _ => None,
    });
    let around = around.expect("the ring");
    let cap = prims.iter().find(|p| matches!(p, Prim::Path { .. }));
    let cap = cap.expect("the cap").bounds();
    assert!(cap.y - around.y >= 4, "{cap:?} in {around:?}");
    assert!(around.y + around.h - cap.y - cap.h >= 4, "{cap:?}");
    assert!(around.x + around.w - cap.x - cap.w >= 4, "{cap:?}");
}

#[test]
fn a_chip_and_a_button_use_the_control_token_and_a_quiet_selection_its_own() {
    let (prims, _, t) = drawn(|ui| {
        ui.chip(None, None, "c");
        ui.list_row(|ui| {
            ui.label("row");
        })
        .shows(State::SelectedQuiet);
    });
    let c = |x: Token| t.colour(x).to_argb();
    let fills: Vec<u32> = surfaces(&prims).0.iter().map(|f| f.0).collect();
    assert_eq!(fills, [c(Token::Control), c(Token::SelQuiet)]);
    assert_ne!(c(Token::Control), c(Token::SelQuiet));
}

#[test]
fn a_flat_button_is_muted_until_the_pointer_is_on_it() {
    let ink = |state: Option<State>| {
        let (prims, _, t) = drawn(move |ui| {
            let mut b = ui.command_button("a.run");
            b.flat();
            if let Some(s) = state {
                b.shows(s);
            }
        });
        (runs(&prims)[0].2, t)
    };
    let (rest, t) = ink(None);
    assert_eq!(rest, t.colour(Token::Muted).to_argb());
    assert_eq!(ink(Some(State::Hover)).0, t.colour(Token::Fg).to_argb());
}

#[test]
fn a_strong_text_has_the_ink_of_the_text_on_a_selection_only() {
    let inks = |selected: bool| {
        let (prims, _, t) = drawn(move |ui| {
            let mut row = ui.list_row(|ui| {
                ui.label("strong").colour(Token::Muted).strong_selected();
                ui.label("link").colour(Token::Accent);
                ui.keycap("P");
            });
            if selected {
                row.shows(State::Selected);
            }
        });
        (runs(&prims).iter().map(|r| r.2).collect::<Vec<_>>(), t)
    };
    let (rest, t) = inks(false);
    let c = |x: Token| t.colour(x).to_argb();
    assert_eq!(rest[..2], [c(Token::Muted), c(Token::Accent)]);
    assert_ne!(rest[2], c(Token::Fg), "the cap of a key is quiet at rest");
    let selected = [c(Token::Fg), c(Token::Accent), c(Token::Fg)];
    assert_eq!(inks(true).0, selected);
}

#[test]
fn a_field_box_shows_the_one_ring_of_its_plain_field() {
    let (prims, _, t) = drawn(|ui| {
        let q = ui.state("q", String::new());
        ui.field_box(move |ui| {
            ui.input(q).plain().label("Query");
        });
    });
    let rings = surfaces(&prims).1;
    assert_eq!(rings.len(), 1, "{rings:?}");
    assert_eq!(rings[0].0, t.colour(Token::BorderStrong).to_argb());
}
#[test]
fn a_quiet_selection_is_neither_hover_nor_selection_in_any_theme() {
    for t in mot::Theme::builtin() {
        let c = |x: Token| t.colour(x).to_argb();
        assert_ne!(c(Token::SelQuiet), c(Token::Hover));
        assert_ne!(c(Token::SelQuiet), c(Token::Sel));
    }
}

#[test]
fn a_quiet_selection_has_a_ring_in_high_contrast_only() {
    for (theme, ringed) in [("dark", false), ("light", false), ("high-contrast", true)] {
        let (prims, _, t) = drawn_in(theme, |ui| {
            ui.list_row(|ui| {
                ui.label("row");
            })
            .shows(State::SelectedQuiet);
        });
        let (fills, rings) = surfaces(&prims);
        assert_eq!(fills[0].0, t.colour(Token::SelQuiet).to_argb(), "{theme}");
        let edge = t.colour(Token::SelQuietRing).to_argb();
        assert_eq!(
            rings.iter().any(|r| r.0 == edge),
            ringed,
            "{theme}: {rings:?}"
        );
        assert_eq!(rings.is_empty(), !ringed, "{theme}: {rings:?}");
    }
}

#[test]
fn a_rows_ring_lies_over_the_surface_of_its_state() {
    let (prims, _, t) = drawn(|ui| {
        ui.list_row(|ui| {
            ui.label("row");
        })
        .shows(State::SelectedQuiet)
        .ring(Token::BorderStrong);
    });
    let surface = t.colour(Token::SelQuiet).to_argb();
    let ring = t.colour(Token::BorderStrong).to_argb();
    let fill = prims
        .iter()
        .position(|p| matches!(p, Prim::Quad { fill, .. } if *fill == surface));
    let edge = prims
        .iter()
        .position(|p| matches!(p, Prim::Ring { argb, .. } if *argb == ring));
    assert!(
        fill.is_some() && edge > fill,
        "surface {fill:?}, ring {edge:?}"
    );
}
// Proves: a dimmed text is in the theme's faded colour in every theme; on a selection high contrast keeps the
// selection's own ink, and there each of the two is at least 7:1 on every ground that it is drawn on.
#[test]
fn a_dimmed_text_is_faded_and_on_a_selection_high_contrast_keeps_its_ink() {
    for (theme, selected) in [
        ("dark", false),
        ("light", false),
        ("high-contrast", false),
        ("high-contrast", true),
    ] {
        let (prims, _, t) = drawn_in(theme, move |ui| {
            let mut row = ui.row(move |ui| {
                ui.text(|_| "ignored".to_owned()).colour(Token::Fg).dim();
            });
            if selected {
                row.shows(State::Selected);
            }
        });
        let want = if selected { Token::Fg } else { Token::Faded };
        let drawn = runs(&prims);
        assert_eq!(drawn.len(), 1, "{theme}");
        assert_eq!(
            drawn[0].2,
            t.colour(want).to_argb(),
            "{theme}, selected {selected}"
        );
        if theme != "high-contrast" {
            continue;
        }
        let grounds: &[Token] = if selected {
            &[Token::Sel, Token::SelQuiet]
        } else {
            &[Token::Editor, Token::Panel, Token::Raised, Token::Hover]
        };
        for &ground in grounds {
            let ratio = contrast(drawn[0].2, t.colour(ground).to_argb());
            assert!(
                ratio >= 7.0,
                "{ratio:.2} on {ground:?}, selected {selected}"
            );
        }
    }
}

// Proves: the palette's card has the ring of the theme's modal width, and the field that is its head has no ring of
// its own, also in high contrast and with the focus.
#[test]
fn a_modal_card_has_the_modal_ring_and_its_head_field_none() {
    for theme in ["dark", "light", "high-contrast"] {
        let (prims, _, t) = drawn_in(theme, |ui| {
            let q = ui.state("q", String::new());
            ui.card(mynd::Level::Modal, move |ui| {
                ui.input(q).head().label("Query").autofocus();
            });
        });
        let ring = t.colour(Token::ShModalRing).to_argb();
        let width = t.metric(Token::ShModalRingW).0 as u32;
        assert_eq!(surfaces(&prims).1, [(ring, width)], "{theme}");
    }
}

// Proves: the caret of an empty field does not touch the first letter of its hint; the field of a card's head has more room
// there, and a large one has larger letters and a caret of 2 by 18.
#[test]
fn the_hint_of_a_field_has_room_for_the_caret() {
    // the room, the size of the letters, and the size of the caret
    let of = |head: bool, large: bool| {
        let (prims, _, t) = drawn(move |ui| {
            let q = ui.state("q", String::new());
            let mut field = ui.input(q);
            field.hint("Filter").autofocus();
            if head {
                field.head();
            }
            if large {
                field.large();
            }
        });
        let ink = t.colour(Token::Fg).to_argb();
        let caret = prims.iter().find_map(|p| match p {
            Prim::Quad { rect, fill, .. } if rect.w <= 2 && *fill == ink => Some(*rect),
            _ => None,
        });
        let caret = caret.expect("the caret");
        let hint = prims.iter().find_map(|p| match p {
            Prim::Text { run, .. } => Some(run.x),
            _ => None,
        });
        let room = hint.expect("the hint") - (caret.x + caret.w);
        // the size of a letter is in 64ths of a px
        (room, runs(&prims)[0].1 / 64, (caret.w, caret.h))
    };
    let (room, letters, caret) = of(false, false);
    assert!((2..=5).contains(&room), "{room}");
    assert_eq!((letters, caret.0), (13, 1));
    let (room, letters, caret) = of(true, false);
    assert!((6..=10).contains(&room), "{room}");
    assert_eq!((letters, caret.0), (13, 1));
    let (room, letters, caret) = of(true, true);
    assert!((6..=10).contains(&room), "{room}");
    assert_eq!((letters, caret), (15, (2, 18)));
}

// Proves: what fills the corner of a card is as round as the card there, so nothing stands over its edge.
#[test]
fn a_fill_at_the_corner_of_a_card_is_round() {
    let (prims, _, t) = drawn(|ui| {
        ui.card(mynd::Level::Modal, |ui| {
            ui.row(|_| {})
                .width(Size::Fill(1.0))
                .height(Lp(30.0))
                .fill(Token::AccentFill);
        })
        .pad(mynd::Pad::default());
    });
    let fill = t.colour(Token::AccentFill).to_argb();
    let fills = surfaces(&prims).0;
    let mine: Vec<f32> = fills.iter().filter(|f| f.0 == fill).map(|f| f.1).collect();
    assert!(
        !mine.is_empty() && mine.iter().all(|r| *r >= 8.0),
        "{mine:?}"
    );
    // away from the corners it is square
    let (prims, _, t) = drawn(|ui| {
        ui.card(mynd::Level::Modal, |ui| {
            ui.row(|_| {})
                .width(Size::Fill(1.0))
                .height(Lp(30.0))
                .fill(Token::AccentFill);
        })
        .pad(mynd::Pad::all(size::S4));
    });
    let fill = t.colour(Token::AccentFill).to_argb();
    let fills = surfaces(&prims).0;
    assert!(fills.contains(&(fill, 0.0)), "{fills:?}");
}

// Proves: the row whose menu is open looks the same whether it is the selected one or not: the quiet tint and a line.
#[test]
fn the_row_of_an_open_menu_looks_the_same_selected_or_not() {
    for theme in ["dark", "light", "high-contrast"] {
        saman::entry(|b| {
            let (_sb, mut e) = engine();
            let mut w = win(theme);
            let (l, files) = files(&mut e, 3);
            let mut docs = Documents::new();
            docs.register("one", move |ui, a| {
                let l = a.list::<File>(0)?;
                ui.list(l, |ui, f| {
                    ui.item_row(
                        move |r| f.name(r).to_string(),
                        move |ui| {
                            ui.text(move |r| f.name(r).to_string());
                        },
                    );
                })
                .group("rows")
                .height(Size::Fill(1.0));
                Ok(())
            });
            let i = docs
                .open(&mut e, "one", Args::new().with_list(l), at(400.0, 600.0))
                .expect("open");
            frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            docs.focus_list(1, "rows");
            let c = |x: Token| w.theme.colour(x).to_argb();
            let (tint, line) = (c(Token::SelQuiet), c(Token::BorderStrong));
            let list = docs.boxes(docs.root(i).expect("a root"));
            let list = list.iter().find(|x| x.kind == "list").expect("a list").id;
            for file in [files[0], files[2]] {
                let item = docs.item_block(list, file.key()).expect("a row");
                docs.mark_menu(1, Some(item));
                docs.repaint(1);
                let prims = content_prims(&frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]));
                let (fills, rings) = surfaces(&prims);
                assert!(fills.iter().any(|f| f.0 == tint), "{theme}: {fills:?}");
                assert_eq!(
                    rings.iter().filter(|r| r.0 == line).count(),
                    1,
                    "{theme}: {rings:?}"
                );
                docs.mark_menu(1, None);
            }
        })
        .unwrap();
    }
}

// Proves: a page that has nothing to show can have code in its sentence, and the sentence stays one text.
#[test]
fn an_empty_state_can_have_code_in_its_sentence() {
    let words = [
        (mynd::Ink::Plain, "You were in ".to_owned()),
        (mynd::Ink::Code, "src/a.rs".to_owned()),
        (mynd::Ink::Plain, ".".to_owned()),
    ];
    let (prims, all, t) = drawn(move |ui| {
        ui.empty_state_rich("x", "title", &words, |_| {});
    });
    assert_eq!(
        text(&all, "You were in src/a.rs.").rect.x.0,
        size::EMPTY_SIDE
    );
    let code = t.colour(Token::Control).to_argb();
    let fills = surfaces(&prims).0;
    assert_eq!(fills.iter().filter(|f| f.0 == code).count(), 1, "{fills:?}");
}

// Proves: the mark at the left of a block is 2 px wide and as high as the block, in its own colour.
#[test]
fn a_mark_at_the_left_is_two_px_wide() {
    let (prims, _, t) = drawn(|ui| {
        ui.row(|ui| {
            ui.label("File");
        })
        .width(Lp(100.0))
        .height(Lp(26.0))
        .mark_left(Token::Accent);
    });
    let accent = t.colour(Token::Accent).to_argb();
    let at = prims
        .iter()
        .position(|p| matches!(p, Prim::Ring { argb, width: 2, .. } if *argb == accent));
    let at = at.expect("the mark");
    let Prim::Clip { rect, .. } = &prims[at - 1] else {
        panic!("the mark is a whole ring: {prims:?}");
    };
    assert_eq!((rect.w, rect.h), (2, 26));
}

// Proves: a text that is cut in the middle keeps its first and its last letters, and is whole where it fits.
#[test]
fn a_text_cut_in_the_middle_keeps_its_end() {
    const LONG: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaz";
    let (prims, _, _) = drawn(|ui| {
        ui.row(|ui| {
            ui.label(LONG).cut_middle();
        })
        .width(Lp(100.0));
        ui.label("z");
        ui.label("a");
        ui.row(|ui| {
            ui.label("aaz").cut_middle();
        });
    });
    // a glyph's key holds its subpixel place above its 16 bits of glyph
    let drawn: Vec<Vec<u32>> = prims
        .iter()
        .filter_map(|p| match p {
            Prim::Text { run, .. } => {
                Some(run.glyphs.iter().map(|g| g.key.glyph & 0xffff).collect())
            }
            _ => None,
        })
        .collect();
    let (z, a) = (drawn[1][0], drawn[2][0]);
    assert!(drawn[0].len() < LONG.len(), "cut by the clip: {drawn:?}");
    assert_eq!(drawn[0].first(), Some(&a), "the start goes: {drawn:?}");
    assert_eq!(drawn[0].last(), Some(&z), "the end goes: {drawn:?}");
    assert_eq!(drawn[3], [a, a, z], "a name that fits is cut");
}

// Proves: a path that is cut gives up the end of its folder only: its last name is whole, right after the ellipsis, and a
// last name with no room of its own is cut too.
#[test]
fn a_path_that_is_cut_keeps_its_last_name() {
    let folder = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let path = |name: &str| format!("{folder}/{name}");
    let (short, long) = (path("zzzz"), path(&"z".repeat(80)));
    let (prims, _, _) = drawn(move |ui| {
        for words in [short.as_str(), long.as_str(), "a/z"] {
            ui.row(|ui| {
                ui.label(words).cut_folder();
            })
            .width(Lp(100.0));
        }
        ui.label("a\u{2026}/z");
    });
    let drawn: Vec<Vec<u32>> = prims
        .iter()
        .filter_map(|p| match p {
            Prim::Text { run, .. } => {
                Some(run.glyphs.iter().map(|g| g.key.glyph & 0xffff).collect())
            }
            _ => None,
        })
        .collect();
    let [a, dots, slash, z] = drawn[3][..] else {
        panic!("{drawn:?}");
    };
    let kept = drawn[0].len() - 6;
    assert!(kept > 0 && kept < folder.len(), "{drawn:?}");
    let mut want = vec![a; kept];
    want.extend([dots, slash, z, z, z, z]);
    assert_eq!(drawn[0], want);
    assert!(drawn[1].len() < 80 && drawn[1].last() == Some(&z));
    assert_eq!(drawn[2], [a, slash, z], "a path that fits is cut");
}

// Proves: the marks of a row that is stale are drawn at the look's strength (55 %), except in high contrast.
#[test]
fn a_stale_mark_is_weaker_except_in_high_contrast() {
    for (theme, full) in [("dark", false), ("light", false), ("high-contrast", true)] {
        let (prims, _, t) = drawn_in(theme, |ui| {
            ui.row(|ui| {
                ui.label("M").colour(Token::Warn);
            })
            .stale();
        });
        let whole = t.colour(Token::Warn).to_argb();
        let drawn = runs(&prims)[0].2;
        // premultiplied: each channel, the alpha too, is that part of the whole one
        for shift in [24, 16, 8, 0] {
            let was = (whole >> shift) & 0xff;
            let want = if full { was } else { (was * 0x8c + 127) / 255 };
            let got = (drawn >> shift) & 0xff;
            assert!(got.abs_diff(want) <= 1, "{theme}: {drawn:#x} of {whole:#x}");
        }
    }
}

#[test]
fn an_icon_button_has_no_surface_and_a_subtle_picture() {
    let (prims, _, t) = drawn(|ui| {
        ui.icon_button(mynd::Icon("x"), "Close", "a.run");
    });
    let (fills, rings) = surfaces(&prims);
    assert!(fills.is_empty() && rings.is_empty(), "{fills:?} {rings:?}");
    let tints: Vec<u32> = prims
        .iter()
        .filter_map(|p| match p {
            Prim::Sprite { tint, .. } => Some(*tint),
            _ => None,
        })
        .collect();
    assert_eq!(tints, [t.colour(Token::Subtle).to_argb()]);
}

/// The font, size and colour of the run of each text, in the order drawn.
fn runs(prims: &[Prim]) -> Vec<(u32, u32, u32)> {
    prims
        .iter()
        .filter_map(|p| match p {
            Prim::Text { run, .. } => run
                .glyphs
                .first()
                .map(|g| (g.key.font, g.key.size_px, run.color)),
            _ => None,
        })
        .collect()
}

#[test]
fn each_part_of_the_kit_writes_in_its_role() {
    let (prims, _, t) = drawn(|ui| {
        ui.text(|_| "mm".to_owned()).style(mynd::Style::Label);
        ui.text(|_| "mm".to_owned()).style(mynd::Style::Section);
        ui.section_title("mm");
        ui.notice("info", Tone::Info, |_| "mm".to_owned());
        ui.chip(None, None, "mm");
        ui.text(|_| "mm".to_owned()).style(mynd::Style::Small);
    });
    let r = runs(&prims);
    let c = |x: Token| t.colour(x).to_argb();
    assert_eq!(r[2], r[1], "a section's title is in the section role");
    assert_eq!(r[1].2, c(Token::Subtle));
    assert_eq!((r[3].0, r[3].1), (r[0].0, r[0].1), "a notice is a label");
    assert_eq!(r[3].2, c(Token::Fg));
    assert_eq!((r[4].0, r[4].1), (r[5].0, r[5].1), "a chip is small");
    assert_eq!(r[4].2, c(Token::Muted));
}

#[test]
fn an_empty_state_stands_at_the_start_edge_with_the_looks_room() {
    let (_, all, _) = drawn(|ui| {
        ui.empty_state(
            "x",
            "title",
            |_| "why".to_owned(),
            |ui| {
                ui.command_button("a.run");
            },
        );
    });
    let icon = all.iter().find(|x| x.kind == "icon").expect("an icon");
    assert_eq!(
        (icon.rect.x.0, icon.rect.y.0, icon.rect.w.0, icon.rect.h.0),
        (
            size::EMPTY_SIDE,
            size::EMPTY_TOP,
            size::BIG_ICON,
            size::BIG_ICON
        )
    );
    assert_eq!(text(&all, "title").rect.x.0, size::EMPTY_SIDE);
    assert_eq!(text(&all, "why").rect.x.0, size::EMPTY_SIDE);
}

#[test]
fn a_hovered_button_has_a_ring_that_shows_in_dark_and_high_contrast() {
    for theme in ["dark", "high-contrast"] {
        for icon in [false, true] {
            saman::entry(|b| {
                let (_sb, mut e) = engine();
                let mut w = win(theme);
                let mut docs = Documents::new();
                docs.register("one", move |ui, _| {
                    let mut x = if icon {
                        ui.icon_button(mynd::Icon("x"), "Close", "a.run")
                    } else {
                        ui.command_button("a.run")
                    };
                    x.shows(State::Hover);
                    Ok(())
                });
                let i = docs
                    .open(&mut e, "one", Args::new(), at(400.0, 100.0))
                    .expect("open");
                let prims = content_prims(&frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]));
                let strong = w.theme.colour(mot::Token::BorderStrong).to_argb();
                let (_, rings) = surfaces(&prims);
                assert!(
                    rings.iter().any(|(argb, _)| *argb == strong),
                    "{theme}, icon {icon}: {rings:?}"
                );
            })
            .unwrap();
        }
    }
}

// Catches: a password that can be copied, that has undo steps, or that a screen reader or an agent reads
#[test]
fn the_text_of_a_password_field_is_read_by_nothing() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let field = std::rc::Rc::new(std::cell::Cell::new(None::<mynd::BlockId>));
        let out = field.clone();
        let mut docs = Documents::new();
        docs.register("field", move |ui, _| {
            let q = ui.state("q", String::new());
            out.set(Some(ui.input(q).secret().label("Password").id()));
            Ok(())
        });
        let i = docs
            .open(&mut e, "field", Args::new(), at(400.0, 100.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let block = field.get().expect("the field");
        assert!(docs.set_focus(1, block));
        docs.field_insert(&mut e, block, "orchard");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(docs.field_select_all(&e, block));
        assert_eq!(docs.field_selection(&e, block), None);
        docs.field_undo(&mut e, block);
        assert_eq!(docs.field_value(&e, block).as_deref(), Some("orchard"));
        assert!(docs.field_secret(block));
    })
    .unwrap();
}

// Proves: all of a field that is selected has the surface of a selection with the keys, in each theme, and the text reads on
// it; without the keys nothing lies behind it.
#[test]
fn the_selected_value_of_a_field_with_the_keys_has_the_stronger_tint() {
    saman::entry(|b| {
        for (theme, least) in [("dark", 4.5), ("light", 4.5), ("high-contrast", 7.0)] {
            let (_sb, mut e) = engine();
            let mut w = win(theme);
            let field = std::rc::Rc::new(std::cell::Cell::new(None::<mynd::BlockId>));
            let out = field.clone();
            let mut docs = Documents::new();
            docs.register("field", move |ui, _| {
                let q = ui.state("q", "orchard".to_owned());
                out.set(Some(ui.input(q).label("Query").id()));
                Ok(())
            });
            let i = docs
                .open(&mut e, "field", Args::new(), at(400.0, 100.0))
                .expect("open");
            frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let block = field.get().expect("the field");
            assert!(docs.set_focus(1, block));
            assert!(docs.field_select_all(&e, block));
            let fill = w.theme.colour(Token::Sel).to_argb();
            let ink = w.theme.colour(Token::Fg).to_argb();
            let lies = |commits: &[glitnir::layer::LayerCommit]| {
                content_prims(commits)
                    .into_iter()
                    .any(|p| matches!(p, Prim::Quad { fill: f, .. } if f == fill))
            };
            let commits = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            assert!(lies(&commits), "{theme}: no selection tint");
            let ratio = contrast(ink, fill);
            assert!(ratio >= least, "{theme}: {ratio:.2}");
            docs.clear_focus(1);
            let commits = frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
            assert!(!lies(&commits), "{theme}: a tint without the keys");
        }
    })
    .unwrap();
}

/// The contrast of the premultiplied colour INK, laid on the opaque colour GROUND.
fn contrast(ink: u32, ground: u32) -> f32 {
    let alpha = (ink >> 24) as f32 / 255.0;
    let light = |argb: u32, under: u32, share: f32| {
        [16, 8, 0]
            .into_iter()
            .zip([0.2126, 0.7152, 0.0722])
            .map(|(shift, weight)| {
                let v = ((argb >> shift) & 0xff) as f32 + share * ((under >> shift) & 0xff) as f32;
                let v = v / 255.0;
                let v = if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                };
                v * weight
            })
            .sum::<f32>()
    };
    let (a, b) = (light(ink, ground, 1.0 - alpha), light(ground, ground, 0.0));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn a_zero_count_of_the_status_bar_reads_on_the_bar() {
    for (theme, least) in [("dark", 4.5), ("light", 4.5), ("high-contrast", 7.0)] {
        let (_, _, t) = drawn_in(theme, |ui| {
            ui.label("0");
        });
        let c = |x: Token| t.colour(x).to_argb();
        let got = contrast(c(Token::ZeroCount), c(Token::Gap));
        assert!(got >= least, "{theme}: {got}");
    }
}

#[test]
fn a_dimmed_text_reads_on_every_ground_and_looks_weaker_than_a_normal_one() {
    for (theme, least) in [("dark", 4.5), ("light", 4.5), ("high-contrast", 7.0)] {
        let states = [
            None,
            Some(State::Hover),
            Some(State::Selected),
            Some(State::SelectedQuiet),
        ];
        for state in states {
            let (prims, _, t) = drawn_in(theme, move |ui| {
                let mut row = ui.list_row(|ui| {
                    ui.label("dimmed");
                });
                row.dim();
                if let Some(s) = state {
                    row.shows(s);
                }
                ui.label("plain");
            });
            let c = |x: Token| t.colour(x).to_argb();
            let grounds = match state {
                None => vec![c(Token::Editor), c(Token::Panel), c(Token::Raised)],
                Some(_) => vec![surfaces(&prims).0[0].0],
            };
            let texts = runs(&prims);
            let (dimmed, plain) = (texts[0].2, texts[1].2);
            for ground in grounds {
                let got = contrast(dimmed, ground);
                assert!(got >= least, "{theme} {state:?}: {got} on {ground:#010x}");
                if theme != "high-contrast" {
                    assert!(
                        got * 1.5 < contrast(plain, ground),
                        "{theme} {state:?}: a dimmed text looks like a normal one"
                    );
                }
            }
        }
    }
}

/// The outlines that were drawn, each with its colour.
fn outlines(prims: &[Prim]) -> Vec<(glitnir::path::Path, u32)> {
    prims
        .iter()
        .filter_map(|p| match p {
            Prim::Path { path, fill, .. } => Some((path.as_ref().clone(), *fill)),
            _ => None,
        })
        .collect()
}

// Proves: the cap of a key is one line round its name, one px at the top and the sides and two at the bottom, and the
// thick lower line goes into the corners; the name has 5 px of room inside the line.
#[test]
fn a_key_cap_is_one_line_that_is_thicker_below() {
    let (prims, all, t) = drawn(|ui| {
        ui.row(|ui| {
            ui.keycap("Ctrl P");
        });
    });
    let caps = outlines(&prims);
    assert_eq!(caps.len(), 1, "{:?}", surfaces(&prims));
    assert_eq!(caps[0].1, t.colour(Token::BorderStrong).to_argb());
    assert_eq!(surfaces(&prims), (Vec::new(), Vec::new()), "another part");
    let area = glitnir::path::bounds(&caps[0].0);
    let name = text(&all, "Ctrl P").rect;
    assert_eq!((area.x, area.h), (0, size::KEY as i32));
    assert_eq!(name.x.0, 6.0, "the room before the name");
    let room = area.w as f32 - name.w.0;
    assert!((12.0..13.0).contains(&room), "{room} of room");
    let share = glitnir::path::fill_coverage(&caps[0].0, area);
    let at = |x: i32, y: i32| share[(y * area.w + x) as usize];
    let (mid, low) = (area.w / 2, area.h - 1);
    let down: Vec<u8> = (0..area.h).map(|y| at(mid, y)).collect();
    let mut want = vec![0; area.h as usize];
    for y in [0, low - 1, low] {
        want[y as usize] = 255;
    }
    assert_eq!(down, want, "the lines above and below");
    let across: Vec<u8> = (0..area.w).map(|x| at(x, area.h / 2)).collect();
    let mut want = vec![0; area.w as usize];
    (want[0], want[area.w as usize - 1]) = (255, 255);
    assert_eq!(across, want, "the lines at the sides");
    // over the thick line the corner is still a line, and outside of the round corner there is nothing
    assert!(at(1, low - 2) > 128, "the corner is open");
    assert!(at(0, low) < 32, "the corner is square");
}

// Proves: on a main button the key is as strong as the words, and on another button weaker, except in high contrast.
#[test]
fn the_key_of_a_main_button_is_as_strong_as_its_words() {
    for theme in ["dark", "light", "high-contrast"] {
        for primary in [true, false] {
            let (prims, _, _) = drawn_in(theme, move |ui| {
                let mut b = ui.command_button("a.run");
                b.words("Paste").key_hint("Enter");
                if primary {
                    b.primary();
                }
            });
            let inks: Vec<u32> = runs(&prims).iter().map(|r| r.2).collect();
            let line = outlines(&prims)[0].1;
            assert_eq!(line, inks[1], "{theme}: the cap is not of the key's colour");
            let same = primary || theme == "high-contrast";
            assert_eq!(inks[0] == inks[1], same, "{theme}, main {primary}");
        }
    }
}

// Proves: the key of a second button, of a flat one and of one that deletes can be read on each ground of a button.
#[test]
fn the_key_of_a_button_can_be_read_on_each_ground() {
    for (theme, least) in [("dark", 4.5), ("light", 4.5), ("high-contrast", 7.0)] {
        for (flat, red) in [(false, false), (true, false), (false, true), (true, true)] {
            let (prims, _, t) = drawn_in(theme, move |ui| {
                let mut b = ui.command_button("a.run");
                b.words("Delete").key_hint("Shift Del");
                if flat {
                    b.flat();
                }
                if red {
                    b.colour(Token::Error);
                }
            });
            let key = runs(&prims)[1].2;
            let c = |x: Token| t.colour(x).to_argb();
            let grounds = if flat {
                [Token::Editor, Token::Panel, Token::Raised].as_slice()
            } else {
                &[Token::Control]
            };
            for ground in grounds {
                let got = contrast(key, c(*ground));
                assert!(got >= least, "{theme} {flat} {red}: {got} on {ground:?}");
            }
        }
    }
}

// Proves: a main button that is off has no surface, a quiet ring and words that can be read; a second button beside it
// has its surface, so that the two are not one look.
#[test]
fn a_main_button_that_is_off_has_a_ring_and_words_that_can_be_read() {
    for (theme, words, ring) in [
        ("dark", Token::Subtle, Token::Border),
        ("light", Token::Subtle, Token::Border),
        ("high-contrast", Token::Disabled, Token::BorderSubtle),
    ] {
        let look = |primary: bool| {
            drawn_in(theme, move |ui| {
                let mut b = ui.command_button("a.run");
                b.words("Paste").key_hint("Enter");
                if primary {
                    b.primary().disabled();
                }
            })
        };
        let (prims, _, t) = look(true);
        let c = |x: Token| t.colour(x).to_argb();
        let edge = vec![(c(ring), 1)];
        assert_eq!(surfaces(&prims), (Vec::new(), edge), "{theme}");
        for (_, _, ink) in runs(&prims) {
            assert_eq!(ink, c(words), "{theme}");
            for ground in [Token::Editor, Token::Panel, Token::Raised] {
                let got = contrast(ink, c(ground));
                assert!(got >= 4.5, "{theme}: {got} on {ground:?}");
            }
        }
        let (second, _, _) = look(false);
        assert_eq!(surfaces(&second).0[0].0, c(Token::Control), "{theme}");
        assert_eq!(runs(&second)[0].2, c(Token::Fg), "{theme}");
    }
}

// Proves: the box of a field with the keys has a soft line of 2 px outside its ring, except in high contrast; its hint is
// subtle, and it starts where the field does, as the box has the room; with the keys it leaves 4 px to the caret.
#[test]
fn a_field_box_with_the_keys_has_a_soft_line_outside() {
    for theme in ["dark", "light", "high-contrast"] {
        for keys in [true, false] {
            let (prims, all, t) = drawn_in(theme, move |ui| {
                let q = ui.state("q", String::new());
                ui.field_box(move |ui| {
                    let mut field = ui.input(q);
                    field.plain().label("Query").hint("Search");
                    if keys {
                        field.autofocus();
                    }
                });
            });
            let c = |x: Token| t.colour(x).to_argb();
            let ring = |argb: u32, width: u32| {
                prims.iter().find_map(|p| match p {
                    Prim::Ring {
                        rect,
                        argb: a,
                        width: w,
                        ..
                    } if *a == argb && *w == width => Some(*rect),
                    _ => None,
                })
            };
            let edge = if keys {
                Token::Focus
            } else {
                Token::BorderStrong
            };
            let inner = ring(c(edge), 1).unwrap_or_else(|| panic!("{theme}: no ring"));
            let soft = ring(c(Token::AccentTint), 2);
            let want = (keys && theme != "high-contrast").then(|| {
                let (x, y) = (kvardi::Px(inner.x - 2), kvardi::Px(inner.y - 2));
                let (w, h) = (kvardi::Px(inner.w + 4), kvardi::Px(inner.h + 4));
                glitnir::geom::Rect::new(x, y, w, h)
            });
            assert_eq!(soft, want, "{theme}, keys {keys}");
            let hint = prims.iter().find_map(|p| match p {
                Prim::Text { run, .. } => Some((run.x, run.color)),
                _ => None,
            });
            let field = all.iter().find(|x| x.kind == "input").expect("a field");
            let caret = if keys { size::S1 } else { 0.0 };
            let at = (field.rect.x.0 + caret) as i32;
            assert_eq!(hint, Some((at, c(Token::Subtle))), "{theme}");
        }
    }
}

// Proves: the box of a marked row is a filled one with its number, a little larger than the empty one and in the same
// place; the empty one has the strong ink on a selected row, and the number keeps its own.
#[test]
fn the_box_of_a_marked_row_is_filled_and_has_its_number() {
    for theme in ["dark", "light", "high-contrast"] {
        for selected in [false, true] {
            let look = |number: Option<usize>| {
                drawn_in(theme, move |ui| {
                    let mut row = ui.list_row(move |ui| {
                        ui.mark_box(number, "a.run", None);
                    });
                    if selected {
                        row.shows(mynd::kit::State::Selected);
                    }
                })
            };
            let (empty, boxes, t) = look(None);
            let c = |x: Token| t.colour(x).to_argb();
            let ink = if selected { Token::Fg } else { Token::Subtle };
            assert!(surfaces(&empty).1.contains(&(c(ink), 2)), "{theme}");
            let side = |b: &&BoxFact| (b.rect.w.0, b.rect.h.0) == (size::MARK, size::MARK);
            let at = boxes.iter().find(side).expect("the box").rect;
            let (marked, _, _) = look(Some(2));
            let fill = marked.iter().find_map(|p| match p {
                Prim::Quad { rect, fill, .. } if *fill == c(Token::AccentFill) => Some(*rect),
                _ => None,
            });
            let fill = fill.expect("a filled box");
            assert_eq!((fill.w, fill.h), (16, 16), "{theme}");
            assert_eq!(fill.x, at.x.0 as i32 - 1, "{theme}");
            assert_eq!(runs(&marked)[0].2, c(Token::OnAccent), "{theme}");
        }
    }
}

// Proves: a row that flows puts what does not fit in the next line, with its gap between the lines too, and the lines of
// a dialog's buttons stand at the end edge.
#[test]
fn a_row_that_flows_goes_on_in_the_next_line() {
    let places = |end: bool| {
        let all = boxes(move |ui| {
            let mut row = ui.row(|ui| {
                for name in ["one", "two", "three"] {
                    ui.row(move |ui| {
                        ui.label(name);
                    })
                    .width(Lp(150.0))
                    .height(Lp(26.0));
                }
            });
            row.gap(Lp(8.0)).width(Size::Fill(1.0));
            if end {
                row.flow_end();
            } else {
                row.flow();
            }
        });
        let at = |t: &str| text(&all, t).rect;
        let (one, two, three) = (at("one"), at("two"), at("three"));
        assert_eq!(one.y, two.y);
        assert_eq!(three.y.0 - one.y.0, 34.0);
        [one.x.0, two.x.0, three.x.0]
    };
    assert_eq!(places(false), [0.0, 158.0, 0.0]);
    assert_eq!(places(true), [92.0, 250.0, 250.0]);
}

/// The top of what stands under a list of N rows, each 30 high, in a pane 600 high whose foot takes 100. MOST: the most
/// height of the list; none: it gives way to the foot.
fn under_a_list(n: usize, most: Option<f32>) -> f32 {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, _) = files(&mut e, n);
        let mut docs = Documents::new();
        docs.register("one", move |ui, a| {
            let l = a.list::<File>(0)?;
            ui.column(move |ui| {
                let mut list = ui.list(l, |ui, f| {
                    ui.row(move |ui| {
                        ui.text(move |r| f.name(r).to_string());
                    })
                    .height(Lp(30.0));
                });
                match most {
                    Some(lp) => list.max_height(lp),
                    None => list.shrink(),
                };
                ui.row(|ui| {
                    ui.label("foot");
                })
                .height(Lp(100.0));
            })
            .height(Size::Fill(1.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new().with_list(l), at(400.0, 600.0))
            .expect("open");
        // the first frame learns the heights of the rows
        for _ in 0..2 {
            frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        }
        let all = docs.boxes(docs.root(i).expect("a root"));
        let foot = all.iter().rfind(|x| x.kind == "row").expect("a foot");
        assert_eq!(foot.rect.h.0, 100.0);
        foot.rect.y.0
    })
    .unwrap()
}

// Proves: a list that shrinks is as high as its rows, and gives way only when its pane is full; one with a most height
// stops there.
#[test]
fn a_list_is_as_high_as_its_rows_until_its_room_ends() {
    assert_eq!(under_a_list(3, None), 90.0);
    assert_eq!(under_a_list(40, None), 500.0);
    assert_eq!(under_a_list(3, Some(180.0)), 90.0);
    assert_eq!(under_a_list(40, Some(180.0)), 180.0);
}

// Proves: the picture of a row that the edge of its list cuts is cut there too, and a picture inside has no clip.
#[test]
fn a_picture_is_cut_at_the_edge_of_its_list() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, _) = files(&mut e, 9);
        let mut docs = Documents::new();
        docs.register("one", move |ui, a| {
            let l = a.list::<File>(0)?;
            ui.list(l, |ui, _| {
                ui.row(|ui| {
                    ui.icon(|_| mynd::Icon("info"))
                        .width(Lp(16.0))
                        .height(Lp(30.0));
                })
                .height(Lp(30.0));
            })
            .height(Lp(100.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new().with_list(l), at(400.0, 600.0))
            .expect("open");
        let prims = content_prims(&frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]));
        let mut clip = None;
        let mut cut = Vec::new();
        for p in &prims {
            match p {
                Prim::Clip { rect, .. } => clip = Some(rect.y + rect.h),
                Prim::Unclip { .. } => clip = None,
                Prim::Sprite { at, .. } => cut.push((at.1, clip)),
                _ => {}
            }
        }
        // three whole rows, and ten px of the fourth one
        assert!(cut.len() > 3, "{cut:?}");
        assert!(cut[..3].iter().all(|c| c.1.is_none()), "{cut:?}");
        assert_eq!(cut[3].1, Some(100), "{cut:?}");
    })
    .unwrap();
}

// Proves: each state has a dot of its own: only what runs has a halo, and what is off is a ring.
#[test]
fn a_dot_has_the_colour_of_its_state() {
    let of = |dot: Dot| {
        let (prims, _, t) = drawn(move |ui| ui.dot(move |_| dot));
        let (fills, rings) = surfaces(&prims);
        let fills: Vec<u32> = fills.into_iter().map(|f| f.0).collect();
        let rings: Vec<u32> = rings.into_iter().map(|r| r.0).collect();
        (fills, rings, t)
    };
    for (dot, fill, ring) in [
        (Dot::Runs, Some(Token::Accent), Some(Token::AccentTint)),
        (Dot::Done, Some(Token::Ok), None),
        (Dot::NeedsYou, Some(Token::Attention), None),
        (Dot::Waits, Some(Token::Subtle), None),
        (Dot::Failed, Some(Token::Error), None),
        (Dot::Off, None, Some(Token::Subtle)),
    ] {
        let (fills, rings, t) = of(dot);
        let c = |x: Option<Token>| -> Vec<u32> {
            x.into_iter().map(|x| t.colour(x).to_argb()).collect()
        };
        assert_eq!((fills, rings), (c(fill), c(ring)), "{dot:?}");
    }
}

// Proves: a disc with two letters is wider, and the number of a button stands on its corner in the colour of what needs
// the user.
#[test]
fn a_disc_fits_its_sign_and_a_badge_stands_on_its_button() {
    let all = boxes(|ui| {
        ui.disc("C", Token::A1);
        ui.disc("C2", Token::A1);
        ui.disc("X12", Token::A1);
    });
    let discs = all.iter().filter(|x| x.kind == "row");
    let wide: Vec<f32> = discs.map(|x| x.rect.w.0).collect();
    let three = size::DISC_WIDE + size::DISC_MORE;
    assert_eq!(wide, [size::DISC, size::DISC_WIDE, three]);
    let badge = |words: &'static str| {
        let (prims, _, t) = drawn(move |ui| {
            ui.icon_button(mynd::Icon("bot"), "Agents", "a.run")
                .badge(words);
        });
        let want = t.colour(Token::Attention).to_argb();
        surfaces(&prims).0.iter().any(|f| f.0 == want)
    };
    assert!(badge("3") && !badge(""));
}

// Proves: a button that ends something is drawn in the colour of an error, and has no ring at rest.
#[test]
fn a_button_that_ends_something_has_the_surface_of_an_error() {
    let (prims, _, t) = drawn(|ui| {
        ui.command_button("a.run").danger();
    });
    let (fills, rings) = surfaces(&prims);
    let radius = t.metric(Token::RBtn).0;
    assert_eq!(fills, [(t.colour(Token::Error).to_argb(), radius)]);
    assert!(rings.is_empty(), "{rings:?}");
}

// Proves: the box of a question has the soft line of a field with the keys only while something in it has them.
#[test]
fn a_box_that_asks_shows_whether_it_has_the_keys() {
    let ask = |keys: bool| {
        move |ui: &mut mynd::Ui| {
            ui.ask_box(move |ui| {
                let mut b = ui.command_button("a.run");
                if keys {
                    b.autofocus();
                }
            });
        }
    };
    for keys in [false, true] {
        let (prims, _, t) = drawn(ask(keys));
        let soft = t.colour(Token::AccentTint).to_argb();
        let rings = surfaces(&prims).1;
        assert_eq!(rings.iter().any(|r| r.0 == soft), keys, "{rings:?}");
        // high contrast has one ring: the box's own, or the one of the keys, which is two times as wide
        let (prims, _, t) = drawn_in("high-contrast", ask(keys));
        let own = t.colour(Token::Attention).to_argb();
        let rings = surfaces(&prims).1;
        assert_eq!(rings.iter().any(|r| r.0 == own), !keys, "{rings:?}");
        let focus = t.colour(Token::Focus).to_argb();
        let widths = prims.iter().filter_map(|p| match p {
            Prim::Ring {
                argb, width, rect, ..
            } if *argb == focus && rect.w == 400 => Some(*width),
            _ => None,
        });
        let want: &[u32] = if keys { &[2] } else { &[] };
        assert_eq!(widths.collect::<Vec<_>>(), want);
    }
}

// Proves: a picture before the words of a button makes it wider by its room, and the words stand after it.
#[test]
fn a_picture_before_the_words_of_a_button_has_its_room() {
    let look = |lead: bool| {
        let (prims, all, _) = drawn(move |ui| {
            // in a row a button is as wide as what it has
            ui.row(move |ui| {
                let mut b = ui.command_button("a.run");
                b.words("Go");
                if lead {
                    b.lead(mynd::Icon("play"));
                }
            });
        });
        let wide = all.iter().find(|x| x.kind == "button").expect("a button");
        let picture = prims.iter().find_map(|p| match p {
            Prim::Sprite { at, .. } => Some(at.0),
            _ => None,
        });
        let words = prims.iter().find_map(|p| match p {
            Prim::Text { run, .. } => Some(run.x),
            _ => None,
        });
        (wide.rect.w.0, picture, words.expect("words"))
    };
    let (plain, with) = (look(false), look(true));
    let room = size::CHEVRON + size::TREE_GAP;
    assert_eq!(with.0 - plain.0, room);
    assert_eq!((plain.1, with.1), (None, Some(plain.2)));
    assert_eq!(with.2 - plain.2, room as i32);
}

// Proves: the rows of a list stand its gap apart, also where it scrolls.
#[test]
fn the_rows_of_a_list_stand_its_gap_apart() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, _) = files(&mut e, 4);
        let mut docs = Documents::new();
        docs.register("one", move |ui, a| {
            let l = a.list::<File>(0)?;
            ui.list(l, |ui, f| {
                ui.row(move |ui| {
                    ui.text(move |r| f.name(r).to_string());
                })
                .height(Lp(30.0));
            })
            .gap(Lp(2.0));
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new().with_list(l), at(400.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let all = docs.boxes(docs.root(i).expect("a root"));
        let tops = all.iter().filter(|x| x.kind == "row").map(|x| x.rect.y.0);
        assert_eq!(tops.collect::<Vec<_>>(), [0.0, 32.0, 64.0, 96.0]);
    })
    .unwrap();
}

// Proves: a menu's row is as high as it says: the line stands over it, the reason under it, and both are as wide as it is.
#[test]
fn a_row_of_a_menu_has_its_line_above_and_its_reason_below() {
    use mynd::kit::{MENU_ROW, MenuRow};
    let row = MenuRow {
        words: "Cut".into(),
        key: "Ctrl X".into(),
        part: true,
        off: true,
        why: "Nothing is selected".into(),
        ..MenuRow::default()
    };
    let high = row.height();
    assert_eq!(high, size::MENU_RULE + size::TREE_ROW + size::MENU_WHY);
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, _) = files(&mut e, 2);
        let mut docs = Documents::new();
        docs.register("one", move |ui, a| {
            let l = a.list::<File>(0)?;
            let row = row.clone();
            ui.menu(l, ("Menu", "menu"), move |ui, f| {
                let row = row.clone();
                ui.menu_item(move |_| row.clone(), |_| None, ("menu.choose", f.erase()));
            });
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new().with_list(l), at(240.0, 600.0))
            .expect("open");
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let all = docs.boxes(docs.root(i).expect("a root"));
        let of = |t: &str| -> Vec<mynd::LpRect> {
            all.iter()
                .filter(|x| x.kind == "text" && x.text == t)
                .map(|x| x.rect)
                .collect()
        };
        let (cut, why) = (of("Cut"), of("Nothing is selected"));
        assert_eq!((cut.len(), why.len()), (2, 2));
        assert_eq!(
            cut[1].y.0 - cut[0].y.0,
            high,
            "the second row stands under the first"
        );
        assert!(why[0].y.0 >= cut[0].y.0 + cut[0].h.0, "{why:?} {cut:?}");
        assert_eq!(why[0].x.0, cut[0].x.0, "the reason stands under the words");
        let presses = all.iter().filter(|x| docs.tag(x.id) == Some(MENU_ROW));
        let wide: Vec<f32> = presses.map(|x| x.rect.w.0).collect();
        assert_eq!(wide, [240.0 - 2.0 * size::S1; 2]);
    })
    .unwrap();
}

// Proves: a dialog stands under the top of its pane with the pane around it, and its buttons at the end edge.
#[test]
fn a_dialog_stands_over_its_pane() {
    let all = boxes(|ui| {
        ui.stack(|ui| {
            ui.column(|_| {})
                .width(Size::Fill(1.0))
                .height(Size::Fill(1.0));
            ui.dialog(
                "ask",
                "End it?",
                size::DIALOG_TOP,
                |ui| {
                    ui.label("This stops.");
                },
                |ui| {
                    ui.row(|ui| {
                        ui.label("yes");
                    })
                    .width(Lp(60.0));
                },
            );
        })
        .width(Size::Fill(1.0))
        .height(Size::Fill(1.0));
    });
    let title = text(&all, "End it?").rect;
    assert_eq!(title.x.0, 2.0 * size::S4);
    assert!(title.y.0 >= size::DIALOG_TOP + size::S4, "{title:?}");
    let yes = text(&all, "yes").rect;
    assert_eq!(yes.x.0, 400.0 - 2.0 * size::S4 - 60.0);
    assert!(yes.y.0 > text(&all, "This stops.").rect.bottom().0);
}

// Proves: code that is higher than its box says how many lines follow, each step on takes from that number, and at the
// end the line stays and says that all is shown; code that fits has no such line.
#[test]
fn code_that_is_cut_says_how_many_lines_follow() {
    let steps = |n: usize| {
        saman::entry(|b| {
            let (_sb, mut e) = engine();
            let mut w = win("dark");
            let (l, _) = files(&mut e, n);
            let mut docs = Documents::new();
            docs.register("one", move |ui, a| {
                let l = a.list::<File>(0)?;
                ui.column(move |ui| {
                    let names = ("What it runs", "code");
                    let more = ("a.more", "Page Down");
                    ui.code_reader(
                        l,
                        90.0,
                        names,
                        more,
                        |_| true,
                        |ui, f| {
                            ui.row(move |ui| {
                                ui.text(move |r| f.name(r).to_string());
                            })
                            .height(Lp(size::CODE_LINE));
                        },
                    );
                });
                Ok(())
            });
            let i = docs
                .open(&mut e, "one", Args::new().with_list(l), at(400.0, 600.0))
                .expect("open");
            let mut said = Vec::new();
            for _ in 0..4 {
                for _ in 0..2 {
                    frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
                }
                let all = docs.boxes(docs.root(i).expect("a root"));
                let line = all.into_iter().map(|x| x.text);
                said.push(line.filter(|t| t.contains("line")).collect::<String>());
                assert!(docs.read_on(&mut e, 1, "code"));
            }
            said
        })
        .unwrap()
    };
    // five lines are in the box, and a step is four
    assert_eq!(
        steps(14),
        [
            "9 more lines",
            "5 more lines",
            "1 more line",
            "All lines shown"
        ]
    );
    assert_eq!(steps(5), ["", "", "", ""]);
}

// Proves: the name of a key on a tint can be read there: it has the muted colour, not the subtle one.
#[test]
fn a_key_on_a_tint_can_be_read() {
    for theme in ["dark", "light", "high-contrast"] {
        let (prims, _, t) = drawn_in(theme, |ui| {
            ui.key_words("Esc", "deny");
        });
        let muted = t.colour(Token::Muted).to_argb();
        assert!(runs(&prims).iter().all(|r| r.2 == muted), "{theme}");
        // the tint lies over the panel; the title row's pill has the same tint over the window's ground
        let over = |tint: Token, ground: Token| {
            let (top, under) = (t.colour(tint).to_argb(), t.colour(ground).to_argb());
            // the theme's colours have their alpha in them already
            let a = f64::from(top >> 24) / 255.0;
            let part = |shift: u32| {
                let of = |c: u32| f64::from((c >> shift) & 0xff);
                ((of(top) + of(under) * (1.0 - a)).round() as u32) << shift
            };
            0xff00_0000 | part(16) | part(8) | part(0)
        };
        let least = if theme == "high-contrast" { 7.0 } else { 4.5 };
        let panel = over(Token::AttentionTint, Token::Panel);
        assert!(contrast(muted, panel) >= least, "{theme}");
        // the chosen row of a choice on such a card has the panel's own ground
        for ink in [muted, t.colour(Token::Fg).to_argb()] {
            let chosen = t.colour(Token::Panel).to_argb();
            assert!(contrast(ink, chosen) >= least, "{theme}: the chosen row");
        }
        // the two chips of the title row
        for (words, tint) in [
            (Token::AttentionFg, Token::AttentionTint),
            (Token::AccentFg, Token::AccentTint),
        ] {
            let got = contrast(t.colour(words).to_argb(), over(tint, Token::Gap));
            assert!(got >= least, "{theme}: {got} on {tint:?}");
        }
    }
}

// Proves: in a selected row the letter of a writer keeps the ink that its own colour needs, as in a row at rest: in high
// contrast 7:1 or more.
#[test]
fn the_letter_of_a_writer_can_be_read_in_a_selected_row() {
    for theme in ["dark", "light", "high-contrast"] {
        let (prims, _, t) = drawn_in(theme, |ui| {
            ui.list_row(|ui| {
                ui.initial("claude", Token::A2);
            })
            .shows(State::Selected);
        });
        let c = |x: Token| t.colour(x).to_argb();
        let ink = runs(&prims)[0].2;
        assert_eq!(ink, c(Token::Editor), "{theme}");
        let got = contrast(ink, c(Token::A2));
        assert!(theme != "high-contrast" || got >= 7.0, "{theme}: {got}");
    }
}
