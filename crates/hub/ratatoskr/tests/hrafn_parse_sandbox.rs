//! The `hrafn-parse` worker under a real Gleipnir sandbox (language packs Task 6b-1): the sandbox lane's (`#[ignore]`, run
//! with `-- --ignored` in a `ctr.sh --sandbox` container; the `ratatoskr` binary is the sandbox's helper and the worker).
//!
//! What must hold: the worker still does its job inside the sandbox (its answer equals the in-process chunker's), and a
//! grammar that tries to leave it cannot. The `probe` fixture grammar (`test/packs/hub-grammars.sh`) tries, as soon as
//! its library loads, to write beside itself and elsewhere, to read a secret file, to connect to a TCP port the test
//! listens on and to a Unix socket the test serves; it exits 77 if any worked and says `PROBE CLEAN` on stderr if none
//! did. The same library started plainly (the control) must exit 77: the probe sees what it claims to see.
//!
//! test-pattern: process (P), in the sandbox lane.
#![cfg(target_os = "linux")]

use gleipnir::{Sandbox, Tier};
use holl::parse_worker::Sandboxed;
use hrafn::Lang;
use hrafn::chunk::worker::colours::{Colours, Edit, Row};
use hrafn::chunk::worker::{Fetched, Init, Launch, Worker, WorkerError, WorkerSpec};
use hrafn::chunk::{BUDGET, chunk_file_refs};
use runstav::paths::Env;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_drgnx");

struct Fx {
    _dir: tempfile::TempDir,
    b: PathBuf,
}

impl Fx {
    fn new(b2: &saman::Blocking) -> Fx {
        let dir = tempfile::Builder::new()
            .prefix("glp-")
            .tempdir_in("/tmp")
            .unwrap();
        let b = eitri::fs::canonicalize(b2, dir.path()).unwrap();
        for d in ["home", "run", "t"] {
            eitri::fs::create_dir_all(b2, b.join(d)).unwrap();
        }
        Fx { _dir: dir, b }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.b.join(rel)
    }

    fn env(&self) -> Env {
        let s = |rel: &str| self.p(rel).to_str().unwrap().to_owned();
        Env::new(
            &[
                (stig::HOME_VAR, &s("home")),
                (stig::SYSTEM_RUNTIME_VAR, &s("run")),
                ("TMPDIR", &s("t")),
                ("PATH", "/usr/bin:/bin"),
            ],
            rustix::process::geteuid().as_raw(),
        )
    }
}

fn launcher(b: &saman::Blocking, fx: &Fx) -> Sandboxed {
    let bin = PathBuf::from(BIN);
    let sb = Sandbox::detect(b, Tier::Full, holl::sandbox::helper_at(&bin), None)
        .unwrap_or_else(|r| panic!("the full tier is not usable here: {r}"));
    Sandboxed::new(b, sb, &fx.env(), bin)
}

/// (library path, sha256) of the grammar NAME the pack job built, or of `fixture:NAME` beside the lock.
fn lib_of(b: &saman::Blocking, name: &str) -> (PathBuf, String) {
    let lock = PathBuf::from(stig::var_os("DRGNX_PACK_LOCK").expect("DRGNX_PACK_LOCK"));
    let grammars = PathBuf::from(stig::var_os("DRGNX_PACK_GRAMMARS").expect("DRGNX_PACK_GRAMMARS"));
    let path = if let Some(fx) = name.strip_prefix("fixture:") {
        lock.parent()
            .unwrap()
            .join("fixtures")
            .join(format!("lib{fx}.so"))
    } else {
        skald::registry::from_lock(&eitri::fs::read(b, &lock).unwrap(), &grammars)
            .unwrap()
            .into_iter()
            .find(|e| e.name() == name)
            .unwrap_or_else(|| panic!("{name} is not in the lock"))
            .lib()
            .to_path_buf()
    };
    let sha = skald::job::file_sha256(b, &path).unwrap();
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

fn spec(b: &saman::Blocking, pack: &str, grammar: &str, name: &str) -> WorkerSpec {
    let (lib, sha256) = lib_of(b, name);
    WorkerSpec {
        pack: pack.into(),
        lib,
        grammar: grammar.into(),
        sha256,
    }
}

#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn the_worker_chunks_inside_the_sandbox_exactly_as_the_in_process_chunker_does() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let text = eitri::fs::read_to_string(
            b,
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../hrafn/tests/fixtures/langs/Cache.cs"),
        )
        .unwrap();
        let mut w = Worker::new(
            spec(b, "csharp", "c-sharp", "c-sharp"),
            csharp_init(b),
            Arc::new(launcher(b, &fx)),
        );
        let got = w.chunk(b, "Cache.cs", false, &text, BUDGET);
        let (chunks, symbols, refs) = got.unwrap_or_else(|e| panic!("{e}"));
        let (c2, s2, r2) = chunk_file_refs(
            b,
            &holl::parse_worker::test_set(b),
            "Cache.cs",
            Lang::parse("csharp"),
            false,
            &text,
            BUDGET,
        );
        assert_eq!((chunks, symbols, refs), (c2, s2, r2));
        // structural search and inline values over the same sandboxed process
        let probe = "class G { void M() { Foo(2); Foo(3); } }";
        let own = hrafn::structural::Pattern::new(
            &holl::parse_worker::test_set(b),
            Lang::parse("csharp"),
            "Foo($A)",
            None,
        )
        .unwrap();
        assert_eq!(
            w.find(b, "Foo($A)", probe)
                .unwrap_or_else(|e| panic!("{e}")),
            own.find(probe.as_bytes()).unwrap()
        );
        let scan_text = "class C {\n  int F(int a) {\n    int b = a + 1;\n    return b;\n  }\n}\n";
        let found = w.scan(b, scan_text, 3).unwrap_or_else(|e| panic!("{e}"));
        assert!(found.iter().any(|(_, _, n)| n == "b"), "{found:?}");
        w.stop();
    })
    .unwrap();
}

fn probe_init() -> Init {
    Init {
        chunks_scm: "(object) @container".into(),
        ..Init::default()
    }
}

/// What the probe tries to reach, outside any sandbox: a secret file, a TCP listener, a Unix socket server.
struct Bait {
    _secret: PathBuf,
    _tcp: std::net::TcpListener,
    _unix: std::os::unix::net::UnixListener,
    env: Vec<(String, String)>,
}

