//! Cargo's JSON messages (`--message-format=json`) read into [`Diag`]s: the compiler's and clippy's own words about one
//! span, which a rule turns into an edit.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// One diagnostic at one span of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diag {
    /// The file, as a path under the root the check ran in.
    pub file: PathBuf,
    pub byte_start: usize,
    pub byte_end: usize,
    /// The line of the span's start (1 based).
    pub line: usize,
    /// The diagnostic's code: `clippy::unwrap_used`, `unused_variables`, `E0061`.
    pub code: String,
    /// The lint's name; empty for a compiler error with a number.
    pub lint: String,
    pub message: String,
    /// `error` or `warning` (the other levels are dropped).
    pub level: String,
    /// The span lies in the expansion of a macro: the text there is not the user's.
    pub from_macro: bool,
    /// What the compiler says the callee is, from its note "… defined here" (`method`, `associated function`,
    /// `function`): a callee of our own, with its signature in the tree. None when the note is not there.
    pub defined: Option<String>,
}

impl Diag {
    pub fn is_error(&self) -> bool {
        self.level == "error"
    }
}

#[derive(Deserialize)]
struct Line {
    reason: String,
    message: Option<Msg>,
}

#[derive(Deserialize)]
struct Msg {
    level: String,
    message: String,
    code: Option<Code>,
    spans: Vec<Span>,
    #[serde(default)]
    children: Vec<Child>,
}

/// A note or help under a message.
#[derive(Deserialize)]
struct Child {
    message: String,
}

#[derive(Deserialize)]
struct Code {
    code: String,
}

#[derive(Deserialize)]
struct Span {
    file_name: String,
    byte_start: usize,
    byte_end: usize,
    line_start: usize,
    is_primary: bool,
    expansion: Option<Box<Expansion>>,
}

/// The macro call that a span's code comes from.
#[derive(Deserialize)]
struct Expansion {
    /// Where the macro is called.
    span: Option<Span>,
}

/// SPAN when it lies in a file of the tree at ROOT, else the macro call it comes from, outward, that does: an error in
/// the expansion of a std macro (`format!`, `vec!`) belongs to the code that calls the macro, never to the toolchain's
/// own file. None when no span on the way is the tree's.
fn in_tree<'s>(span: &'s Span, root: &Path) -> Option<&'s Span> {
    let mut s = span;
    loop {
        let p = Path::new(&s.file_name);
        if p.is_relative() || p.starts_with(root) {
            return Some(s);
        }
        s = s.expansion.as_ref()?.span.as_ref()?;
    }
}

/// Whether CODE is a compiler error number (`E0061`), which `-W` cannot name.
pub fn is_error_number(code: &str) -> bool {
    code.len() > 1 && code.starts_with('E') && code[1..].bytes().all(|b| b.is_ascii_digit())
}

/// The diagnostics in OUT (cargo's stdout), each once: a warning or an error with a primary span. A line that is not
/// JSON, and a message with no span, are skipped. Files are joined to ROOT.
pub fn parse(out: &str, root: &Path) -> Vec<Diag> {
    let mut diags: Vec<Diag> = Vec::new();
    let mut seen = HashSet::new();
    for line in out.lines() {
        let Ok(l) = serde_json::from_str::<Line>(line) else {
            continue;
        };
        let Some(m) = l.message.filter(|_| l.reason == "compiler-message") else {
            continue;
        };
        if m.level != "error" && m.level != "warning" {
            continue;
        }
        let Some(primary) = m.spans.iter().find(|s| s.is_primary) else {
            continue;
        };
        let from_macro = primary.expansion.is_some();
        let Some(s) = in_tree(primary, root) else {
            continue;
        };
        let code = m.code.map(|c| c.code).unwrap_or_default();
        let file = if Path::new(&s.file_name).is_absolute() {
            PathBuf::from(&s.file_name)
        } else {
            root.join(&s.file_name)
        };
        let d = Diag {
            file,
            byte_start: s.byte_start,
            byte_end: s.byte_end,
            line: s.line_start,
            lint: if is_error_number(&code) {
                String::new()
            } else {
                code.clone()
            },
            code,
            message: m.message,
            level: m.level,
            from_macro,
            defined: m
                .children
                .iter()
                .find_map(|c| c.message.strip_suffix(" defined here").map(str::to_string)),
        };
        // the same span comes once for each target of the package (library and test build)
        let key = (
            d.file.clone(),
            d.byte_start,
            d.byte_end,
            d.code.clone(),
            d.message.clone(),
        );
        if seen.insert(key) {
            diags.push(d);
        }
    }
    diags
}
