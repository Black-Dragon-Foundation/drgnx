//! Input (`mynd`'s pointer, keys, focus, fields and drag): a click runs the object's default command, a secondary
//! click offers its menu, Tab walks document order, a binding's `when` sees the focus's type, a drag lights only the
//! targets with a command for the pair, fields keep the preedit out of their state, and lists select by key.
//! test-pattern: open a document, run a frame so the blocks have places, then feed events and read what ran.

mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bod::CommandId;
use common::{File, Folder, at, content_prims, engine, file, files, folder, frame, frame_in, win};
use kvardi::Lp;
use lykill::{KeyCode, KeyEvent, Keymap, Named};
use mynd::{
    Args, BlockId, Button, Commands, Documents, Handled, Icon, Obj, Offer, PointerEv, Present,
    TextEv, Ui,
};
use tafl::{AnyObj, Engine, InstanceKey, Origin, Splice};

impl Present for File {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| it.name(r).to_string()).width(Lp(120.0));
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("file.open").add("file.rename");
    }
}

impl Present for Folder {
    fn present(ui: &mut Ui, it: Obj<Self>) {
        ui.text(move |r| format!("{}/", it.name(r)))
            .width(Lp(120.0));
    }
    fn commands(c: &mut Commands<Self>) {
        c.default("folder.open");
    }
}

/// The calls a spy command saw.
type Calls = Rc<RefCell<Vec<(String, Vec<AnyObj>)>>>;

/// Documents with File and Folder presented, and spy commands `file.open`, `folder.open`, and the drops
/// `file.move` (and `file.copy` when TWO) taking (File, Folder).
fn docs_with_spies(two: bool) -> (Documents, Calls) {
    let calls: Calls = Rc::new(RefCell::new(Vec::new()));
    let mut docs = Documents::new();
    docs.present::<File>();
    docs.present::<Folder>();
    for id in ["file.open", "file.rename"] {
        let c = calls.clone();
        docs.command::<File>(id, move |_, f| {
            c.borrow_mut().push((id.to_string(), vec![f.erase()]));
            Ok(())
        });
    }
    let c = calls.clone();
    docs.command::<Folder>("folder.open", move |_, d| {
        c.borrow_mut()
            .push(("folder.open".to_string(), vec![d.erase()]));
        Ok(())
    });
    let drops: &[&'static str] = if two {
        &["file.move", "file.copy"]
    } else {
        &["file.move"]
    };
    for &id in drops {
        let c = calls.clone();
        docs.command2::<File, Folder>(id, move |_, f, d| {
            c.borrow_mut()
                .push((id.to_string(), vec![f.erase(), d.erase()]));
            Ok(())
        });
    }
    (docs, calls)
}

/// The centre of block B as last placed.
fn centre(docs: &Documents, b: BlockId) -> (Lp, Lp) {
    let r = docs.placed(b).expect("the block is placed").rect;
    (Lp(r.x.0 + r.w.0 / 2.0), Lp(r.y.0 + r.h.0 / 2.0))
}

fn click(docs: &mut Documents, e: &mut Engine, at: (Lp, Lp), button: Button) -> Handled {
    docs.pointer(
        e,
        PointerEv::Down {
            window: 1,
            at,
            button,
        },
    );
    docs.pointer(
        e,
        PointerEv::Up {
            window: 1,
            at,
            button,
        },
    )
}

fn key(named: Named) -> KeyEvent {
    KeyEvent::plain(KeyCode::Named(named))
}

/// A row of two files and two folders, each in its presentation; returns the instance and the four shows.
fn shelf(
    docs: &mut Documents,
    e: &mut Engine,
    objs: (Obj<File>, Obj<File>, Obj<Folder>, Obj<Folder>),
) -> (mynd::InstanceId, Vec<BlockId>) {
    docs.register("shelf", |ui, a| {
        let (f0, f1) = (a.obj::<File>(0)?, a.obj::<File>(1)?);
        let (d0, d1) = (a.obj::<Folder>(2)?, a.obj::<Folder>(3)?);
        ui.row(|ui| {
            ui.show(f0);
            ui.show(f1);
            ui.show(d0);
            ui.show(d1);
        });
        Ok(())
    });
    let args = Args::new()
        .with_obj(objs.0)
        .with_obj(objs.1)
        .with_obj(objs.2)
        .with_obj(objs.3);
    let i = docs.open(e, "shelf", args, at(800.0, 100.0)).expect("open");
    let root = docs.root(i).expect("the instance has a root");
    (i, docs.find(root, "show"))
}

#[test]
fn click_runs_the_default_command_with_the_object() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let objs = (
            file(&mut e, "a.rs"),
            file(&mut e, "b.rs"),
            folder(&mut e, "x"),
            folder(&mut e, "y"),
        );
        let (mut docs, calls) = docs_with_spies(false);
        let (i, shows) = shelf(&mut docs, &mut e, objs);
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let p = centre(&docs, shows[1]);
        click(&mut docs, &mut e, p, Button::Primary);
        assert_eq!(
            *calls.borrow(),
            vec![("file.open".to_string(), vec![objs.1.erase()])]
        );
    })
    .unwrap();
}

#[test]
fn secondary_click_lists_the_types_commands_default_first() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let objs = (
            file(&mut e, "a.rs"),
            file(&mut e, "b.rs"),
            folder(&mut e, "x"),
            folder(&mut e, "y"),
        );
        let (mut docs, calls) = docs_with_spies(false);
        let (i, shows) = shelf(&mut docs, &mut e, objs);
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let p = centre(&docs, shows[0]);
        let got = click(&mut docs, &mut e, p, Button::Secondary);
        let offer = Offer {
            commands: vec![CommandId::from("file.open"), CommandId::from("file.rename")],
            args: vec![objs.0.erase()],
        };
        assert_eq!(got, Handled::Offers(offer));
        assert!(calls.borrow().is_empty(), "a secondary click ran a command");
    })
    .unwrap();
}

#[test]
fn tab_order_is_document_order() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let ids = Rc::new(Cell::new([None::<BlockId>; 3]));
        let out = ids.clone();
        let mut docs = Documents::new();
        docs.register("form", move |ui, _| {
            let (a, c) = (ui.state("a", String::new()), ui.state("c", String::new()));
            let mut got = [None; 3];
            ui.column(|ui| {
                got[0] = Some(ui.input(a).label("First").id());
                ui.label("not focusable");
                got[1] = Some(ui.icon_button(Icon("x"), "Close", "view.close").id());
                got[2] = Some(ui.input(c).label("Third").id());
            });
            out.set(got);
            Ok(())
        });
        let i = docs
            .open(&mut e, "form", Args::new(), at(400.0, 300.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let want = ids.get().map(|b| b.expect("a block"));
        let mut seen = Vec::new();
        for _ in 0..4 {
            assert_eq!(docs.key(b2, &mut e, 1, key(Named::Tab)), Handled::Yes);
            seen.push(docs.focused(1));
        }
        assert_eq!(
            seen,
            vec![Some(want[0]), Some(want[1]), Some(want[2]), Some(want[0])]
        );
    })
    .unwrap();
}

