//! The usage golden: names of drgnx's own tree at a pinned commit ([`USAGES_PIN`]), each with its definitions and the
//! files that use it, written down by reading the code. A run asks `find_usages` (and, for a `text` case, the search) of
//! an index of the pinned files, and every listed definition and site must be found: a pattern the reference queries
//! miss fails a row, not an agent's search.
//!
//! - A case's `kind` says what it tests ([`KINDS`]): a type, a constant, a static, a struct field, a call through
//!   `Self::`, a call through a module path, a plain call, a trait's method, a method, a type inside a generic, a type
//!   in an `impl` head, a macro, a `Type::name` path, or an exact text.
//! - Each definition is `(path, first line)`; each site is a file. A definition counts as found when the answer's
//!   definitions hold it, a site when the answer's places hold its file (the text kind: its hits).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, BufRead};
use std::path::Path;

/// The commit the golden's lines and files are of (drgnx's `rel/0.1.0` when it was written).
pub const USAGES_PIN: &str = "400ed833f5af8f2513714e810384da73fa6f9ded";
/// The kinds a case may have.
pub const KINDS: [&str; 13] = [
    "type",
    "const",
    "static",
    "field",
    "self-call",
    "path-call",
    "call",
    "trait-method",
    "method",
    "generic",
    "impl",
    "macro",
    "qualified",
];
/// The kind of a case answered by the search's exact route, not by the usages.
pub const TEXT: &str = "text";

/// One name and where it lives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsageCase {
    pub id: String,
    /// One of [`KINDS`] or [`TEXT`].
    pub kind: String,
    /// The name as `find_usages` is asked it (`Type::name` for a path), or the text.
    pub name: String,
    /// `(path, first line)` of each definition.
    pub defs: Vec<(String, u32)>,
    /// The files that use it.
    pub sites: Vec<String>,
}

/// What a run found for one case.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageAnswer {
    /// `(path, first line)` of the definitions found.
    pub defs: Vec<(String, u32)>,
    /// The files of the places found.
    pub sites: Vec<String>,
}

/// A run's scores.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageReport {
    /// Per kind: the definitions and sites found, and those listed.
    pub kinds: BTreeMap<String, (usize, usize)>,
    /// Each one not found: `<id>: def <path>:<line>` or `<id>: site <path>`.
    pub misses: Vec<String>,
}

impl UsageReport {
    /// The share of all listed definitions and sites that were found.
    pub fn recall(&self) -> f64 {
        let (found, listed) = self
            .kinds
            .values()
            .fold((0, 0), |(f, l), (kf, kl)| (f + kf, l + kl));
        if listed == 0 {
            return 0.0;
        }
        found as f64 / listed as f64
    }
}

/// The golden at PATH.
pub fn read_usages(b: &saman::Blocking, path: &Path) -> io::Result<Vec<UsageCase>> {
    let f = std::io::BufReader::new(eitri::fs::open(b, path)?);
    f.lines()
        .filter(|l| l.as_ref().map_or(true, |l| !l.trim().is_empty()))
        .map(|l| serde_json::from_str(&l?).map_err(io::Error::other))
        .collect()
}

/// The scores of CASES, each answered by ANSWERS (by id; a case with no answer finds nothing).
pub fn score(cases: &[UsageCase], answers: &BTreeMap<String, UsageAnswer>) -> UsageReport {
    let none = UsageAnswer::default();
    let mut r = UsageReport::default();
    for c in cases {
        let a = answers.get(&c.id).unwrap_or(&none);
        let (found, listed) = r.kinds.entry(c.kind.clone()).or_default();
        for (path, line) in &c.defs {
            *listed += 1;
            if a.defs.iter().any(|(p, l)| p == path && l == line) {
                *found += 1;
            } else {
                r.misses.push(format!("{}: def {path}:{line}", c.id));
            }
        }
        for path in &c.sites {
            *listed += 1;
            if a.sites.contains(path) {
                *found += 1;
            } else {
                r.misses.push(format!("{}: site {path}", c.id));
            }
        }
    }
    r
}
