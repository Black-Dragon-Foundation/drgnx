//! Attempts on the results of builds (`serve::results`): a build leaves its result, and a job that names it runs over it or
//! goes back to the hub.
//!
//! test-pattern: [D] `serve` driven by hand over the fake platform, with the real register, locks and folders; no container
//! starts, so what a mount shows is not a matter here.

use super::*;
use crate::sync::outputs::{Lend, hold_for_job};
use crate::sync::register::Register;
use forseti::results::{Gone, HeldResult, Name, State};

fn job(id: &str) -> JobRef {
    JobRef {
        job: id.into(),
        ..jr()
    }
}

/// The build of the tree that has the key KEY.
fn build(key: &str) -> forseti::JobSpec {
    let mut spec = spec_with_target();
    spec.derived.result_key = key.into();
    spec
}

/// The tests that start from the result of BUILD, on the tree that has the key KEY.
fn tests(build: &str, key: &str) -> forseti::JobSpec {
    let mut spec = spec_with_target();
    spec.name = "test".into();
    spec.derived.start_from = Some(forseti::StartFrom {
        job: build.into(),
        key: key.into(),
        may_build: false,
        fresh_only: None,
    });
    spec
}

/// A `serve` with its hub, and the folder of its runner.
struct Case<'a> {
    b: &'a saman::Blocking,
    d: tempfile::TempDir,
    s: Serve<Out>,
    out: Out,
    calls: Shared<Calls>,
    up: Up,
}

impl<'a> Case<'a> {
    fn new(b: &'a saman::Blocking) -> Case<'a> {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, up) = serve(b, d.path());
        hello(b, &mut s);
        Case {
            b,
            d,
            s,
            out,
            calls,
            up,
        }
    }

    fn root(&self) -> std::path::PathBuf {
        self.d.path().join("root")
    }

    fn dir(&self, id: &str) -> std::path::PathBuf {
        attempts::dir(&self.root(), id, 1)
    }

    /// The attempt of SPEC as the job ID starts: the frames that its start gives.
    fn start(&mut self, id: &str, spec: &forseti::JobSpec) -> Vec<Frame> {
        self.out.take();
        offer_and_start_as(self.b, &mut self.s, &self.out, spec, &job(id));
        self.out.take()
    }

    /// The job ID ends with VERDICT and the last lines LOG: its `finished` result and every other frame.
    fn end(&mut self, id: &str, verdict: &str, log: &str) -> (serde_json::Value, Vec<Frame>) {
        let dir = self.dir(id);
        eitri::fs::write(self.b, dir.join(attempts::LOG), log).unwrap();
        let result = format!(r#"{{"verdict":"{verdict}"}}"#);
        eitri::replace_file(self.b, &dir.join(RESULT), result.as_bytes()).unwrap();
        self.s.handle(
            self.b,
            Frame::Attach {
                r: job(id),
                log_offset: 0,
            },
        );
        saman::lock(&self.up).clear();
        assert!(self.s.pump(self.b, true) == Next::Go);
        assert!(self.s.tick(self.b) == Next::Go);
        let frames = self.out.take();
        let result = frames.iter().find_map(|f| match f {
            Frame::Finished { r, result } if r.job == id => Some(result.clone()),
            _ => None,
        });
        (result.expect("a finished frame"), frames)
    }

    fn fact(&self, id: &str) -> Lend {
        let at = self.dir(id).join(crate::sync::outputs::LEND_FILE);
        let text = eitri::read_string(self.b, &at, eitri::SMALL_FILE).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// What the output of the job ID started from.
    fn from(&self, id: &str) -> Option<Name> {
        match self.fact(id) {
            Lend::Started { outputs } => outputs[0].from.clone(),
            other => panic!("{id} has no start: {other:?}"),
        }
    }

    fn state(&self, build: &str) -> Option<State> {
        let reg = Register::open(self.b, &self.root()).unwrap();
        reg.results()
            .get(&Name::new(build, "target"))
            .map(|r| r.state.clone())
    }
}

/// The last list of results that FRAMES told the hub.
fn held(frames: &[Frame]) -> Option<Vec<HeldResult>> {
    frames.iter().rev().find_map(|f| match f {
        Frame::Held { results } => Some(results.clone()),
        _ => None,
    })
}

fn refused(frames: &[Frame]) -> Option<forseti::WaitReason> {
    frames.iter().find_map(|f| match f {
        Frame::Refuse { reason, .. } => reason.clone(),
        _ => None,
    })
}

/// [D] (check `h-gate-zero-1`, 2026-12-25: the tests of one check ran in the folder of another check's build) A build that
/// passed leaves its result and the hub hears of it. The tests start from that one, not from the newest, and leave none.
#[test]
fn tests_start_from_the_result_that_they_name_and_leave_none() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        c.start("b1", &build("k1"));
        assert_eq!(c.from("b1"), None, "the first build starts empty");
        let (_, frames) = c.end("b1", "Pass", "");
        let one = HeldResult {
            name: Name::new("b1", "target"),
            key: "k1".into(),
        };
        assert_eq!(held(&frames), Some(vec![one]));
        c.start("b2", &build("k2"));
        c.end("b2", "Pass", "");
        c.start("t1", &tests("b1", "k1"));
        assert_eq!(c.from("t1"), Some(Name::new("b1", "target")));
        let (result, frames) = c.end("t1", "Pass", "");
        assert_eq!(result["lend"]["outcome"], "started", "{result}");
        assert_eq!(held(&frames), None, "the list did not change");
        assert_eq!(c.state("t1"), None);
    })
    .unwrap();
}

