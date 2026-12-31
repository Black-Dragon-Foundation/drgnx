//! The languages come from the packs, and nothing that the index stores changed with that (design "languages and
//! agents as extensions", batch L1). The pieces of the chunker, their names and their vector keys are held by the
//! goldens (`chunk_golden`, `chunk_cpp`, `chunk_csharp`, `notebook`); this file holds the names and the choice of a
//! file's language.
//!
//! test-pattern: pure (D).

use hrafn::chunk::Kinds;
use hrafn::{Class, Lang, classify};

#[test]
fn the_stored_names_do_not_change() {
    for name in [
        "elisp",
        "rust",
        "c",
        "cpp",
        "shell",
        "python",
        "javascript",
        "typescript",
        "tsx",
        "go",
        "java",
        "csharp",
        "org",
        "markdown",
        "notebook",
        "text",
    ] {
        assert_eq!(Lang::parse(name).as_str(), name);
    }
    assert_eq!(Lang::parse("bash"), Lang::TEXT);
    assert_eq!(Lang::parse("toml"), Lang::TEXT);

    let mut grammars = Kinds::opened().hub_grammars();
    grammars.sort_unstable();
    assert_eq!(
        grammars,
        [
            ("c", "c"),
            ("cpp", "cpp"),
            ("csharp", "c-sharp"),
            ("dart", "dart"),
            ("elisp", "elisp"),
            ("go", "go"),
            ("java", "java"),
            ("javascript", "javascript"),
            ("luau", "luau"),
            ("python", "python"),
            ("rust", "rust"),
            ("shell", "bash"),
            ("tsx", "tsx"),
            ("typescript", "typescript"),
        ]
    );
}

/// Each file goes to the language it went to before the packs gave the endings.
#[test]
fn a_files_language_does_not_change() {
    let of = |path: &str, head: &str| classify(path, head.as_bytes()).0.as_str().to_owned();
    for (path, lang) in [
        ("a.el", "elisp"),
        ("a.rs", "rust"),
        ("a.c", "c"),
        ("a.h", "c"),
        ("a.cc", "cpp"),
        ("a.cpp", "cpp"),
        ("a.cxx", "cpp"),
        ("a.hpp", "cpp"),
        ("a.hh", "cpp"),
        ("a.h++", "cpp"),
        ("a.sh", "shell"),
        ("a.bash", "shell"),
        ("a.zsh", "shell"),
        ("a.py", "python"),
        ("a.pyi", "python"),
        ("a.pyw", "text"),
        ("a.js", "javascript"),
        ("a.mjs", "javascript"),
        ("a.cjs", "javascript"),
        ("a.jsx", "javascript"),
        ("a.ts", "typescript"),
        ("a.mts", "typescript"),
        ("a.cts", "typescript"),
        ("a.tsx", "tsx"),
        ("a.go", "go"),
        ("a.java", "java"),
        ("a.cs", "csharp"),
        ("a.org", "org"),
        ("a.md", "markdown"),
        ("a.markdown", "markdown"),
        ("a.mdown", "text"),
        ("a.ipynb", "notebook"),
        ("a.RS", "text"),
        ("a.json", "text"),
        ("a.lua", "text"),
    ] {
        assert_eq!(of(path, ""), lang, "{path}");
    }
    assert_eq!(of("a.h", "namespace a {}\n"), "cpp");
    for (head, lang) in [
        ("#!/bin/sh\n", "shell"),
        ("#!/usr/bin/env bash\n", "shell"),
        ("#!/bin/zsh\n", "shell"),
        ("#!/bin/dash\n", "shell"),
        ("#!/bin/ash\n", "shell"),
        ("#!/bin/ksh\n", "shell"),
        ("#!/usr/bin/env node\n", "javascript"),
        ("#!/usr/bin/nodejs\n", "javascript"),
        ("#!/usr/bin/python3.14\n", "python"),
        ("#!/usr/bin/env -S emacs --script\n", "elisp"),
        ("#!/usr/bin/emacs-30 --script\n", "elisp"),
        ("#!/usr/bin/fish\n", "text"),
        ("no shebang: sh\n", "text"),
    ] {
        assert_eq!(of("run", head), lang, "{head}");
    }

    let class = |path: &str| classify(path, b"").1;
    assert_eq!(class("a_test.rs"), Class::Test);
    assert_eq!(class("a-test.el"), Class::Test);
    assert_eq!(class("tests/a.py"), Class::Test);
    assert_eq!(class("a_test.go"), Class::Code);
    assert_eq!(class("a.org"), Class::Docs);
}