/// An overlay keeps the pointer and Tab inside it, and gives back the focus it took when it closes.
#[test]
fn an_overlay_keeps_tab_and_pointer_and_gives_the_focus_back() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let ids = Rc::new(Cell::new([None::<BlockId>; 2]));
        let out = ids.clone();
        let mut docs = Documents::new();
        docs.register("under", move |ui, _| {
            let a = ui.state("a", String::new());
            ui.column(|ui| {
                let mut got = out.get();
                got[0] = Some(ui.input(a).label("Under").id());
                out.set(got);
            });
            Ok(())
        });
        let out = ids.clone();
        docs.register("over", move |ui, _| {
            let a = ui.state("a", String::new());
            ui.column(|ui| {
                let mut got = out.get();
                got[1] = Some(ui.input(a).label("Over").id());
                out.set(got);
            });
            Ok(())
        });
        let under = docs
            .open(&mut e, "under", Args::new(), at(400.0, 300.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[under]);
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Tab)), Handled::Yes);
        let taken = docs.focused(1);
        let over = docs
            .open(&mut e, "over", Args::new(), at(100.0, 50.0))
            .expect("open");
        docs.open_overlay(1, over);
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[under, over]);
        let [_, inner] = ids.get();
        for _ in 0..2 {
            docs.key(b2, &mut e, 1, key(Named::Tab));
            assert_eq!(docs.focused(1), inner, "Tab stays in the overlay");
        }
        // a point of the window that only the document under covers: nothing is there while the overlay is open
        assert!(docs.hit(1, (Lp(300.0), Lp(200.0))).is_none());
        docs.close(&mut e, over);
        assert_eq!(docs.focused(1), taken, "the focus comes back");
        assert!(docs.hit(1, (Lp(300.0), Lp(200.0))).is_some());
    })
    .unwrap();
}

/// Proves: a second overlay stands on the first one: it has the pointer and the keys, its end gives them back to the first
/// one, and the end of the first one under it leaves it the keys, which go back to the window at its own end.
#[test]
fn an_overlay_over_an_overlay_leaves_it_open() {
    saman::entry(|b2| {
        for lower_first in [false, true] {
            let (_sb, mut e) = engine();
            let mut w = win("dark");
            let mut docs = Documents::new();
            for name in ["under", "layer", "menu"] {
                docs.register(name, move |ui, _| {
                    let a = ui.state("a", String::new());
                    ui.column(|ui| {
                        ui.input(a).label(name).autofocus();
                    });
                    Ok(())
                });
            }
            let mut open = |docs: &mut Documents, name: &str, size: f32| {
                docs.open(&mut e, name, Args::new(), at(size, size))
                    .expect("open")
            };
            let under = open(&mut docs, "under", 400.0);
            let layer = open(&mut docs, "layer", 200.0);
            let menu = open(&mut docs, "menu", 50.0);
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[under]);
            let first = docs.focused(1);
            docs.open_overlay(1, layer);
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[under, layer]);
            let second = docs.focused(1);
            assert_ne!(first, second);
            docs.open_overlay(1, menu);
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[under, layer, menu]);
            let third = docs.focused(1);
            assert_ne!(second, third);
            let beside = (Lp(100.0), Lp(100.0));
            assert!(docs.hit(1, beside).is_none());
            if lower_first {
                docs.close(&mut e, layer);
                assert_eq!(docs.focused(1), third);
                docs.close(&mut e, menu);
            } else {
                docs.close(&mut e, menu);
                assert_eq!(docs.focused(1), second);
                docs.close(&mut e, layer);
            }
            assert_eq!(docs.focused(1), first);
            assert!(docs.hit(1, beside).is_some());
        }
    })
    .unwrap();
}

/// A list that a command sent the keys to gets them when it is in the overlay; one under the overlay waits for its end.
#[test]
fn a_list_in_an_overlay_gets_the_keys_that_a_command_sent_it() {
    saman::entry(|b2| {
        for wanted in ["over", "under"] {
            let (_sb, mut e) = engine();
            let mut w = win("dark");
            let (l, _) = files(&mut e, 2);
            let mut docs = Documents::new();
            let ids = Rc::new(Cell::new([None::<BlockId>; 2]));
            for (n, name) in ["under", "over"].into_iter().enumerate() {
                let out = ids.clone();
                docs.register(name, move |ui, a| {
                    let l = a.list::<File>(0)?;
                    let mut rows = ui.list(l, |ui, f| {
                        ui.text(move |r| f.name(r).to_string());
                    });
                    let mut got = out.get();
                    got[n] = Some(rows.group(name).id());
                    out.set(got);
                    Ok(())
                });
            }
            let args = || Args::new().with_list(l);
            let under = docs.open(&mut e, "under", args(), at(400.0, 300.0));
            let under = under.expect("open");
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[under]);
            let over = docs.open(&mut e, "over", args(), at(100.0, 50.0));
            let over = over.expect("open");
            docs.open_overlay(1, over);
            docs.want_list(1, wanted);
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[under, over]);
            let [below, above] = ids.get();
            if wanted == "over" {
                assert_eq!(docs.focused(1), above);
            } else {
                assert_ne!(docs.focused(1), below, "the keys left the overlay");
                docs.close(&mut e, over);
                frame(b2, &mut docs, &mut e, &mut w, 1.0, &[under]);
                assert_eq!(docs.focused(1), below);
            }
        }
    })
    .unwrap();
}

/// The plan's `focus_is_File_selects_a_binding`, in snake case (rustc's `non_snake_case`).
#[test]
fn focus_is_file_selects_a_binding() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let objs = (
            file(&mut e, "a.rs"),
            file(&mut e, "b.rs"),
            folder(&mut e, "x"),
            folder(&mut e, "y"),
        );
        let (mut docs, calls) = docs_with_spies(false);
        let mut k = Keymap::new();
        k.bind("ctrl+o", "file.open", "focus == File")
            .expect("bind");
        docs.set_keymap(k);
        let (i, shows) = shelf(&mut docs, &mut e, objs);
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        // on a folder the binding does not hold
        assert!(docs.set_focus(1, shows[2]), "a folder takes no focus");
        assert_eq!(docs.key(b, &mut e, 1, KeyEvent::ctrl('o')), Handled::No);
        assert!(calls.borrow().is_empty());
        // on a file it runs with the file
        assert!(docs.set_focus(1, shows[0]), "a file takes no focus");
        assert_eq!(docs.key(b, &mut e, 1, KeyEvent::ctrl('o')), Handled::Yes);
        assert_eq!(
            *calls.borrow(),
            vec![("file.open".to_string(), vec![objs.0.erase()])]
        );
    })
    .unwrap();
}

