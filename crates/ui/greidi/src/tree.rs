//! A window's tree: the nodes it holds now (each update merged in), its grafts, and whether an assistive technology is
//! listening.

use std::collections::HashMap;

use accesskit::{Node, NodeId, TreeId, TreeUpdate};

/// One window's accessibility tree.
pub struct Tree {
    window: u64,
    active: bool,
    nodes: HashMap<(TreeId, NodeId), Node>,
    roots: HashMap<TreeId, NodeId>,
    focus: Option<(TreeId, NodeId)>,
    grafts: HashMap<u64, TreeId>,
}

impl Tree {
    /// WINDOW's tree with no platform adapter (there is none yet: the UI plan's Task 7b), ACTIVE or not.
    pub fn detached(window: u64, active: bool) -> Tree {
        Tree {
            window,
            active,
            nodes: HashMap::new(),
            roots: HashMap::new(),
            focus: None,
            grafts: HashMap::new(),
        }
    }

    pub fn window(&self) -> u64 {
        self.window
    }

    /// Whether an assistive technology listens.
    pub fn active(&self) -> bool {
        self.active
    }

    /// Merge U in: its nodes replace those of the same id. An update that carries the tree's info is the whole tree
    /// (its root is set, and the tree's nodes it does not name go). The update's focus becomes the tree's.
    pub fn update(&mut self, u: TreeUpdate) {
        let t = u.tree_id;
        if let Some(info) = u.tree {
            self.nodes.retain(|(tree, _), _| *tree != t);
            self.roots.insert(t, info.root);
        }
        for (id, node) in u.nodes {
            self.nodes.insert((t, id), node);
        }
        self.focus = Some((t, u.focus));
    }

    /// Pane PANE's subtree id (the same for the pane's life; never the root tree's).
    pub fn graft(&mut self, pane: u64) -> TreeId {
        *self
            .grafts
            .entry(pane)
            .or_insert_with(|| TreeId(accesskit::Uuid::from_u128(u128::from(pane) + 1)))
    }

    /// The node ID of tree T, as the tree holds it now.
    pub fn node(&self, t: TreeId, id: NodeId) -> Option<&Node> {
        self.nodes.get(&(t, id))
    }

    /// Tree T's root.
    pub fn root(&self, t: TreeId) -> Option<NodeId> {
        self.roots.get(&t).copied()
    }

    /// The focused node: its tree and its id.
    pub fn focus(&self) -> Option<(TreeId, NodeId)> {
        self.focus
    }

    /// The focused node itself.
    pub fn focused_node(&self) -> Option<&Node> {
        self.focus.and_then(|k| self.nodes.get(&k))
    }

    /// How many nodes the tree holds.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}
