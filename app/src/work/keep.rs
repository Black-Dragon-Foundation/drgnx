//! The words of the Work view's fields are there after the editor ends and starts again: each project has a draft with a
//! journal, as a message to an agent has (`agents::drafts`), so that "Delete a text" looks into it. The fields of the
//! surfaces and the kept ones ([`Left`]) are what is so, and the draft follows them.
//!
//! A field is three lines of the draft: what it asks and what went out, what the field says, and the words that went out.
//! The words stand as they are, so that a search finds them.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{Asking, Left, Written, is_panel};
use crate::frame::App;

/// The name of the draft of a project's fields among the drafts has this before the project's folder.
pub(crate) const WORK_DRAFT: &str = "work/";

/// Said of a write that was on its way when the editor ended.
const ENDED: &str = "The editor ended before the hub answered. Enter sends it again.";

/// Stands for the words in the parameters of a write, which are on a line of their own.
const WORDS: &str = "$words";

fn draft_name(root: &Path) -> String {
    format!("{WORK_DRAFT}{}", root.display())
}

/// The first line of a field.
struct Head {
    asking: Asking,
    /// It was in a left panel.
    panel: bool,
    sent: Option<Sent>,
}

struct Sent {
    params: Value,
    lost: bool,
    refused: String,
}

impl Head {
    fn line(&self) -> String {
        let (ask, id) = match &self.asking {
            Asking::New { parent } => ("new", parent.as_ref()),
            Asking::Type { id } => ("type", Some(id)),
            Asking::Title { id } => ("title", Some(id)),
            Asking::Note { id } => ("note", Some(id)),
            Asking::Move { id } => ("move", Some(id)),
            Asking::State { id } => ("state", Some(id)),
            Asking::Label { id } => ("label", Some(id)),
        };
        let sent = self
            .sent
            .as_ref()
            .map(|s| json!({ "params": s.params, "lost": s.lost, "refused": s.refused }));
        json!({ "ask": ask, "id": id, "panel": self.panel, "sent": sent }).to_string()
    }

    /// None: LINE is not a first line.
    fn of(line: &str) -> Option<Head> {
        let head: Value = serde_json::from_str(line).ok()?;
        let id = head["id"].as_str().map(str::to_owned);
        let asking = match (head["ask"].as_str()?, id) {
            ("new", parent) => Asking::New { parent },
            ("type", Some(id)) => Asking::Type { id },
            ("title", Some(id)) => Asking::Title { id },
            ("note", Some(id)) => Asking::Note { id },
            ("move", Some(id)) => Asking::Move { id },
            ("state", Some(id)) => Asking::State { id },
            ("label", Some(id)) => Asking::Label { id },
            _ => return None,
        };
        let sent = &head["sent"];
        let sent = sent.is_object().then(|| Sent {
            params: sent["params"].clone(),
            lost: sent["lost"].as_bool().unwrap_or_default(),
            refused: sent["refused"].as_str().unwrap_or_default().to_owned(),
        });
        Some(Head {
            asking,
            panel: head["panel"].as_bool().unwrap_or_default(),
            sent,
        })
    }
}