/// Press on FROM, move past the threshold onto TO.
fn drag_onto(docs: &mut Documents, e: &mut Engine, from: (Lp, Lp), to: (Lp, Lp)) {
    docs.pointer(
        e,
        PointerEv::Down {
            window: 1,
            at: from,
            button: Button::Primary,
        },
    );
    docs.pointer(
        e,
        PointerEv::Move {
            window: 1,
            at: (Lp(from.0.0 + 10.0), from.1),
        },
    );
    docs.pointer(e, PointerEv::Move { window: 1, at: to });
}

#[test]
fn a_drag_lights_only_targets_with_a_command() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let objs = (
            file(&mut e, "a.rs"),
            file(&mut e, "b.rs"),
            folder(&mut e, "x"),
            folder(&mut e, "y"),
        );
        let (mut docs, calls) = docs_with_spies(false);
        let (i, shows) = shelf(&mut docs, &mut e, objs);
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (from, to) = (centre(&docs, shows[0]), centre(&docs, shows[2]));
        drag_onto(&mut docs, &mut e, from, to);
        assert_eq!(
            docs.drag().map(|d| (d.ty, d.obj)),
            Some(("File", objs.0.erase()))
        );
        // folders have `file.move` for (File, Folder); files have commands, but none taking a File
        let mut lit = docs.lit().to_vec();
        lit.sort();
        let mut want = vec![shows[2], shows[3]];
        want.sort();
        assert_eq!(lit, want);
        docs.pointer(
            &mut e,
            PointerEv::Up {
                window: 1,
                at: to,
                button: Button::Primary,
            },
        );
        assert_eq!(
            *calls.borrow(),
            vec![(
                "file.move".to_string(),
                vec![objs.0.erase(), objs.2.erase()]
            )]
        );
        assert!(docs.lit().is_empty(), "the targets stay lit after the drop");
    })
    .unwrap();
}

#[test]
fn a_drop_with_two_commands_offers_both() {
    saman::entry(|b| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let objs = (
            file(&mut e, "a.rs"),
            file(&mut e, "b.rs"),
            folder(&mut e, "x"),
            folder(&mut e, "y"),
        );
        let (mut docs, calls) = docs_with_spies(true);
        let (i, shows) = shelf(&mut docs, &mut e, objs);
        frame(b, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (from, to) = (centre(&docs, shows[1]), centre(&docs, shows[3]));
        drag_onto(&mut docs, &mut e, from, to);
        let got = docs.pointer(
            &mut e,
            PointerEv::Up {
                window: 1,
                at: to,
                button: Button::Primary,
            },
        );
        assert!(
            calls.borrow().is_empty(),
            "a drop with two commands ran one"
        );
        let offer = Offer {
            commands: vec![CommandId::from("file.copy"), CommandId::from("file.move")],
            args: vec![objs.1.erase(), objs.3.erase()],
        };
        assert_eq!(got, Handled::Offers(offer));
    })
    .unwrap();
}

#[test]
fn field_preedit_never_writes_state_until_commit() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let field = Rc::new(Cell::new(None::<(BlockId, tafl::State<String>)>));
        let out = field.clone();
        let mut docs = Documents::new();
        docs.register("field", move |ui, _| {
            let q = ui.state("q", String::new());
            let b = ui.input(q).label("Query").id();
            out.set(Some((b, q)));
            Ok(())
        });
        let i = docs
            .open(&mut e, "field", Args::new(), at(400.0, 100.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (b, q) = field.get().expect("the field");
        assert!(docs.set_focus(1, b), "the field takes no focus");
        assert_eq!(
            docs.text_input(
                b2,
                &mut e,
                1,
                TextEv::Preedit {
                    text: "ka".into(),
                    cursor: (2, 2),
                }
            ),
            Handled::Yes
        );
        assert_eq!(e.peek(q), "", "the preedit reached the state");
        assert_eq!(docs.preedit(b), Some("ka"));
        assert_eq!(
            docs.text_input(b2, &mut e, 1, TextEv::Commit("\u{304b}".into())),
            Handled::Yes
        );
        assert_eq!(e.peek(q), "\u{304b}");
        assert_eq!(docs.preedit(b), None);
        assert_eq!(
            docs.text_input(b2, &mut e, 1, TextEv::Commit("x".into())),
            Handled::Yes
        );
        assert_eq!(
            docs.text_input(
                b2,
                &mut e,
                1,
                TextEv::DeleteSurrounding {
                    before: 1,
                    after: 0
                }
            ),
            Handled::Yes
        );
        assert_eq!(e.peek(q), "\u{304b}");
    })
    .unwrap();
}

/// A document of one or two lists of L (the second in the same group when GROUPED); the list blocks.
fn lists(docs: &mut Documents, two: bool) -> Rc<RefCell<Vec<BlockId>>> {
    let ids = Rc::new(RefCell::new(Vec::new()));
    let out = ids.clone();
    docs.register("lists", move |ui, a| {
        let l = a.list::<File>(0)?;
        let mut got = Vec::new();
        for _ in 0..if two { 2 } else { 1 } {
            let b = ui
                .list(l, |ui, f| {
                    ui.show(f);
                })
                .group("files")
                .max_rows(10)
                .id();
            got.push(b);
        }
        *out.borrow_mut() = got;
        Ok(())
    });
    ids
}

#[test]
fn list_navigation_needs_no_frame_round_trip() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 10);
        let mut docs = Documents::new();
        docs.present::<File>();
        let ids = lists(&mut docs, false);
        let i = docs
            .open(&mut e, "lists", Args::new().with_list(l), at(400.0, 400.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let b = ids.borrow()[0];
        assert!(docs.set_focus(1, b), "the list takes no focus");
        docs.select(b, objs[0].key());
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Down)), Handled::Yes);
        // no frame in between: the selection moved inside the event
        assert_eq!(docs.selection(&mut e, b), Some(objs[1].key()));
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::End)), Handled::Yes);
        assert_eq!(docs.selection(&mut e, b), Some(objs[9].key()));
    })
    .unwrap();
}

#[test]
fn a_selection_survives_a_resync_by_id() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 10);
        let mut docs = Documents::new();
        docs.present::<File>();
        let ids = lists(&mut docs, false);
        let i = docs
            .open(&mut e, "lists", Args::new().with_list(l), at(400.0, 400.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let b = ids.borrow()[0];
        docs.select(b, objs[4].key());
        // a resync: the list is reset and filled again with the same objects, in another order
        e.write(Origin::Model, |wr| {
            l.splice(wr, Splice::Reset { total: 0, epoch: 1 });
            let items = objs.iter().rev().map(|o| o.model_ref()).collect();
            l.splice(wr, Splice::Insert { after: None, items });
        });
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(docs.selection(&mut e, b), Some(objs[4].key()));
        // an item that left the list is selected no more
        e.write(Origin::Model, |wr| {
            l.splice(
                wr,
                Splice::Remove {
                    keys: vec![objs[4].key()],
                },
            )
        });
        assert_eq!(docs.selection(&mut e, b), None);
    })
    .unwrap();
}

