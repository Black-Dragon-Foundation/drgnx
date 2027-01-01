//! "Waits for" of a breakpoint (docs/guide/debugging.md, "Wait for another breakpoint"): the choices of the pencil, and
//! the one that was picked. The hub holds the relation and refuses a ring; the list leaves such a choice out.

use std::collections::BTreeMap;
use std::path::Path;

use mynd::Chosen;
use runstav::path_text;

use super::rows::{Point, file_name};
use crate::frame::App;

/// What the drop-down gives its choice with.
pub(super) const COMMAND: &str = "debug.bp-after";

/// The file and the breakpoint of each that breakpoint ID can wait for: each other one that does not wait for ID, also
/// over others. Two that wait for each other would never stop.
fn others(points: &BTreeMap<String, Vec<Point>>, id: u64) -> Vec<(&str, &Point)> {
    let all: Vec<(&str, &Point)> = points
        .iter()
        .flat_map(|(path, list)| list.iter().map(move |p| (path.as_str(), p)))
        .collect();
    let waits_for_it = |mut at: u64| {
        for _ in 0..all.len() {
            let held = all.iter().find(|(_, p)| p.id == at);
            match held.and_then(|(_, p)| p.after) {
                Some(next) if next == id => return true,
                Some(next) => at = next,
                None => break,
            }
        }
        false
    };
    let free = all
        .iter()
        .filter(|(_, p)| p.id != id && !waits_for_it(p.id));
    free.copied().collect()
}

/// CHOICES as one text, which a model holds: a line each, the value, a tab, the words.
pub(super) fn lines(choices: &[(String, String)]) -> String {
    let one =
        |(value, words): &(String, String)| format!("{value}\t{}\n", words.replace('\n', " "));
    choices.iter().map(one).collect()
}

impl App {
    /// The choices of "Waits for" of breakpoint ID in ROOT, each a value and its words: none, then each other one with
    /// its file, its line and, where the file is open, the code of the line.
    pub(super) fn waits_choices(&mut self, root: &Path, id: u64) -> Vec<(String, String)> {
        let Some(d) = self.debugger.get(root) else {
            return Vec::new();
        };
        let held: Vec<(String, u64, u32)> = others(&d.data.breakpoints, id)
            .into_iter()
            .map(|(path, p)| (path.to_owned(), p.id, p.line))
            .collect();
        let mut out = vec![(String::new(), "No other breakpoint".to_owned())];
        for (path, id, line) in held {
            let mut words = format!("{} {line}", file_name(&path));
            if let Some(code) = self.code_of_line(&path, line) {
                words = format!("{words}  {code}");
            }
            out.push((id.to_string(), words));
        }
        out
    }

    /// The words of line LINE of the file PATH, when a tab shows its text.
    pub(super) fn code_of_line(&mut self, path: &str, line: u32) -> Option<String> {
        let mut open = self.file_texts();
        let doc = open.find(|(p, _)| path_text::encode(p) == path)?.1;
        let text = self.docs.docs().text_doc(doc, |d| {
            let row = (line as usize).checked_sub(d.begins().line + 1)?;
            let chars = d.buffer().line_chars(row)?;
            Some(d.buffer().slice(chars).chars().collect::<String>())
        });
        let code = text.ok()??;
        Some(code.trim().to_owned()).filter(|c| !c.is_empty())
    }

    /// What the "Waits for" lists gave, held until the fields are taken. Whether something was picked.
    pub(crate) fn take_debug_given(&mut self) -> bool {
        let windows: Vec<u64> = self.wins.keys().copied().collect();
        let mut did = false;
        for os in windows {
            for given in self.docs.documents().take_given_for(os, COMMAND) {
                let (Chosen::Choice(value), Some(root)) = (given.value, self.debug_root(os)) else {
                    continue;
                };
                if let Some(d) = self.debugger.get_mut(&root) {
                    d.after = value.parse().ok();
                    did = true;
                }
                self.sync_debugger(&root);
            }
        }
        did
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches: a list that offers a breakpoint that waits for this one, also over a third
    #[test]
    fn the_list_leaves_out_what_waits_for_this_one() {
        let point = |id: u64, after: Option<u64>| Point {
            column: None,
            id,
            line: u32::try_from(id).unwrap(),
            enabled: true,
            condition: String::new(),
            log: String::new(),
            hit: String::new(),
            after,
            waiting: after.is_some(),
        };
        // 2 waits for 1, and 3 for 2
        let list = vec![
            point(1, None),
            point(2, Some(1)),
            point(3, Some(2)),
            point(4, None),
        ];
        let points = BTreeMap::from([("/p/a.py".to_owned(), list)]);
        let ids = |of: u64| -> Vec<u64> { others(&points, of).iter().map(|(_, p)| p.id).collect() };
        assert_eq!(ids(1), [4]);
        assert_eq!(ids(2), [1, 4]);
        assert_eq!(ids(3), [1, 2, 4]);
    }
}
