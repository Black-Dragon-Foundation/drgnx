//! What the handlers owe the hub's answers, over a fake [`Host`]: a gate that does not say yes leaves the call undone,
//! an untrusted root starts nothing, and a bisect's predicate starts only as a sealed job.

use crate::bisect::Outcome;
use crate::bisect_wire::Jobs;
use crate::host::{History, Host, SealedJob, SealedSpec};
use crate::marks::Lines;
use crate::{Terminals, agent, wire};
use hattr::host::{Base, Boxed, Reader};
use runstav::methods::Params;
use runstav::methods::matrix::Action;
use serde_json::{Value, json};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

/// What the fake's gate answers.
#[derive(Clone, Copy)]
enum Answer {
    Refused,
    Never,
}

#[derive(Default)]
struct Seen {
    events: Vec<String>,
    /// Each sealed start asked: its label, its tree, its command.
    sealed: Vec<(String, PathBuf, Vec<String>)>,
    terminals: usize,
}

struct Fake {
    settings: Arc<hattr::Settings>,
    bus: straumr::Bus,
    debug: wire::Hub,
    answer: Answer,
    /// Whether a sealed job can start.
    seals: bool,
    seen: Mutex<Seen>,
    /// The folder of the fake shell's environment: every path the debugger computes is in it.
    _home: tempfile::TempDir,
    env: stofn::shell_env::ShellEnv,
}

impl Fake {
    fn new(answer: Answer, seals: bool) -> Arc<Fake> {
        let home = tempfile::tempdir().unwrap();
        Arc::new(Fake {
            env: stofn::shell_env::ShellEnv::isolated(home.path()),
            _home: home,
            settings: Arc::new(hattr::Settings::new()),
            bus: straumr::Bus::new(straumr::Limits::default()),
            debug: wire::Hub::default(),
            answer,
            seals,
            seen: Mutex::new(Seen::default()),
        })
    }

    fn seen<R>(&self, f: impl FnOnce(&mut Seen) -> R) -> R {
        f(&mut saman::lock(&self.seen))
    }
}

impl Base for Fake {
    fn settings(&self) -> &Arc<hattr::Settings> {
        &self.settings
    }
}

impl Reader for Fake {
    fn reads(&self) -> Arc<dyn hattr::reads::Reads> {
        self.settings.clone()
    }
    fn bus(&self) -> &straumr::Bus {
        &self.bus
    }
    fn broadcast(&self, event: &str, _data: Value) {
        self.seen(|s| s.events.push(event.to_owned()));
    }
}

impl Host for Fake {
    fn debug(&self) -> &wire::Hub {
        &self.debug
    }
    fn deny(&self) -> Option<norn::deny::SharedDeny> {
        Some(norn::deny::SharedDeny::empty())
    }
    fn same_project<'a>(&'a self, _sid: &'a str, _root: &'a str) -> Boxed<'a, bool> {
        Box::pin(async { true })
    }
    fn gate<'a>(
        &'a self,
        _sid: &'a str,
        _op: &'static str,
        _action: Action,
        _args: &'a Value,
    ) -> Boxed<'a, villa::Result<()>> {
        match self.answer {
            Answer::Refused => Box::pin(async { Err(villa::Error::refused("the matrix says no")) }),
            Answer::Never => Box::pin(std::future::pending()),
        }
    }
    fn sink(&self) -> Arc<dyn kall::Sink> {
        unreachable!("no test here makes a debugger")
    }
    fn shell_env(&self) -> &stofn::shell_env::ShellEnv {
        &self.env
    }
    fn tree(&self) -> &saman::tree::Tree {
        unreachable!("no test here starts an owner")
    }
    fn parsers(&self) -> Arc<hrafn::chunk::Parsers> {
        unreachable!("no test here parses")
    }
    fn writer(&self) -> vitni::coord::Writer {
        unreachable!("no test here writes a record")
    }
    fn store_open(&self) -> bool {
        false
    }
    fn checkpoints(&self) -> Option<eykt::snapshot::Checkpoints> {
        None
    }
    fn task_of(&self, _root: &str) -> Option<String> {
        None
    }
    fn terminals(&self) -> Arc<dyn Terminals> {
        self.seen(|s| s.terminals += 1);
        unreachable!("no test here may open a terminal")
    }
    fn sealed_start<'a>(&'a self, job: SealedSpec) -> Boxed<'a, villa::Result<SealedJob>> {
        self.seen(|s| s.sealed.push((job.label, job.tree, job.argv)));
        let seals = self.seals;
        Box::pin(async move {
            if !seals {
                return Err(villa::Error::unavailable("no sandbox can start here"));
            }
            Ok(SealedJob {
                id: "j1".to_owned(),
                end: Box::pin(async { Ok(Some(0)) }),
            })
        })
    }
    fn job_stop<'a>(&'a self, _id: &'a str) -> Boxed<'a, ()> {
        Box::pin(async {})
    }
    fn history(&self) -> Arc<dyn History> {
        unreachable!("no test here gathers states")
    }
    fn mirror_lines<'a>(&'a self, _path: &'a str) -> Boxed<'a, Option<Lines>> {
        Box::pin(async { None })
    }
    fn debug_seen<'a>(&'a self, _roots: Vec<String>) -> Boxed<'a, ()> {
        Box::pin(async {})
    }
    fn trusted<'a>(&'a self, _root: &'a Path) -> Boxed<'a, bool> {
        Box::pin(async { false })
    }
}