// Proves: a row that is revealed before the first frame of its list moves the list only when it is out of view, and then it
// shows whole at the bottom.
#[test]
fn a_row_that_is_revealed_before_the_first_frame_is_in_view_and_moves_no_more_than_it_must() {
    saman::entry(|b2| {
        for (row, first) in [(0, true), (3, true), (9, true), (30, false), (49, false)] {
            let (_sb, mut e) = engine();
            let mut w = win("dark");
            let (l, objs) = files(&mut e, 50);
            let mut docs = Documents::new();
            docs.present::<File>();
            let ids = lists(&mut docs, false);
            let i = docs
                .open(&mut e, "lists", Args::new().with_list(l), at(400.0, 800.0))
                .expect("open");
            let b = ids.borrow()[0];
            docs.select(b, objs[row].key());
            docs.reveal_selection(&mut e, 1, "files");
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
            let list = docs.placed(b).expect("the list").rect;
            let of = |n: usize| {
                let row = docs.item_block(b, objs[n].key())?;
                Some(docs.placed(row)?.rect)
            };
            let it = of(row).expect("the row");
            let (top, end) = (it.y.0 - list.y.0, it.y.0 + it.h.0 - list.y.0 - list.h.0);
            assert!(
                top > -0.5 && end < 0.5,
                "row {row} is cut: {it:?} in {list:?}"
            );
            if first {
                let y = of(0).expect("the first row").y.0;
                assert!((y - list.y.0).abs() < 0.5, "row {row} moved the list");
            } else {
                assert!(end.abs() < 0.5, "row {row} is not at the bottom: {end}");
            }
        }
    })
    .unwrap();
}

#[test]
fn a_group_shares_one_selection() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 10);
        let mut docs = Documents::new();
        docs.present::<File>();
        let ids = lists(&mut docs, true);
        let i = docs
            .open(&mut e, "lists", Args::new().with_list(l), at(400.0, 800.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (a, b) = (ids.borrow()[0], ids.borrow()[1]);
        docs.select(a, objs[2].key());
        assert_eq!(docs.selection(&mut e, b), Some(objs[2].key()));
        docs.select(b, objs[7].key());
        assert_eq!(docs.selection(&mut e, a), Some(objs[7].key()));
    })
    .unwrap();
}

/// The rectangles of the quads filled with FILL, and of the rings in RING, in a frame's content layer.
fn marks(
    commits: &[glitnir::layer::LayerCommit],
    fill: u32,
    ring: u32,
) -> (Vec<glitnir::geom::Rect>, Vec<glitnir::geom::Rect>) {
    let prims = content_prims(commits);
    let quads = prims
        .iter()
        .filter_map(|p| match p {
            glitnir::prim::Prim::Quad { rect, fill: f, .. } if *f == fill => Some(*rect),
            _ => None,
        })
        .collect();
    let rings = prims
        .iter()
        .filter_map(|p| match p {
            glitnir::prim::Prim::Ring { rect, argb, .. } if *argb == ring => Some(*rect),
            _ => None,
        })
        .collect();
    (quads, rings)
}

#[test]
fn the_selected_row_of_a_list_has_a_surface_and_the_focus_ring_only_while_the_list_has_the_focus() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 10);
        let mut docs = Documents::new();
        docs.present::<File>();
        let ids = lists(&mut docs, false);
        let i = docs
            .open(&mut e, "lists", Args::new().with_list(l), at(400.0, 400.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let b = ids.borrow()[0];
        docs.select(b, objs[2].key());
        let sel = w.theme.colour(mot::Token::Sel).to_argb();
        let quiet = w.theme.colour(mot::Token::SelQuiet).to_argb();
        let focus = w.theme.colour(mot::Token::Focus).to_argb();
        // no focus: the row has the quiet surface and no ring
        let c = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (q, r) = marks(&c, quiet, focus);
        assert_eq!(q.len(), 1, "the selected row has no quiet surface: {q:?}");
        assert!(r.is_empty(), "a ring without the focus: {r:?}");
        // the list has the focus: the selection surface and the ring, on the same row
        assert!(docs.set_focus(1, b));
        let c = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (q, r) = marks(&c, sel, focus);
        assert_eq!(q.len(), 1, "the selected row has no surface: {q:?}");
        assert_eq!(r, q, "the ring is not on the selected row");
    })
    .unwrap();
}

#[test]
fn an_item_with_a_heading_has_its_selection_on_its_row_and_a_click_on_the_heading_selects_nothing()
{
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 3);
        let mut docs = Documents::new();
        let blocks = Rc::new(RefCell::new(Vec::<BlockId>::new()));
        let out = blocks.clone();
        docs.register("list", move |ui, a| {
            let l = a.list::<File>(0)?;
            let parts = out.clone();
            let rows = ui.list(l, move |ui, f| {
                parts.borrow_mut().push(ui.label("Today").id());
                let mut row = ui.item_row(
                    move |r| f.name(r).to_string(),
                    move |ui| {
                        ui.label("Rename").press("file.rename", Some(f.erase()));
                    },
                );
                let row = row.width(mynd::Size::Fill(1.0));
                let row = row.press("file.open", Some(f.erase())).id();
                parts.borrow_mut().push(row);
            });
            out.borrow_mut().push(rows.id());
            Ok(())
        });
        let i = docs
            .open(&mut e, "list", Args::new().with_list(l), at(400.0, 400.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        // the list, then the heading and the row of each item
        let ids = blocks.borrow().clone();
        let (list, heading, row) = (ids[0], ids[3], ids[4]);
        let on_heading = centre(&docs, heading);
        docs.click_focus(&mut e, 1, on_heading);
        let now = docs.selection(&mut e, list);
        assert_eq!(now, None, "a heading was selected");
        let on_row = centre(&docs, row);
        assert!(docs.click_focus(&mut e, 1, on_row));
        assert_eq!(docs.selection(&mut e, list), Some(objs[1].key()));
        let sel = w.theme.colour(mot::Token::Sel).to_argb();
        let focus = w.theme.colour(mot::Token::Focus).to_argb();
        let c = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (q, _) = marks(&c, sel, focus);
        let at = docs.placed(row).expect("placed").rect;
        assert_eq!(
            q,
            vec![at.to_px(&common::scale(1.0))],
            "the selection is not on the row"
        );
        docs.walk_focus(1, false);
        assert_eq!(docs.focused(1), Some(list), "Tab stops at a row or in one");
    })
    .unwrap();
}