/// [D] A test stage of a pack that names no build (`outputs-from`): it starts from the closest result, which is that of its
/// own tree, and a stage whose folder is scratch leaves none, so it takes no space after its end.
#[test]
fn tests_that_name_no_build_start_from_the_closest_and_scratch_leaves_none() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        c.start("b1", &build("k1"));
        c.end("b1", "Pass", "");
        let mut spec = build("k1");
        spec.name = "test".into();
        spec.derived.outputs_mode = forseti::OutputsMode::Scratch;
        c.start("t1", &spec);
        assert_eq!(c.from("t1"), Some(Name::new("b1", "target")));
        let (_, frames) = c.end("t1", "Pass", "");
        assert_eq!(held(&frames), None, "the list did not change");
        assert!(!matches!(c.state("t1"), Some(State::Ready { .. })));
    })
    .unwrap();
}

/// [D] A job whose named result is not here goes back to the hub with the reason, and nothing of it stays: it never starts
/// empty. A result of other files is another reason, which starts no new build.
#[test]
fn a_job_whose_named_result_is_not_here_goes_back_to_the_hub() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        let name = Name::new("b1", "target");
        let frames = c.start("t1", &tests("b1", "k1"));
        assert_eq!(
            refused(&frames),
            Some(forseti::WaitReason::ResultGone {
                name: name.clone(),
                why: Gone::NoRecord
            }),
            "{frames:?}"
        );
        assert!(!eitri::fs::present(b, c.dir("t1")));
        c.start("b1", &build("k1"));
        c.end("b1", "Pass", "");
        let frames = c.start("t2", &tests("b1", "k2"));
        assert_eq!(
            refused(&frames),
            Some(forseti::WaitReason::ResultOfOtherTree { name })
        );
        assert!(
            saman::lock(&c.calls)
                .launched
                .iter()
                .all(|(j, _)| j == "b1")
        );
    })
    .unwrap();
}

