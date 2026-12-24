//! The rule `page-in-summary`: every page of `docs/` is in the book's table of contents, `docs/SUMMARY.md`
//! (docs/develop/standards/README.md). The one definition: `cargo xtask standards` (the commit hook and the gate) and the
//! workflow `Documentation book` (`cargo xtask doc-summary`) both ask [`check`].

use std::path::{Path, PathBuf};

use super::Finding;

const SUMMARY: &str = "docs/SUMMARY.md";

/// A finding for each page of ROOT's `docs/` that no entry of the table of contents links.
pub(super) fn check(b: &saman::Blocking, root: &Path) -> Vec<Finding> {
    let summary = eitri::fs::read_to_string(b, root.join(SUMMARY)).unwrap_or_default();
    let mut pages = Vec::new();
    walk(b, &root.join("docs"), &mut pages);
    pages.sort();
    pages
        .into_iter()
        .filter_map(|p| {
            let page = p
                .strip_prefix(root.join("docs"))
                .ok()?
                .to_str()?
                .to_string();
            (page != "SUMMARY.md" && !summary.contains(&format!("({page})"))).then(|| Finding {
                file: format!("docs/{page}").into(),
                line: 1,
                id: "standards".into(),
                rule: "page-in-summary".into(),
                message: format!("the page has no entry `({page})` in {SUMMARY}"),
                krate: None,
            })
        })
        .collect()
}

/// The markdown files of DIR and below.
fn walk(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for p in entries.flatten().map(|e| e.path()) {
        if eitri::fs::is_dir(b, &p) {
            walk(b, &p, out);
        } else if p.extension().is_some_and(|e| e == "md") {
            out.push(p);
        }
    }
}

/// test-pattern: a temp tree for the walk and the links.
#[cfg(test)]
mod tests {
    use super::*;

    /// A page with no entry is a finding, also in a folder below; a listed page, the table of contents itself and a file
    /// that is no page are not.
    #[test]
    fn a_page_without_an_entry_in_the_summary_is_refused() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let docs = d.path().join("docs");
            eitri::fs::create_dir_all(b, docs.join("guide")).unwrap();
            for (name, text) in [
                ("SUMMARY.md", "- [Listed](guide/listed.md)\n"),
                ("guide/listed.md", "# Listed\n"),
                ("guide/new.md", "# New\n"),
                ("top.md", "# Top\n"),
                ("guide/picture.svg", "<svg/>\n"),
            ] {
                eitri::fs::write(b, docs.join(name), text).unwrap();
            }
            let found: Vec<String> = check(b, d.path())
                .iter()
                .map(|f| f.file.display().to_string())
                .collect();
            assert_eq!(found, ["docs/guide/new.md", "docs/top.md"]);
        })
        .unwrap();
    }
}
