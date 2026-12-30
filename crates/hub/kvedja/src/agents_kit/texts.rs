//! The kit's texts, built in from the repository's `agents/kit/`: each is a skill with a `name` and a `description` in
//! its front matter, versioned with drgnx.

/// One text of the kit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Text {
    /// The skill's name (`drgnx-search-and-read`), also its folder and file name where a CLI takes files.
    pub name: &'static str,
    /// The file as shipped: front matter, then the body.
    pub source: &'static str,
}

/// Every text of the kit, in the order the instructions block names them.
pub const TEXTS: &[Text] = &[
    Text {
        name: "drgnx-search-and-read",
        source: include_str!("../../../../../agents/kit/search-and-read.md"),
    },
    Text {
        name: "drgnx-edit",
        source: include_str!("../../../../../agents/kit/edit.md"),
    },
    Text {
        name: "drgnx-wait",
        source: include_str!("../../../../../agents/kit/wait.md"),
    },
    Text {
        name: "drgnx-knowledge",
        source: include_str!("../../../../../agents/kit/knowledge.md"),
    },
    Text {
        name: "drgnx-design",
        source: include_str!("../../../../../agents/kit/design.md"),
    },
    Text {
        name: "drgnx-track",
        source: include_str!("../../../../../agents/kit/track.md"),
    },
    Text {
        name: "drgnx-agents",
        source: include_str!("../../../../../agents/kit/agents.md"),
    },
];

impl Text {
    /// The text without its front matter, for a CLI that takes plain instructions.
    pub fn body(&self) -> &'static str {
        let s = self.source;
        let Some(rest) = s.strip_prefix("---\n") else {
            return s;
        };
        match rest.find("\n---\n") {
            Some(end) => rest[end + 5..].trim_start_matches('\n'),
            None => s,
        }
    }

    /// The front matter's `description`.
    pub fn description(&self) -> &'static str {
        self.source
            .lines()
            .find_map(|l| l.strip_prefix("description: "))
            .unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    //! Every tool and op an agent-facing text names is a row of the hub's tool table, so a rename cannot leave a dead name
    //! in a text again. test-pattern: A (one table, every text).

    use std::collections::BTreeSet;

    use regex::Regex;

    use super::TEXTS;

    /// `TOOL op=OP` in TEXT, as an agent would call it (`mcp__drgnx__` before the tool is dropped).
    fn calls(text: &str) -> BTreeSet<(String, String)> {
        let re = Regex::new(r"(?:mcp__drgnx__)?\b(work|memory|hub|code|change|tx) op=([a-z_]+)")
            .unwrap();
        re.captures_iter(text)
            .map(|c| (c[1].to_owned(), c[2].to_owned()))
            .collect()
    }

    #[test]
    fn every_op_an_agent_text_names_is_in_the_tool_table() {
        let mut texts: Vec<(String, String)> = TEXTS
            .iter()
            .map(|t| (t.name.to_owned(), t.source.to_owned()))
            .collect();
        for (name, text) in [
            ("WENT_AWAY", mimir::bridge::WENT_AWAY),
            ("RESTARTING", mimir::bridge::RESTARTING),
            ("BOOTSTRAP", crate::agents_kit::events::BOOTSTRAP),
            ("hook.rs", include_str!("hook.rs")),
        ] {
            texts.push((name.to_owned(), text.to_owned()));
        }
        // the refusal texts build `code` calls from a literal op: `code_call(cx, "symbols", …)`
        let code_ops = Regex::new(r#"code_call\(\s*cx,\s*"([a-z_]+)""#).unwrap();
        let mut named: BTreeSet<(String, String, String)> = BTreeSet::new();
        for (name, text) in &texts {
            for (tool, op) in calls(text) {
                named.insert((name.clone(), tool, op));
            }
            for c in code_ops.captures_iter(text) {
                named.insert((name.clone(), "code".into(), c[1].to_owned()));
            }
        }
        assert!(named.len() > 10, "the scan found too few names: {named:?}");
        let missing: Vec<_> = named
            .iter()
            .filter(|(_, tool, op)| {
                !verk::table::TOOL_TABLE
                    .iter()
                    .any(|r| r.tool == tool && r.op == op)
            })
            .collect();
        assert!(missing.is_empty(), "names that no row serves: {missing:?}");
    }
}
