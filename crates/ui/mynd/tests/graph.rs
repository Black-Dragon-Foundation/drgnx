//! The kit graph layout (`mynd::spatial::graph`): its properties over generated graphs (proptest; pure) and the pure
//! helpers `chain`, `nav` and `fit`.
//! test-pattern: build a graph from a generated spec, lay it out, then check each property on the placed result.

use std::collections::{BTreeMap, BTreeSet};

use mynd::spatial::graph::{
    Edge, Graph, MIN_WIDTH, NavDir, Node, Placed, Size, chain, fit, layout, nav,
};
use proptest::prelude::*;

type G = Graph<u16>;
type P = Placed<u16>;

/// A node spec: (layer, group, wide w, wide h, narrow w, narrow h).
type NodeSpec = (u8, Option<u16>, u32, u32, u32, u32);

fn node_spec() -> impl Strategy<Value = NodeSpec> {
    (
        1u8..=6,
        proptest::option::weighted(0.7, 0u16..4),
        20u32..60,
        6u32..25,
        14u32..30,
        4u32..10,
    )
}

fn node(id: u16, s: &NodeSpec) -> Node<u16> {
    Node {
        id,
        layer: s.0,
        group: s.1,
        wide: Size { w: s.2, h: s.3 },
        narrow: Size { w: s.4, h: s.5 },
    }
}

/// Node ids start at 100, so a group key (0..4) never names a node.
fn graph_of(nodes: &[NodeSpec], edges: &[(usize, usize, u8)]) -> G {
    let n = nodes.len();
    Graph {
        layers: 6,
        nodes: nodes
            .iter()
            .enumerate()
            .map(|(i, s)| node(100 + i as u16, s))
            .collect(),
        edges: edges
            .iter()
            .filter(|(a, b, _)| *a < n && *b < n)
            .map(|&(a, b, kind)| Edge {
                from: 100 + a as u16,
                to: 100 + b as u16,
                kind,
            })
            .collect(),
        collapsed: BTreeSet::new(),
    }
}

fn gen_nodes() -> impl Strategy<Value = Vec<NodeSpec>> {
    proptest::collection::vec(node_spec(), 0..24)
}

fn gen_edges() -> impl Strategy<Value = Vec<(usize, usize, u8)>> {
    proptest::collection::vec((0usize..24, 0usize..24, 0u8..3), 0..30)
}

/// The row of a placed node: its index in `rows`.
fn row_index(p: &P, g: &G, id: u16) -> Result<usize, String> {
    let r = p.at.get(&id).ok_or(format!("{id} is not placed"))?;
    let layer = g
        .nodes
        .iter()
        .find(|n| n.id == id)
        .map(|n| n.layer)
        .ok_or(format!("{id} is not a node"))?;
    p.rows
        .iter()
        .position(|row| row.y == r.y && row.layer == layer)
        .ok_or(format!("{id} {r:?} sits in no row of its layer"))
}

fn check_overlap(p: &P) -> Result<(), String> {
    let v: Vec<_> = p.at.iter().collect();
    for (i, (a, ra)) in v.iter().enumerate() {
        for (b, rb) in &v[i + 1..] {
            let x = ra.x < rb.x + rb.w && rb.x < ra.x + ra.w;
            let y = ra.y < rb.y + rb.h && rb.y < ra.y + ra.h;
            if x && y {
                return Err(format!("{a} {ra:?} overlaps {b} {rb:?}"));
            }
        }
    }
    Ok(())
}

fn check_layers(p: &P, g: &G) -> Result<(), String> {
    for n in &g.nodes {
        if p.at.contains_key(&n.id) {
            row_index(p, g, n.id)?;
        }
    }
    for w in p.rows.windows(2) {
        if w[1].layer < w[0].layer || w[1].y <= w[0].y {
            return Err(format!("row {:?} after {:?}", w[1], w[0]));
        }
    }
    Ok(())
}

