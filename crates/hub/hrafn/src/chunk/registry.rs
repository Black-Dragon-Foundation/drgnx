//! The chunker's rules of each tree-sitter language, from its pack (language packs Task 5): the manifest's docs rules
//! and `queries/chunks.scm`, compiled into the hub. The grammars come from the pack registry (`skald::registry`): the
//! libraries the pack job built, never a crate linked into the hub. What is built from them lives in a
//! [`super::ParserSet`]; this file holds the pure functions.

use super::engine::{DocKind, Spec};
use super::ts::Kind;
use skald::manifest::DocMember;

/// (pack.toml, queries/chunks.scm) of each kind's pack.
pub(super) fn source(kind: Kind) -> (&'static str, &'static str) {
    macro_rules! pack {
        ($p:literal) => {
            (
                include_str!(concat!("../../../../../packs/", $p, "/pack.toml")),
                include_str!(concat!("../../../../../packs/", $p, "/queries/chunks.scm")),
            )
        };
    }
    match kind {
        Kind::Rust => pack!("rust"),
        Kind::C => pack!("c"),
        Kind::Cpp => pack!("cpp"),
        Kind::Shell => pack!("shell"),
        Kind::Python => pack!("python"),
        Kind::JavaScript => pack!("javascript"),
        Kind::TypeScript => pack!("typescript"),
        Kind::Tsx => pack!("tsx"),
        Kind::Go => pack!("go"),
        Kind::Java => pack!("java"),
        Kind::Csharp => pack!("csharp"),
        Kind::Elisp => pack!("elisp"),
    }
}

fn doc_kind(m: &DocMember) -> DocKind {
    match m {
        DocMember::Line => DocKind::Line,
        DocMember::Block => DocKind::Block,
        DocMember::Docstring => DocKind::Docstring,
    }
}

/// KIND's chunking rules built on LANGUAGE (its grammar). A pack that does not compile against its grammar is a bug a
/// test pins.
pub(super) fn build_with(kind: Kind, language: &tree_sitter::Language) -> Result<Spec, String> {
    let (manifest, scm) = source(kind);
    let m = skald::read(manifest.as_bytes()).map_err(|e| e.to_string())?;
    let docs = m.hrafn.and_then(|h| h.docs).unwrap_or_default();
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

/// The name of the grammar KIND's pack owns (its first `:grammars` entry; a test pins it).
pub(super) fn grammar_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Rust => "rust",
        Kind::C => "c",
        Kind::Cpp => "cpp",
        Kind::Shell => "bash",
        Kind::Python => "python",
        Kind::JavaScript => "javascript",
        Kind::TypeScript => "typescript",
        Kind::Tsx => "tsx",
        Kind::Go => "go",
        Kind::Java => "java",
        Kind::Csharp => "c-sharp",
        Kind::Elisp => "elisp",
    }
}

pub(super) fn pack_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Rust => "rust",
        Kind::C => "c",
        Kind::Cpp => "cpp",
        Kind::Shell => "shell",
        Kind::Python => "python",
        Kind::JavaScript => "javascript",
        Kind::TypeScript => "typescript",
        Kind::Tsx => "tsx",
        Kind::Go => "go",
        Kind::Java => "java",
        Kind::Csharp => "csharp",
        Kind::Elisp => "elisp",
    }
}

/// The packs whose grammar the hub parses with, as (pack, grammar): what the doctor checks is built.
pub fn hub_grammars() -> Vec<(&'static str, &'static str)> {
    Kind::ALL
        .iter()
        .map(|k| (pack_name(*k), grammar_name(*k)))
        .collect()
}