#[test]
fn a_click_on_a_field_in_a_row_gives_it_the_keys_and_a_click_beside_it_gives_them_to_the_list() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 3);
        let mut docs = Documents::new();
        let blocks = Rc::new(RefCell::new(Vec::<BlockId>::new()));
        let out = blocks.clone();
        docs.register("form", move |ui, a| {
            let l = a.list::<File>(0)?;
            let parts = out.clone();
            let rows = ui.list(l, move |ui, _| {
                ui.row(|ui| {
                    parts.borrow_mut().push(ui.label("Name").id());
                    let value = ui.state("value", "one".to_string());
                    parts
                        .borrow_mut()
                        .push(ui.input(value).width(Lp(120.0)).id());
                })
                .width(mynd::Size::Fill(1.0));
            });
            out.borrow_mut().push(rows.id());
            Ok(())
        });
        let i = docs
            .open(&mut e, "form", Args::new().with_list(l), at(400.0, 400.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        // the list, then the name and the field of each item
        let ids = blocks.borrow().clone();
        let (list, name, field) = (ids[0], ids[3], ids[4]);
        let on_field = centre(&docs, field);
        assert_eq!(docs.press_field(&e, 1, on_field, 1, false), Some(field));
        docs.click_focus(&mut e, 1, on_field);
        assert_eq!(docs.focused(1), Some(field), "the release took the keys");
        assert_eq!(docs.selection(&mut e, list), Some(objs[1].key()));
        let beside = centre(&docs, name);
        docs.click_focus(&mut e, 1, beside);
        assert_eq!(docs.focused(1), Some(list), "the field kept the keys");
    })
    .unwrap();
}

#[test]
fn an_input_in_a_group_drives_the_groups_list_and_enter_runs_the_selected_rows_default() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 10);
        let (mut docs, calls) = docs_with_spies(false);
        let blocks = Rc::new(Cell::new(None::<(BlockId, BlockId)>));
        let out = blocks.clone();
        docs.register("palette", move |ui, a| {
            let l = a.list::<File>(0)?;
            ui.column(|ui| {
                let q = ui.state("q", String::new());
                let input = ui.input(q).group("pal").id();
                let list = ui
                    .list(l, |ui, f| {
                        ui.show(f);
                    })
                    .group("pal")
                    .max_rows(10)
                    .id();
                out.set(Some((input, list)));
            });
            Ok(())
        });
        let i = docs
            .open(
                &mut e,
                "palette",
                Args::new().with_list(l),
                at(400.0, 400.0),
            )
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (input, list) = blocks.get().expect("the blocks");
        assert!(docs.set_focus(1, input));
        // the focus stays in the field; Down and Up move the list's selection
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Down)), Handled::Yes);
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Down)), Handled::Yes);
        assert_eq!(docs.selection(&mut e, list), Some(objs[2].key()));
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Up)), Handled::Yes);
        assert_eq!(docs.selection(&mut e, list), Some(objs[1].key()));
        assert_eq!(docs.focused(1), Some(input), "the focus left the field");
        // Enter runs the selected row's default command on its object
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Down)), Handled::Yes);
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Enter)), Handled::Yes);
        let seen: Vec<(String, Vec<AnyObj>)> = calls.borrow().clone();
        assert_eq!(seen, vec![("file.open".to_string(), vec![objs[2].erase()])]);
    })
    .unwrap();
}

#[test]
fn a_list_that_has_the_focus_with_no_selection_shows_its_first_row_selected_and_a_focused_field_has_the_ring()
 {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, _objs) = files(&mut e, 10);
        let (mut docs, _calls) = docs_with_spies(false);
        let blocks = Rc::new(Cell::new(None::<BlockId>));
        let out = blocks.clone();
        docs.register("palette", move |ui, a| {
            let l = a.list::<File>(0)?;
            ui.column(|ui| {
                let q = ui.state("q", String::new());
                out.set(Some(ui.input(q).group("pal").id()));
                ui.list(l, |ui, f| {
                    ui.show(f);
                })
                .group("pal")
                .max_rows(10);
            });
            Ok(())
        });
        let i = docs
            .open(
                &mut e,
                "palette",
                Args::new().with_list(l),
                at(400.0, 400.0),
            )
            .expect("open");
        let sel = w.theme.colour(mot::Token::Sel).to_argb();
        let focus = w.theme.colour(mot::Token::Focus).to_argb();
        // no focus: no selected row and no ring
        let c = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (q, r) = marks(&c, sel, focus);
        assert!(
            q.is_empty() && r.is_empty(),
            "marks without the focus: {q:?} {r:?}"
        );
        // the field has the focus, and nothing is selected: the first row is, as Enter would run it, and the field has its ring
        assert!(docs.set_focus(1, blocks.get().expect("the field")));
        let c = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (q, r) = marks(&c, sel, focus);
        assert_eq!(q.len(), 1, "the first row has no selection surface: {q:?}");
        assert_eq!(r.len(), 2, "the row's ring and the field's ring: {r:?}");
        assert!(r.contains(&q[0]), "the ring is not on the first row");
    })
    .unwrap();
}

#[test]
fn an_autofocus_block_takes_the_focus_of_a_window_that_has_none_and_never_takes_it_back() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("actions", |ui, _| {
            ui.column(|ui| {
                ui.row(|ui| {
                    ui.label("Open");
                })
                .press("x.open", None);
                ui.row(|ui| {
                    ui.label("Other");
                })
                .press("x.other", None)
                .autofocus();
            });
            Ok(())
        });
        let i = docs
            .open(&mut e, "actions", Args::new(), at(400.0, 200.0))
            .expect("open");
        let first = |docs: &Documents| docs.focus_press(1).map(|(id, _)| id.to_string());
        assert_eq!(first(&docs), None);
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(first(&docs).as_deref(), Some("x.other"));
        // Tab moves it; a later frame leaves it where it went
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Tab)), Handled::Yes);
        let moved = first(&docs);
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert_eq!(first(&docs), moved);
    })
    .unwrap();
}

/// Proves: after a list is built again the focus is on the block that runs the same command, else on the arm's
/// `autofocus` block, else nowhere, and a lost focus is not taken by a later frame.
#[test]
fn after_a_rebuild_the_focus_is_on_the_same_block_or_nowhere() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let slab = e.slab(InstanceKey {
            doc: "test".into(),
            path: Vec::<u32>::new().into(),
        });
        // 0: three rows; 1: the same three; 2: without the third; 3: with an asking row in its place
        let n = e.state(slab, 0u32);
        docs.register("strip", move |ui, _| {
            ui.switch(
                move |r| n.get(r),
                |ui, n| {
                    let n = *n;
                    ui.column(move |ui| {
                        for cmd in ["x.one", "x.two"] {
                            ui.row(|ui| {
                                ui.label(cmd);
                            })
                            .press(cmd, None);
                        }
                        if n < 2 {
                            ui.row(|ui| {
                                ui.label("x.three");
                            })
                            .press("x.three", None);
                        }
                        if n == 3 {
                            ui.row(|ui| {
                                ui.label("x.ask");
                            })
                            .press("x.ask", None)
                            .autofocus();
                        }
                    });
                },
            );
            Ok(())
        });
        let i = docs
            .open(&mut e, "strip", Args::new(), at(400.0, 200.0))
            .expect("open");
        let on = |docs: &Documents| docs.focus_press(1).map(|(id, _)| id.to_string());
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        for _ in 0..3 {
            assert_eq!(docs.key(b2, &mut e, 1, key(Named::Tab)), Handled::Yes);
        }
        assert_eq!(on(&docs).as_deref(), Some("x.three"));
        for (value, want) in [(1, Some("x.three")), (2, None), (0, None)] {
            e.write(Origin::User, |wr| n.set(wr, value));
            docs.sync(&mut e);
            frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
            assert_eq!(on(&docs).as_deref(), want, "arm {value}");
        }
        // the focused row goes, and the new arm asks with an `autofocus` block
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Tab)), Handled::Yes);
        while on(&docs).as_deref() != Some("x.three") {
            assert_eq!(docs.key(b2, &mut e, 1, key(Named::Tab)), Handled::Yes);
        }
        e.write(Origin::User, |wr| n.set(wr, 3));
        docs.sync(&mut e);
        assert_eq!(on(&docs).as_deref(), Some("x.ask"));
    })
    .unwrap();
}

