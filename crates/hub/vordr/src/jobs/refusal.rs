//! What a pack may say and no job can run with: a refusal that belongs to one entry, toolchain or cache. The pack is read, so
//! every other stage works; a check that uses the entry is refused with it ([`JobPack::refused`]), and `jobs pack lint`
//! names them all ([`super::lint`]).

use std::ops::Range;

use forseti::Canon;

use super::{Cx, JobPack, LintError};

/// Whose refusal it is, by name: a stage's or an artifact's, or that of a table which entries name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Of {
    Entry(String),
    Toolchain(String),
    Cache(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// None: not yet given by the reader ([`Cx::own`]), or a preset's, whose list is its own.
    pub of: Option<Of>,
    pub error: LintError,
}

impl Cx<'_> {
    /// A refusal of what is being read; [`Cx::own`] says whose it is.
    pub(crate) fn refuse(&mut self, span: Option<Range<usize>>, msg: impl Into<String>) {
        let error = LintError {
            file: self.file.to_string(),
            line: self.line(span),
            msg: msg.into(),
        };
        self.refusals.push(Refusal { of: None, error });
    }

    /// The refusals since the last call are OF's.
    pub(crate) fn own(&mut self, of: Of) {
        for r in self.refusals.iter_mut().filter(|r| r.of.is_none()) {
            r.of = Some(of.clone());
        }
    }

    /// Everything that is wrong with the text: what refuses the whole of it, then what refuses a part.
    pub(crate) fn all(self) -> Vec<LintError> {
        let parts = self.refusals.into_iter().map(|r| r.error);
        self.errs.into_iter().chain(parts).collect()
    }
}

impl JobPack {
    /// Why no job can run the entry NAME, whose resolved form is CANON ([`JobPack::resolve`]): its own refusals and those of
    /// its toolchain, its caches and its project preset. Empty: it can. The entries it needs or uses are asked for their own.
    pub fn refused(&self, name: &str, canon: &Canon) -> Vec<&LintError> {
        let Some(e) = self.entry(name) else {
            return vec![];
        };
        let has_cache = |n: &str| match canon.get("caches") {
            Some(Canon::List(l)) => l
                .iter()
                .any(|c| matches!(c.get("name"), Some(Canon::Str(s)) if s == n)),
            _ => false,
        };
        let own = self.refusals.iter().filter(|r| match &r.of {
            Some(Of::Entry(n)) => n == name,
            Some(Of::Toolchain(n)) => e.toolchain.as_ref() == Some(n),
            Some(Of::Cache(n)) => has_cache(n),
            None => false,
        });
        let preset = self
            .presets
            .iter()
            .filter(|p| e.preset.as_ref() == Some(&p.name))
            .flat_map(|p| &p.refusals);
        own.map(|r| &r.error).chain(preset).collect()
    }

    /// Whether the pack has what OF names.
    pub(super) fn has(&self, of: &Of) -> bool {
        match of {
            Of::Entry(n) => self.entry(n).is_some(),
            Of::Toolchain(n) => self.toolchains.iter().any(|t| &t.name == n),
            Of::Cache(n) => self.caches.iter().any(|c| &c.name == n),
        }
    }
}
