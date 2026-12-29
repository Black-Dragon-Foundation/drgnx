//! The lists-views standard's conformance (docs/develop/standards/lists-views.md): a list builds and lays out only the
//! rows in view and one screen of overscan, however long its collection.
//! test-pattern: a 1M-item list in a pane 60 rows high, scrolled to the middle; count what one frame built and placed.

use crate::common;

use std::cell::Cell;
use std::rc::Rc;

use common::{File, at, engine, files, frame, win};
use kvardi::Lp;
use mynd::{Anchor, Args, BlockId, Documents, Size};

#[test]
fn list_of_1m_rows_lays_out_visible_only() {
    saman::entry(|b2| {
        let (_sb, mut e) = engine();
        let mut w = win("dark");
        let (l, objs) = files(&mut e, 1_000_000);
        let list = Rc::new(Cell::new(None::<BlockId>));
        let out = list.clone();
        let mut docs = Documents::new();
        docs.register("list", move |ui, a| {
            let l = a.list::<File>(0)?;
            out.set(Some(
                ui.list(l, |ui, f| {
                    ui.text(move |r| f.name(r).to_string()).height(Lp(26.0));
                })
                .height(Size::Fill(1.0))
                .label("Files")
                .id(),
            ));
            Ok(())
        });
        let i = docs
            .open(
                &mut e,
                "list",
                Args::new().with_list(l),
                at(400.0, 60.0 * 26.0),
            )
            .expect("open");
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let b = list.get().expect("the list");
        docs.scroll_to(
            b,
            Anchor {
                key: objs[500_000].key(),
                offset: Lp(0.0),
            },
        );
        let before = docs.counters().layouts;
        frame(b2, &mut docs, &mut e, &mut w, 1.0, &[i]);
        let items = docs.find(b, "item");
        assert!(
            (60..=180).contains(&items.len()),
            "{} rows built for 60 in view",
            items.len()
        );
        let view = docs.placed(b).map(|p| p.rect);
        assert!(view.is_some(), "the list is not placed");
        let view = view.unwrap();
        let shown = items
            .iter()
            .filter_map(|x| docs.placed(*x))
            .filter(|p| p.rect.y.0 >= view.y.0 && p.rect.bottom().0 <= view.bottom().0)
            .count();
        assert_eq!(shown, 60, "the rows in view");
        let laid = docs.counters().layouts - before;
        assert!(
            laid <= 3 * 180 + 10,
            "{laid} layouts for one scroll of a 1M-row list"
        );
    })
    .unwrap();
}