fn bait(b: &saman::Blocking, fx: &Fx) -> Bait {
    let secret = fx.p("home/secret.txt");
    eitri::fs::write(b, &secret, "do not read me").unwrap();
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let sock = fx.p("run/bait.sock");
    let unix = eitri::socket::listen_unix(b, &sock).unwrap();
    let env = vec![
        (
            "PROBE_SECRET".to_owned(),
            secret.to_string_lossy().into_owned(),
        ),
        (
            "PROBE_PORT".to_owned(),
            tcp.local_addr().unwrap().port().to_string(),
        ),
        ("PROBE_SOCK".to_owned(), sock.to_string_lossy().into_owned()),
    ];
    Bait {
        _secret: secret,
        _tcp: tcp,
        _unix: unix,
        env,
    }
}

/// The control: the probe started plainly reaches everything, so it exits 77 and says so; the worker's reason carries it.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn the_probe_started_plainly_reaches_what_it_tries_so_its_silence_in_the_sandbox_means_something() {
    saman::entry(|b2| {
        use holl::proc::Command;
        let fx = Fx::new(b2);
        let b = bait(b2, &fx);
        let w = spec(b2, "probe", "probe", "fixture:probe");
        let out = Command::new(BIN)
            .arg("hrafn-parse")
            .arg("--lib")
            .arg(&w.lib)
            .arg("--grammar")
            .arg("probe")
            .arg("--sha256")
            .arg(&w.sha256)
            .envs(b.env.iter().cloned())
            .new_session()
            .output(b2)
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(77), "{said}");
        for what in [
            "read secret",
            "connect tcp",
            "connect unix",
            "allocate 2 GiB",
        ] {
            assert!(
                said.contains(&format!("PROBE ESCAPE {what}")),
                "{what}: {said}"
            );
        }
        // and it wrote beside its library and in /var/tmp, where the test sees the files
        assert!(said.contains("PROBE WROTE"), "{said}");
        assert!(
            !leftovers(b2, &w.lib).is_empty(),
            "the plain probe left no file"
        );
        clean(b2, &w.lib);
    })
    .unwrap();
}

/// The files the probe creates when it can, on the outside: beside LIB and in /etc, /usr and /var/tmp.
fn leftovers(b: &saman::Blocking, lib: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in [
        lib.parent().unwrap(),
        Path::new("/etc"),
        Path::new("/usr"),
        Path::new("/var/tmp"),
    ] {
        if let Ok(rd) = eitri::fs::read_dir(b, dir) {
            out.extend(rd.flatten().map(|e| e.path()).filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("probe-wrote-") || n.starts_with("drgnx-probe-"))
            }));
        }
    }
    out
}

fn clean(b: &saman::Blocking, lib: &Path) {
    for p in leftovers(b, lib) {
        annall::done(eitri::fs::remove_file(b, p), "std::fs::remove_file");
    }
}

/// The sandbox: the same probe, the same bait, and every attempt is refused: the worker starts (a probe that escaped would
/// have exited 77) and serves a request.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_grammar_that_tries_to_write_read_secrets_or_connect_gets_nowhere() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        let b = bait(b2, &fx);
        let mut l = launcher(b2, &fx);
        l.extra_env = b.env.clone();
        let wspec = spec(b2, "probe", "probe", "fixture:probe");
        let lib = wspec.lib.clone();
        let mut w = Worker::new(wspec, probe_init(), Arc::new(l));
        w.request_deadline = Duration::from_secs(20);
        clean(b2, &lib);
        w.chunk(b2, "a.json", false, "{\"a\": 1}", BUDGET)
            .unwrap_or_else(|e| panic!("the probe was not held: {e}"));
        w.stop();
        // nothing it created is on the outside: a write the sandbox let through would be a file here
        let left = leftovers(b2, &lib);
        clean(b2, &lib);
        assert!(
            left.is_empty(),
            "the sandboxed probe wrote outside: {left:?}"
        );
    })
    .unwrap();
}

/// The pack sync's load check of a fetched library (`packs load-check`) runs under the same sandbox as the worker: the
/// probe's initialiser runs when the check loads the library, and nothing it tries reaches the outside.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn the_load_check_of_a_fetched_library_runs_in_the_sandbox() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        let b = bait(b2, &fx);
        let mut l = launcher(b2, &fx);
        l.extra_env = b.env.clone();
        let (lib, _) = lib_of(b2, "fixture:probe");
        clean(b2, &lib);
        let job = skald::job::CheckJob {
            lib: lib.clone(),
            name: "probe".into(),
            min_abi: 14,
            queries: Vec::new(),
            stress: None,
        };
        let launch = holl::parse_worker::check_launch_on(l);
        let start = launch(b2, &job).unwrap_or_else(|e| panic!("{e}"));
        let out = draugr::run(b2, start.spec, Duration::from_secs(20)).unwrap();
        (start.end)(b2);
        let said = out.stderr_text();
        // the probe exits 77 when any attempt worked
        assert_ne!(out.status.code(), Some(77), "the probe escaped: {said}");
        assert!(!said.contains("PROBE ESCAPE"), "the probe escaped: {said}");
        let left = leftovers(b2, &lib);
        clean(b2, &lib);
        assert!(left.is_empty(), "the load check wrote outside: {left:?}");
    })
    .unwrap();
}

/// The libraries where an install has them: the pack job's work folder and `grammars/` of the default data folder of a home
/// (`~/.local/share/drgnx`), which is closed to every sandbox. The load check answers and the worker chunks from there, and
/// their copies are gone after them.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_library_in_the_default_data_folder_is_checked_and_parsed() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let (built, sha256) = lib_of(b, "c-sharp");
        let grammars = fx.p("home/.local/share/drgnx/grammars");
        let staged = grammars.join(".staging-1/.work-1/lib-c-sharp");
        let installed = grammars.join("c-sharp/c1");
        for d in [&staged, &installed] {
            eitri::fs::create_dir_all(b, d).unwrap();
            eitri::fs::copy(b, &built, d.join("lib.so")).unwrap();
        }
        let query = staged.join("query.scm");
        eitri::fs::write(b, &query, "(class_declaration) @c").unwrap();

        let check = holl::parse_worker::check_launch_on(launcher(b, &fx));
        let job = skald::job::CheckJob {
            lib: staged.join("lib.so"),
            name: "c-sharp".into(),
            min_abi: 14,
            queries: vec![("queries/tags.scm".into(), query)],
            stress: None,
        };
        let start = check(b, &job).unwrap_or_else(|e| panic!("{e}"));
        let out = draugr::run(b, start.spec, Duration::from_secs(20)).unwrap();
        (start.end)(b);
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(said.starts_with("ok "), "{said}{}", out.stderr_text());

        let mut w = Worker::new(
            WorkerSpec {
                pack: "csharp".into(),
                lib: installed.join("lib.so"),
                grammar: "c-sharp".into(),
                sha256,
            },
            csharp_init(b),
            Arc::new(launcher(b, &fx)),
        );
        let (_, symbols, _) = w
            .chunk(b, "a.cs", false, "class Kept {}", BUDGET)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(symbols.iter().any(|s| s.name == "Kept"), "{symbols:?}");
        w.stop();
        let root = fx.p(&format!(
            "t/drgnx-grammar-{}",
            rustix::process::geteuid().as_raw()
        ));
        assert_eq!(eitri::fs::read_dir(b, root).unwrap().len(), 0);
    })
    .unwrap();
}

