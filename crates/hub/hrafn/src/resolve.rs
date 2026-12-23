//! The resolver (agent workbench, spec §5.2 and §5.4): which uses of a name reach one definition. `change rename` and the
//! other change ops apply only to the sites that [`uses_of`] proves; the rest are listed as ambiguous, with the reason. `tx
//! check` asks [`unresolved`] for the names of a changed file that nothing defines.
//!
//! Rust first: a definition and the uses that reach it through `use` items, paths and the module tree. A language with no
//! resolver here has every site ambiguous (`NoGrammar`).

use std::collections::BTreeMap;

use crate::chunk::ParserSet;

/// The definition that a resolver asks about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefRef {
    pub path: String,
    pub name: String,
    /// The type or trait that holds the definition (a method), when it has one.
    pub definer: Option<String>,
}

/// A use of a name, and what is known of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Site {
    /// The use reaches the definition: the grammar and the module tree prove it.
    Proven { path: String, line: u32, col: u32 },
    /// The use may reach the definition; WHY says what is missing.
    Ambiguous {
        path: String,
        line: u32,
        why: AmbiguousWhy,
    },
}

/// Why a site is not proven.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AmbiguousWhy {
    /// Another type has a definition of the same name, and the receiver's type is not known.
    SameNameOtherType,
    /// The use is in the body of a macro.
    MacroBody,
    /// The name comes through a re-export that the resolver does not follow.
    ReExport,
    /// A glob import may bring the name.
    GlobImport,
    /// The file's language has no resolver.
    NoGrammar,
}

/// The files of a view and their text.
pub trait ResolveView {
    /// Every file of the view, by path.
    fn files(&self) -> villa::Result<Vec<String>>;
    /// The text of PATH; none for a file that is not there.
    fn text(&self, path: &str) -> villa::Result<Option<String>>;
}

/// A view over texts that the caller holds: the overlay's texts, or the texts of a test.
#[derive(Clone, Debug, Default)]
pub struct Texts(pub BTreeMap<String, String>);

impl ResolveView for Texts {
    fn files(&self) -> villa::Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn text(&self, _path: &str) -> villa::Result<Option<String>> {
        Ok(None)
    }
}

/// The uses of DEF in the files of VIEW, parsed with SET, in path and line order.
pub fn uses_of(
    _b: &saman::Blocking,
    _set: &ParserSet,
    _view: &impl ResolveView,
    _def: &DefRef,
) -> villa::Result<Vec<Site>> {
    Ok(Vec::new())
}

/// The names that TEXT (the file PATH of VIEW) calls with no definition in sight: not defined in the file, not imported, not
/// brought by a glob import, and not defined in any file of the view. A pair is the line and the name.
pub fn unresolved(
    _b: &saman::Blocking,
    _set: &ParserSet,
    _view: &impl ResolveView,
    _path: &str,
    _text: &str,
) -> villa::Result<Vec<(u32, String)>> {
    Ok(vec![(0, "stub".to_owned())])
}