/// Proves: each arrow between a given and a chosen focus, with two windows. A given focus follows `autofocus` also when
/// its old block is still there; Tab, a click, Enter and a typed character make it chosen; a chosen one whose block goes
/// is given again where the new arm asks.
#[test]
fn a_given_focus_follows_autofocus_and_a_chosen_one_stays() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let slab = e.slab(InstanceKey {
            doc: "test".into(),
            path: Vec::<u32>::new().into(),
        });
        // the rows that ask with `autofocus`: 0: a; 1: c; 2: a, and c too; 3: c, and b is gone
        let n = e.state(slab, 0u32);
        docs.register("strip", move |ui, _| {
            ui.switch(
                move |r| n.get(r),
                |ui, n| {
                    let n = *n;
                    ui.column(move |ui| {
                        for cmd in ["x.a", "x.b", "x.c"] {
                            if n == 3 && cmd == "x.b" {
                                continue;
                            }
                            let mut row = ui.row(|ui| {
                                ui.label(cmd);
                            });
                            row.press(cmd, None);
                            let asks = match n {
                                0 => cmd == "x.a",
                                2 => cmd == "x.a" || cmd == "x.c",
                                _ => cmd == "x.c",
                            };
                            if asks {
                                row.autofocus();
                            }
                        }
                    });
                },
            );
            Ok(())
        });
        let mut roots = Vec::new();
        for window in [1, 2] {
            let mut place = at(400.0, 200.0);
            place.window = window;
            roots.push(
                docs.open(&mut e, "strip", Args::new(), place)
                    .expect("open"),
            );
        }
        let on = |docs: &Documents, w: u64| docs.focus_press(w).map(|(id, _)| id.to_string());
        let mut both = |docs: &mut Documents, e: &mut Engine| {
            for window in [1, 2] {
                frame_in(b2, docs, e, &mut w, 1.0, window, &roots);
            }
            (on(docs, 1), on(docs, 2))
        };
        let want = |a: &str, b: &str| (Some(a.to_owned()), Some(b.to_owned()));
        let arm = |e: &mut Engine, v: u32| e.write(Origin::User, |wr| n.set(wr, v));

        // nowhere -> given
        assert_eq!(both(&mut docs, &mut e), want("x.a", "x.a"));
        // given -> chosen, by Tab
        assert_eq!(docs.key(b2, &mut e, 2, key(Named::Tab)), Handled::Yes);
        assert_eq!(both(&mut docs, &mut e), want("x.a", "x.b"));
        // a given one follows `autofocus`, though its block is still there; a chosen one stays
        arm(&mut e, 1);
        assert_eq!(both(&mut docs, &mut e), want("x.c", "x.b"));
        // given -> chosen, by Enter
        docs.key(b2, &mut e, 1, key(Named::Enter));
        arm(&mut e, 0);
        assert_eq!(both(&mut docs, &mut e), want("x.c", "x.b"));
        // given -> chosen, by a click on the block that has the focus
        docs.clear_focus(1);
        assert_eq!(both(&mut docs, &mut e), want("x.a", "x.b"));
        let row = docs.focused(1).expect("the focused row");
        let middle = centre(&docs, row);
        docs.click_focus(&mut e, 1, middle);
        arm(&mut e, 1);
        assert_eq!(both(&mut docs, &mut e), want("x.a", "x.b"));
        // given -> chosen, by a typed character
        docs.clear_focus(1);
        assert_eq!(both(&mut docs, &mut e), want("x.c", "x.b"));
        docs.key(b2, &mut e, 1, KeyEvent::ch('z'));
        arm(&mut e, 0);
        assert_eq!(both(&mut docs, &mut e), want("x.c", "x.b"));
        // chosen -> given, when its block goes and the arm asks; then it follows
        arm(&mut e, 3);
        assert_eq!(both(&mut docs, &mut e), want("x.c", "x.c"));
        arm(&mut e, 0);
        assert_eq!(both(&mut docs, &mut e), want("x.c", "x.a"));
        // a given one stays while an `autofocus` block still puts it there
        docs.clear_focus(1);
        arm(&mut e, 1);
        assert_eq!(both(&mut docs, &mut e), want("x.c", "x.c"));
        arm(&mut e, 2);
        assert_eq!(both(&mut docs, &mut e), want("x.c", "x.c"));
    })
    .unwrap();
}

/// Proves: a chosen focus that is nowhere stays so when an overlay opens and closes: no `autofocus` takes it.
#[test]
fn a_chosen_focus_that_is_nowhere_stays_so_under_an_overlay() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let slab = e.slab(InstanceKey {
            doc: "test".into(),
            path: Vec::<u32>::new().into(),
        });
        let gone = e.state(slab, false);
        docs.register("page", move |ui, _| {
            ui.column(move |ui| {
                ui.row(|ui| {
                    ui.label("first");
                })
                .press("x.first", None)
                .autofocus();
                ui.switch(
                    move |r| gone.get(r),
                    |ui, gone| {
                        if !*gone {
                            ui.row(|ui| {
                                ui.label("second");
                            })
                            .press("x.second", None);
                        }
                    },
                );
            });
            Ok(())
        });
        docs.register("over", move |ui, _| {
            ui.label("over");
            Ok(())
        });
        let page = docs
            .open(&mut e, "page", Args::new(), at(400.0, 200.0))
            .expect("open");
        let mut roots = vec![page];
        frame_in(b2, &mut docs, &mut e, &mut w, 1.0, 1, &roots);
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Tab)), Handled::Yes);
        e.write(Origin::User, |wr| gone.set(wr, true));
        frame_in(b2, &mut docs, &mut e, &mut w, 1.0, 1, &roots);
        assert!(docs.focused(1).is_none(), "its block is gone");
        let over = docs
            .open(&mut e, "over", Args::new(), at(400.0, 200.0))
            .expect("open");
        docs.open_overlay(1, over);
        roots.push(over);
        frame_in(b2, &mut docs, &mut e, &mut w, 1.0, 1, &roots);
        docs.close(&mut e, over);
        roots.pop();
        frame_in(b2, &mut docs, &mut e, &mut w, 1.0, 1, &roots);
        assert!(
            docs.focused(1).is_none(),
            "`autofocus` took a focus of the user"
        );
    })
    .unwrap();
}