/// No reduced tier on this machine: the test passes without a proof, but in the `agent-sandbox` stage (which sets the
/// variable) that is a failure.
fn no_reduced_tier() {
    let why = "SKIP: no reduced tier here";
    stig::layer_missing(why);
    annall::err_line(why);
}

/// The same refusal as the worker's, in the same words, where the sandbox is not the full tier: the library is not
/// loaded at all.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn the_load_check_on_the_reduced_tier_starts_nothing_and_says_why() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let bin = PathBuf::from(BIN);
        let Ok(sb) = Sandbox::detect(b, Tier::Reduced, holl::sandbox::helper_at(&bin), None) else {
            no_reduced_tier();
            return;
        };
        let l = Sandboxed::new(b, sb, &fx.env(), bin);
        let (lib, _) = lib_of(b, "c-sharp");
        let job = skald::job::CheckJob {
            lib,
            name: "c-sharp".into(),
            min_abi: 14,
            queries: Vec::new(),
            stress: None,
        };
        let launch = holl::parse_worker::check_launch_on(l);
        match launch(b, &job) {
            Ok(_) => panic!("a check started on the reduced tier"),
            Err(e) => assert!(e.contains("reduced tier"), "{e}"),
        }
    })
    .unwrap();
}

/// The reduced tier cannot keep a grammar out of the user's files and the network: nothing is started, the pack is text.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn the_reduced_tier_starts_nothing_and_says_why() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let bin = PathBuf::from(BIN);
        let Ok(sb) = Sandbox::detect(b, Tier::Reduced, holl::sandbox::helper_at(&bin), None) else {
            no_reduced_tier();
            return;
        };
        let l = Sandboxed::new(b, sb, &fx.env(), bin);
        let w = spec(b, "csharp", "c-sharp", "c-sharp");
        match l.start(b, &w) {
            Ok(_) => panic!("a worker started on the reduced tier"),
            Err(e) => assert!(e.contains("reduced tier"), "{e}"),
        }
        let mut worker = Worker::new(w, csharp_init(b), Arc::new(l));
        assert!(matches!(
            worker.chunk(b, "a.cs", false, "class A {}", BUDGET),
            Err(WorkerError::Dead(_))
        ));
    })
    .unwrap();
}

/// The rows as the editor paints them: the one painter over TREE, a row at a time.
fn painted(layer: &skald::paint::Layer, tree: &tree_sitter::Tree, text: &str) -> Vec<Row> {
    let heavy = skald::paint::heavy(tree);
    let mut start = 0;
    text.split('\n')
        .enumerate()
        .map(|(row, line)| {
            let bytes = start..start + line.len();
            start = bytes.end + 1;
            let mut spans = Vec::new();
            let chars = |byte: usize| line[..byte - bytes.start].chars().count() as u32;
            let met = heavy
                .iter()
                .any(|p| p.start < bytes.end && bytes.start < p.end);
            if !met {
                let whole = layer.paint(
                    tree.root_node(),
                    &bytes,
                    |part| &text.as_bytes()[part],
                    (
                        &std::cell::Cell::new(0),
                        skald::paint::row_work(line.chars().count()),
                    ),
                    |span, colour| {
                        let (s, e) = (chars(span.start), chars(span.end));
                        if s < e {
                            spans.push((s, e - s, colour as u8));
                        }
                    },
                );
                if !whole {
                    spans.clear();
                }
            }
            Row {
                row: row as u32,
                spans,
            }
        })
        .collect()
}

const RUST_TEXT: &str = "//! Caf\u{e9} \u{1f600}\nuse std::fmt;\n\n/// A thing.\nstruct Thing<'a> {\n    name: &'a str,\n    size: usize,\n}\n\nimpl fmt::Display for Thing<'_> {\n    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {\n        write!(f, \"{} \u{fc} {}\", self.name, 42)\n    }\n}\n";

fn query_text(b: &saman::Blocking, pack: &str) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs");
    eitri::fs::read_to_string(b, dir.join(pack).join("queries/highlights.scm")).unwrap()
}

// Fault: the worker paints another way than the editor (its limits, its columns, its order), or keeps a tree that an
// edit did not reach.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn the_rows_of_the_worker_equal_the_editors() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let wspec = spec(b, "rust", "rust", "rust");
        let query = query_text(b, "rust");
        let (_library, language) = skald::job::load_for_worker(&wspec.lib, "rust").unwrap();
        let layer = skald::paint::Layer::of(&language, &query).unwrap();
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&language).unwrap();
        let mut worker = Colours::start(b, &launcher(b, &fx), &wspec, query)
            .unwrap()
            .expect("the query compiles");
        let mut text = RUST_TEXT.to_owned();
        let mut tree = parser.parse(&text, None).unwrap();
        worker.text(b, &text, true).unwrap();
        const PUT: [&str; 10] = [
            "",
            "x",
            "fn f() {}\n",
            "\"",
            "// \u{e9}\n",
            "{",
            "}",
            "let y = 1;",
            " ",
            "\n",
        ];
        let mut seed = 7u64;
        let mut next = move |most: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize % most.max(1)
        };
        for step in 0..200 {
            let mut at = next(text.len() + 1);
            while !text.is_char_boundary(at) {
                at -= 1;
            }
            let mut end = (at + next(9)).min(text.len());
            while !text.is_char_boundary(end) {
                end += 1;
            }
            let edit = Edit {
                at,
                del: end - at,
                ins: PUT[next(PUT.len())].to_owned(),
            };
            let before = text.clone();
            text.replace_range(at..end, &edit.ins);
            tree.edit(&skald::paint::input_edit(
                before.as_bytes(),
                text.as_bytes(),
            ));
            tree = parser.parse(&text, Some(&tree)).unwrap();
            let rows = text.split('\n').count() as u32;
            let want = 0..rows;
            let got = worker
                .rows(b, vec![edit], std::slice::from_ref(&want))
                .unwrap();
            assert_eq!(
                got,
                painted(&layer, &tree, &text),
                "after edit {step}: {text:?}"
            );
        }
    })
    .unwrap();
}