/// [D] (tests that compiled the workspace again in a test's memory, 2026-12-24) A stage that may not compile gets the
/// variable that stops its tool, and the stop is `infra: not fresh`, also when the runner's own note comes after the line (a
/// stage that was stopped left no report, 2026-12-29: two checks ended red). The result that did not serve it is lost, so the
/// next job that names it makes the build run again. The same line from a stage without the variable, or before another line
/// of the job, is the job's own text: red stays red.
#[test]
fn a_stop_at_a_unit_that_is_not_fresh_is_no_red() {
    saman::entry(|b| {
        let line = "drgnx: not fresh: huginn v0.1.0: the file `src/lib.rs` has changed\n";
        let mut c = Case::new(b);
        c.start("b1", &build("k1"));
        let (result, _) = c.end("b1", "Red", line);
        assert_eq!(result["verdict"], "Red", "a build may print it: {result}");
        c.start("b2", &build("k1"));
        c.end("b2", "Pass", "");
        let mut may = tests("b2", "k1");
        let mut held = tests("b2", "k1");
        for (spec, may_build) in [(&mut may, true), (&mut held, false)] {
            if let Some(f) = &mut spec.derived.start_from {
                f.may_build = may_build;
                f.fresh_only = Some("SCRIPT".into());
            }
        }
        let note = "sleipnir job-exec: the stage's report junit.xml was not written\n";
        for (id, spec, log, stopped) in [
            (
                "t2",
                tests("b2", "k1"),
                format!("{line}test x ... FAILED\n"),
                false,
            ),
            ("t3", may, line.to_string(), false),
            ("t1", held, format!("{line}{note}"), true),
        ] {
            assert!(matches!(c.state("b2"), Some(State::Ready { .. })), "{id}");
            c.start(id, &spec);
            let set = saman::lock(&c.calls).envs.last().is_some_and(|env| {
                env.contains(&("DRGNX_NO_COMPILE".to_string(), "1".to_string()))
            });
            assert_eq!(set, id != "t3", "{id}: the variable");
            let ran = saman::lock(&c.calls).commands.last().cloned();
            let mut want = tests_spec().command;
            if id == "t1" {
                want.splice(0..0, ["bash", "-c", "SCRIPT", "bash"].map(String::from));
            }
            assert_eq!(ran, Some(want), "{id}: the command");
            let (result, _) = c.end(id, "Red", &log);
            if stopped {
                assert_eq!(result["verdict"]["Infra"], "not fresh", "{id}: {result}");
                let why = result["infra"].as_str().unwrap_or_default();
                assert!(why.contains("huginn v0.1.0"), "{id}: {result}");
            } else {
                assert_eq!(result["verdict"], "Red", "{id}: {result}");
            }
        }
        let frames = c.start("t4", &tests("b2", "k1"));
        assert!(
            matches!(
                refused(&frames),
                Some(forseti::WaitReason::ResultGone { .. })
            ),
            "{frames:?}"
        );
    })
    .unwrap();
}

/// [D] (a runner that was installed while jobs ran: a build that passed was lost) A `serve` that starts again beside a
/// running build takes its start up again, and the build's pass leaves the result. A new link hears the whole list.
#[test]
fn a_build_that_passes_after_a_restart_leaves_its_result() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        c.start("b1", &build("k1"));
        // a running attempt has no result yet, and its job-exec holds the parts
        eitri::fs::remove_file(b, c.dir("b1").join(RESULT)).unwrap();
        let exec = hold_for_job(b, &c.dir("b1")).unwrap();
        assert_eq!(exec.len(), 1, "the lock of its own part");
        let Case { d, s, up, .. } = c;
        drop(s);
        let role = MachineRole::Dedicated;
        let (mut s, out, calls, up) =
            serve_up(b, d.path(), role, Shared::default(), None, None, up);
        hello(b, &mut s);
        assert_eq!(held(&out.take()), Some(vec![]), "the build runs");
        let mut c = Case {
            b,
            d,
            s,
            out,
            calls,
            up,
        };
        drop(exec);
        let (_, frames) = c.end("b1", "Pass", "");
        assert_eq!(held(&frames).map(|h| h.len()), Some(1));
        assert!(matches!(c.state("b1"), Some(State::Ready { .. })));
    })
    .unwrap();
}

