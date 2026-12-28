//! The `hrafn-parse` worker as a real process (language packs Task 6b-1): the hub's own binary loads a grammar library and
//! answers framed requests. These tests start it plainly (no sandbox: that lane is `hrafn_parse_sandbox.rs`) and check
//! what must hold whatever a grammar does: the answer equals the in-process chunker's, a library with the wrong hash is
//! refused, and a grammar that faults or spins on its first token costs the worker, never the caller, which gets an error
//! (its file reads as text) and finds the process gone.
//!
//! The libraries come from the pack job's folder (`DRGNX_PACK_LOCK`, `DRGNX_PACK_GRAMMARS`, `test/packs/hub-grammars.sh`):
//! the C# grammar, and `fixtures/libloopy.so` and `fixtures/libcrashy.so` beside the lock.
//!
//! test-pattern: process (P). The waits are the worker's deadlines, set to what a failing grammar needs, never more.

use holl::proc::{Command, Io};
use hrafn::Lang;
use hrafn::chunk::worker::{Init, Launch, Started, Worker, WorkerError, WorkerSpec};
use hrafn::chunk::{BUDGET, chunk_file_refs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_drgnx");

/// Starts the worker plainly, in a process group of its own; the pids it started are kept.
struct Plain {
    pids: Arc<Mutex<Vec<i32>>>,
}

impl Launch for Plain {
    fn start(&self, b: &saman::Blocking, spec: &WorkerSpec) -> Result<Started, String> {
        let mut c = Command::new(BIN)
            .arg("hrafn-parse")
            .arg("--lib")
            .arg(&spec.lib)
            .arg("--grammar")
            .arg(&spec.grammar)
            .arg("--sha256")
            .arg(&spec.sha256)
            .new_session()
            .spawn(b, Io::Pipe, Io::Pipe, Io::Pipe)
            .map_err(|e| e.to_string())?;
        let pid = c.id() as i32;
        saman::lock(&self.pids).push(pid);
        let stdin = c.stdin.take().ok_or_else(|| "no stdin".to_string())?;
        let mut stderr = c.stderr.take().ok_or_else(|| "no stderr".to_string())?;
        let tail = Arc::new(Mutex::new(String::new()));
        let t2 = tail.clone();
        saman::spawn_thread("hrafn-parse-stderr", move |_b| {
            let mut s = String::new();
            annall::done(
                std::io::Read::read_to_string(&mut stderr, &mut s),
                "std::io::Read::read_to_string",
            );
            *saman::lock(&t2) = s;
        })
        .map_err(|e| e.to_string())?;
        let stdout = c.stdout.take().ok_or_else(|| "no stdout".to_string())?;
        Ok(Started {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            kill: Box::new(move || {
                // SAFETY: killpg(2) of a process group this launcher made.
                unsafe { libc::killpg(pid, libc::SIGKILL) };
                annall::done(c.kill(), "hrafn_parse");
                annall::done(c.wait(), "hrafn_parse");
            }),
            stderr: Box::new(move || saman::lock(&tail).clone()),
        })
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: kill(2) with signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// (library path, sha256) of the grammar NAME the pack job built, or of FILE in its `fixtures`.
fn lib_of(b: &saman::Blocking, name: &str) -> (PathBuf, String) {
    let lock = PathBuf::from(stig::var_os("DRGNX_PACK_LOCK").expect("DRGNX_PACK_LOCK"));
    let grammars = PathBuf::from(stig::var_os("DRGNX_PACK_GRAMMARS").expect("DRGNX_PACK_GRAMMARS"));
    let path = if let Some(fx) = name.strip_prefix("fixture:") {
        lock.parent()
            .unwrap()
            .join("fixtures")
            .join(format!("lib{fx}.so"))
    } else {
        let entries =
            skald::registry::from_lock(&eitri::fs::read(b, &lock).unwrap(), &grammars).unwrap();
        entries
            .into_iter()
            .find(|e| e.name() == name)
            .unwrap_or_else(|| panic!("{name} is not in the lock"))
            .lib()
            .to_path_buf()
    };
    let sha =
        skald::job::file_sha256(b, &path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    (path, sha)
}

fn csharp_init(b: &saman::Blocking) -> Init {
    let m = skald::builtin::get("csharp").expect("the csharp pack");
    let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs/csharp/queries");
    Init::from_manifest(
        m,
        eitri::fs::read_to_string(b, pack.join("chunks.scm")).unwrap(),
        Some(eitri::fs::read_to_string(b, pack.join("tags.scm")).unwrap()),
    )
}

fn fixture_init() -> Init {
    // any pattern the JSON grammar accepts: the lexer is what the fixtures break
    Init {
        chunks_scm: "(object) @container".into(),
        ..Init::default()
    }
}

fn worker(
    pack: &str,
    grammar: &str,
    lib: PathBuf,
    sha256: String,
    init: Init,
) -> (Worker, Arc<Mutex<Vec<i32>>>) {
    let pids = Arc::new(Mutex::new(Vec::new()));
    let spec = WorkerSpec {
        pack: pack.into(),
        lib,
        grammar: grammar.into(),
        sha256,
    };
    (
        Worker::new(spec, init, Arc::new(Plain { pids: pids.clone() })),
        pids,
    )
}

#[test]
fn the_worker_chunks_a_file_exactly_as_the_in_process_chunker_does() {
    saman::entry(|b| {
        let text = eitri::fs::read_to_string(
            b,
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../hrafn/tests/fixtures/langs/Cache.cs"),
        )
        .unwrap();
        let (lib, sha) = lib_of(b, "c-sharp");
        let (mut w, pids) = worker("csharp", "c-sharp", lib, sha, csharp_init(b));
        let (chunks, symbols, refs) = w.chunk(b, "Cache.cs", false, &text, BUDGET).unwrap();
        let (c2, s2, r2) = chunk_file_refs(
            b,
            &holl::parse_worker::test_set(b),
            "Cache.cs",
            Lang::Csharp,
            false,
            &text,
            BUDGET,
        );
        assert_eq!(chunks, c2);
        assert_eq!(symbols, s2);
        assert_eq!(refs, r2);
        assert!(!symbols.is_empty());
        // a second file reuses the same process
        w.chunk(b, "Other.cs", false, "class A { void F() {} }", BUDGET)
            .unwrap();
        assert_eq!(saman::lock(&pids).len(), 1);
        w.stop();
        let pid = saman::lock(&pids)[0];
        assert!(!alive(pid), "the worker is gone after stop");
    })
    .unwrap();
}

#[test]
fn a_library_whose_hash_is_not_the_given_one_is_refused_and_the_pack_ends_up_text() {
    saman::entry(|b| {
        let (lib, _) = lib_of(b, "c-sharp");
        let (mut w, _) = worker("csharp", "c-sharp", lib, "0".repeat(64), csharp_init(b));
        // the supervisor's window allows three restarts: the fourth failure puts the pack down
        for _ in 0..3 {
            assert!(matches!(
                w.chunk(b, "a.cs", false, "class A {}", BUDGET),
                Err(WorkerError::File(_))
            ));
        }
        assert!(matches!(
            w.chunk(b, "a.cs", false, "class A {}", BUDGET),
            Err(WorkerError::Dead(_))
        ));
        assert!(w.dead().is_some());
    })
    .unwrap();
}

/// A grammar that faults on its first token: the worker dies, the caller gets an error for the file, and the next file
/// gets a new worker (until the fourth crash in the supervisor's window makes the pack text). This test process is the
/// proof the caller survives.
#[test]
fn a_grammar_that_faults_costs_the_worker_never_the_caller() {
    saman::entry(|b| {
        // the workers fault on purpose: no core dump for the kernel to write (a piped `core_pattern` takes seconds each)
        draugr::limit_cores().unwrap();
        let (lib, sha) = lib_of(b, "fixture:crashy");
        let (mut w, pids) = worker("crashy", "crashy", lib, sha, fixture_init());
        for _ in 0..3 {
            let e = w
                .chunk(b, "a.json", false, "{\"a\": 1}", BUDGET)
                .unwrap_err();
            assert!(matches!(e, WorkerError::File(_)), "{e:?}");
        }
        assert!(matches!(
            w.chunk(b, "a.json", false, "{}", BUDGET),
            Err(WorkerError::Dead(_))
        ));
        let pids = saman::lock(&pids).clone();
        assert_eq!(pids.len(), 4, "a new process for each of the four tries");
        assert!(
            pids.iter().all(|p| !alive(*p)),
            "no worker is left: {pids:?}"
        );
    })
    .unwrap();
}

/// A grammar that spins on its first token (a scanner that never returns): the hub's deadline ends it, the whole process
/// group, and the file reads as text.
#[test]
fn a_grammar_that_spins_is_cut_at_the_deadline_and_killed() {
    saman::entry(|b| {
        let (lib, sha) = lib_of(b, "fixture:loopy");
        let (mut w, pids) = worker("loopy", "loopy", lib, sha, fixture_init());
        w.request_deadline = Duration::from_secs(2);
        let e = w
            .chunk(b, "a.json", false, "{\"a\": 1}", BUDGET)
            .unwrap_err();
        assert!(
            matches!(&e, WorkerError::File(m) if m.contains("no answer")),
            "{e:?}"
        );
        let pid = saman::lock(&pids)[0];
        assert!(!alive(pid), "the spinning worker was killed");
    })
    .unwrap();
}

/// The hub reads the fetched packs from `active.toml` and the lock: a pack the built-in set does not have, with `hrafn`
/// queries and a built, hashed library; the built-in ones, and one whose library is missing, are left out.
#[test]
fn the_hub_finds_the_fetched_packs_in_active_toml() {
    saman::entry(|b2| {
        use runstav::paths::{Env, config_dir, data_dir, state_dir};
        let dir = tempfile::tempdir().unwrap();
        let b = dir.path().to_str().unwrap().to_owned();
        let env = Env::new(
            &[
                (stig::HOME_VAR, b.as_str()),
                (stig::Xdg::Data.var(), &format!("{b}/data")),
                (stig::Xdg::State.var(), &format!("{b}/state")),
                (stig::Xdg::Config.var(), &format!("{b}/config")),
                (stig::SYSTEM_RUNTIME_VAR, &format!("{b}/run")),
            ],
            rustix::process::geteuid().as_raw(),
        );
        let (real_lib, sha) = lib_of(b2, "c-sharp");
        let libdir = data_dir(&env).join("grammars/c-sharp/abc123");
        // the platform's library name, as the lock's reader builds it (`.dylib` on macOS)
        let lib_name = format!("libtree-sitter-c-sharp.{}", skald::job::LIB_EXT);
        eitri::fs::create_dir_all(b2, &libdir).unwrap();
        eitri::fs::copy(b2, &real_lib, libdir.join(&lib_name)).unwrap();
        eitri::fs::create_dir_all(b2, config_dir(&env)).unwrap();
        eitri::fs::write(
            b2,
            config_dir(&env).join(skald::lock::FILE),
            format!(
                "schema = 1\n\n[[grammars]]\nname = \"c-sharp\"\ncommit = \"abc123\"\nlib_sha256 = \"{sha}\"\n"
            ),
        )
        .unwrap();
        // the fetched pack's folder: the csharp pack under another name and extension
        let pack = dir.path().join("packs/csx");
        eitri::fs::create_dir_all(b2, pack.join("queries")).unwrap();
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs/csharp");
        let manifest = eitri::fs::read_to_string(b2, src.join("pack.toml"))
            .unwrap()
            .replace("pack = \"csharp\"", "pack = \"csx\"")
            .replace("extensions = [\"cs\"]", "extensions = [\"xcs\"]");
        eitri::fs::write(b2, pack.join("pack.toml"), manifest).unwrap();
        for f in ["chunks.scm", "tags.scm"] {
            eitri::fs::copy(
                b2,
                src.join("queries").join(f),
                pack.join("queries").join(f),
            )
            .unwrap();
        }
        let active = format!(
            "schema = 1

[[packs]]
name = \"csx\"
manifest = \"{m}\"
grammars = [{{ lang = \"c-sharp\", dir = \"{l}\" }}]

[[packs]]
name = \"csharp\"
manifest = \"{src}/pack.toml\"
grammars = [{{ lang = \"c-sharp\", dir = \"{l}\" }}]

[[packs]]
name = \"gone\"
manifest = \"{dir}/packs/gone/pack.toml\"
",
            m = pack.join("pack.toml").display(),
            l = libdir.display(),
            src = src.display(),
            dir = dir.path().display(),
        );
        eitri::fs::create_dir_all(b2, state_dir(&env).join("packs")).unwrap();
        eitri::fs::write(b2, state_dir(&env).join("packs/active.toml"), active).unwrap();

        let got = holl::parse_worker::fetched(b2, &env);
        assert_eq!(got.len(), 1, "csharp is built in and gone has no folder");
        let f = &got[0];
        assert_eq!(f.spec.pack, "csx");
        assert_eq!(f.spec.grammar, "c-sharp");
        assert_eq!(f.spec.sha256, sha);
        assert_eq!(f.spec.lib, libdir.join(&lib_name));
        assert_eq!(f.extensions, ["xcs"]);
        assert!(f.init.chunks_scm.contains("@definition.class"));
        assert!(
            f.init
                .tags_scm
                .as_deref()
                .is_some_and(|t| t.contains("@reference.call"))
        );
        // no library, no pack
        eitri::fs::remove_file(b2, libdir.join(&lib_name)).unwrap();
        assert!(holl::parse_worker::fetched(b2, &env).is_empty());
    })
    .unwrap();
}

/// What is hashed is what is loaded: the library's file is replaced between the two (as a writer of the folder could), and
/// the worker still serves the grammar it hashed, because it loads through the descriptor it hashed. Linux only: the
/// descriptor is named through /proc; macOS loads by path, inside a sandbox that grants the one file read-only
/// (`hrafn::chunk::worker::serve_with`).
#[cfg(target_os = "linux")]
#[test]
fn the_library_loaded_is_the_one_hashed_whatever_the_path_becomes() {
    saman::entry(|b| {
        use hrafn::chunk::worker::{Reply, read_frame, serve_with, write_frame};
        let (real, sha) = lib_of(b, "c-sharp");
        let (other, _) = lib_of(b, "fixture:loopy");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("libx.so");
        eitri::fs::copy(b, &real, &path).unwrap();
        let mut input = Vec::new();
        write_frame(&mut input, &serde_json::to_vec(&csharp_init(b)).unwrap()).unwrap();
        let mut out = Vec::new();
        let swap = || {
            let tmp = dir.path().join("swap");
            eitri::fs::copy(b, &other, &tmp).unwrap();
            eitri::fs::rename(b, &tmp, &path).unwrap();
        };
        let code = serve_with(b, &path, "c-sharp", &sha, &mut &input[..], &mut out, &swap);
        assert_eq!(code, 0, "the swapped file was loaded, not the hashed one");
        let first = read_frame(&mut &out[..], 1 << 20).unwrap().unwrap();
        assert!(matches!(
            serde_json::from_slice::<Reply>(&first).unwrap(),
            Reply::Ready { .. }
        ));
    })
    .unwrap();
}

const PROBE_TEXT: &str = "class G { void M() { Foo(2); Foo(3); } }";
const SCAN_TEXT: &str = "class C {\n  int F(int a) {\n    int b = a + 1;\n    return b;\n  }\n}\n";

/// What the worker answers to a structural find and an inline scan is what the hub's own C# grammar answers.
#[test]
fn the_worker_finds_and_scans_exactly_as_the_built_in_c_sharp_does() {
    saman::entry(|b| {
        let (lib, sha) = lib_of(b, "c-sharp");
        let (mut w, _) = worker("csharp", "c-sharp", lib, sha, csharp_init(b));
        let found = w.find(b, "Foo($A)", PROBE_TEXT).unwrap();
        let own = hrafn::structural::Pattern::new(
            &holl::parse_worker::test_set(b),
            Lang::Csharp,
            "Foo($A)",
            None,
        )
        .unwrap();
        assert_eq!(found, own.find(PROBE_TEXT.as_bytes()).unwrap());
        assert_eq!(found.len(), 2);
        assert!(matches!(
            w.find(b, "Foo(", PROBE_TEXT),
            Err(WorkerError::Pattern(_))
        ));
        // the worker is still the same process after a refused pattern
        assert_eq!(w.find(b, "Foo($A)", PROBE_TEXT).unwrap(), found);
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
        let mut parser = tree_sitter::Parser::new();
        let lock = std::path::PathBuf::from(stig::var_os("DRGNX_PACK_LOCK").unwrap());
        let grammars = std::path::PathBuf::from(stig::var_os("DRGNX_PACK_GRAMMARS").unwrap());
        let loaded = skald::registry::Grammars::load_lock(b, &lock, &grammars)
            .unwrap()
            .get("c-sharp")
            .unwrap();
        parser.set_language(loaded.language()).unwrap();
        let tree = parser.parse(SCAN_TEXT, None).unwrap();
        let want = hrafn::inline_scan::scan(&tree, SCAN_TEXT, 3, &lists);
        assert!(!want.is_empty());
        assert_eq!(w.scan(b, SCAN_TEXT, 3).unwrap(), want);
        w.stop();
    })
    .unwrap();
}

/// The same containment for the other two operations: a grammar that faults or spins on its first token costs the worker
/// whatever is asked of it.
#[test]
fn a_faulting_or_spinning_grammar_costs_the_worker_for_a_find_and_a_scan_too() {
    saman::entry(|b| {
        let (lib, sha) = lib_of(b, "fixture:crashy");
        let (mut w, pids) = worker("crashy", "crashy", lib, sha, fixture_init());
        assert!(matches!(
            w.find(b, "x", "{\"a\": 1}"),
            Err(WorkerError::File(_))
        ));
        assert!(matches!(
            w.scan(b, "{\"a\": 1}", 0),
            Err(WorkerError::File(_))
        ));
        assert!(saman::lock(&pids).iter().all(|p| !alive(*p)));
        let (lib, sha) = lib_of(b, "fixture:loopy");
        let (mut w, pids) = worker("loopy", "loopy", lib, sha, fixture_init());
        w.request_deadline = Duration::from_secs(2);
        assert!(
            matches!(w.scan(b, "{\"a\": 1}", 0), Err(WorkerError::File(m)) if m.contains("no answer"))
        );
        assert!(saman::lock(&pids).iter().all(|p| !alive(*p)));
    })
    .unwrap();
}