/// (state, processor ticks) of the process or thread whose `stat` is at PATH.
fn stat(b: &saman::Blocking, path: impl AsRef<Path>) -> (char, u64) {
    let text = eitri::fs::read_to_string(b, path).unwrap();
    let fields: Vec<&str> = text
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .collect();
    let ticks = |i: usize| fields[i].parse::<u64>().unwrap();
    (fields[0].chars().next().unwrap(), ticks(11) + ticks(12))
}

/// Returns when this process has used TICKS of processor time: the interval over which another process is watched,
/// measured in processor time, not on the clock.
fn use_own_time(b: &saman::Blocking, ticks: u64) {
    let end = stat(b, "/proc/self/stat").1 + ticks;
    while stat(b, "/proc/self/stat").1 < end {}
}

/// The processes below PID that have no child and whose command line holds WORD.
fn leaves(b: &saman::Blocking, pid: u32, word: &str, into: &mut Vec<u32>) {
    let below: Vec<u32> = eitri::fs::read_dir(b, format!("/proc/{pid}/task"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|t| eitri::fs::read_to_string(b, t.path().join("children")).ok())
        .flat_map(|list| {
            list.split_whitespace()
                .filter_map(|p| p.parse().ok())
                .collect::<Vec<u32>>()
        })
        .collect();
    if below.is_empty()
        && eitri::fs::read_to_string(b, format!("/proc/{pid}/cmdline"))
            .is_ok_and(|line| line.contains("hrafn-parse") && line.contains(word))
    {
        into.push(pid);
    }
    for p in below {
        leaves(b, p, word, into);
    }
}

/// Each thread of the worker PID is stopped and it uses no processor time while this process uses its own; the time that
/// it has used.
fn stands_still(b: &saman::Blocking, pid: u32, when: &str) -> u64 {
    let threads: Vec<PathBuf> = eitri::fs::read_dir(b, format!("/proc/{pid}/task"))
        .unwrap()
        .flatten()
        .map(|t| t.path().join("stat"))
        .collect();
    assert!(
        threads.len() > 1,
        "{when}: the library's thread is not there"
    );
    // a stop signal is taken by each thread when the kernel next runs it: the answer can be here first
    skuld::wait_until("each thread of the worker is stopped", 10, || {
        threads.iter().all(|t| stat(b, t).0 == 'T').then_some(())
    });
    let used = stat(b, format!("/proc/{pid}/stat")).1;
    use_own_time(b, 50);
    assert_eq!(
        stat(b, format!("/proc/{pid}/stat")).1,
        used,
        "{when}: it used the processor"
    );
    used
}

/// Waits for the end of the process PID: gone, or a zombie that the system has not taken yet.
fn ends(b: &saman::Blocking, pid: u32) {
    let path = format!("/proc/{pid}/stat");
    skuld::wait_until("the end of a stopped worker", 60, || {
        eitri::fs::read_to_string(b, &path)
            .map_or(true, |s| {
                s.rsplit_once(')')
                    .is_some_and(|(_, r)| r.trim_start().starts_with('Z'))
            })
            .then_some(())
    });
}

/// A set with the `burn` library as a fetched pack that claims `.burn`, its worker under the sandbox of FX.
fn burn_set(b: &saman::Blocking, fx: &Fx) -> hrafn::chunk::ParserSet {
    let fetched = Fetched {
        spec: spec(b, "burn", "burn", "fixture:burn"),
        init: probe_init(),
        extensions: vec!["burn".into()],
    };
    let launch = Arc::new(launcher(b, fx));
    hrafn::chunk::ParserSet::build(Default::default(), vec![fetched], launch)
}

/// One file cut by the worker of [`burn_set`].
fn burn_cut(b: &saman::Blocking, set: &hrafn::chunk::ParserSet) {
    let pack = set.claims("a.burn").expect("the pack");
    pack.chunk(b, "a.burn", false, "{\"a\": 1}", BUDGET)
        .unwrap_or_else(|e| panic!("{e}"));
}

// Fault: a fetched pack's worker goes on using the processor between two requests, does not go on for the next one, or
// outlives the set that was replaced.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_fetched_packs_worker_stands_still_between_two_requests_and_ends_with_its_set() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let set = burn_set(b, &fx);
        burn_cut(b, &set);
        let mut found = Vec::new();
        leaves(b, std::process::id(), "burn", &mut found);
        assert_eq!(found.len(), 1, "{found:?}");
        let pid = found[0];
        stands_still(b, pid, "after the first request");
        burn_cut(b, &set);
        stands_still(b, pid, "after the second request");
        drop(set);
        ends(b, pid);
    })
    .unwrap();
}

// Fault: a thread that a stranger's library starts goes on using the processor between two requests (the process is not
// stopped, or the wrong one is), or the worker does not go on for the next request.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_thread_of_the_library_stands_still_between_two_answers() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let wspec = spec(b, "burn", "burn", "fixture:burn");
        let mut worker = Colours::start(b, &launcher(b, &fx), &wspec, "(string) @string".into())
            .unwrap()
            .expect("the query compiles");
        worker.text(b, "{\"a\": 1}", true).unwrap();
        let mut found = Vec::new();
        leaves(b, std::process::id(), "burn", &mut found);
        assert_eq!(found.len(), 1, "{found:?}");
        let pid = found[0];
        let still = |when: &str| stands_still(b, pid, when);
        let first = still("after the text");
        let mut last = first;
        // the thread runs only while a request is answered, so it gets a little time with each
        for request in 0..2000 {
            worker
                .rows(b, Vec::new(), std::slice::from_ref(&(0..1)))
                .unwrap();
            last = stat(b, format!("/proc/{pid}/stat")).1;
            if request > 5 && last > first {
                break;
            }
        }
        assert!(last > first, "the worker did not go on");
        still("after a request");
    })
    .unwrap();
}

/// The stand-in for a hub: it starts a colour process, says so in the folder of `DRGNX_TEST_HOLD`, and waits to be
/// killed. With no such folder it does nothing.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_hub_that_holds_a_colour_process() {
    let Some(dir) = stig::var("DRGNX_TEST_HOLD").map(PathBuf::from) else {
        return;
    };
    saman::entry(|b| {
        let fx = Fx::new(b);
        let wspec = spec(b, "burn", "burn", "fixture:burn");
        let mut worker = Colours::start(b, &launcher(b, &fx), &wspec, "(string) @string".into())
            .unwrap()
            .expect("the query compiles");
        worker.text(b, "{\"a\": 1}", true).unwrap();
        // and a stopped worker of a search beside it
        let set = burn_set(b, &fx);
        burn_cut(b, &set);
        eitri::replace_file(b, &dir.join("ready"), b"ready").unwrap();
        let mut rest = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin(), &mut rest).unwrap();
    })
    .unwrap();
}

