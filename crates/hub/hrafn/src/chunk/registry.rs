//! The chunker's rules of each tree-sitter language, from its pack (language packs Task 5): the manifest's docs rules
//! and `queries/chunks.scm`, compiled into the hub. The grammars come from the pack registry (`skald::registry`): the
//! libraries the pack job built, never a crate linked into the hub. What is built from them lives in a
//! [`super::ParserSet`]; this file holds the pure functions.

use super::engine::{DocKind, Spec};
use crate::files::Lang;
use skald::builtin::file;
use skald::manifest::{DocMember, Helper, Hrafn, Manifest};
use std::sync::OnceLock;

/// The built-in packs Hrafn parses: each one with a `[hrafn]` section that names its `chunks.scm`, with that section.
fn packs() -> &'static [(&'static Manifest, &'static Hrafn, Lang)] {
    static ALL: OnceLock<Vec<(&'static Manifest, &'static Hrafn, Lang)>> = OnceLock::new();
    ALL.get_or_init(|| {
        skald::builtin::manifests()
            .iter()
            .filter_map(|m| {
                let h = m.hrafn.as_ref().filter(|h| h.chunks.is_some())?;
                Some((m, h, Lang::of_pack(&h.lang)))
            })
            .collect()
    })
}

/// The languages Hrafn parses with a grammar, in the order of their packs.
pub(crate) fn langs() -> &'static [Lang] {
    static ALL: OnceLock<Vec<Lang>> = OnceLock::new();
    ALL.get_or_init(|| packs().iter().map(|p| p.2).collect())
}

fn pack(lang: Lang) -> Option<(&'static Manifest, &'static Hrafn)> {
    packs().iter().find(|p| p.2 == lang).map(|p| (p.0, p.1))
}

/// The language a file extension (without the dot) says: its pack's `[hrafn] extensions`, else `[files] extensions`.
pub(crate) fn of_extension(ext: &str) -> Lang {
    packs()
        .iter()
        .find(|(m, h, _)| {
            h.extensions
                .as_ref()
                .unwrap_or(&m.files.extensions)
                .iter()
                .any(|e| e == ext)
        })
        .map_or(Lang::TEXT, |p| p.2)
}

/// The language whose pack claims the interpreter BASE of a `#!` line.
pub(crate) fn of_interpreter(base: &str) -> Option<Lang> {
    static ALL: OnceLock<Vec<(regex::Regex, Lang)>> = OnceLock::new();
    ALL.get_or_init(|| {
        packs()
            .iter()
            .flat_map(|(m, _, lang)| {
                m.files
                    .shebangs
                    .iter()
                    .filter_map(|re| Some((regex::Regex::new(re).ok()?, *lang)))
            })
            .collect()
    })
    .iter()
    .find(|(re, _)| re.is_match(base))
    .map(|p| p.1)
}

/// The file name endings that mark a test (`_test.rs`).
pub(crate) fn test_suffixes() -> &'static [&'static str] {
    static ALL: OnceLock<Vec<&'static str>> = OnceLock::new();
    ALL.get_or_init(|| {
        packs()
            .iter()
            .flat_map(|p| p.1.tests.iter().map(String::as_str))
            .collect()
    })
}

/// LANG as people write it: its pack's name.
pub(crate) fn display_name(lang: Lang) -> Option<&'static str> {
    pack(lang).map(|(m, _)| m.name.as_str())
}

/// The character a metavariable's `$` becomes in LANG's patterns.
pub(crate) fn sigil(lang: Lang) -> char {
    pack(lang)
        .and_then(|(_, h)| h.sigil.as_deref()?.chars().next())
        .unwrap_or('$')
}

/// The named helpers LANG's pack asks for.
pub(super) fn helpers(lang: Lang) -> &'static [Helper] {
    pack(lang).map_or(&[], |(_, h)| h.helpers.as_slice())
}

/// The text of the file FILE of LANG's pack (empty when it has none: it then compiles to nothing).
fn text_of(lang: Lang, name: &str) -> &'static str {
    file(pack_name(lang), name).unwrap_or_default()
}

/// (pack.toml, queries/chunks.scm) of LANG's pack.
pub(super) fn source(lang: Lang) -> (&'static str, &'static str) {
    let chunks = pack(lang).and_then(|(_, h)| h.chunks.as_deref());
    (
        text_of(lang, "pack.toml"),
        text_of(lang, chunks.unwrap_or("queries/chunks.scm")),
    )
}

/// LANG's `tags.scm`.
pub(super) fn tags_source(lang: Lang) -> &'static str {
    let tags = pack(lang).and_then(|(_, h)| h.tags.as_deref());
    text_of(lang, tags.unwrap_or("queries/tags.scm"))
}

/// LANG's `folds.scm`.
pub(super) fn folds_source(lang: Lang) -> &'static str {
    text_of(lang, "queries/folds.scm")
}

/// LANG's doc rules.
pub(super) fn docs(lang: Lang) -> skald::manifest::Docs {
    pack(lang)
        .and_then(|(_, h)| h.docs.clone())
        .unwrap_or_default()
}

fn doc_kind(m: &DocMember) -> DocKind {
    match m {
        DocMember::Line => DocKind::Line,
        DocMember::Block => DocKind::Block,
        DocMember::Docstring => DocKind::Docstring,
    }
}

/// LANG's chunking rules built on LANGUAGE (its grammar). A pack that does not compile against its grammar is a bug a
/// test pins.
pub(super) fn build_with(lang: Lang, language: &tree_sitter::Language) -> Result<Spec, String> {
    let (_, scm) = source(lang);
    let (_, h) = pack(lang).ok_or("no such pack")?;
    let docs = h.docs.clone().unwrap_or_default();
    spec_from(language, scm, &docs)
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

/// The name of the grammar LANG's pack owns (its first `:grammars` entry with a repository).
pub(crate) fn grammar_name(lang: Lang) -> &'static str {
    pack(lang)
        .and_then(|(m, _)| m.grammars.iter().find(|g| g.repo.is_some()))
        .map_or(lang.as_str(), |g| g.name.as_str())
}

pub(super) fn pack_name(lang: Lang) -> &'static str {
    pack(lang).map_or(lang.as_str(), |(m, _)| m.pack.as_str())
}

/// The packs whose grammar the hub parses with, as (pack, grammar): what the doctor checks is built.
pub fn hub_grammars() -> Vec<(&'static str, &'static str)> {
    langs()
        .iter()
        .map(|l| (pack_name(*l), grammar_name(*l)))
        .collect()
}