/// VALUE with each FROM in it as TO.
fn swapped(value: &Value, from: &Value, to: &Value) -> Value {
    if value == from {
        return to.clone();
    }
    match value {
        Value::Array(all) => all.iter().map(|v| swapped(v, from, to)).collect(),
        Value::Object(all) => Value::Object(
            all.iter()
                .map(|(key, v)| (key.clone(), swapped(v, from, to)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The three lines of one field, after TEXT.
fn put_field(
    text: &mut String,
    asking: &Asking,
    panel: bool,
    typed: &str,
    written: Option<&Written>,
) {
    // a field that is as good as empty keeps nothing
    if written.is_none() && typed.trim().is_empty() {
        return;
    }
    let sent = written.map(|w| Sent {
        params: swapped(&w.params, &json!(w.words), &json!({ WORDS: true })),
        lost: w.lost,
        refused: w.refused.clone(),
    });
    let head = Head {
        asking: asking.clone(),
        panel,
        sent,
    };
    let one_line = |words: &str| words.replace('\n', " ");
    let words = written.map_or_else(String::new, |w| one_line(&w.words));
    for line in [head.line(), one_line(typed), words] {
        text.push_str(&line);
        text.push('\n');
    }
}

impl App {
    /// The draft of each project that has a Work view follows its fields; a draft that is read now gives back the fields
    /// of before. Whether it gave one.
    pub(crate) fn keep_work_fields(&mut self, b: &saman::Blocking) -> bool {
        if self.unsaved.journals.is_none() {
            return false;
        }
        let surfaces = self.work.surfaces.values();
        let mut roots: BTreeSet<PathBuf> = surfaces.filter_map(|s| s.of.clone()).collect();
        roots.extend(self.work.left.iter().map(|l| l.root.clone()));
        roots.extend(self.work.kept.keys().cloned());
        let mut came = false;
        for root in roots {
            let Some(doc) = self.draft_doc(&draft_name(&root)) else {
                continue;
            };
            if self.work.kept.insert(root.clone(), doc) != Some(doc) {
                let held = self.draft_text(doc);
                came |= self.read_work_fields(&root, &held);
            }
            let text = self.work_fields_text(&root);
            if self.draft_text(doc) != text {
                self.put_draft(b, doc, &text);
            }
        }
        if came {
            self.sync_work();
        }
        came
    }

    /// What the draft of the project at ROOT holds: its fields that are open and the kept ones.
    fn work_fields_text(&self, root: &Path) -> String {
        let mut text = String::new();
        for (key, s) in &self.work.surfaces {
            if s.of.as_deref() != Some(root) {
                continue;
            }
            let Some(asking) = &s.asking else {
                continue;
            };
            let typed = self.engine.peek(s.core.entry);
            let written = s.written.as_ref();
            put_field(&mut text, asking, is_panel(*key), &typed, written);
        }
        for l in self.work.left.iter().filter(|l| l.root == root) {
            let written = l.written.as_ref();
            put_field(&mut text, &l.asking, l.panel, &l.typed, written);
        }
        text
    }

    /// The fields that HELD, a draft of the project at ROOT, has and the editor does not: they are kept for a surface
    /// of the project. Whether there was one.
    fn read_work_fields(&mut self, root: &Path, held: &str) -> bool {
        let mut came = false;
        let now = self.work_fields_text(root);
        let lines: Vec<&str> = held.lines().collect();
        for &[head, typed, words] in lines.as_chunks::<3>().0 {
            let Some(head) = Head::of(head) else {
                continue;
            };
            let live: Vec<&str> = now.lines().collect();
            let same = |l: &[&str; 3]| {
                l[1] == typed && Head::of(l[0]).is_some_and(|h| h.asking == head.asking)
            };
            if live.as_chunks::<3>().0.iter().any(same) {
                continue;
            }
            let written = head.sent.map(|sent| {
                self.work.last += 1;
                // no answer can come for one that was on its way: it goes again with its `req`
                let ended = sent.refused.is_empty();
                Written {
                    asking: head.asking.clone(),
                    words: words.to_owned(),
                    params: swapped(&sent.params, &json!({ WORDS: true }), &json!(words)),
                    undo: None,
                    field: self.work.last,
                    lost: sent.lost || ended,
                    refused: if ended {
                        ENDED.to_owned()
                    } else {
                        sent.refused
                    },
                }
            });
            self.work.left.push(Left {
                key: u64::MAX,
                panel: head.panel,
                root: root.to_path_buf(),
                asking: head.asking,
                typed: typed.to_owned(),
                written,
            });
            came = true;
        }
        came
    }

    /// The draft SESSION is deleted: the fields of its project close, and the kept ones go, or they would write it
    /// again.
    pub(crate) fn drop_work_draft(&mut self, session: &str) {
        self.work.left.retain(|l| draft_name(&l.root) != session);
        self.work.kept.retain(|root, _| draft_name(root) != session);
        for s in self.work.surfaces.values_mut() {
            if s.of.as_deref().is_none_or(|of| draft_name(of) != session) || s.asking.is_none() {
                continue;
            }
            (s.asking, s.sent, s.written) = (None, None, None);
            s.refused.clear();
            s.version += 1;
            let entry = s.core.entry;
            self.engine.write(tafl::Origin::Model, |w| {
                entry.set(w, String::new());
            });
        }
    }

    /// What the draft of the fields of window OS's project holds, for a test.
    pub fn work_draft_text(&self, os: u64) -> Option<String> {
        let doc = self.work.kept.get(self.root_at(os)?)?;
        Some(self.draft_text(*doc))
    }
}