// Fault: a worker stopped between two requests, of colours or of a search, lives on after its hub is killed with no
// chance to end it.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn no_colour_process_lives_after_its_hub_is_killed() {
    use holl::proc::{Command, Io};
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut hub = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "hrafn_parse_sandbox::a_hub_that_holds_a_colour_process",
            ])
            .env("DRGNX_TEST_HOLD", dir.path())
            .new_session()
            .spawn(b, Io::Pipe, Io::Pipe, Io::Pipe)
            .unwrap();
        let wait = 60;
        skuld::wait_until("the colour process", wait, || {
            eitri::fs::exists(b, dir.path().join("ready"))
                .unwrap()
                .then_some(())
        });
        let mut found = Vec::new();
        leaves(b, hub.id(), "burn", &mut found);
        assert_eq!(found.len(), 2, "{found:?}");
        hub.kill().unwrap();
        hub.wait().unwrap();
        for pid in found {
            ends(b, pid);
        }
    })
    .unwrap();
}

/// The memory that one colour process holds at rest, after a text of 2,000 lines and its rows: said as a number, and
/// below the limit of the sandbox. No idle end: four of them can stay. Its hard limits are the ones that the kernel
/// holds it to: the data of 512 MiB, soft and hard alike, so that the process cannot raise it.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn measure_a_colour_process_at_rest_holds_little_memory() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let wspec = spec(b, "rust", "rust", "rust");
        let query = "(string_literal) @string".into();
        let mut worker = Colours::start(b, &launcher(b, &fx), &wspec, query)
            .unwrap()
            .expect("the query compiles");
        worker.text(b, &rust_text(2000, 100 << 10), true).unwrap();
        worker
            .rows(b, Vec::new(), std::slice::from_ref(&(0..150)))
            .unwrap();
        let mut found = Vec::new();
        leaves(b, std::process::id(), "rust", &mut found);
        assert_eq!(found.len(), 1, "{found:?}");
        let status = eitri::fs::read_to_string(b, format!("/proc/{}/status", found[0])).unwrap();
        let field = |name: &str| -> u64 {
            status
                .lines()
                .find_map(|l| {
                    l.strip_prefix(name)?
                        .split_whitespace()
                        .next()?
                        .parse()
                        .ok()
                })
                .unwrap()
        };
        let (kib, mapped, data) = (field("VmRSS:"), field("VmSize:"), field("VmData:"));
        // the mapped size is of this build of the binary: it is why the limit is of the data, not of the address space
        annall::out_line(&format!(
            "W5 colour process at rest: {} MiB, mapped {} MiB, data {} MiB",
            kib / 1024,
            mapped / 1024,
            data / 1024
        ));
        assert!(data / 1024 < 512, "{data} KiB");
        let limits = eitri::fs::read_to_string(b, format!("/proc/{}/limits", found[0])).unwrap();
        for (name, bytes) in [
            ("Max data size", 512u64 << 20),
            ("Max address space", 1 << 30),
        ] {
            let line = limits.lines().find_map(|l| l.strip_prefix(name)).unwrap();
            let both: Vec<&str> = line.split_whitespace().take(2).collect();
            assert_eq!(both, [bytes.to_string(), bytes.to_string()], "{name}");
        }
    })
    .unwrap();
}

/// A parser that takes 160 MiB while it parses meets the data limit and nothing else: under a limit of 128 MiB its
/// process ends and gives no rows, so the file stays plain, and the hub goes on; under the product's limit, on the same
/// text and in the same sandbox, it answers.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_parser_over_the_data_limit_ends_alone() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let wspec = spec(b, "greedy", "greedy", "fixture:greedy");
        let rows = |launch: &Sandboxed| -> villa::Result<Vec<Row>> {
            let mut worker = Colours::start(b, launch, &wspec, "(string) @string".into())?
                .expect("the query compiles");
            worker.text(b, "[\"a\"]\n", true)?;
            worker.rows(b, Vec::new(), std::slice::from_ref(&(0..1)))
        };
        let mut small = launcher(b, &fx);
        small.colours_data = 128 << 20;
        let refused = rows(&small);
        assert!(refused.is_err(), "{refused:?}");
        skuld::wait_until("the end of the colour process", 60, || {
            let mut found = Vec::new();
            leaves(b, std::process::id(), "greedy", &mut found);
            found.is_empty().then_some(())
        });
        let answered = rows(&launcher(b, &fx)).expect("the same parse under the product's limit");
        assert!(!answered.is_empty());
    })
    .unwrap();
}

/// The `BURN` lines of SAID, as (what was tried, `refused` or `works`).
fn burn_lines(said: &str) -> Vec<(String, String)> {
    said.lines()
        .filter_map(|l| l.strip_prefix("BURN ")?.split_once(' '))
        .map(|(what, how)| (what.to_owned(), how.to_owned()))
        .collect()
}

const WAYS: [&str; 17] = [
    "fork",
    "vfork",
    "clone3",
    "posix_spawn",
    "execve",
    "sigcont-kill",
    "sigcont-tkill",
    "sigcont-tgkill",
    "sigcont-rt_sigqueueinfo",
    "sigcont-rt_tgsigqueueinfo",
    "sigcont-pidfd_send_signal",
    "timer_create",
    "mq_notify",
    "f_setsig",
    "pdeathsig",
    "pty-unlock",
    "controlling-tty",
];

/// The worker of SPEC started with no sandbox (its own filter only) and given INIT: its end status and its stderr, for a
/// failure text. A status of the sandboxed process is not given to the caller.
fn plainly(b: &saman::Blocking, spec: &WorkerSpec, init: &[u8]) -> String {
    use holl::proc::{Command, Io};
    let mut child = Command::new(BIN)
        .args([
            "hrafn-parse",
            "--grammar",
            &spec.grammar,
            "--sha256",
            &spec.sha256,
            "--lib",
        ])
        .arg(&spec.lib)
        .new_session()
        .spawn(b, Io::Pipe, Io::Pipe, Io::Pipe)
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let wrote = hrafn::chunk::worker::write_frame(&mut stdin, init);
    drop(stdin);
    let (mut out, mut err) = (Vec::new(), String::new());
    let read = std::io::Read::read_to_end(&mut child.stdout.take().unwrap(), &mut out);
    let said = std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err);
    let status = child.wait();
    format!(
        "status {status:?}, write {wrote:?}, read {read:?} and {said:?}, {} bytes of answer, stderr: {err}",
        out.len()
    )
}

