//! A fetched pack's files go through the parse worker (language packs Task 6b-1): the chunker asks the set's fetched
//! packs before it reads a `Text` file as text; the worker's answer is the file's chunks, symbols and references; a worker
//! that cannot run leaves the file as text, said once per set; a set with another fetched pack has another stamp.
//!
//! The worker here runs in-process on two pipes (`serve` is the same code the `ratatoskr hrafn-parse` process runs), on the
//! C# grammar the pack job built, under an extension no built-in language has. The process, the sandbox and the broken
//! grammars are `ratatoskr`'s `hrafn_parse*` tests. Nothing here is process-wide: each set is the test's own.
//!
//! test-pattern: pure (D).

use hrafn::chunk::worker::{Fetched, Init, Launch, Started, WorkerSpec, serve};
use hrafn::chunk::{BUDGET, ParserSet, Unavailable, chunk_file_refs};
use hrafn::{Lang, classify};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Runs `serve` on two pipes instead of a process.
struct InProcess;

impl Launch for InProcess {
    fn start(&self, _b2: &saman::Blocking, s: &WorkerSpec) -> Result<Started, String> {
        let (req_r, req_w) = io::pipe().map_err(|e| e.to_string())?;
        let (rep_r, rep_w) = io::pipe().map_err(|e| e.to_string())?;
        let (lib, grammar, sha) = (s.lib.clone(), s.grammar.clone(), s.sha256.clone());
        saman::spawn_thread("hrafn-test-serve", move |b| {
            let (mut r, mut w) = (req_r, rep_w);
            serve(b, &lib, &grammar, &sha, &mut r, &mut w);
        })
        .map_err(|e| e.to_string())?;
        Ok(Started {
            stdin: Box::new(req_w),
            stdout: Box::new(rep_r),
            kill: Box::new(|| {}),
            stderr: Box::new(String::new),
            still: Box::new(|_, _| Ok(())),
        })
    }
}

struct Refuses;

impl Launch for Refuses {
    fn start(&self, _b: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
        Err("the sandbox is on its reduced tier".into())
    }
}

fn lock_paths() -> (PathBuf, PathBuf) {
    (
        PathBuf::from(stig::var_os("DRGNX_PACK_LOCK").expect("DRGNX_PACK_LOCK")),
        PathBuf::from(stig::var_os("DRGNX_PACK_GRAMMARS").expect("DRGNX_PACK_GRAMMARS")),
    )
}

fn grammars(b: &saman::Blocking) -> skald::registry::Grammars {
    let (lock, grammars) = lock_paths();
    skald::registry::Grammars::load_lock(b, &lock, &grammars).unwrap()
}

fn csharp_lib(b: &saman::Blocking) -> (PathBuf, String) {
    let (lock, grammars) = lock_paths();
    let e = skald::registry::from_lock(&eitri::fs::read(b, lock).unwrap(), &grammars)
        .unwrap()
        .into_iter()
        .find(|e| e.name() == "c-sharp")
        .expect("c-sharp is in the lock");
    (e.lib().to_path_buf(), e.sha256().to_owned())
}

fn fetched(b: &saman::Blocking) -> Fetched {
    let (lib, sha256) = csharp_lib(b);
    let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs/csharp");
    let m = skald::builtin::get("csharp").unwrap();
    Fetched {
        spec: WorkerSpec {
            pack: "csharpx".into(),
            lib,
            grammar: "c-sharp".into(),
            sha256,
        },
        init: Init::from_manifest(
            m,
            eitri::read_string(b, &pack.join("queries/chunks.scm"), 4 << 20).unwrap(),
            Some(eitri::read_string(b, &pack.join("queries/tags.scm"), 4 << 20).unwrap()),
        ),
        // no built-in language has it: the file is `Text` until a fetched pack claims it
        extensions: vec!["xcs".into()],
    }
}

fn dead(b: &saman::Blocking, set: &ParserSet) -> Vec<(String, Unavailable)> {
    set.unavailable(b)
        .into_iter()
        .filter(|(_, w)| matches!(w, Unavailable::Worker(_)))
        .collect()
}

/// The row of the Hrafn state design: two sets that hold a pack of the same name each own its worker. One set's pack dies
/// and the other's keeps chunking; the dead one is not revived by the other's answers and ends without touching it.
#[test]
fn fetched_packs_of_two_sets_do_not_meet() {
    saman::entry(|b| {
        use hrafn::chunk::worker::WorkerError;
        let (text, path) = ("class C { void M() {} }\n", "src/C.xcs");
        let live = ParserSet::build(grammars(b), vec![fetched(b)], Arc::new(InProcess));
        let ended = ParserSet::build(grammars(b), vec![fetched(b)], Arc::new(Refuses));
        let chunk = |set: &ParserSet| {
            set.fetched("csharpx")
                .expect("the set holds the pack")
                .chunk(b, path, false, text, BUDGET)
        };
        assert!(chunk(&live).is_ok());
        assert!(matches!(chunk(&ended), Err(WorkerError::Dead(_))));
        // each answer is its own set's: the live set's answer does not revive the other, the other's death does not end it
        for _ in 0..3 {
            assert!(chunk(&live).is_ok());
            assert!(matches!(chunk(&ended), Err(WorkerError::Dead(_))));
        }
        assert!(dead(b, &live).is_empty());
        assert_eq!(dead(b, &ended).len(), 1);
        // the same pack, the same stamp: nothing in it names the set
        assert_eq!(live.stamp(), ended.stamp());
        drop(ended);
        assert!(chunk(&live).is_ok());
        assert!(dead(b, &live).is_empty());
    })
    .unwrap();
}