/// [D] The hub's set of needed results goes on record, whole, and the newest one wins: the disk plan reads it there.
#[test]
fn the_results_that_the_hub_names_are_kept() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        for id in ["b1", "b2"] {
            c.start(id, &build(id));
            c.end(id, "Pass", "");
        }
        let spare = |c: &Case<'_>| {
            let reg = Register::open(b, &c.root()).unwrap();
            let names: Vec<String> = reg
                .results()
                .evictable()
                .map(|r| r.name.to_string())
                .collect();
            names
        };
        assert_eq!(spare(&c), ["b1/target", "b2/target"]);
        for (needed, left) in [("b1", "b2/target"), ("b2", "b1/target")] {
            let needed = vec![Name::new(needed, "target")];
            c.s.handle(b, Frame::Results { needed });
            assert_eq!(spare(&c), [left]);
        }
    })
    .unwrap();
}

/// [D] (the fleet's full-disk row, 2026-12-25: the pass at the end of the last tests found the result still needed, and no
/// other pass came) The hub's word that no job needs a result any more starts the pass of a full disk.
#[test]
fn a_full_disk_is_freed_when_the_last_need_of_a_result_ends() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        c.start("b1", &build("b1"));
        c.end("b1", "Pass", "");
        let needed = vec![Name::new("b1", "target")];
        c.s.handle(b, Frame::Results { needed });
        saman::lock(&c.calls).disk_free = [15 * GB].into();
        assert!(c.s.disk_event() == Next::Go);
        assert!(matches!(c.state("b1"), Some(State::Ready { .. })), "needed");
        c.s.handle(b, Frame::Results { needed: vec![] });
        let state = c.state("b1");
        assert!(!matches!(state, Some(State::Ready { .. })), "{state:?}");
    })
    .unwrap();
}

/// [D] A pass on the loop's thread goes by the free space that it was planned by: under the floor, the result goes. The
/// floor is 1 GB, which the disk under the test has and the platform's disk has not.
#[test]
fn a_pass_beside_the_loop_reads_the_disk_that_it_was_planned_by() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        c.start("b1", &build("b1"));
        c.end("b1", "Pass", "");
        let role = forseti::MachineRole::Dedicated;
        let own = Default::default();
        let mut policy =
            forseti::disk::policy::resolve(1000 * GB, role, &own, Default::default()).0;
        policy.stop_floor = GB;
        let root = c.d.path().join("root");
        let mut reg = Register::open(b, &root).unwrap();
        reg.set_policy(b, &policy).unwrap();
        drop(reg);
        saman::lock(&c.calls).disk_free = [0].into();
        let (tx, rx) = mpsc::channel();
        c.s.events = Some(tx);
        assert!(c.s.disk_event() == Next::Go);
        let part = root.join("parts/b1.1.target");
        drive(b, &mut c.s, &rx, "the result stays", |_| {
            !eitri::fs::present(b, &part)
        });
    })
    .unwrap();
}

/// [D] A disk pass that removes a result tells the hub so by itself: no job is started from it, and no job's end or new link
/// has to come first.
#[test]
fn the_hub_hears_that_a_disk_pass_removed_a_result() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        for id in ["b1", "b2"] {
            c.start(id, &build(id));
            c.end(id, "Pass", "");
        }
        c.out.take();
        let part = forseti::disk::plan::Evict {
            id: "part:b2.1.target".into(),
            step: 0,
            why: forseti::disk::plan::Why::Ordered("the test".into()),
            score: None,
            rule: "parts".into(),
        };
        let why = forseti::disk::pass::Why::Clean { free: 0, clean: 0 };
        assert!(c.s.guard_pass(Some((1, vec![part])), why) == Next::Go);
        let left: Vec<String> = held(&c.out.take())
            .expect("a list of results")
            .iter()
            .map(|h| h.name.to_string())
            .collect();
        assert_eq!(left, ["b1/target"], "the part under it stays");
    })
    .unwrap();
}