fn check_groups(p: &P, g: &G) -> Result<(), String> {
    let mut by_layer: BTreeMap<u8, Vec<(u32, u32, Option<u16>)>> = BTreeMap::new();
    for n in &g.nodes {
        if let Some(r) = p.at.get(&n.id) {
            by_layer
                .entry(n.layer)
                .or_default()
                .push((r.y, r.x, n.group));
        }
    }
    for (layer, mut list) in by_layer {
        list.sort();
        let mut seen: BTreeSet<Option<u16>> = BTreeSet::new();
        let mut last: Option<Option<u16>> = None;
        for (_, _, group) in list {
            if last != Some(group) {
                if !seen.insert(group) {
                    return Err(format!("group {group:?} is split in layer {layer}"));
                }
                last = Some(group);
            }
        }
    }
    Ok(())
}

fn check_width(p: &P) -> Result<(), String> {
    for (id, r) in &p.at {
        if r.x + r.w > p.size.w {
            return Err(format!("{id} {r:?} past {}", p.size.w));
        }
    }
    for lane in &p.lanes {
        if lane.x >= p.size.w {
            return Err(format!("lane {lane:?} past the width"));
        }
    }
    Ok(())
}

fn check_lanes(p: &P, g: &G) -> Result<(), String> {
    let mut lanes: BTreeMap<(u16, u16), BTreeSet<u32>> = BTreeMap::new();
    for lane in &p.lanes {
        lanes
            .entry((lane.from, lane.to))
            .or_default()
            .insert(lane.row);
    }
    for e in &g.edges {
        if !p.at.contains_key(&e.from) || !p.at.contains_key(&e.to) {
            continue;
        }
        let (a, b) = (row_index(p, g, e.from)?, row_index(p, g, e.to)?);
        let (lo, hi) = (a.min(b), a.max(b));
        if hi <= lo + 1 {
            continue;
        }
        let want: BTreeSet<u32> = (lo as u32 + 1..hi as u32).collect();
        let got = lanes.get(&(e.from, e.to)).cloned().unwrap_or_default();
        let ported = p
            .ports
            .iter()
            .any(|q| q.target == e.to && q.parents.contains(&e.from));
        if got != want && !ported {
            return Err(format!(
                "{e:?} crosses rows {want:?} with lanes in {got:?} and no port"
            ));
        }
    }
    Ok(())
}

fn check_capacity(p: &P) -> Result<(), String> {
    let mut at: BTreeMap<(u32, u32), Vec<(u16, u16)>> = BTreeMap::new();
    for lane in &p.lanes {
        let row = p
            .rows
            .get(lane.row as usize)
            .ok_or(format!("lane {lane:?} is in no row"))?;
        // a lane sits in a gap, a unit clear of every node of its row
        for (id, r) in &p.at {
            if r.y == row.y && lane.x + 1 > r.x && lane.x < r.x + r.w + 1 {
                return Err(format!("lane {lane:?} is not in a gap: {id} {r:?}"));
            }
        }
        at.entry((lane.row, lane.x))
            .or_default()
            .push((lane.from, lane.to));
    }
    // one slot, one bundle: lanes sharing a slot share their source
    for (slot, list) in at {
        if !list.iter().all(|x| x.0 == list[0].0) {
            return Err(format!("slot {slot:?} holds two bundles: {list:?}"));
        }
    }
    Ok(())
}

fn all_checks(p: &P, g: &G) -> Result<(), String> {
    check_overlap(p)?;
    check_layers(p, g)?;
    check_groups(p, g)?;
    check_width(p)?;
    check_lanes(p, g)?;
    check_capacity(p)
}