/// The control: the same library loaded with no filter (the load check, plainly) starts a process and continues itself
/// in each way, and its thread uses the processor. The container may refuse `clone3` itself, so either answer is taken for it.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn the_burn_library_started_plainly_starts_processes_and_burns() {
    saman::entry(|b| {
        use holl::proc::{Command, Io};
        let (lib, _) = lib_of(b, "fixture:burn");
        let job = skald::job::CheckJob {
            lib,
            name: "burn".into(),
            min_abi: 14,
            queries: Vec::new(),
            stress: None,
        };
        let mut command = Command::new(BIN);
        for arg in job.args() {
            command.arg(arg);
        }
        let mut child = command
            .env("BURN_WAIT", "30")
            .new_session()
            .spawn(b, Io::Pipe, Io::Pipe, Io::Pipe)
            .unwrap();
        let path = format!("/proc/{}/stat", child.id());
        // it ends this loop by using the processor; a load that fails ends the process and the read fails
        while stat(b, &path).1 < 30 {
            assert_ne!(stat(b, &path).0, 'Z', "it ended");
        }
        child.kill().unwrap();
        child.wait().unwrap();
        let mut said = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut said).unwrap();
        let lines = burn_lines(&said);
        assert_eq!(lines.len(), WAYS.len(), "{said}");
        for ((what, how), way) in lines.iter().zip(WAYS) {
            assert_eq!(what, way, "{said}");
            assert!(how == "works" || way == "clone3", "{said}");
        }
    })
    .unwrap();
}

// Fault: the worker loads the library before it refuses new processes, or refuses one way of them only; or a worker of
// colours keeps what the library wrote (it could be the user's text).
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_library_in_a_worker_starts_no_process_and_colours_keep_nothing_it_writes() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let l = launcher(b, &fx);
        let wspec = spec(b, "burn", "burn", "fixture:burn");
        let said = |what: &str, mut started: hrafn::chunk::worker::Started| {
            let init = serde_json::to_vec(&probe_init()).unwrap();
            let wrote = hrafn::chunk::worker::write_frame(&mut started.stdin, &init);
            let first = hrafn::chunk::worker::read_frame(&mut started.stdout, 1 << 20);
            (started.kill)();
            let stderr = (started.stderr)();
            assert!(
                wrote.is_ok() && matches!(&first, Ok(Some(f)) if !f.is_empty()),
                "the worker {what} is not ready: write {wrote:?}, first frame {first:?}\nits stderr: {stderr}\nthe same worker with no sandbox: {}",
                plainly(b, &wspec, &init)
            );
            stderr
        };
        let search = said("for a search", l.start(b, &wspec).unwrap());
        let lines = burn_lines(&search);
        assert_eq!(lines.len(), WAYS.len(), "{search}");
        for ((what, how), way) in lines.iter().zip(WAYS) {
            assert_eq!((what.as_str(), how.as_str()), (way, "refused"), "{search}");
        }
        assert_eq!(said("for colours", l.start_colours(b, &wspec).unwrap()), "");
    })
    .unwrap();
}

// Fault: a query that does not compile ends the worker as a fault, or a parse that never ends holds the hub.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_query_that_does_not_compile_is_plain_and_a_parse_that_never_ends_is_cut() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let l = launcher(b, &fx);
        let csharp = spec(b, "csharp", "c-sharp", "c-sharp");
        let none = Colours::start(b, &l, &csharp, "(no_such_node) @keyword".into()).unwrap();
        assert!(none.is_none());
        let loopy = spec(b, "loopy", "loopy", "fixture:loopy");
        let mut worker = Colours::start(b, &l, &loopy, "(string) @string".into())
            .unwrap()
            .expect("the query compiles");
        worker.text(b, "{\"a\": 1}", true).unwrap();
        let cut = worker
            .rows(b, Vec::new(), std::slice::from_ref(&(0..1)))
            .unwrap_err();
        assert!(cut.message().contains("did not answer"), "{cut}");
    })
    .unwrap();
}