/// [D] (the user, 2026-12-28) The hub's setting `disk.stack-max` reaches the runner's books: the result of that many parts is
/// one folder after its build ended, and the report that follows has the size of that folder. Nothing else has to happen.
#[test]
fn a_result_of_the_set_depth_is_joined_after_its_build() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        let set = forseti::disk::policy::RawPolicy {
            stack_max: Some(2),
            ..Default::default()
        };
        let role = forseti::MachineRole::Dedicated;
        let policy = forseti::disk::policy::resolve(1000 * GB, role, &set, Default::default()).0;
        let mut reg = Register::open(b, &c.root()).unwrap();
        reg.set_policy(b, &policy).unwrap();
        drop(reg);
        c.start("b1", &build("k1"));
        c.end("b1", "Pass", "");
        c.start("b2", &build("k2"));
        let (_, frames) = c.end("b2", "Pass", "");
        let Some(State::Ready { parts, .. }) = c.state("b2") else {
            panic!("{:?}", c.state("b2"));
        };
        assert_eq!(parts.len(), 1, "{parts:?}");
        // where nothing stacks, a build works in a copy: it has one part from its start
        if crate::sync::share::probe(b, &c.root()).facts.overlay {
            assert_eq!(parts[0].0, "b2.1.target.flat1");
            let last = frames.iter().rev().find_map(|f| match f {
                Frame::Disk(r) => Some(r),
                _ => None,
            });
            let items = &last.expect("a report after the join").items;
            let flat = items.iter().find(|i| i.id == "part:b2.1.target.flat1");
            let flat = flat.expect("the report has the folder");
            assert!(flat.sizing.settled(), "{flat:?}");
        }
    })
    .unwrap();
}

/// [D] (review of the flat folder, 2026-12-28: a join that failed each time was a line in a log only) The report says of a
/// result that did not become one folder that no build starts from it, by itself; when the result is gone, it says so no more.
#[test]
fn a_result_that_stays_on_its_parts_is_in_the_report() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        let set = forseti::disk::policy::RawPolicy {
            stack_max: Some(2),
            ..Default::default()
        };
        let role = forseti::MachineRole::Dedicated;
        let policy = forseti::disk::policy::resolve(1000 * GB, role, &set, Default::default()).0;
        let mut reg = Register::open(b, &c.root()).unwrap();
        reg.set_policy(b, &policy).unwrap();
        drop(reg);
        if !crate::sync::share::probe(b, &c.root()).facts.overlay {
            return;
        }
        let stuck = |frames: &[Frame]| {
            let reports = frames.iter().rev().find_map(|f| match f {
                Frame::Disk(r) => Some(r.stuck.clone()),
                _ => None,
            });
            reports.expect("a report")
        };
        c.start("b1", &build("k1"));
        let (_, frames) = c.end("b1", "Pass", "");
        assert_eq!(stuck(&frames), Vec::<String>::new());
        // the rule of its units cannot be read, so its join fails
        let mut spec = build("k2");
        spec.derived.outputs[0].trim.prune = Some(forseti::PruneDecl {
            used: "used-units".into(),
            key: "(".into(),
            dirs: vec!["deps".into()],
        });
        c.start("b2", &spec);
        let files = c.root().join("parts/b2.1.target/files");
        eitri::fs::write(b, files.join("used-units"), "u\n").unwrap();
        let (_, frames) = c.end("b2", "Pass", "");
        let Some(State::Ready { parts, .. }) = c.state("b2") else {
            panic!("{:?}", c.state("b2"));
        };
        assert_eq!(parts.len(), 2, "the row can fail: {parts:?}");
        let said = stuck(&frames);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("b2/target: "), "{said:?}");
        let part = forseti::disk::plan::Evict {
            id: "part:b2.1.target".into(),
            step: 0,
            why: forseti::disk::plan::Why::Ordered("the test".into()),
            score: None,
            rule: "parts".into(),
        };
        let why = forseti::disk::pass::Why::Order { number: 1 };
        assert!(c.s.guard_pass(Some((1, vec![part])), why) == Next::Go);
        assert_eq!(stuck(&c.out.take()), Vec::<String>::new());
    })
    .unwrap();
}

