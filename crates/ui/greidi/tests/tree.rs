//! A window's accessibility tree (`greidi::Tree`): updates merge into what it holds, a pane's graft keeps its id.
//! test-pattern: a detached tree (no adapter), two updates, then read the nodes back.

use greidi::Tree;
use greidi::accesskit::{Node, NodeId, Role, TreeId, TreeInfo, TreeUpdate};

fn node(role: Role, label: &str, children: &[u64]) -> Node {
    let mut n = Node::new(role);
    n.set_label(label);
    n.set_children(children.iter().map(|c| NodeId(*c)).collect::<Vec<_>>());
    n
}

#[test]
fn an_update_merges_into_the_tree_and_a_graft_keeps_its_id() {
    let mut t = Tree::detached(7, true);
    assert!(t.active());
    t.update(TreeUpdate {
        nodes: vec![
            (NodeId(1), node(Role::Window, "drgnx", &[2, 3])),
            (NodeId(2), node(Role::Button, "Open", &[])),
            (NodeId(3), node(Role::Label, "ready", &[])),
        ],
        tree: Some(TreeInfo::new(NodeId(1))),
        tree_id: TreeId::ROOT,
        focus: NodeId(2),
    });
    // a later update names only what changed
    t.update(TreeUpdate {
        nodes: vec![(NodeId(3), node(Role::Label, "saved", &[]))],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(2),
    });
    assert_eq!(t.len(), 3);
    assert_eq!(t.root(TreeId::ROOT), Some(NodeId(1)));
    let label = |id| {
        t.node(TreeId::ROOT, NodeId(id))
            .and_then(|n| n.label().map(str::to_string))
    };
    assert_eq!(label(2).as_deref(), Some("Open"));
    assert_eq!(label(3).as_deref(), Some("saved"));
    assert_eq!(t.focus(), Some((TreeId::ROOT, NodeId(2))));
    let g = t.graft(4);
    assert_ne!(g, TreeId::ROOT, "a pane's graft is the root tree");
    assert_eq!(t.graft(4), g, "a pane's graft changed");
    assert_ne!(t.graft(5), g, "two panes share a graft");
}

#[test]
fn a_detached_tree_is_inactive_and_still_holds_its_nodes() {
    let mut t = Tree::detached(7, false);
    assert!(!t.active());
    t.update(TreeUpdate {
        nodes: vec![(NodeId(1), node(Role::Window, "drgnx", &[]))],
        tree: Some(TreeInfo::new(NodeId(1))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
    });
    assert_eq!(t.len(), 1);
    assert_eq!(greidi::text::name("  two\n words "), "two words");
}