/// The reading order of a layer's placed nodes.
fn reading(p: &P, g: &G, layer: u8) -> Vec<u16> {
    let mut v: Vec<_> = g
        .nodes
        .iter()
        .filter(|n| n.layer == layer)
        .filter_map(|n| p.at.get(&n.id).map(|r| ((r.y, r.x), n.id)))
        .collect();
    v.sort();
    v.into_iter().map(|x| x.1).collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn graph_no_two_nodes_overlap(n in gen_nodes(), e in gen_edges(), width in 120u32..600) {
        let g = graph_of(&n, &e);
        let p = layout(&g, width, None);
        prop_assert!(!n.is_empty() || p.at.is_empty());
        check_overlap(&p).map_err(TestCaseError::fail)?;
        prop_assert_eq!(p.at.len(), g.nodes.len(), "every node is placed");
    }

    #[test]
    fn graph_layers_never_move(n in gen_nodes(), e in gen_edges(), width in 120u32..600) {
        let g = graph_of(&n, &e);
        let p = layout(&g, width, None);
        prop_assert_eq!(p.at.len(), g.nodes.len(), "every node is placed");
        check_layers(&p, &g).map_err(TestCaseError::fail)?;
    }

    #[test]
    fn graph_groups_are_contiguous(n in gen_nodes(), e in gen_edges(), width in 120u32..600) {
        let g = graph_of(&n, &e);
        let p = layout(&g, width, None);
        prop_assert_eq!(p.at.len(), g.nodes.len(), "every node is placed");
        prop_assert!(g.nodes.is_empty() || !p.rows.is_empty(), "the nodes sit in rows");
        check_groups(&p, &g).map_err(TestCaseError::fail)?;
    }

    #[test]
    fn graph_same_input_same_output(n in gen_nodes(), e in gen_edges(), width in 120u32..600) {
        let g = graph_of(&n, &e);
        let a = layout(&g, width, None);
        prop_assert_eq!(&a, &layout(&g, width, None));
        let b = layout(&g, width, Some(&a));
        prop_assert_eq!(&b, &layout(&g, width, Some(&a)));
    }

    /// Adding a node (with the previous layout): the other layers keep their x and their line; in its own layer the
    /// old nodes keep their reading order.
    #[test]
    fn graph_adding_one_node_moves_only_its_group_row(
        n in gen_nodes(), e in gen_edges(), extra in node_spec(),
        links in proptest::collection::vec((0usize..24, 0u8..3), 0..4),
        width in 120u32..600,
    ) {
        let g0 = graph_of(&n, &e);
        let l0 = layout(&g0, width, None);
        let id = 100 + n.len() as u16;
        let mut g1 = g0.clone();
        g1.nodes.push(node(id, &extra));
        for (a, kind) in links {
            if a < n.len() {
                g1.edges.push(Edge { from: 100 + a as u16, to: id, kind });
            }
        }
        let l1 = layout(&g1, width, Some(&l0));
        all_checks(&l1, &g1).map_err(TestCaseError::fail)?;
        for nd in &g0.nodes {
            let (r0, r1) = (&l0.at[&nd.id], &l1.at[&nd.id]);
            if nd.layer != extra.0 {
                prop_assert_eq!(r0.x, r1.x, "{} moved sideways", nd.id);
                let i0 = row_index(&l0, &g0, nd.id).map_err(TestCaseError::fail)?;
                let i1 = row_index(&l1, &g1, nd.id).map_err(TestCaseError::fail)?;
                prop_assert_eq!(l0.rows[i0].line, l1.rows[i1].line, "{} changed line", nd.id);
            }
        }
        let old = reading(&l0, &g0, extra.0);
        let kept: Vec<u16> = reading(&l1, &g1, extra.0).into_iter().filter(|x| *x != id).collect();
        prop_assert_eq!(old, kept, "the layer's old nodes changed order");
    }

    #[test]
    fn graph_removing_it_restores_the_previous(
        n in gen_nodes(), e in gen_edges(), extra in node_spec(), width in 120u32..600,
    ) {
        let g0 = graph_of(&n, &e);
        let l0 = layout(&g0, width, None);
        let mut g1 = g0.clone();
        g1.nodes.push(node(100 + n.len() as u16, &extra));
        let l1 = layout(&g1, width, Some(&l0));
        prop_assert_eq!(layout(&g0, width, Some(&l1)), l0);
    }

    #[test]
    fn graph_width_is_respected(n in gen_nodes(), e in gen_edges(), width in 120u32..600) {
        let g = graph_of(&n, &e);
        let p = layout(&g, width, None);
        prop_assert_eq!(p.size.w, width);
        prop_assert_eq!(p.at.len(), g.nodes.len(), "every node is placed");
        check_width(&p).map_err(TestCaseError::fail)?;
    }

    #[test]
    fn graph_every_long_edge_has_a_lane_or_a_port(n in gen_nodes(), e in gen_edges(), width in 120u32..600) {
        let g = graph_of(&n, &e);
        let p = layout(&g, width, None);
        prop_assert_eq!(p.at.len(), g.nodes.len(), "every node is placed");
        check_lanes(&p, &g).map_err(TestCaseError::fail)?;
        prop_assert!(g.edges.is_empty() || !p.rows.is_empty());
    }

    #[test]
    fn graph_no_gap_exceeds_its_lane_capacity(n in gen_nodes(), e in gen_edges(), width in 120u32..600) {
        let g = graph_of(&n, &e);
        let p = layout(&g, width, None);
        prop_assert_eq!(p.at.len(), g.nodes.len(), "every node is placed");
        check_capacity(&p).map_err(TestCaseError::fail)?;
        prop_assert!(g.nodes.is_empty() || !p.rows.is_empty());
    }
}

