//! Meaning: the blocks as an accessibility tree (spec §9.7). A block's role comes from its kind (a list is a list box
//! and its items carry their place in the whole collection; a presentation with a default command is a link in flow
//! and a button in a track), its name from its `.label()`, a field's hint or its text projection. Built only while an
//! assistive technology listens: with none, the meaning costs nothing.

use std::collections::HashMap;

use greidi::accesskit::{
    Live, Node, NodeId, Role as AkRole, Toggled, TreeId, TreeInfo, TreeUpdate,
};
use tafl::Engine;

use crate::block::{Axis, BlockId, BlockName, InstanceId, Kind, Role};
use crate::chooser::Part;
use crate::control::Control;
use crate::form::Form;
use crate::host::Documents;

/// The meaning's counters.
#[derive(Default)]
pub(crate) struct Meaning {
    /// Meaning builds run (one per window per call while its tree is active).
    pub runs: u64,
}

/// The window's own node (the instances' roots are its children).
const WINDOW_NODE: NodeId = NodeId(u64::MAX);

impl Documents {
    /// The meaning of window T's instances into T: built and handed over only while T is active. The focus is the
    /// focused block, a focused list's selected row, or the part that is on in a focused choice.
    pub fn meaning(&mut self, e: &mut Engine, t: &mut greidi::Tree) {
        if !t.active() {
            return;
        }
        self.mean.runs += 1;
        let window = t.window();
        let roots: Vec<BlockId> = self
            .instances
            .iter()
            .flatten()
            .filter(|x| x.at.window == window)
            .map(|x| x.root)
            .collect();
        let places = self.places(e, &roots);
        let mut nodes = Vec::new();
        let mut top = Node::new(AkRole::Window);
        for r in &roots {
            if let Some(k) = self.key_of(*r) {
                top.push_child(node_id(k));
            }
            for b in self.tree.subtree(*r) {
                self.node_of(e, b, &places, &mut nodes);
            }
        }
        nodes.push((WINDOW_NODE, top));
        let focus = self
            .focused(window)
            .map(|f| {
                let inner = self.focus_row(e, f).or_else(|| self.part_on(f));
                inner.unwrap_or(f)
            })
            .and_then(|b| self.key_of(b))
            .map_or(WINDOW_NODE, node_id);
        t.update(TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(WINDOW_NODE)),
            tree_id: TreeId::ROOT,
            focus,
        });
    }

    /// The role a block was given (`role = …`: a `status` block is a polite live region, an `alert` an assertive one) and
    /// its name, for a block that has a role.
    pub fn role_and_name(&self, e: &mut Engine, b: BlockId) -> Option<(Role, String)> {
        let role = self.tree.get(b)?.mods.role?;
        Some((role, self.name_of(e, b)))
    }

    /// The selected row's block of focused list F.
    fn focus_row(&self, e: &mut Engine, f: BlockId) -> Option<BlockId> {
        let k = self.selection(e, f)?;
        self.item_block(f, k)
    }

    /// Each list item's row and its collection's length, under ROOTS. The rows built are consecutive, so the first
    /// one's row gives the others' (one lookup per list, not one per row).
    fn places(&self, e: &mut Engine, roots: &[BlockId]) -> HashMap<BlockId, (usize, usize)> {
        let mut out = HashMap::new();
        for r in roots {
            for b in self.tree.subtree(*r) {
                let Some(Kind::Each { list, items, .. }) = self.tree.get(b).map(|n| &n.kind) else {
                    continue;
                };
                let len = list.len_now(e);
                let Some(first) = items.first().and_then(|(k, _)| list.index_now(e, *k)) else {
                    continue;
                };
                for (j, (_, id)) in items.iter().enumerate() {
                    out.insert(*id, (first + j, len));
                }
            }
        }
        out
    }

    /// Block B's node into OUT, none for a block with no meaning (a spacer); a view's text runs and a canvas's presented
    /// shapes are nodes of their own under it. PLACES: the list items' rows.
    fn node_of(
        &self,
        e: &mut Engine,
        b: BlockId,
        places: &HashMap<BlockId, (usize, usize)>,
        out: &mut Vec<(NodeId, Node)>,
    ) {
        let Some(n) = self.tree.get(b).filter(|_| !self.tree.unseen(b)) else {
            return;
        };
        let parent = n.parent.and_then(|p| self.tree.get(p));
        let role = match &n.kind {
            Kind::Spacer => return,
            Kind::View(_) => AkRole::MultilineTextInput,
            Kind::Text { heading: true, .. } => AkRole::Heading,
            Kind::Text { .. } => AkRole::Label,
            Kind::Icon(_) | Kind::Picture(_) => AkRole::Image,
            Kind::Button { .. } => AkRole::Button,
            Kind::Input { .. } if n.mods.secret => AkRole::PasswordInput,
            Kind::Input { .. } => AkRole::TextInput,
            Kind::Canvas { .. } => AkRole::Canvas,
            Kind::Each { .. } if n.mods.role == Some(Role::Menu) => AkRole::Menu,
            Kind::Each { windowed: true, .. } => AkRole::ListBox,
            Kind::Each { .. } => AkRole::List,
            Kind::Item { .. } if parent.is_some_and(|p| p.mods.role == Some(Role::Menu)) => {
                AkRole::MenuItem
            }
            Kind::Item { .. } => match parent.map(|p| &p.kind) {
                Some(Kind::Each { windowed: true, .. }) => AkRole::ListBoxOption,
                _ => AkRole::ListItem,
            },
            Kind::Show { form, .. } if self.default_command(b).is_some() => match form {
                Form::Tab => AkRole::Tab,
                _ if matches!(parent.map(|p| &p.kind), Some(Kind::Track(Axis::Row))) => {
                    AkRole::Button
                }
                _ => AkRole::Link,
            },
            _ if matches!(n.mods.part_of, Some(Part::Drop(_))) => AkRole::ComboBox,
            _ if matches!(n.mods.part_of, Some(Part::Row(..))) => AkRole::ListBoxOption,
            _ => match (n.mods.control, n.mods.role) {
                (Some(Control::Choice), _) => AkRole::RadioGroup,
                (Some(Control::Part(_) | Control::Radio(_)), _) => AkRole::RadioButton,
                (Some(Control::Switch(_)), _) => AkRole::Switch,
                (Some(Control::Mark(_) | Control::Check(_)), _) => AkRole::CheckBox,
                // the words beside a dot say what it means, and a disc's name does too
                (Some(Control::Dot(_) | Control::Disc(_)), _) => AkRole::GenericContainer,
                (None, Some(Role::Status)) => AkRole::Status,
                (None, Some(Role::Heading)) => AkRole::Heading,
                (None, Some(Role::Toolbar)) => AkRole::Toolbar,
                (None, Some(Role::Group)) => AkRole::Group,
                (None, Some(Role::Alert)) => AkRole::Alert,
                (None, Some(Role::Button)) => AkRole::Button,
                (None, Some(Role::Menu)) => AkRole::Menu,
                (None, None) => AkRole::GenericContainer,
            },
        };
        let mut node = Node::new(role);
        let name = self.name_of(e, b);
        if !name.is_empty() {
            node.set_label(name);
        }
        match n.mods.role {
            Some(Role::Status) => node.set_live(Live::Polite),
            Some(Role::Alert) => node.set_live(Live::Assertive),
            _ => {}
        }
        let off = match &n.kind {
            // the row of a menu's item is off, and the reason under it is not
            Kind::Item { .. } if role == AkRole::MenuItem => {
                let under = self.tree.subtree(b).into_iter();
                let mut under = under.filter_map(|x| self.tree.get(x));
                under.any(|x| x.mods.disabled)
            }
            _ => n.mods.disabled,
        };
        if off {
            node.set_disabled();
        }
        if let Some(
            Control::Part(on)
            | Control::Switch(on)
            | Control::Mark(on)
            | Control::Check(on)
            | Control::Radio(on),
        ) = n.mods.control
        {
            node.set_toggled(if on { Toggled::True } else { Toggled::False });
        }
        match &n.mods.part_of {
            Some(Part::Drop(rule)) => node.set_expanded(e.peek(rule.open) != 0),
            Some(Part::Row(rule, i)) => node.set_selected(e.peek(rule.open) == *i as u64 + 1),
            Some(Part::Number(_)) | None => {}
        }
        if let Some(key) = &n.mods.keycap {
            node.set_keyboard_shortcut(key.as_str());
        }
        if let Kind::Input { state } = &n.kind
            && !n.mods.secret
        {
            node.set_value(e.peek(*state));
        }
        if let Some(&(i, len)) = places.get(&b) {
            node.set_position_in_set(i + 1);
            node.set_size_of_set(len);
        }
        let mut kids: Vec<NodeId> = n
            .children
            .iter()
            .filter(|c| !matches!(self.tree.get(**c).map(|x| &x.kind), Some(Kind::Spacer)))
            .filter_map(|c| self.key_of(*c))
            .map(node_id)
            .collect();
        match &n.kind {
            Kind::View(_) => self.view_meaning(b, &mut node, &mut kids, out),
            Kind::Canvas { .. } => self.shape_nodes(b, &mut kids, out),
            _ => {}
        }
        node.set_children(kids);
        out.push((node_id(n.key), node));
    }

    /// Canvas B's presented shapes as nodes (KIDS gets their ids, OUT the nodes): a button when the object's type has a
    /// default command, else an image; named by the shape's label or the type's name.
    fn shape_nodes(&self, b: BlockId, kids: &mut Vec<NodeId>, out: &mut Vec<(NodeId, Node)>) {
        let (Some(n), Some(shapes)) = (self.tree.get(b), self.lay.shapes.get(&b)) else {
            return;
        };
        for (i, s) in shapes.iter().enumerate() {
            let Some(o) = s.obj else { continue };
            let Ok(sub) = u8::try_from(i + 1) else { break };
            if sub == u8::MAX {
                break;
            }
            let role = if self
                .pres
                .by_type
                .get(o.ty())
                .is_some_and(|p| p.default.is_some())
            {
                AkRole::Button
            } else {
                AkRole::Image
            };
            let mut node = Node::new(role);
            node.set_label(greidi::text::name(s.label.as_deref().unwrap_or(o.ty())));
            let id = NodeId(n.key.item(sub));
            kids.push(id);
            out.push((id, node));
        }
    }

    /// Block B's name: its `.label()`, a field's hint, a button's label, or its text projection.
    fn name_of(&self, e: &mut Engine, b: BlockId) -> String {
        let Some(n) = self.tree.get(b) else {
            return String::new();
        };
        if let Some(l) = &n.mods.label {
            return greidi::text::name(l);
        }
        match &n.kind {
            Kind::Input { .. } => greidi::text::name(n.mods.hint.as_deref().unwrap_or("")),
            Kind::Button { label, .. } | Kind::Canvas { label, .. } => greidi::text::name(label),
            Kind::Item { .. } => {
                let row = self.tree.get(self.row_of_item(b));
                let says = row.and_then(|n| n.mods.item_row.as_ref());
                let says = says.map(|says| says.pull(e));
                greidi::text::name(&says.unwrap_or_else(|| self.text(e, b)))
            }
            Kind::Text { .. } | Kind::Show { .. } => greidi::text::name(&self.text(e, b)),
            _ => String::new(),
        }
    }

    /// How many meaning builds ran.
    pub fn meaning_runs(&self) -> u64 {
        self.mean.runs
    }

    /// The interactive blocks of instance I that have no name (no `.label()`, no hint, no text): each fails the
    /// accessibility check. Interactive: a field, a button, a presentation with a default command.
    pub fn unnamed_controls(&self, e: &mut Engine, i: InstanceId) -> Vec<BlockName> {
        let Some(root) = self.root(i) else {
            return Vec::new();
        };
        self.tree
            .subtree(root)
            .into_iter()
            .filter(|b| match self.tree.get(*b).map(|n| &n.kind) {
                Some(Kind::Input { .. } | Kind::Button { .. }) => true,
                Some(Kind::Show { .. }) => self.default_command(*b).is_some(),
                _ => false,
            })
            .filter(|b| self.name_of(e, *b).is_empty())
            .filter_map(|b| self.key_of(b))
            .collect()
    }
}

/// The node id of block K: its display items' id space, sub-part 0.
fn node_id(k: BlockName) -> NodeId {
    NodeId(k.item(0))
}
