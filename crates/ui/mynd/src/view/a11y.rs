//! A view's meaning: a multi-line text field whose children are text runs for a window of 500 lines around the user's
//! caret (or the top of the view), each line split into runs of at most 255 chars, with their character lengths; the
//! caret (or the selection) is the field's text selection. A screen reader reads the text near the caret without the
//! whole document in the tree.

use greidi::accesskit::{Node, NodeId, Role as AkRole, TextPosition, TextSelection};

use super::Source;
use crate::block::{BlockId, BlockName};
use crate::host::Documents;

/// The lines a view's meaning holds.
const WINDOW: usize = 500;

/// The most chars of one text run.
const RUN: usize = 255;

/// The node id of run CHUNK of line LINE of view block NAME (the top bit set: never a block's node).
fn run_id(name: BlockName, line: usize, chunk: usize) -> NodeId {
    NodeId(
        (1 << 63)
            | ((u64::from(name.instance.0) & 0xffff) << 47)
            | ((u64::from(name.part) & 0xffff) << 31)
            | ((line as u64 & 0xff_ffff) << 7)
            | (chunk as u64 & 0x7f),
    )
}

impl Documents {
    /// View block B's text runs: their ids into KIDS, their nodes into OUT, and the caret as NODE's text selection.
    pub(crate) fn view_meaning(
        &self,
        b: BlockId,
        node: &mut Node,
        kids: &mut Vec<NodeId>,
        out: &mut Vec<(NodeId, Node)>,
    ) {
        let (Some(vk), Some(name)) = (self.view_kind(b), self.key_of(b)) else {
            return;
        };
        let Source::View(v) = vk.src else {
            return;
        };
        let Ok(p) = self.pane(v) else {
            return;
        };
        let st = self.text.store.state();
        let Ok(view) = st.view(p.n) else {
            return;
        };
        let Ok(doc) = st.docs.get(view.doc) else {
            return;
        };
        let buf = doc.buffer();
        let sels = view.cursors.get(st.me, buf).unwrap_or_default();
        let total = buf.lines();
        let around = sels
            .first()
            .map_or(view.scroll.top_line, |s| buf.line_of_char(s.head));
        let first = around
            .saturating_sub(WINDOW / 2)
            .min(total.saturating_sub(WINDOW));
        let at = |c: usize| -> Option<TextPosition> {
            let line = buf.line_of_char(c);
            let start = buf.line_chars(line)?.start;
            let col = c - start;
            (first..first + WINDOW)
                .contains(&line)
                .then(|| TextPosition {
                    node: run_id(name, line, col / RUN),
                    character_index: col % RUN,
                })
        };
        let selection = sels.first().and_then(|s| {
            Some(TextSelection {
                anchor: at(s.anchor)?,
                focus: at(s.head)?,
            })
        });
        for line in first..(first + WINDOW).min(total) {
            let Some(chars) = buf.line_chars(line) else {
                break;
            };
            let text: Vec<char> = buf.slice(chars).chars().collect();
            let chunks: Vec<&[char]> = if text.is_empty() {
                vec![&text[..]]
            } else {
                text.chunks(RUN).collect()
            };
            for (k, chunk) in chunks.iter().enumerate() {
                let mut run = Node::new(AkRole::TextRun);
                let s: String = chunk.iter().collect();
                run.set_character_lengths(
                    chunk
                        .iter()
                        .map(|c| u8::try_from(c.len_utf8()).unwrap_or(4))
                        .collect::<Vec<u8>>(),
                );
                run.set_value(s);
                let id = run_id(name, line, k);
                kids.push(id);
                out.push((id, run));
            }
        }
        if let Some(sel) = selection {
            node.set_text_selection(sel);
        }
    }
}
