//! The filter of Run and Debug (docs/guide/debugging.md, "Filter the view"). It narrows the rows that are loaded: a row
//! stays with all that it is in, a closed one that holds a hit shows open, and what the user opened does not change.

use super::DOC;
use super::rows::DebugRow;
use crate::frame::App;
use tafl::Origin;

/// The rows of ALL that hold WORD in their name or value, each with all that it is in, and how many hold it. Large and
/// small letters are the same.
pub(super) fn narrowed(all: Vec<DebugRow>, word: &str) -> (Vec<DebugRow>, usize) {
    let word = word.to_lowercase();
    let level = |r: &DebugRow| match r.kind.as_str() {
        "section" => 0,
        _ => 1 + r.depth,
    };
    let mut keep = vec![false; all.len()];
    let mut around: Vec<usize> = Vec::new();
    let mut hits = 0;
    for (i, r) in all.iter().enumerate() {
        while around.last().is_some_and(|a| level(&all[*a]) >= level(r)) {
            around.pop();
        }
        around.push(i);
        let mut words = [&r.name, &r.value].into_iter();
        if r.kind != "section" && words.any(|t| t.to_lowercase().contains(&word)) {
            hits += 1;
            for at in &around {
                keep[*at] = true;
            }
        }
    }
    let kept = all
        .into_iter()
        .zip(keep)
        .filter_map(|(r, k)| k.then_some(r));
    (kept.collect(), hits)
}

impl App {
    /// Whether the keys of window OS are in its Run and Debug.
    pub(crate) fn debug_has_keys(&self, os: u64) -> bool {
        if self.palette.at.is_some() {
            return false;
        }
        let docs = self.docs.docs();
        let tag = docs.focused(os).and_then(|b| docs.tag(b));
        tag.is_some_and(|t| t == DOC || t.starts_with("debug"))
            || docs
                .focus_press(os)
                .is_some_and(|(cmd, _)| cmd.0.starts_with("debug."))
    }

    /// The filter of window OS's Run and Debug opens, or goes.
    pub(super) fn debug_filter(&mut self, os: u64) -> villa::Result<()> {
        let Some(root) = self.debug_root(os) else {
            return Ok(());
        };
        if self.debugger.get(&root).is_some_and(|d| d.filtering) {
            self.close_debug_filter(os);
            return Ok(());
        }
        if let Some(d) = self.debugger.get_mut(&root) {
            d.filtering = true;
        }
        self.sync_debugger(&root);
        self.go_to_view(os, DOC, true)?;
        self.docs.documents().focus_field(os, "debug-filter");
        Ok(())
    }

    /// `Esc` in Run and Debug takes the filter away; the selected row stays. Whether there was one.
    pub(crate) fn debug_end_filter(&mut self, os: u64) -> bool {
        let open = self.debug_root(os).and_then(|r| self.debugger.get(&r));
        if !open.is_some_and(|d| d.filtering) || !self.debug_has_keys(os) {
            return false;
        }
        self.close_debug_filter(os);
        true
    }

    fn close_debug_filter(&mut self, os: u64) {
        let Some(root) = self.debug_root(os) else {
            return;
        };
        let Some(d) = self.debugger.get_mut(&root) else {
            return;
        };
        d.filtering = false;
        d.word.clear();
        let field = d.filter;
        self.engine
            .write(Origin::Model, |w| field.set(w, String::new()));
        self.sync_debugger(&root);
        self.docs.documents().want_list(os, DOC);
    }

    /// Each turn: a view with a filter follows what is typed in it. Whether one changed.
    pub(crate) fn sync_debug_filter(&mut self) -> bool {
        let mut changed = Vec::new();
        for (root, d) in &mut self.debugger {
            if !d.filtering {
                continue;
            }
            let typed = self.engine.peek(d.filter);
            if typed != d.word {
                d.word = typed;
                changed.push(root.clone());
            }
        }
        for root in &changed {
            self.sync_debugger(root);
        }
        !changed.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::super::rows::{Data, plan, row};
    use super::*;

    fn at(kind: &str, name: &str, depth: u32) -> DebugRow {
        let mut r = row(kind, name, name);
        r.depth = depth;
        r
    }

    // Catches: a hit without the rows that it is in, or a section's title that counts
    #[test]
    fn a_row_stays_with_all_that_it_is_in() {
        let all = vec![
            at("section", "Variables", 0),
            at("scope", "Locals", 0),
            at("var", "body", 1),
            at("var", "Mass", 2),
            at("var", "step", 1),
            at("section", "Watch", 0),
            at("watch", "speed", 0),
        ];
        let (rows, hits) = narrowed(all.clone(), "mass");
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Variables", "Locals", "body", "Mass"]);
        assert_eq!(hits, 1);
        assert_eq!(narrowed(all, "variables").1, 0);
    }

    // Catches: a hit in a closed section that does not show, or a section that stays open after the filter
    #[test]
    fn a_hit_in_a_closed_section_shows_while_the_filter_looks() {
        let mut data = Data::default();
        data.watches.push("speed".to_owned());
        data.folded.insert("watch".to_owned());
        let closed = plan(&data);
        assert!(!closed.iter().any(|r| r.name == "speed"));
        data.wide = true;
        let (rows, hits) = narrowed(plan(&data), "spe");
        data.wide = false;
        assert!(rows.iter().any(|r| r.name == "speed"));
        assert_eq!(hits, 1);
        let names = |rows: Vec<DebugRow>| rows.into_iter().map(|r| r.name).collect::<Vec<_>>();
        assert_eq!(names(plan(&data)), names(closed));
    }
}