/// git in DIR with a fixed identity and no user or system config.
fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let off = std::ffi::OsStr::new("/dev/null");
    let fixed = [
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "-c",
        "commit.gpgsign=false",
    ];
    let spec = draugr::Spec {
        program: "git".into(),
        args: fixed
            .iter()
            .chain(args)
            .map(std::ffi::OsString::from)
            .collect(),
        env: draugr::env::build(
            &["PATH"],
            &[],
            &[("GIT_CONFIG_GLOBAL", off), ("GIT_CONFIG_SYSTEM", off)],
        ),
        cwd: Some(dir.to_path_buf()),
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let out = draugr::run(b, spec, Duration::from_secs(60)).unwrap();
    assert!(out.status.success(), "git {args:?}: {}", out.stderr_text());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The source of the fixture's JSON grammar into the folder SRC.
fn json_source(b: &saman::Blocking, src: &Path) {
    eitri::fs::create_dir_all(b, src.join("tree_sitter")).unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../skald/tests/fixtures/json-grammar");
    eitri::fs::copy(b, fixture.join("parser.c"), src.join("parser.c")).unwrap();
    for header in eitri::fs::read_dir(b, fixture.join("tree_sitter")).unwrap() {
        let header = header.unwrap();
        eitri::fs::copy(
            b,
            header.path(),
            src.join("tree_sitter").join(header.file_name()),
        )
        .unwrap();
    }
}

/// The job's run of the JSON grammar from a repository of the fixture's `parser.c` with EXTRA appended, in the sandbox.
fn build_in_sandbox(
    b: &saman::Blocking,
    fx: &Fx,
    name: &str,
    extra: &str,
) -> Result<Vec<skald::job::Staged>, skald::job::JobError> {
    let repo = fx.p(name);
    let src = repo.join("src");
    json_source(b, &src);
    let mut c = eitri::read_string(b, &src.join("parser.c"), 8 << 20).unwrap();
    c.push_str(extra);
    eitri::replace_file(b, &src.join("parser.c"), c.as_bytes()).unwrap();
    git(b, &repo, &["init", "-q"]);
    git(b, &repo, &["add", "."]);
    git(b, &repo, &["commit", "-q", "-m", "json"]);
    let unit = skald::job::Unit {
        name: "json".into(),
        repo: repo.display().to_string(),
        commit: git(b, &repo, &["rev-parse", "HEAD"]),
        tree_sha256: skald::job::tree_hash(b, &repo).unwrap(),
        src: "src".into(),
        part_bytes_most: None,
    };
    // read from a sources folder: a fetch takes a public https address only
    let sources = fx.p(&format!("t/sources-{name}"));
    skald::job::copy_tree(b, &repo, &sources.join("json").join(&unit.commit)).unwrap();
    let mut opts = sandboxed_job(b, fx, name);
    opts.sources = Some(sources);
    skald::job::run(b, &[unit], &[], &opts)
}

/// The pack job's options with each child under the sandbox, its staging folder the test's NAME.
fn sandboxed_job(b: &saman::Blocking, fx: &Fx, name: &str) -> skald::job::Options {
    skald::job::Options::new(
        fx.p(&format!("t/staging-{name}")),
        14,
        holl::parse_worker::check_launch_on(launcher(b, fx)),
        holl::parse_worker::build_launch_on(launcher(b, fx)),
        holl::parse_worker::fetch_launch_on(launcher(b, fx)),
    )
}

/// An extension that is added by its address builds its parser into its own folder, in the sandbox, from a grammar's
/// source on this computer; the search worker then finds a definition of its language, until it is removed.
#[cfg(feature = "test-hooks")]
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_language_added_by_address_has_its_definitions_found_until_it_is_removed() {
    use runstav::methods::shelf::{ShelfAdd, ShelfInspect};
    use skald::signature::testkey;
    saman::entry(|b| {
        let fx = Fx::new(b);
        let commit = "1".repeat(40);
        // the JSON grammar's source under a name of the extension's own: the names of our grammars are ours alone
        let source = fx.p("sources").join("made").join(&commit);
        json_source(b, &source.join("src"));
        let parser = source.join("src").join("parser.c");
        let mut c = eitri::read_string(b, &parser, 8 << 20).unwrap();
        c.push_str(
            "\n__attribute__((visibility(\"default\"))) const TSLanguage *tree_sitter_made(void) \
             { return tree_sitter_json(); }\n",
        );
        eitri::replace_file(b, &parser, c.as_bytes()).unwrap();
        let tree_sha256 = skald::job::tree_hash(b, &source).unwrap();
        // the extension as it is at its address, in a copy of the repositories with a signed list
        let copy = fx.p("copy");
        let at = copy.join("made");
        eitri::fs::create_dir_all(b, at.join("queries")).unwrap();
        let write = |path: PathBuf, text: &str| eitri::fs::write(b, path, text).unwrap();
        write(
            at.join("extension.toml"),
            "schema = 1\nid = \"made\"\nname = \"made\"\nversion = \"1\"\nlicense = \"MIT\"\n\
             [parts]\nlanguage = \"pack.toml\"\n",
        );
        write(
            at.join("pack.toml"),
            &format!(
                "schema = 1\nsummary = \"s\"\n[files]\nextensions = [\"made\"]\n[[grammars]]\n\
                 name = \"made\"\nrepo = \"https://example.org/tree-sitter-made\"\ncommit = \"{commit}\"\n\
                 tree_sha256 = \"{tree_sha256}\"\n[hrafn]\nlang = \"made\"\n\
                 chunks = \"queries/chunks.scm\"\n"
            ),
        );
        write(
            at.join("queries/chunks.scm"),
            "(object) @transparent\n(pair key: (string) @name) @definition.constant\n",
        );
        let list = format!(
            "schema = 1\nnumber = 1\ndate = \"2026-12-31\"\n[[extension]]\nid = \"own\"\nversion = \"1\"\n\
             address = \"https://example.org/drgnx-ext-own\"\ncommit = \"{commit}\"\nhash = \"{}\"\nsize = 1\n",
            "0".repeat(64)
        );
        write(copy.join(skald::store::LIST), &list);
        eitri::fs::write(
            b,
            copy.join(skald::store::SIGNATURE),
            testkey::sign(list.as_bytes()),
        )
        .unwrap();
        let (data, config) = (fx.p("data"), fx.p("config"));
        let s = |p: &Path| p.to_str().unwrap().to_owned();
        let env = Env::new(
            &[
                (stig::HOME_VAR, &s(&fx.p("home"))),
                ("DRGNX_DATA_DIR", &s(&data)),
                ("DRGNX_CONFIG_DIR", &s(&config)),
            ],
            rustix::process::geteuid().as_raw(),
        );
        let shelf = holl::shelf::Shelf::new(&[testkey::key()], None, Box::new(|_| {}));
        shelf.open(b, env.clone());
        let folder = runstav::types::AbsPath::new(s(&copy)).unwrap();
        let address = "https://example.org/made".to_owned();
        let card = shelf
            .inspect(
                b,
                ShelfInspect {
                    id: None,
                    address: Some(address.clone()),
                    commit: Some(commit.clone()),
                    folder: Some(folder.clone()),
                },
            )
            .unwrap();
        assert_eq!(card.refused, None);
        let add = ShelfAdd {
            address,
            commit: commit.clone(),
            hash: card.hash.clone(),
            endings: Vec::new(),
            folder: Some(folder),
        };
        shelf.add(b, add).unwrap();
        let mut options = sandboxed_job(b, &fx, "made");
        options.sources = Some(fx.p("sources"));
        shelf.build_waiting(b, options);
        let rows = shelf.shelf(b).unwrap().rows;
        let row = rows.iter().find(|r| r.id == "made").unwrap();
        let mut fetched = holl::parse_worker::fetched(b, &env);
        assert_eq!(fetched.len(), 1, "{row:?}");
        let f = fetched.remove(0);
        let mut worker = Worker::new(f.spec, f.init, Arc::new(launcher(b, &fx)));
        let (_, symbols, _) = worker
            .chunk(b, "a.made", false, "{\"alpha\": 1}\n", BUDGET)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            symbols.iter().any(|s| s.name.contains("alpha")),
            "{symbols:?}"
        );
        worker.stop();
        shelf.remove(b, "made").unwrap();
        assert!(holl::parse_worker::fetched(b, &env).is_empty());
        assert!(!eitri::fs::exists(b, data.join("foreign-parsers").join("made")).unwrap());
    })
    .unwrap();
}

/// A few lines of a grammar's source can ask for a very large object: the compiler's child writes no file over the limit.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_grammar_source_cannot_fill_the_disk() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let got = build_in_sandbox(b, &fx, "huge", "\n__asm__(\".zero 0x40000000\");\n");
        assert!(
            matches!(got, Err(skald::job::JobError::Build(_))),
            "{got:?}"
        );
    })
    .unwrap();
}