/// [D] (the user, 2026-12-28: 143 GB that each job needed read as idle) The report says of a part that a job needs what holds
/// it, and of the same part without a need that it is kept.
#[test]
fn a_part_that_a_job_needs_is_reported_as_held() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        c.start("b1", &build("b1"));
        c.end("b1", "Pass", "");
        let mut reason = |needed: Vec<Name>| {
            c.s.handle(b, Frame::Results { needed });
            c.out.take();
            assert!(c.s.disk_report() == Next::Go);
            let frames = c.out.take();
            let report = frames.iter().find_map(|f| match f {
                Frame::Disk(r) => Some(r),
                _ => None,
            });
            report.expect("a report").states["part:b1.1.target"].reason()
        };
        let held = reason(vec![Name::new("b1", "target")]);
        assert_eq!(held, "held by a job that runs or waits");
        assert_eq!(reason(vec![]), "in budget");
    })
    .unwrap();
}

/// [D] A result is joined while a job reads the parts it had: no needed result names these parts then, but the job does. The
/// disk pass must not plan them (it would count bytes that no removal frees, and take nothing else for the limit), and the
/// report says what holds them. After the job's end they are free.
#[test]
fn the_parts_that_a_running_job_reads_are_held_after_a_join() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        for id in ["b1", "b2"] {
            c.start(id, &build(id));
            c.end(id, "Pass", "");
        }
        c.start("t1", &tests("b2", "b2"));
        let set = forseti::disk::policy::RawPolicy {
            stack_max: Some(2),
            ..Default::default()
        };
        let role = forseti::MachineRole::Dedicated;
        let policy = forseti::disk::policy::resolve(1000 * GB, role, &set, Default::default()).0;
        let mut reg = Register::open(b, &c.root()).unwrap();
        reg.set_policy(b, &policy).unwrap();
        drop(reg);
        c.out.take();
        assert!(c.s.results_kept() == Next::Go);
        // where nothing stacks, each job works in a copy and reads no other part
        if !crate::sync::share::probe(b, &c.root()).facts.overlay {
            return;
        }
        let old = "part:b1.1.target";
        let Some(State::Ready { parts, .. }) = c.state("b2") else {
            panic!("{:?}", c.state("b2"));
        };
        assert_eq!(parts.len(), 1, "joined while the job runs: {parts:?}");
        let held = |c: &Case<'_>| c.s.live_held().contains(old);
        assert!(held(&c), "{:?}", c.s.live_held());
        // no job ended here: the join itself is the event that reads the sizes and tells the hub
        let frames = c.out.take();
        let report = frames.iter().rev().find_map(|f| match f {
            Frame::Disk(r) => Some(r),
            _ => None,
        });
        let report = report.expect("a report of the join");
        assert_eq!(
            report.states[old].reason(),
            "held by a job that runs or waits"
        );
        c.end("t1", "Pass", "");
        assert!(!held(&c), "{:?}", c.s.live_held());
    })
    .unwrap();
}

/// The loop's events by hand (a pump and an owed look before each, as a tick does) until DONE; ten seconds with no
/// event, or 500 events, fail the test with WHAT.
fn drive(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    rx: &mpsc::Receiver<Event>,
    what: &str,
    done: impl Fn(&Serve<Out>) -> bool,
) {
    for _ in 0..500 {
        // a loop with no folder watch paces its passes by a clock: here each event is followed by one, and so is the start
        s.last_pump = None;
        assert!(s.pump(b, true) == Next::Go);
        assert!(s.look_tick() == Next::Go);
        if done(s) {
            return;
        }
        match saman::recv_timeout(b, rx, Duration::from_secs(10)) {
            Ok(Event::Done(id, end)) => assert!(s.call_done(b, id, end) == Next::Go),
            Ok(Event::Cleaned) => s.cleaned(b),
            Ok(Event::OutputLet(id)) => s.output_let(&id),
            Ok(_) => {}
            Err(_) => panic!("no event for ten seconds: {what}"),
        }
    }
    panic!("500 events: {what}");
}