#[test]
fn a_fetched_packs_files_are_chunked_by_its_worker_and_read_as_text_when_it_cannot_run() {
    saman::entry(|b| {
        let text = "namespace N { class Cache { void Put(int k) {} } }\n";
        let path = "src/Cache.xcs";
        // before: a set with no fetched pack reads it as text, no symbols
        let bare = ParserSet::of_grammars(grammars(b));
        assert_eq!(classify(path, text.as_bytes()).0, Lang::TEXT);
        let before = chunk_file_refs(b, &bare, path, Lang::TEXT, false, text, BUDGET);
        assert!(before.1.is_empty());
        let stamp0 = bare.stamp().to_owned();

        // with the pack: the worker's chunks, symbols and references, the same a built-in C# file gives
        let set = ParserSet::build(grammars(b), vec![fetched(b)], Arc::new(InProcess));
        assert_eq!(set.claims(path).map(|p| p.pack()), Some("csharpx"));
        assert!(set.claims("src/other.rs").is_none());
        let (chunks, symbols, _) = chunk_file_refs(b, &set, path, Lang::TEXT, false, text, BUDGET);
        let (c2, s2, _) = chunk_file_refs(
            b,
            &set,
            "Cache.cs",
            Lang::parse("csharp"),
            false,
            text,
            BUDGET,
        );
        let names = |v: &[hrafn::chunk::Symbol]| -> Vec<(String, String)> {
            v.iter().map(|s| (s.name.clone(), s.kind.clone())).collect()
        };
        assert_eq!(names(&symbols), names(&s2));
        assert!(names(&symbols).contains(&("Put".into(), "method".into())));
        assert_eq!(chunks.len(), c2.len());
        assert!(set.said().is_empty());
        // structural search and inline values go to the same worker and agree with the built-in C# path
        let probe = "class G { void M() { Foo(2); Foo(3); } }";
        let pack = set.fetched("csharpx").unwrap();
        let found = pack.find(b, "Foo($A)", probe).unwrap();
        let pattern =
            hrafn::structural::Pattern::new(&set, Lang::parse("csharp"), "Foo($A)", None).unwrap();
        assert_eq!(found, pattern.find(probe.as_bytes()).unwrap());
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].captures.get("A").map(String::as_str), Some("3"));
        // a pattern the grammar refuses: the pattern's error, the worker kept
        assert!(matches!(
            pack.find(b, "Foo(", probe),
            Err(hrafn::chunk::worker::WorkerError::Pattern(_))
        ));
        assert!(dead(b, &set).is_empty());
        let source = "class C {\n  int F(int a) {\n    int b = a + 1;\n    return b;\n  }\n}\n";
        let i = skald::builtin::get("csharp")
            .unwrap()
            .inline
            .as_ref()
            .unwrap();
        let lists = hrafn::inline_scan::Lists {
            functions: i.functions.clone(),
            loops: i.loops.clone(),
            names: i.names.clone(),
        };
        let loaded = grammars(b).get("c-sharp").unwrap();
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(loaded.language()).unwrap();
        let tree = parser.parse(source, None).unwrap();
        let built_in = hrafn::inline_scan::scan(&tree, source, 3, &lists);
        assert_eq!(pack.scan(b, source, 3).unwrap(), built_in);
        assert!(!built_in.is_empty());
        // the stamp moved with the pack: the index parses a project's files again
        assert_ne!(stamp0, set.stamp());

        // a worker that cannot run: the file is text again, said once per set with the reason
        let refused = ParserSet::build(grammars(b), vec![fetched(b)], Arc::new(Refuses));
        let (chunks, symbols, _) =
            chunk_file_refs(b, &refused, path, Lang::TEXT, false, text, BUDGET);
        assert!(symbols.is_empty());
        assert!(!chunks.is_empty(), "the file is still indexed, as text");
        drop(chunk_file_refs(
            b,
            &refused,
            path,
            Lang::TEXT,
            false,
            text,
            BUDGET,
        ));
        let said_now = refused.said();
        assert_eq!(said_now.len(), 1, "{said_now:?}");
        assert_eq!(said_now[0].0, "csharpx");
        assert!(
            said_now[0].1.to_string().contains("reduced tier"),
            "{said_now:?}"
        );
        assert_eq!(dead(b, &refused).len(), 1);
        // the first set is another set's business: it still works
        assert!(set.said().is_empty());
    })
    .unwrap();
}