fn run<R>(f: impl Future<Output = R>) -> R {
    saman::Executor::new(1).unwrap().block_on(f)
}

#[test]
fn a_refused_gate_does_no_debugger_work() {
    let host = Fake::new(Answer::Refused, true);
    let said = run(agent::tool(&*host, "s1", "debug_live", json!({})));
    assert_eq!(
        said.map_err(|e| e.message().to_owned()),
        Err("the matrix says no".to_owned())
    );
    assert!(host.seen(|s| s.events.is_empty() && s.sealed.is_empty() && s.terminals == 0));
}

#[test]
fn a_gate_that_never_answers_does_no_debugger_work() {
    let host = Fake::new(Answer::Never, true);
    let mut call = Box::pin(agent::tool(&*host, "s1", "debug_live", json!({})));
    let waits = call.as_mut().poll(&mut Context::from_waker(Waker::noop()));
    assert!(matches!(waits, Poll::Pending), "the call waits on the gate");
    // the hub stops: the call is dropped where it waits
    drop(call);
    assert!(host.seen(|s| s.events.is_empty() && s.sealed.is_empty() && s.terminals == 0));
}

#[test]
fn an_untrusted_root_starts_nothing() {
    let host = Fake::new(Answer::Refused, true);
    let caller = stofn::caller::Caller {
        class: runstav::registry::Class::User,
        sid: None,
        job: None,
        conn_id: 1,
    };
    let start = serde_json::from_value(json!({"root": "/p", "config": "launch:0"})).unwrap();
    let said = run(wire::serve(&*host, &caller, Params::DebugStart(start)));
    let said = said.ok().and_then(Result::ok).unwrap_or(Value::Null);
    assert_eq!(said["needs"], json!("trust"));
    assert_eq!(host.seen(|s| s.terminals), 0);
}

/// A bisect's `exit` predicate over HOST.
fn jobs(host: &Arc<Fake>) -> Jobs {
    let predicate =
        serde_json::from_value(json!({"kind": "exit", "argv": ["true"], "code": 1})).unwrap();
    let host: Arc<dyn Host> = host.clone();
    Jobs::new(Arc::downgrade(&host), "b1".to_owned(), predicate)
}

#[test]
fn a_bisects_predicate_runs_only_as_a_sealed_job() {
    let host = Fake::new(Answer::Refused, true);
    let got = run(jobs(&host).run_in(Path::new("/slots/b1")));
    assert!(matches!(got, Outcome::Good), "exit 0, and 1 is the bad one");
    assert_eq!(
        host.seen(|s| s.sealed.clone()),
        [(
            "bisect-b1".to_owned(),
            PathBuf::from("/slots/b1"),
            vec!["true".to_owned()]
        )]
    );
}

#[test]
fn a_sealed_job_that_is_refused_skips_the_state() {
    let host = Fake::new(Answer::Refused, false);
    let got = run(jobs(&host).run_in(Path::new("/slots/b1")));
    assert!(
        matches!(&got, Outcome::Skip(why) if why.contains("no sandbox")),
        "a state whose job cannot be sealed is skipped"
    );
    assert_eq!(host.seen(|s| (s.sealed.len(), s.terminals)), (1, 0));
}