/// [D] (the desktop, 2026-12-21 and 22: folders of 17 and 23 GB stayed after their jobs) At the end of the tests `job-exec`
/// still holds their own part, so it stays. When that process goes, the kernel gives the lock and the part goes: no restart,
/// no timer. The build's part stays.
#[test]
fn the_part_of_tests_goes_when_their_process_lets_go() {
    saman::entry(|b| {
        let mut c = Case::new(b);
        c.start("b1", &build("k1"));
        c.end("b1", "Pass", "");
        c.start("t1", &tests("b1", "k1"));
        let part = |job: &str| c.d.path().join(format!("root/parts/{job}.1.target"));
        let (own, below) = (part("t1"), part("b1"));
        let exec = hold_for_job(b, &c.dir("t1")).unwrap();
        assert_eq!(exec.len(), 2, "its own part and the build's");
        let (tx, rx) = mpsc::channel();
        c.s.events = Some(tx);
        let result = c.dir("t1").join(RESULT);
        eitri::replace_file(b, &result, br#"{"verdict":"Pass"}"#).unwrap();
        saman::lock(&c.up).clear();
        c.s.handle(
            b,
            Frame::Attach {
                r: job("t1"),
                log_offset: 0,
            },
        );
        let k = ("t1".to_string(), 1);
        drive(b, &mut c.s, &rx, "the job's end", |s| {
            !s.live.contains_key(&k)
                && !s.look_due
                && !s.running("results kept")
                && !s.running("gone")
        });
        assert!(eitri::fs::present(b, &own), "its process holds it");
        drop(exec);
        drive(b, &mut c.s, &rx, "the part stays", |_| {
            !eitri::fs::present(b, &own)
        });
        assert!(eitri::fs::present(b, &below));
    })
    .unwrap();
}

/// [D] The start call of an attempt that is given back does not remove its files (a checkout is thousands of them, and the
/// call holds a thread of the starts): one rename frees the name, and the files go later, on the guard's class or at the
/// runner's next start. An attempt that took the name again loses nothing.
#[test]
fn the_folder_of_a_given_back_attempt_moves_at_once_and_its_files_go_later() {
    saman::entry(|b| {
        for restarts in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let (mut s, out, _calls, _) = serve(b, d.path());
            let root = d.path().join("root");
            let suite = spec_with_target();
            hello(b, &mut s);
            out.take();
            s.handle(
                b,
                Frame::Job {
                    r: jr(),
                    spec: Box::new(suite.clone()),
                    priority: forseti::Priority::P3,
                    expected: None,
                    input_key: String::new(),
                    est: Default::default(),
                },
            );
            let dir = attempts::dir(&root, "j1", 1);
            let meta = s.live[&("j1".to_string(), 1)].meta.clone();
            eitri::fs::create_dir_all(b, dir.join("tree")).unwrap();
            eitri::fs::write(b, dir.join("tree/source.rs"), b"1").unwrap();
            // the attempts' files that are in the trash
            let trashed = || {
                eitri::fs::read_dir(b, root.join("trash")).map_or(0, |all| {
                    all.flatten()
                        .filter(|t| eitri::fs::present(b, t.path().join("tree/source.rs")))
                        .count()
                })
            };
            let ctx = s.ctx();
            ctx.drop_given_back(b, &dir, &meta);
            assert!(!eitri::fs::present(b, &dir), "the name is free");
            assert_eq!(trashed(), 1, "the start call removed no file");
            // the job is offered again with the same attempt number
            ctx.register_job(b, &dir, &suite).unwrap();
            eitri::fs::create_dir_all(b, &dir).unwrap();
            eitri::fs::write(b, dir.join("again"), b"1").unwrap();
            if restarts {
                crate::sync::guard::restart(b, &mut Register::open(b, &root).unwrap());
                assert_eq!(trashed(), 1, "the start waits for no removal");
            }
            // a look's end, also the one that each hello starts
            ctx.remove_gone(b, Default::default());
            assert_eq!(trashed(), 0, "the files went (a restart: {restarts})");
            assert!(eitri::fs::present(b, dir.join("again")));
            let jobs: Vec<String> = Register::open(b, &root)
                .unwrap()
                .items()
                .into_iter()
                .filter(|i| i.kind == ItemKind::JobFolder)
                .map(|i| i.id)
                .collect();
            assert_eq!(
                jobs,
                ["jobs/j1.1"],
                "the register holds the new folder only"
            );
        }
    })
    .unwrap();
}
