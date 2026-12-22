//! The model as the wire carries it (`Model::wire`, `work/map`) and the core's one signal that the model changed
//! (`Core::take_changed`), which the hub's shell publishes on.  Pure.

use vegvisir::{Core, Event, GraphFact, ItemId};

fn plan(id: &str, title: &str) -> Event {
    Event::Graph(GraphFact::Plan {
        id: id.into(),
        title: title.into(),
        rank: 1,
        progress: None,
        updated: 0,
    })
}

#[test]
fn the_wire_model_has_the_items_edges_overlaps_and_needs_you_of_the_model() {
    let mut c = Core::new();
    c.step(plan("p1", "plan"));
    c.step(Event::Graph(GraphFact::Spec {
        id: "s1".into(),
        title: "spec".into(),
        updated: 0,
    }));
    c.step(Event::Graph(GraphFact::Derives {
        plan: "p1".into(),
        spec: "s1".into(),
    }));
    let w = c.model().wire();
    let ids: Vec<&ItemId> = w.items.iter().map(|i| &i.id).collect();
    assert!(ids.contains(&&ItemId("plan:p1".into())), "{ids:?}");
    assert!(ids.contains(&&ItemId("spec:s1".into())), "{ids:?}");
    assert_eq!(w.edges, c.model().edges());
    assert_eq!(w.overlaps, c.model().overlaps());
    assert_eq!(w.needs_you, c.model().needs_you());
    // the form is plain JSON that reads back as the same model
    let text = serde_json::to_string(&w).unwrap();
    let back: vegvisir::Wire = serde_json::from_str(&text).unwrap();
    assert_eq!(back, w);
}

#[test]
fn the_core_says_the_model_changed_once_for_each_change_and_never_for_a_view() {
    let mut c = Core::new();
    assert!(!c.take_changed(), "a new core has changed nothing");
    c.step(plan("p1", "plan"));
    assert!(c.take_changed(), "a fact changed the model");
    assert!(!c.take_changed(), "the signal is taken");
    c.step(plan("p1", "plan renamed"));
    assert!(c.take_changed());
    // a view opening or closing is no change of the model
    c.step(Event::View(vegvisir::ViewOp::Close {
        view: vegvisir::ViewId {
            conn: 1,
            view: "v".into(),
        },
    }));
    assert!(!c.take_changed());
}
