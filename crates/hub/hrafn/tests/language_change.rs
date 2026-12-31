//! The languages of a parser set are one snapshot: a program with none works, one that comes is used by the next set
//! with no restart, a set that was taken stays whole, and a query that does not build is said on the language's page.
//!
//! test-pattern: pure (D): texts in a temporary folder and the built grammars; nothing waits.

use hrafn::chunk::worker::{Launch, Started, WorkerSpec};
use hrafn::chunk::{Kinds, ParserSet, Parsers};
use std::path::Path;
use std::sync::Arc;

struct Never;

impl Launch for Never {
    fn start(&self, _b: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
        Err("no worker in this test".to_owned())
    }
}

/// The set of the rust folder in the release under ROOT, its colour query with MORE at the end.
fn set_of(b: &saman::Blocking, root: &Path, more: Option<&str>) -> ParserSet {
    let release = root.join("release");
    let texts = skald::builtin::download_texts(&release).join("rust");
    if let Some(more) = more {
        eitri::fs::create_dir_all(b, &texts).unwrap();
        let (_, files) = skald::builtin::FOLDERS
            .iter()
            .find(|(name, _)| *name == "rust")
            .unwrap();
        for (name, text) in *files {
            let at = texts.join(name);
            eitri::fs::create_dir_all(b, at.parent().unwrap()).unwrap();
            let tail = if *name == "queries/highlights.scm" {
                more
            } else {
                ""
            };
            eitri::fs::write(b, at, format!("{text}{tail}")).unwrap();
        }
    }
    let languages =
        skald::builtin::read_set(b, &root.join("data"), &root.join("config"), Some(&release));
    let lock = stig::var_os("DRGNX_PACK_LOCK").expect("DRGNX_PACK_LOCK");
    let libraries = stig::var_os("DRGNX_PACK_GRAMMARS").expect("DRGNX_PACK_GRAMMARS");
    let grammars =
        skald::registry::Grammars::load_lock(b, Path::new(&lock), Path::new(&libraries)).unwrap();
    let kinds = Arc::new(Kinds::new(Arc::new(languages)));
    ParserSet::build_of(kinds, grammars, Vec::new(), Arc::new(Never))
}

fn parses(set: &ParserSet) -> bool {
    let text = "fn a() {}\n";
    let (lang, _) = hrafn::classify("a.rs", text.as_bytes());
    set.tree_without_workers(lang, text).is_some()
}

#[test]
fn a_language_comes_and_changes_with_no_restart() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        // a program with no language at all
        let holder = Parsers::new(set_of(b, dir.path(), None));
        let none = holder.current();
        assert!(none.kinds().languages().manifests().is_empty());
        assert!(!parses(&none));
        // the language comes
        holder.replace(set_of(b, dir.path(), Some("")));
        let first = holder.current();
        assert!(parses(&first));
        assert_eq!(first.query_fault(b, "rust"), None);
        // its queries change, to one that does not build
        holder.replace(set_of(b, dir.path(), Some("(no_such_node) @keyword\n")));
        let changed = holder.current();
        let fault = changed.query_fault(b, "rust").expect("the page says it");
        assert!(fault.contains("highlights.scm"), "{fault}");
        assert!(parses(&changed));
        // the sets that were taken before stay as they were
        assert_eq!(first.query_fault(b, "rust"), None);
        assert!(!parses(&none));
    })
    .unwrap();
}