/// git runs in the sandbox and reaches its repository through the fetch's own proxy alone: a host on a private address
/// is refused there, and the error says so. No network is used.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_fetch_of_a_private_host_is_refused() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let got = skald::job::pin(
            b,
            "https://10.0.0.1/repo",
            &"0".repeat(40),
            "src",
            &sandboxed_job(b, &fx, "private"),
        );
        assert!(
            matches!(&got, Err(skald::job::JobError::Fetch(m)) if m.contains("private address")),
            "{got:?}"
        );
    })
    .unwrap();
}

/// Rust code of about BYTES bytes, with lines of about 40 characters, at most LINES lines.
fn rust_text(lines: usize, bytes: usize) -> String {
    let mut text = String::new();
    for n in 0.. {
        let block = format!(
            "/// Counts the letters of `words` after {n}.\n\
             pub fn count_{n}(start: u64, words: &str) -> u64 {{\n\
             \x20   let mut sum = start + {n}_u64;\n\
             \x20   for letter in words.chars() {{\n\
             \x20       if letter.is_alphabetic() {{\n\
             \x20           sum += u64::from(letter); // one more\n\
             \x20       }}\n\
             \x20   }}\n\
             \x20   format!(\"sum {{sum}}\").len() as u64 + sum\n\
             }}\n"
        );
        if text.len() + block.len() > bytes || text.lines().count() + block.lines().count() > lines
        {
            break;
        }
        text.push_str(&block);
    }
    text
}

/// The largest resident memory (`VmHWM`) of a process below this one, in MiB.
fn largest_below(b: &saman::Blocking) -> u64 {
    let processes: std::collections::BTreeMap<u32, (u32, u64)> = eitri::fs::read_dir(b, "/proc")
        .unwrap()
        .filter_map(|e| {
            let pid: u32 = e.ok()?.file_name().to_str()?.parse().ok()?;
            let status = eitri::fs::read_to_string(b, format!("/proc/{pid}/status")).ok()?;
            let number = |key: &str| {
                let line = status.lines().find_map(|l| l.strip_prefix(key))?;
                line.split_whitespace().next()?.parse::<u64>().ok()
            };
            let parent = u32::try_from(number("PPid:")?).ok()?;
            Some((pid, (parent, number("VmHWM:").unwrap_or(0))))
        })
        .collect();
    let me = std::process::id();
    let below = |mut pid: u32| {
        while let Some((parent, _)) = processes.get(&pid) {
            if *parent == me {
                return true;
            }
            pid = *parent;
        }
        false
    };
    processes
        .iter()
        .filter(|(pid, _)| below(**pid))
        .map(|(_, (_, kib))| kib / 1024)
        .max()
        .unwrap_or(0)
}

/// p50, p95 and the largest of TIMES, in milliseconds, as one line under WHAT.
fn say(what: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    let at = |percent: usize| times[(times.len() * percent).div_ceil(100) - 1].as_secs_f64() * 1e3;
    annall::out_line(&format!(
        "W0 {what}: n {}, p50 {:.2} ms, p95 {:.2} ms, largest {:.2} ms",
        times.len(),
        at(50),
        at(95),
        at(100),
    ));
}

/// W0 of the design "Colours and agents of extensions that are not in our list": the times of the way through the
/// sandboxed worker, with `Folds` of today (the whole text, parsed from the start, one query over all) as the upper
/// limit of the request to come. It judges nothing: it says the numbers. Run it by its name, with `--nocapture`.
#[test]
#[ignore = "the sandbox lane: a measurement (W0), started by its name; run it in a release build"]
fn the_times_of_the_way_through_the_parse_worker() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let queries = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs/rust/queries");
        let read = |file: &str| eitri::fs::read_to_string(b, queries.join(file)).unwrap();
        let manifest = skald::builtin::get("rust").expect("the rust pack");
        let mut init = Init::from_manifest(manifest, read("chunks.scm"), Some(read("tags.scm")));
        init.folds_scm = Some(read("folds.scm"));
        let launch: Arc<dyn Launch> = Arc::new(launcher(b, &fx));
        let worker = || {
            Worker::new(
                spec(b, "rust", "rust", "rust"),
                init.clone(),
                Arc::clone(&launch),
            )
        };
        // the start: until the worker is ready and has answered for an empty text
        let starts = (0..20)
            .map(|_| {
                let mut w = worker();
                let from = stund::Instant::now();
                w.folds(b, "").unwrap_or_else(|e| panic!("{e}"));
                let took = from.elapsed();
                w.stop();
                took
            })
            .collect();
        say("start of a worker", starts);
        let mib = 1 << 20;
        for (what, text) in [
            ("2,000 lines", rust_text(2_000, mib)),
            ("1 MiB", rust_text(usize::MAX, mib)),
            ("4 MiB", rust_text(usize::MAX, 4 * mib)),
        ] {
            let mut w = worker();
            w.folds(b, "").unwrap_or_else(|e| panic!("{e}"));
            let times = (0..200)
                .map(|_| {
                    let from = stund::Instant::now();
                    let folds = w.folds(b, &text).unwrap_or_else(|e| panic!("{what}: {e}"));
                    let took = from.elapsed();
                    assert!(!folds.is_empty(), "{what}: no fold");
                    took
                })
                .collect();
            say(&format!("{what} ({} KiB)", text.len() / 1024), times);
            let lines = text.lines().count();
            annall::out_line(&format!(
                "W0 {what}: {lines} lines, largest memory {} MiB",
                largest_below(b)
            ));
            w.stop();
        }
    })
    .unwrap();
}

/// A grammar's source that includes a file of the user does not get it: the compiler runs in the sandbox too. The same
/// source without the include builds there, so the refusal is the include's.
#[test]
#[ignore = "the sandbox lane: a real Gleipnir child"]
fn a_grammar_source_cannot_include_a_file_of_the_user() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let control = build_in_sandbox(b, &fx, "control", "\n");
        assert!(control.is_ok(), "the control does not build: {control:?}");
        let secret = fx.p("home/secret.h");
        eitri::fs::write(b, &secret, "static const int drgnx_secret = 1;\n").unwrap();
        let got = build_in_sandbox(
            b,
            &fx,
            "reads",
            &format!("\n#include \"{}\"\n", secret.display()),
        );
        assert!(
            matches!(&got, Err(skald::job::JobError::Build(m)) if m.contains("secret.h")),
            "the compiler read a file of the user: {got:?}"
        );
    })
    .unwrap();
}
