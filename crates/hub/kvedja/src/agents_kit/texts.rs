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