/// Proves: the focus that an overlay holds back follows a part that is built again under it, as the focus itself does.
#[test]
fn the_focus_under_an_overlay_follows_a_part_that_is_built_again() {
    saman::entry(|b2| {
        for chosen in [false, true] {
            let (_sb, mut e) = engine();
            let mut w = win("dark");
            let mut docs = Documents::new();
            let slab = e.slab(InstanceKey {
                doc: "test".into(),
                path: Vec::<u32>::new().into(),
            });
            let n = e.state(slab, 0u32);
            docs.register("page", move |ui, _| {
                ui.column(move |ui| {
                    // the first row asks only after the change: at first the third row has the focus
                    ui.switch(
                        move |r| n.get(r),
                        |ui, n| {
                            let mut row = ui.row(|ui| {
                                ui.label("first");
                            });
                            row.press("x.first", None);
                            if *n > 0 {
                                row.autofocus();
                            }
                        },
                    );
                    ui.switch(
                        move |r| n.get(r),
                        |ui, _| {
                            ui.row(|ui| {
                                ui.label("third");
                            })
                            .press("x.third", None)
                            .autofocus();
                        },
                    );
                });
                Ok(())
            });
            docs.register("over", move |ui, _| {
                ui.label("over");
                Ok(())
            });
            let page = docs
                .open(&mut e, "page", Args::new(), at(400.0, 200.0))
                .expect("open");
            let mut roots = vec![page];
            frame_in(b2, &mut docs, &mut e, &mut w, 1.0, 1, &roots);
            if chosen {
                // round the two rows, back to the third
                assert_eq!(docs.key(b2, &mut e, 1, key(Named::Tab)), Handled::Yes);
                assert_eq!(docs.key(b2, &mut e, 1, key(Named::Tab)), Handled::Yes);
            }
            let over = docs
                .open(&mut e, "over", Args::new(), at(400.0, 200.0))
                .expect("open");
            docs.open_overlay(1, over);
            roots.push(over);
            frame_in(b2, &mut docs, &mut e, &mut w, 1.0, 1, &roots);
            e.write(Origin::User, |wr| n.set(wr, 1));
            frame_in(b2, &mut docs, &mut e, &mut w, 1.0, 1, &roots);
            docs.close(&mut e, over);
            roots.pop();
            frame_in(b2, &mut docs, &mut e, &mut w, 1.0, 1, &roots);
            let on = docs.focus_press(1).map(|(id, _)| id.to_string());
            assert_eq!(on.as_deref(), Some("x.third"), "chosen: {chosen}");
        }
    })
    .unwrap();
}

/// Proves: `autofocus` lands on the first block inside it that does something with Enter, and on a `show` block only
/// when nothing inside does.
#[test]
fn autofocus_lands_on_what_enter_runs_before_the_block_that_only_shows() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (mut docs, _calls) = docs_with_spies(false);
        let (_, objs) = files(&mut e, 1);
        let it = objs[0];
        for (name, with_row) in [("with", true), ("without", false)] {
            docs.register(name, move |ui, _| {
                ui.column(|ui| {
                    ui.show(it);
                    if with_row {
                        ui.row(|ui| {
                            ui.label("Open");
                        })
                        .press("x.open", None);
                    }
                })
                .autofocus();
                Ok(())
            });
        }
        for (window, name, want) in [(1, "with", Some("x.open")), (2, "without", None)] {
            let mut place = at(400.0, 200.0);
            place.window = window;
            let i = docs.open(&mut e, name, Args::new(), place).expect("open");
            frame_in(b2, &mut docs, &mut e, &mut w, 1.0, window, &[i]);
            assert!(docs.focused(window).is_some(), "{name}: no focus");
            let got = docs.focus_press(window).map(|(id, _)| id.to_string());
            assert_eq!(got.as_deref(), want, "{name}");
        }
    })
    .unwrap();
}

#[test]
fn a_focused_press_row_has_the_focus_ring_and_enter_names_its_command() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        docs.register("actions", |ui, _| {
            ui.column(|ui| {
                ui.row(|ui| {
                    ui.label("Open");
                })
                .press("x.open", None);
                ui.row(|ui| {
                    ui.label("Other");
                })
                .press("x.other", None);
            });
            Ok(())
        });
        let i = docs
            .open(&mut e, "actions", Args::new(), at(400.0, 200.0))
            .expect("open");
        let focus = w.theme.colour(mot::Token::Focus).to_argb();
        let sel = w.theme.colour(mot::Token::Sel).to_argb();
        let c = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        assert!(marks(&c, sel, focus).1.is_empty(), "a ring with no focus");
        assert_eq!(docs.focus_press(1), None);
        // Tab walks onto the first row: it is the one a key runs
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Tab)), Handled::Yes);
        let c = frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let (q, r) = marks(&c, sel, focus);
        assert_eq!(
            (q.len(), r.len()),
            (1, 1),
            "the focused row has no ring: {q:?} {r:?}"
        );
        assert_eq!(
            docs.focus_press(1).map(|(id, arg)| (id.to_string(), arg)),
            Some(("x.open".to_string(), None))
        );
        // the next Tab: the other row
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Tab)), Handled::Yes);
        assert_eq!(
            docs.focus_press(1).map(|(id, _)| id.to_string()),
            Some("x.other".to_string())
        );
    })
    .unwrap();
}

#[test]
fn an_arrow_from_a_row_that_has_the_focus_moves_the_lists_one_selection() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 10);
        let mut docs = Documents::new();
        docs.present::<File>();
        let ids = lists(&mut docs, false);
        let i = docs
            .open(&mut e, "lists", Args::new().with_list(l), at(400.0, 400.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let list = ids.borrow()[0];
        // Tab stands on the third row
        let row = docs
            .item_block(list, objs[2].key())
            .expect("the row is built");
        let stop = docs.find(row, "show").first().copied().unwrap_or(row);
        assert!(
            docs.set_focus(1, row) || docs.set_focus(1, stop),
            "no row takes the focus"
        );
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Down)), Handled::Yes);
        assert_eq!(docs.selection(&mut e, list), Some(objs[3].key()));
        assert_eq!(
            docs.focused(1),
            Some(list),
            "one current row: the list has the focus"
        );
    })
    .unwrap();
}

#[test]
fn the_first_down_moves_on_from_the_row_that_is_drawn_as_selected() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 10);
        let mut docs = Documents::new();
        docs.present::<File>();
        let ids = lists(&mut docs, false);
        let i = docs
            .open(&mut e, "lists", Args::new().with_list(l), at(400.0, 400.0))
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let list = ids.borrow()[0];
        assert!(docs.set_focus(1, list));
        assert_eq!(docs.key(b2, &mut e, 1, key(Named::Down)), Handled::Yes);
        assert_eq!(docs.selection(&mut e, list), Some(objs[1].key()));
    })
    .unwrap();
}

