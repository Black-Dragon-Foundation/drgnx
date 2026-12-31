//! Text that a view shows at the end of a line and that is no part of the document: not in a copy, not in a search,
//! not in the accessible text. More than one feature can show some (a value of a stopped program, a line that a model
//! offers), and each sets only its own.

use std::collections::HashMap;
use std::ops::Range;

use skuggsja::Highlights;
use tafl::Obj;

use super::ViewModel;
use crate::LpRect;
use crate::block::BlockId;
use crate::host::Documents;
use mot::Token;

/// One such text: after the end of the line LINE of the text (from 0), in the colour of TOKEN.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ghost {
    pub line: usize,
    pub text: String,
    pub token: Token,
}

/// The ghosts of a view, those of each source together.
#[derive(Default)]
pub(crate) struct Ghosts(Vec<(&'static str, Vec<Ghost>)>);

impl Ghosts {
    /// What each line shows: the texts of all sources for it, in the order that the sources came in.
    pub(super) fn by_line(&self) -> HashMap<usize, Vec<(String, Token)>> {
        let mut all: HashMap<usize, Vec<(String, Token)>> = HashMap::new();
        for ghost in self.0.iter().flat_map(|(_, of)| of) {
            let line = all.entry(ghost.line).or_default();
            line.push((ghost.text.clone(), ghost.token));
        }
        all
    }
}

impl Documents {
    /// The texts of SOURCE in view V are GHOSTS from now on; an empty list takes them away. True when that changed
    /// something: the window has to draw again.
    pub fn set_ghosts(
        &mut self,
        v: Obj<ViewModel>,
        source: &'static str,
        ghosts: Vec<Ghost>,
    ) -> bool {
        let Some(p) = self.text.panes.get_mut(&v.key()) else {
            return false;
        };
        let all = &mut p.ghosts.0;
        let at = all.iter().position(|(s, _)| *s == source);
        match at {
            Some(i) if ghosts.is_empty() => drop(all.remove(i)),
            Some(i) if all[i].1 == ghosts => return false,
            Some(i) => all[i].1 = ghosts,
            None if ghosts.is_empty() => return false,
            None => all.push((source, ghosts)),
        }
        true
    }

    /// The parts of the chars CHARS of document ID that the colours know as a comment or a string; none where the
    /// document has no colours.
    pub fn quiet_parts(&self, id: skra::DocId, chars: Range<usize>) -> Vec<Range<usize>> {
        let Some(colours) = self.text.highlights.get(&id) else {
            return Vec::new();
        };
        let spans = colours.spans(chars).into_iter();
        spans
            .filter(|(_, t)| matches!(t, Token::Comment | Token::Str))
            .map(|(span, _)| span)
            .collect()
    }

    /// The ghosts that view block B drew in the last frame, and where.
    pub fn ghosts(&self, b: BlockId) -> Vec<(String, LpRect)> {
        let drawn = self.text.drawn.get(&b);
        drawn.map(|d| d.ghosts.clone()).unwrap_or_default()
    }
}
