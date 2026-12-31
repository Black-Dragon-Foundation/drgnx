//! The chunker's rules of each tree-sitter language, from its pack (language packs Task 5): the manifest's docs rules
//! and `queries/chunks.scm`. The grammars come from the pack registry (`skald::registry`): the libraries the pack job
//! built, never a crate linked into the hub. What is built from them lives in a [`super::ParserSet`]; this file holds
//! the [`Kinds`] of one snapshot of the languages and the pure functions.

use super::engine::{DocKind, Spec};
use crate::files::{Class, Lang};
use skald::builtin::Languages;
use skald::manifest::{DocMember, Helper, Hrafn, Manifest};
use std::sync::{Arc, OnceLock};

/// The kinds Hrafn parses in one snapshot of the languages, with what is derived from it: made once with the snapshot
/// and never changed.
pub struct Kinds {
    languages: Arc<Languages>,
    /// The language and the place in the snapshot's manifests of each pack whose `[hrafn]` section names its
    /// `chunks.scm`.
    packs: Vec<(Lang, usize)>,
    langs: Vec<Lang>,
    interpreters: Vec<(regex::Regex, Lang)>,
    inline: crate::inline_scan::Lists,
}

impl Kinds {
    pub fn new(languages: Arc<Languages>) -> Kinds {
        let (mut packs, mut langs, mut interpreters) = (Vec::new(), Vec::new(), Vec::new());
        for (i, m) in languages.manifests().iter().enumerate() {
            let Some(h) = m.hrafn.as_ref().filter(|h| h.chunks.is_some()) else {
                continue;
            };
            let Some(lang) = Lang::of_pack(&h.lang) else {
                continue;
            };
            packs.push((lang, i));
            langs.push(lang);
            interpreters.extend(
                m.files
                    .shebangs
                    .iter()
                    .filter_map(|re| Some((regex::Regex::new(re).ok()?, lang))),
            );
        }
        Kinds {
            inline: crate::inline_scan::lists_of(&languages),
            languages,
            packs,
            langs,
            interpreters,
        }
    }