fn spec(layer: u8) -> NodeSpec {
    (layer, None, 40, 10, 20, 6)
}

#[test]
fn graph_under_the_minimum_width_is_the_outline_form() {
    let g = graph_of(&[spec(1), spec(2)], &[(0, 1, 0)]);
    assert!(layout(&g, MIN_WIDTH - 1, None).outline);
    assert!(!layout(&g, MIN_WIDTH, None).outline);
}

#[test]
fn graph_a_collapsed_layer_is_one_thin_row_and_its_nodes_are_not_placed() {
    let mut g = graph_of(&[spec(1), spec(2), spec(3)], &[(0, 1, 0), (1, 2, 0)]);
    g.collapsed.insert(2);
    let p = layout(&g, 300, None);
    assert!(!p.at.contains_key(&101), "the collapsed node is not placed");
    let thin: Vec<_> = p.rows.iter().filter(|r| r.collapsed).collect();
    assert_eq!(thin.len(), 1);
    assert_eq!(thin[0].layer, 2);
    assert_eq!(p.rows.iter().filter(|r| r.layer == 2).count(), 1);
    // the edges through it join the shown nodes on either side: a lane through the thin row
    assert!(p.lanes.iter().any(|l| l.from == 100 && l.to == 102));
}

#[test]
fn graph_chain_holds_every_ancestor_and_descendant_and_nothing_else() {
    // 0 -> 1 -> 3, 0 -> 2 -> 3, 3 -> 4, and a side branch 0 -> 5; 6 is apart
    let nodes: Vec<NodeSpec> = (1..=7).map(|i| spec((i % 6 + 1) as u8)).collect();
    let g = graph_of(
        &nodes,
        &[
            (0, 1, 0),
            (0, 2, 0),
            (1, 3, 0),
            (2, 3, 0),
            (3, 4, 0),
            (0, 5, 0),
        ],
    );
    let c = chain(&g, &103);
    assert_eq!(c, BTreeSet::from([100, 101, 102, 104]));
    let side = chain(&g, &105);
    assert_eq!(side, BTreeSet::from([100]));
    assert!(chain(&g, &106).is_empty());
}

#[test]
fn graph_nav_up_goes_to_a_parent_and_down_to_a_child() {
    let g = graph_of(&[spec(1), spec(2), spec(3)], &[(0, 1, 0), (1, 2, 0)]);
    let p = layout(&g, 300, None);
    assert_eq!(nav(&p, &g, &101, NavDir::Up), Some(100));
    assert_eq!(nav(&p, &g, &101, NavDir::Down), Some(102));
    assert_eq!(nav(&p, &g, &100, NavDir::Up), None);
    assert_eq!(nav(&p, &g, &102, NavDir::Down), None);
    assert_eq!(nav(&p, &g, &100, NavDir::Next), Some(101));
    assert_eq!(nav(&p, &g, &101, NavDir::Prev), Some(100));
}

#[test]
fn graph_fit_never_goes_past_max_pct() {
    let g = graph_of(&[spec(1), spec(2)], &[(0, 1, 0)]);
    let p = layout(&g, 200, None);
    // a view far bigger than the map: capped
    assert_eq!(
        fit(
            &p,
            Size {
                w: 10_000,
                h: 10_000
            },
            200
        ),
        200
    );
    // a view half the map's width: half
    let half = Size {
        w: p.size.w / 2,
        h: 10_000,
    };
    assert_eq!(fit(&p, half, 200), 50);
    assert_eq!(
        fit(
            &p,
            Size {
                w: 10_000,
                h: 10_000
            },
            100
        ),
        100
    );
}
