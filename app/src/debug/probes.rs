//! The probes of a project and what an agent found (docs/guide/debugging.md, "Probes"). A probe records a value each
//! time its line runs and does not stop there. The hub has the probes and sends their hits while a run is recorded; what
//! an agent looks into comes as events, and the editor shows what came while it ran.

use std::collections::BTreeMap;
use std::path::Path;

use runstav::methods::debug_runs::DebugProbes;
use runstav::path_text;
use serde_json::{Value, json};

use super::code::{Place, What};
use super::rows::{DebugRow, row, section};
use super::{DEADLINE, DebugMsg, why};
use crate::frame::{App, Changed};
use crate::link::Msg;

/// How many values of a probe its row draws.
const LAST: usize = 8;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Probe {
    pub id: String,
    pub path: String,
    pub line: u32,
    pub expr: String,
    pub enabled: bool,
}

/// What the run that is recorded now said of one probe.
#[derive(Clone, Debug, Default, PartialEq)]
struct Seen {
    run: String,
    count: u64,
    last: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hypothesis {
    id: String,
    title: String,
    /// `open`, `confirmed` or `rejected`.
    state: String,
    evidence: Vec<String>,
}

/// A change of an agent whose run passed: each file with its new text.
#[derive(Clone, Debug, PartialEq)]
pub struct Fix {
    agent: String,
    files: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Probes {
    pub list: Vec<Probe>,
    seen: BTreeMap<String, Seen>,
    hypotheses: Vec<Hypothesis>,
    fix: Option<Fix>,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

impl Probes {
    pub(super) fn listed(&mut self, probes: &[Value]) {
        self.list = probes
            .iter()
            .map(|p| Probe {
                id: text(&p["id"]),
                path: text(&p["path"]),
                line: u32::try_from(p["line"].as_u64().unwrap_or(0)).unwrap_or(0),
                expr: text(&p["expr"]),
                enabled: p["enabled"] != false,
            })
            .collect();
    }

    /// The HITS of run RUN; those of a new run replace those of the one before. Whether a probe of this list got one.
    fn hit(&mut self, run: &str, hits: &[Value]) -> bool {
        let mut any = false;
        for h in hits {
            let id = text(&h["probe"]);
            if !self.list.iter().any(|p| p.id == id) {
                continue;
            }
            let seen = self.seen.entry(id).or_default();
            if seen.run != run {
                *seen = Seen {
                    run: run.to_owned(),
                    ..Seen::default()
                };
            }
            seen.count += 1;
            seen.last.push(match &h["value"] {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            });
            if seen.last.len() > LAST {
                seen.last.remove(0);
            }
            any = true;
        }
        any
    }

    fn looked(&mut self, data: &Value) {
        let h = &data["hypothesis"];
        if h.is_object() {
            let new = Hypothesis {
                id: text(&h["id"]),
                title: text(&h["title"]),
                state: text(&h["state"]),
                evidence: h["evidence"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(text)
                    .collect(),
            };
            match self.hypotheses.iter_mut().find(|x| x.id == new.id) {
                Some(old) => *old = new,
                None => self.hypotheses.push(new),
            }
        }
        let f = &data["fix"];
        if f.is_object() {
            let files = f["files"].as_array().into_iter().flatten();
            self.fix = Some(Fix {
                agent: text(&f["agent"]),
                files: files
                    .map(|x| (text(&x["path"]), text(&x["text"])))
                    .collect(),
            });
        }
    }
}

/// The values as bars, when all of them are numbers; else the last one.
fn bars(values: &[String]) -> String {
    const STEPS: [char; 8] = [
        '\u{2581}', '\u{2582}', '\u{2583}', '\u{2584}', '\u{2585}', '\u{2586}', '\u{2587}',
        '\u{2588}',
    ];
    let numbers: Option<Vec<f64>> = values
        .iter()
        .map(|v| v.parse().ok().filter(|n: &f64| n.is_finite()))
        .collect();
    let Some(numbers) = numbers else {
        return values.last().cloned().unwrap_or_default();
    };
    let low = numbers.iter().copied().fold(0.0_f64, f64::min);
    let high = numbers.iter().copied().fold(low, f64::max);
    let span = if high > low { high - low } else { 1.0 };
    numbers
        .iter()
        .map(|n| STEPS[(((n - low) / span) * 7.0).round() as usize])
        .collect()
}

/// What an agent looks into: its hypotheses and the change that passed.
pub(super) fn investigation(probes: &Probes, data: &super::rows::Data, out: &mut Vec<DebugRow>) {
    if probes.hypotheses.is_empty() && probes.fix.is_none() {
        return;
    }
    if !section(data, out, "investigation", "Investigation") {
        return;
    }
    for h in &probes.hypotheses {
        let mut r = row("hypothesis", &h.id, &h.title);
        let evidence = h.evidence.join(" \u{b7} ");
        r.value = format!("{}: {evidence}", h.state);
        if evidence.is_empty() {
            r.value = h.state.clone();
        }
        r.current = h.state == "confirmed";
        r.more = h.state == "rejected";
        out.push(r);
    }
    if let Some(fix) = &probes.fix {
        let mut r = row("fix", &fix.agent, "A change passed its run");
        let names: Vec<&str> = fix
            .files
            .iter()
            .map(|(path, _)| super::rows::file_name(path))
            .collect();
        r.value = names.join(", ");
        out.push(r);
    }
}

pub(super) fn probe_rows(data: &super::rows::Data, out: &mut Vec<DebugRow>) {
    let probes = &data.probes;
    if probes.list.is_empty() || !section(data, out, "probes", "Probes") {
        return;
    }
    for (i, p) in probes.list.iter().enumerate() {
        let mut r = row("probe", &p.id, &p.expr);
        r.num = i64::try_from(i).unwrap_or(0);
        r.path = p.path.clone();
        r.line = p.line;
        r.current = p.enabled;
        r.value = match probes.seen.get(&p.id) {
            Some(s) => format!(
                "{} {} {}",
                s.count,
                if s.count == 1 { "hit" } else { "hits" },
                bars(&s.last)
            ),
            None => "no hits".to_owned(),
        };
        out.push(r);
    }
}

/// The name that stands at char COLUMN (from 0) of LINE, or just before it.
fn name_at(line: &str, column: usize) -> String {
    let chars: Vec<char> = line.chars().collect();
    let name = |i: usize| {
        chars
            .get(i)
            .is_some_and(|c| c.is_alphanumeric() || *c == '_')
    };
    let mut at = column.min(chars.len());
    if !name(at) && at > 0 && name(at - 1) {
        at -= 1;
    }
    if !name(at) {
        return String::new();
    }
    let mut from = at;
    while from > 0 && (name(from - 1) || chars[from - 1] == '.') {
        from -= 1;
    }
    let mut to = at;
    while name(to) {
        to += 1;
    }
    chars[from..to].iter().collect()
}

impl App {
    pub(super) fn debug_probes(&mut self, root: &Path) {
        self.probe_op(root, None);
    }

    fn probe_op(&mut self, root: &Path, op: Option<Value>) {
        let Some(d) = self.debugger.get(root) else {
            return;
        };
        let params = d.params(match op {
            Some(op) => json!({ "op": op }),
            None => json!({}),
        });
        ask!(
            self,
            root.to_path_buf(),
            DebugProbes,
            "debug/probe/op",
            params,
            DEADLINE,
            DebugMsg::Probes
        );
    }

    /// The events `debug-probes`, `debug-probe-hits` and `debug-investigation`.
    pub(crate) fn probe_told(&mut self, event: &str, data: &Value) {
        let mut told = Vec::new();
        for (root, d) in &mut self.debugger {
            let mine = data["root"] == path_text::encode(root).as_str();
            let changed = match event {
                "debug-probe-hits" => {
                    let hits = data["hits"].as_array().map_or(&[][..], Vec::as_slice);
                    d.data.probes.hit(&text(&data["run"]), hits)
                }
                "debug-probes" if mine => {
                    let list = data["probes"].as_array().map_or(&[][..], Vec::as_slice);
                    d.data.probes.listed(list);
                    true
                }
                "debug-investigation" if mine => {
                    d.data.probes.looked(data);
                    true
                }
                _ => false,
            };
            if changed {
                told.push(root.clone());
            }
        }
        for root in told {
            self.sync_debugger(&root);
        }
    }

    /// A probe on the caret's line for the name at the cursor.
    pub(super) fn probe_at_cursor(&mut self, os: u64) -> villa::Result<()> {
        let none = || villa::Error::invalid("No file is open.");
        let (tab, view) = self.shown_view(os).ok_or_else(none)?;
        let file = self.path_of_tab(tab).ok_or_else(none)?;
        let root = self.debug_root_of(&file, Some(os)).ok_or_else(none)?;
        let (line, column) = self.docs.documents().view_cursor(view).ok_or_else(none)?;
        let docs = self.docs.docs();
        let doc = docs.view_doc(view)?;
        let expr = docs.text_doc(doc, |t| {
            let at = line.checked_sub(t.begins().line)?;
            let range = t.buffer().line_chars(at)?;
            Some(name_at(&t.buffer().slice(range).to_string(), column))
        })?;
        let expr = expr.filter(|e| !e.is_empty());
        let expr = expr.ok_or_else(|| villa::Error::invalid("Put the cursor on a name first."))?;
        let op = json!({ "op": "add", "path": path_text::encode(&file), "line": line + 1, "expr": expr });
        self.probe_op(&root, Some(op));
        Ok(())
    }

    /// The probe of ROW goes, or goes off and on.
    pub(super) fn change_probe(&mut self, os: u64, row: &DebugRow, remove: bool) {
        let Some(root) = self.debug_root(os) else {
            return;
        };
        let id = usize::try_from(row.num)
            .ok()
            .and_then(|i| self.debugger.get(&root)?.data.probes.list.get(i))
            .map(|p| p.id.clone());
        let Some(id) = id else {
            return;
        };
        let op = match remove {
            true => json!({ "op": "remove", "id": id }),
            false => json!({ "op": "edit", "id": id, "enabled": !row.current }),
        };
        self.probe_op(&root, Some(op));
    }

    /// The page shows the text that each file of the agent's change would have.
    pub(super) fn review_fix(&mut self, os: u64) -> villa::Result<Changed> {
        let fix = self
            .debug_root(os)
            .and_then(|root| self.debugger.get(&root)?.data.probes.fix.clone());
        let Some(fix) = fix else {
            return Ok(Changed::Nothing);
        };
        let mut lines = Vec::new();
        for (path, new) in &fix.files {
            lines.push(path.clone());
            lines.extend(
                (1_u64..)
                    .zip(new.lines())
                    .map(|(n, l)| format!("{n:>4}  {l}")),
            );
            lines.push(String::new());
        }
        let place = Place {
            what: What::Fix,
            session: fix.agent.clone(),
            reference: String::new(),
            of: fix.agent.clone(),
            offset: 0,
        };
        self.open_code(os, place)?;
        self.show_lines(lines);
        Ok(self.all_dirty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches: hits of the run before counted with those of this run, and a probe of another project taking a hit
    #[test]
    fn a_probe_counts_the_hits_of_the_run_that_is_recorded_now() {
        let mut p = Probes::default();
        p.listed(&[json!({"id": "p1", "path": "a.py", "line": 3, "expr": "qty", "enabled": true})]);
        assert!(p.hit("r1", &[json!({"probe": "p1", "value": "2"})]));
        assert!(p.hit("r2", &[json!({"probe": "p1", "value": "4"})]));
        assert!(!p.hit("r2", &[json!({"probe": "p9", "value": "4"})]));
        assert_eq!(p.seen["p1"].count, 1);
        assert_eq!(bars(&["0".into(), "7".into()]), "\u{2581}\u{2588}");
        assert_eq!(bars(&["1".into(), "'a'".into()]), "'a'");
        assert_eq!(name_at("    order = item.qty + 1", 20), "item.qty");
        assert_eq!(name_at("a + b", 2), "");
    }

    // Catches: a second word of the agent on one hypothesis standing as a second hypothesis
    #[test]
    fn a_hypothesis_keeps_its_row() {
        let mut p = Probes::default();
        let told = |state: &str| json!({"hypothesis": {"id": "h1", "title": "t", "state": state, "evidence": ["stop 3"]}});
        p.looked(&told("open"));
        p.looked(&told("rejected"));
        assert_eq!(p.hypotheses.len(), 1);
        assert_eq!(p.hypotheses[0].state, "rejected");
    }
}