    /// The kinds of the set that this program opened.
    pub fn opened() -> &'static Arc<Kinds> {
        static OPENED: OnceLock<Arc<Kinds>> = OnceLock::new();
        OPENED.get_or_init(|| Arc::new(Kinds::new(skald::builtin::opened())))
    }

    /// The node kinds that inline values look for, over every grammar of the snapshot.
    pub fn inline_lists(&self) -> &crate::inline_scan::Lists {
        &self.inline
    }

    /// The snapshot that these are of.
    pub fn languages(&self) -> &Arc<Languages> {
        &self.languages
    }

    /// The languages Hrafn parses with a grammar, in the order of their packs.
    pub(crate) fn langs(&self) -> &[Lang] {
        &self.langs
    }

    fn all(&self) -> impl Iterator<Item = (Lang, &Manifest, &Hrafn)> {
        self.packs.iter().filter_map(|&(lang, i)| {
            let m = self.languages.manifests().get(i)?;
            Some((lang, m, m.hrafn.as_ref()?))
        })
    }

    fn pack(&self, lang: Lang) -> Option<(&Manifest, &Hrafn)> {
        self.all().find(|p| p.0 == lang).map(|p| (p.1, p.2))
    }

    /// The language that NAME (`Lang::as_str`, as the index stores it) names; anything else is text.
    pub fn lang(&self, name: &str) -> Lang {
        [Lang::ORG, Lang::MARKDOWN, Lang::NOTEBOOK]
            .into_iter()
            .chain(self.langs.iter().copied())
            .find(|l| l.as_str() == name)
            .unwrap_or(Lang::TEXT)
    }

    /// A path's language and class as the file list gives them; HEAD is the first bytes of the file (for a `#!` line).
    pub fn classify(&self, path: &str, head: &[u8]) -> (Lang, Class) {
        let lang = crate::files::lang_of(self, path, head);
        (lang, crate::files::class_of(self, path, lang))
    }

    /// The language a file extension (without the dot) says: its pack's `[hrafn] extensions`, else `[files]
    /// extensions`.
    pub(crate) fn of_extension(&self, ext: &str) -> Lang {
        self.all()
            .find(|(_, m, h)| {
                h.extensions
                    .as_ref()
                    .unwrap_or(&m.files.extensions)
                    .iter()
                    .any(|e| e == ext)
            })
            .map_or(Lang::TEXT, |p| p.0)
    }

    /// The language whose pack claims the interpreter BASE of a `#!` line.
    pub(crate) fn of_interpreter(&self, base: &str) -> Option<Lang> {
        self.interpreters
            .iter()
            .find(|(re, _)| re.is_match(base))
            .map(|p| p.1)
    }

    /// Whether the file name NAME ends as a test's does (`_test.rs`).
    pub(crate) fn is_test_name(&self, name: &str) -> bool {
        self.all()
            .flat_map(|p| p.2.tests.iter())
            .any(|s| name.ends_with(s.as_str()))
    }

    /// LANG as people write it: its pack's name.
    pub(crate) fn display_name(&self, lang: Lang) -> Option<&str> {
        self.pack(lang).map(|(m, _)| m.name.as_str())
    }

    /// The character a metavariable's `$` becomes in LANG's patterns.
    pub(crate) fn sigil(&self, lang: Lang) -> char {
        self.pack(lang)
            .and_then(|(_, h)| h.sigil.as_deref()?.chars().next())
            .unwrap_or('$')
    }

    /// The colour query of the language PACK, which the editor compiles.
    pub(super) fn highlights_source(&self, pack: &str) -> Option<&str> {
        self.languages.file(pack, "queries/highlights.scm")
    }

    /// The named helpers LANG's pack asks for.
    pub(crate) fn helpers(&self, lang: Lang) -> &[Helper] {
        self.pack(lang).map_or(&[], |(_, h)| h.helpers.as_slice())
    }

    /// The text of the file FILE of LANG's pack (empty when it has none: it then compiles to nothing).
    fn text_of(&self, lang: Lang, name: &str) -> &str {
        let pack = self.pack(lang).map(|(m, _)| m.pack.as_str());
        pack.and_then(|pack| self.languages.file(pack, name))
            .unwrap_or_default()
    }

    /// (pack.toml, queries/chunks.scm) of LANG's pack.
    pub(super) fn source(&self, lang: Lang) -> (&str, &str) {
        let chunks = self.pack(lang).and_then(|(_, h)| h.chunks.as_deref());
        (
            self.text_of(lang, "pack.toml"),
            self.text_of(lang, chunks.unwrap_or("queries/chunks.scm")),
        )
    }

    /// LANG's `tags.scm`.
    pub(super) fn tags_source(&self, lang: Lang) -> &str {
        let tags = self.pack(lang).and_then(|(_, h)| h.tags.as_deref());
        self.text_of(lang, tags.unwrap_or("queries/tags.scm"))
    }

    /// LANG's `folds.scm`.
    pub(super) fn folds_source(&self, lang: Lang) -> &str {
        self.text_of(lang, "queries/folds.scm")
    }

    /// LANG's doc rules.
    pub(super) fn docs(&self, lang: Lang) -> skald::manifest::Docs {
        self.pack(lang)
            .and_then(|(_, h)| h.docs.clone())
            .unwrap_or_default()
    }

    /// LANG's chunking rules built on LANGUAGE (its grammar). A pack that does not compile against its grammar is a
    /// bug a test pins.
    pub(super) fn build_with(
        &self,
        lang: Lang,
        language: &tree_sitter::Language,
    ) -> Result<Spec, String> {
        let (_, scm) = self.source(lang);
        let (_, h) = self.pack(lang).ok_or("no such pack")?;
        let docs = h.docs.clone().unwrap_or_default();
        spec_from(language, scm, &docs)
    }

    /// The name of the grammar LANG's pack owns (its first `:grammars` entry with a repository).
    pub(crate) fn grammar_name<'a>(&'a self, lang: &'a Lang) -> &'a str {
        self.pack(*lang)
            .and_then(|(m, _)| m.grammars.iter().find(|g| g.repo.is_some()))
            .map_or(lang.as_str(), |g| g.name.as_str())
    }

    pub(super) fn pack_name<'a>(&'a self, lang: &'a Lang) -> &'a str {
        self.pack(*lang)
            .map_or(lang.as_str(), |(m, _)| m.pack.as_str())
    }

    /// The packs whose grammar the hub parses with, as (pack, grammar): what the doctor checks is built.
    pub fn hub_grammars(&self) -> Vec<(&str, &str)> {
        self.all()
            .map(|(_, m, _)| {
                let grammar = m.grammars.iter().find(|g| g.repo.is_some());
                let named = grammar.map_or(m.pack.as_str(), |g| g.name.as_str());
                (m.pack.as_str(), named)
            })
            .collect()
    }
}

fn doc_kind(m: &DocMember) -> DocKind {
    match m {
        DocMember::Line => DocKind::Line,
        DocMember::Block => DocKind::Block,
        DocMember::Docstring => DocKind::Docstring,
    }
}

/// SCM (a `chunks.scm`) compiled against LANGUAGE with the doc rules DOCS: a built-in pack's, or a fetched pack's in the
/// worker.
pub(super) fn spec_from(
    language: &tree_sitter::Language,
    scm: &str,
    docs: &skald::manifest::Docs,
) -> Result<Spec, String> {
    let members: Vec<DocKind> = docs.members.iter().map(doc_kind).collect();
    let top: Vec<DocKind> = docs.top.iter().map(doc_kind).collect();
    Spec::new(
        language,
        scm,
        docs.line.as_deref(),
        docs.block.is_some(),
        &members,
        &top,
    )
}