#[test]
fn a_focused_plain_field_has_a_caret_and_a_ring() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let mut docs = Documents::new();
        let field = Rc::new(Cell::new(None::<BlockId>));
        let out = field.clone();
        docs.register("one", move |ui, _| {
            let q = ui.state("q", "abc".to_owned());
            out.set(Some(ui.input(q).plain().id()));
            Ok(())
        });
        let i = docs
            .open(&mut e, "one", Args::new(), at(400.0, 100.0))
            .expect("open");
        let focus = w.theme.colour(mot::Token::Focus).to_argb();
        let marks_of = |c: &[glitnir::prim::Prim]| {
            let carets = c
                .iter()
                .filter(|p| {
                    matches!(p, glitnir::prim::Prim::Quad { rect, .. } if rect.w <= 2 && rect.h >= 10)
                })
                .count();
            let rings = c
                .iter()
                .filter(|p| matches!(p, glitnir::prim::Prim::Ring { argb, .. } if *argb == focus))
                .count();
            (carets, rings)
        };
        let before = content_prims(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
        assert_eq!(marks_of(&before), (0, 0), "no focus, no caret");
        assert!(docs.set_focus(1, field.get().expect("the field")));
        let after = content_prims(&frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]));
        assert_eq!(marks_of(&after), (1, 1), "{after:?}");
    })
    .unwrap();
}

/// Of COMMITS: the underlines (quads 1 px high in the text's colour) and the caret's left edge (a quad 1 px wide).
fn underlines_and_caret(
    commits: &[glitnir::layer::LayerCommit],
    ink: u32,
) -> (Vec<glitnir::geom::Rect>, Option<i32>) {
    let mut lines = Vec::new();
    let mut caret = None;
    for p in content_prims(commits) {
        if let glitnir::prim::Prim::Quad { rect, fill, .. } = p
            && fill == ink
        {
            if rect.h == 1 && rect.w > 1 {
                lines.push(rect);
            } else if rect.w == 1 {
                caret = Some(rect.x);
            }
        }
    }
    (lines, caret)
}

#[test]
fn a_field_shows_the_composed_text_underlined_with_the_caret_after_it_in_its_own_window() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let fields = Rc::new(RefCell::new(Vec::new()));
        let out = fields.clone();
        let mut docs = Documents::new();
        docs.register("field", move |ui, _| {
            let q = ui.state("q", String::from("ab"));
            out.borrow_mut().push(ui.input(q).label("Query").id());
            Ok(())
        });
        let ink = w.theme.colour(mot::Token::Fg).to_argb();
        let wide = |w: &mut common::Win, text: &str| {
            w.cache
                .get(
                    b2,
                    &w.fonts,
                    stafr::Role::Ui,
                    text,
                    None,
                    &common::scale(1.0),
                )
                .width()
        };
        let mut shown = Vec::new();
        for window in [1, 2] {
            let mut place = at(400.0, 100.0);
            place.window = window;
            let i = docs
                .open(&mut e, "field", Args::new(), place)
                .expect("open");
            shown.push(i);
        }
        let draw = |docs: &mut Documents, e: &mut Engine, w: &mut common::Win, window: u64| {
            docs.frame(
                b2,
                mynd::WindowFrame {
                    engine: e,
                    window,
                    scale: common::scale(1.0),
                    fonts: &w.fonts,
                    cache: &mut w.cache,
                    atlases: &mut w.atlases,
                    theme: &w.theme,
                },
                &[shown[usize::try_from(window - 1).expect("a window")]],
            )
            .expect("the frame")
        };
        draw(&mut docs, &mut e, &mut w, 1);
        draw(&mut docs, &mut e, &mut w, 2);
        let block = fields.borrow()[0];
        assert!(docs.set_focus(1, block), "the field takes no focus");
        let plain = draw(&mut docs, &mut e, &mut w, 1);
        let (lines, before) = underlines_and_caret(&plain, ink);
        assert_eq!(lines, [], "an underline with no composed text");
        let before = before.expect("the caret");

        let compose = |text: &str, cursor| TextEv::Preedit {
            text: text.into(),
            cursor,
        };
        docs.text_input(b2, &mut e, 1, compose("cd", (2, 2)));
        let composed = draw(&mut docs, &mut e, &mut w, 1);
        let (lines, caret) = underlines_and_caret(&composed, ink);
        let under = wide(&mut w, "abcd") - wide(&mut w, "ab");
        assert_eq!(
            lines.iter().map(|r| (r.x, r.w)).collect::<Vec<_>>(),
            [(before, under)],
            "the underline is not under the composed text"
        );
        assert_eq!(caret, Some(before + under), "the caret is not after it");
        let other = draw(&mut docs, &mut e, &mut w, 2);
        assert_eq!(underlines_and_caret(&other, ink).0, [], "another window");

        docs.text_input(b2, &mut e, 1, TextEv::Commit("cd".into()));
        let done = draw(&mut docs, &mut e, &mut w, 1);
        assert_eq!(underlines_and_caret(&done, ink).0, [], "after the commit");

        // a composed text longer than the field shows its end, with the caret after it
        docs.text_input(b2, &mut e, 1, compose(&"x".repeat(100), (100, 100)));
        let long = draw(&mut docs, &mut e, &mut w, 1);
        let (lines, caret) = underlines_and_caret(&long, ink);
        let line = lines.first().expect("the underline");
        assert!(
            line.x < before,
            "the start of the text still shows: {line:?}"
        );
        assert_eq!(caret, Some(line.x + line.w), "the end does not show");

        // the caret stands where the input method says it, and none shows when it hides it
        docs.text_input(
            b2,
            &mut e,
            1,
            TextEv::DeleteSurrounding {
                before: 2,
                after: 0,
            },
        );
        docs.text_input(b2, &mut e, 1, compose("cd", (1, 1)));
        let within = draw(&mut docs, &mut e, &mut w, 1);
        let part = wide(&mut w, "abc") - wide(&mut w, "ab");
        assert_eq!(underlines_and_caret(&within, ink).1, Some(before + part));
        docs.text_input(b2, &mut e, 1, compose("cd", (-1, -1)));
        let hidden = draw(&mut docs, &mut e, &mut w, 1);
        assert_eq!(
            underlines_and_caret(&hidden, ink).1,
            None,
            "a hidden caret shows"
        );
        // bytes that are not between two characters put it at the end
        docs.text_input(b2, &mut e, 1, compose("\u{306b}", (1, 1)));
        let odd = draw(&mut docs, &mut e, &mut w, 1);
        let (lines, caret) = underlines_and_caret(&odd, ink);
        assert_eq!(caret, lines.first().map(|l| l.x + l.w), "not at the end");
    })
    .unwrap();
}
