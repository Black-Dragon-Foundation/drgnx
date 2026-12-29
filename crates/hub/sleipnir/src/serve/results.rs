//! The results of builds in `serve` (docs/develop/sleipnir.md, "The results of builds"): an attempt gets its start and gives
//! its end ([`crate::sync::results`]), and the hub says which results its jobs need and hears which ones are here.
//!
//! The register is the one truth of a result. This module keeps only what the link said and heard ([`Link`]).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use forseti::classify::{RUNNER_NOTE, infra};
use forseti::phase_row::name;
use forseti::results::{Depth, HeldResult, Name, Part, Results, State};
use forseti::{JobSpec, WaitReason};
use serde::{Deserialize, Serialize};

use super::attempts::{self, Meta};
use super::disk_line::LayerEnd;
use super::work::Ctx;
use super::{Next, Serve, calls, note};
use crate::jobs::phases;
use crate::sync::outputs::{self, Lend, Pooled, StartFact};
use crate::sync::register::Register;
use crate::sync::results::{
    self as store, Ask, Ending, Limits, Start, StartError, Store, Tried, Want,
};
use crate::sync::share;
use hofr::Frame;

/// The file in an attempt's folder that holds its starts: the `serve` that finds the attempt alive takes them up again.
const STARTS_FILE: &str = "starts.json";
/// The most bytes of [`STARTS_FILE`]: it names every file of the job's tree, some of them twice.
const STARTS_MAX: u64 = 256 << 20;

/// The last line of a stage that may not compile and whose tool compiled: this, then the unit and the tool's reason. Only the
/// runner's own notes ([`forseti::classify::RUNNER_NOTE`]) may come after it.
const NOT_FRESH_LINE: &str = "drgnx: not fresh: ";
/// How much of a log's end is read for its last line.
const TAIL: u64 = 8 << 10;

/// What an attempt works on: a start for each of its outputs, held until its end.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Starts {
    pub starts: Vec<Start>,
    /// The files that the job read: path and blob id.
    pub tree: Vec<(String, String)>,
}

impl Starts {
    /// The outputs as the job's mounts show them.
    pub fn pooled(&self) -> impl Iterator<Item = Pooled> + '_ {
        self.starts.iter().map(Pooled::of_start)
    }

    /// The lock file of each part that the attempt holds.
    pub fn locks(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.starts.iter().flat_map(Start::lock_paths)
    }

    /// The register's id of each part that the attempt holds.
    pub fn items(&self) -> impl Iterator<Item = String> + '_ {
        let parts = self.starts.iter();
        parts
            .flat_map(|s| std::iter::once(&s.own).chain(&s.below))
            .map(|p| store::item_id(&p.0))
    }

    /// In the attempt's folder DIR, before its job starts: the locks for its `job-exec`, and the starts for a restart.
    fn write(&self, b: &saman::Blocking, dir: &Path) -> villa::Result<()> {
        outputs::write_locks(b, dir, self.locks())?;
        let body = serde_json::to_vec(self)
            .map_err(|e| villa::Error::internal(format!("{STARTS_FILE}: {e}")))?;
        eitri::replace_file(b, &dir.join(STARTS_FILE), &body)
            .map_err(|e| villa::Error::io(format!("{STARTS_FILE}: {e}")))
    }

    /// The starts of the running attempt whose folder is DIR, their locks taken again. One that the register does not show as
    /// being made is left out: no result stays of it. None: the attempt has none.
    pub fn again(b: &saman::Blocking, root: &Path, dir: &Path) -> Option<Starts> {
        let text = match eitri::read_string(b, &dir.join(STARTS_FILE), STARTS_MAX) {
            Err(eitri::FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return None,
            r => r.map_err(|e| e.to_string()),
        };
        let read = text.and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()));
        let Starts { starts, tree } = match read {
            Ok(s) => s,
            Err(e) => {
                annall::eline!("sleipnir serve: {}: its starts: {e}", dir.display());
                return None;
            }
        };
        let starts = starts
            .into_iter()
            .filter_map(|s| {
                s.again(b, root)
                    .map_err(|e| annall::eline!("sleipnir serve: {}: {e}", dir.display()))
                    .ok()
            })
            .collect();
        Some(Starts { starts, tree })
    }
}

/// Whether a job of SPEC starts from its build's result and is stopped at the first unit that is not fresh.
pub(super) fn may_not_compile(spec: &JobSpec) -> bool {
    spec.derived
        .start_from
        .as_ref()
        .is_some_and(|f| !f.may_build)
}

/// The command of a job of SPEC as its container runs it: behind the script that stops its tool, when it may not compile.
pub(super) fn command(spec: &JobSpec) -> Vec<String> {
    let start = spec.derived.start_from.as_ref();
    let script = start
        .filter(|_| may_not_compile(spec))
        .and_then(|f| f.fresh_only.as_deref());
    let before = script.map_or(vec![], |s| vec!["bash", "-c", s, "bash"]);
    let before = before.into_iter().map(String::from);
    before.chain(spec.command.iter().cloned()).collect()
}

/// The red RESULT of the attempt in DIR becomes `infra: not fresh` when its job was stopped at a unit that is not fresh: the
/// last line that its log has from the job says so. Only for a job that ran with [`jord::ownvar::NO_COMPILE`]: any other can
/// print the line. True: it was stopped.
pub(super) fn not_fresh(
    b: &saman::Blocking,
    dir: &Path,
    spec: &JobSpec,
    result: &mut serde_json::Value,
) -> bool {
    if !may_not_compile(spec) || result["verdict"].as_str() != Some("Red") {
        return false;
    }
    let tail = match tail(b, &dir.join(attempts::LOG)) {
        Ok(t) => t,
        Err(e) => {
            annall::eline!("sleipnir serve: {}: the end of its log: {e}", dir.display());
            return false;
        }
    };
    // the runner adds a line of its own when the stage left no report, and a stage that was stopped leaves none
    let mut lines = tail.lines().rev().map(str::trim);
    let last = lines.find(|l| !l.is_empty() && !l.starts_with(RUNNER_NOTE));
    let Some(unit) = last.and_then(|l| l.strip_prefix(NOT_FRESH_LINE)) else {
        return false;
    };
    annall::eline!(
        "sleipnir serve: {}: its build's result is not fresh for it: {unit}",
        dir.display()
    );
    if let Some(o) = result.as_object_mut() {
        o.insert(
            "verdict".into(),
            serde_json::json!({ "Infra": infra::NOT_FRESH }),
        );
        o.insert(
            "infra".into(),
            serde_json::json!(format!("infra: {}: {unit}", infra::NOT_FRESH)),
        );
    }
    true
}

/// The last [`TAIL`] bytes of the file AT, as text.
fn tail(b: &saman::Blocking, at: &Path) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = eitri::fs::open(b, at)?;
    let len = f.metadata()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
    let mut bytes = vec![];
    f.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

impl Ctx {
    /// The results of this runner, for a start of the attempt in DIR.
    fn results(&self, b: &saman::Blocking, dir: &Path) -> Store {
        let policy = self.disk_policy(b);
        let limits = Limits {
            copy_cap: policy.share_copy_cap,
            stack_max: policy.stack_max,
        };
        // the probe runs a process: its time has a row of its own in the attempt's phases
        let lap = stund::Lap::start();
        let store = Store::new(&self.cfg.root, share::probe(b, &self.cfg.root), limits);
        let row = phases::row(name::OUTPUTS_PROBE, &lap);
        note("the phase of the probe", phases::note_all(b, dir, [row]));
        store
    }

    /// The outputs of the attempt in DIR: a mountpoint in SRC for each one when the job writes SRC itself (OWN_TREE), and a
    /// start for each one, all or none. TREE: the files of SRC. A job that names a build's result gets that one, or it goes
    /// back to the hub with the reason and nothing of it stays here. A build that gets no start for a file error builds in
    /// folders of its own.
    pub(super) fn start_results(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        meta: &Meta,
        (src, own_tree): (&Path, bool),
        tree: Vec<(String, String)>,
    ) -> Result<Option<Starts>, WaitReason> {
        let derived = &meta.spec.derived;
        // a stage in its own layer gets its mountpoints there (the runtime makes them in the layer); only a source that
        // the job writes itself, mounted as it is, needs them in it
        if own_tree {
            for d in &derived.outputs {
                let at = forseti::outputs::contract(&meta.spec.cwd, d).inside;
                note(
                    "an output's mountpoint",
                    eitri::fs::create_dir_all(b, src.join(at.trim_start_matches("/work/"))),
                );
            }
        }
        if let Some(reason) = outputs::not_pooled(derived, meta.spec.trust) {
            self.record_lend(b, dir, meta, &Lend::NotPooled { reason });
            return Ok(None);
        }
        let results = self.results(b, dir);
        let mut lent = Starts {
            starts: vec![],
            tree,
        };
        for (slot, decl) in outputs::keys_of(&meta.spec) {
            let (want, key) = match &derived.start_from {
                Some(f) => (Want::Over(Name::new(&f.job, &decl.name)), Some(&f.key)),
                None => (Want::Build, Some(&derived.result_key)),
            };
            let ask = Ask {
                job: &meta.r.job,
                attempt: meta.r.attempt,
                slot: &slot,
                decl: &decl,
                share: &derived.outputs_share,
                key: key.map_or("", String::as_str),
                src,
                tree: &lent.tree,
                want: &want,
            };
            match results.start(b, &ask) {
                Ok(start) => lent.starts.push(start),
                Err(e) => return self.no_start(b, (dir, meta), &results, lent, &want, e),
            }
        }
        if let Err(e) = lent.write(b, dir) {
            let want = Want::Build;
            return self.no_start(b, (dir, meta), &results, lent, &want, e.into());
        }
        let outputs = lent.starts.iter().map(|s| StartFact {
            output: s.output.clone(),
            from: s.from.as_ref().map(|(n, _)| n.clone()),
            distance: s.from.as_ref().map(|(_, d)| *d),
            parts: s.below.len(),
        });
        let fact = Lend::Started {
            outputs: outputs.collect(),
        };
        self.record_lend(b, dir, meta, &fact);
        Ok(Some(lent))
    }

    /// The attempt (its folder and record) has no start for WANT, for E: what it GOT for its other outputs is given up.
    fn no_start(
        &self,
        b: &saman::Blocking,
        (dir, meta): (&Path, &Meta),
        results: &Store,
        got: Starts,
        want: &Want,
        e: StartError,
    ) -> Result<Option<Starts>, WaitReason> {
        for s in got.starts {
            results.give_up(b, s);
        }
        let e = match e {
            StartError::Refused { name, why } => {
                return Err(match why.lost() {
                    Some(why) => WaitReason::ResultGone { name, why },
                    None => WaitReason::ResultOfOtherTree { name },
                });
            }
            StartError::Io(e) => e,
        };
        annall::eline!("sleipnir serve: {}: no start: {e}", meta.r.job);
        if let Want::Over(name) = want {
            // the record goes with it, so the build runs again here or elsewhere and no job meets the same files
            note("a result that cannot be read", results.lost(b, name));
            return Err(WaitReason::ResultGone {
                name: name.clone(),
                why: forseti::results::Gone::Unreadable,
            });
        }
        let reason = outputs::Private::Io;
        self.record_lend(b, dir, meta, &Lend::Private { reason });
        Ok(None)
    }

    /// The results that a job of SPEC was to run over cannot serve it: they are lost, so no other job gets the same files and
    /// the next one that names them makes the build run again.
    pub(super) fn lose_results(&self, b: &saman::Blocking, spec: &JobSpec) {
        let Some(from) = &spec.derived.start_from else {
            return;
        };
        let results = Store::records(&self.cfg.root);
        for d in &spec.derived.outputs {
            // another job over the same result may have said it already
            note(
                "a result that is not fresh for its job",
                results.lost(b, &Name::new(&from.job, &d.name)),
            );
        }
    }

    /// The end of the attempt of SPEC that worked on GOT, with RESULT: a build that ended by itself leaves its result, except
    /// one of a stage whose folder is scratch. The parts that its job wrote, for its disk line.
    pub(super) fn end_results(
        &self,
        b: &saman::Blocking,
        got: Starts,
        spec: &forseti::JobSpec,
        result: &serde_json::Value,
    ) -> Vec<LayerEnd> {
        let scratch = spec.derived.outputs_mode == forseti::OutputsMode::Scratch;
        let ending = match result["verdict"].as_str() {
            _ if scratch => Ending::Cut,
            Some("Pass") => Ending::Passed,
            Some("Red") => Ending::Red,
            _ => Ending::Cut,
        };
        // an end asks nothing of the file system, so it is not probed
        let results = Store::records(&self.cfg.root);
        let mut parts = vec![];
        for start in got.starts {
            let mut part = LayerEnd::of(b, &start);
            match results.end(b, start, ending, &got.tree) {
                Ok(kept) => part.kept = kept,
                Err(e) => annall::eline!("sleipnir serve: {}: {e}", part.layer),
            }
            parts.push(part);
        }
        parts
    }

    /// The books of the ended builds: their files on the disk, then a flat folder for one result of too many parts that is
    /// not in STAYS ([`store::flatten`]).
    fn keep_results(&self, b: &saman::Blocking, stays: &BTreeSet<Name>) -> villa::Result<Kept> {
        store::sync(b, &self.cfg.root)?;
        let reg = Register::open(b, &self.cfg.root)?;
        let ready = reg.results().records().iter();
        let wide = ready
            .filter(|r| matches!(&r.state, State::Ready { parts, .. } if parts.len() > 1))
            .map(|r| r.name.clone());
        let mut kept = Kept {
            tried: None,
            wide: wide.collect(),
            blind: store::blind(b, &reg),
        };
        // the probe runs a process: only where a result has parts to join
        if !kept.wide.is_empty() {
            let mount = share::probe(b, &self.cfg.root).facts.stack_max;
            let set = self.disk_policy(b).stack_max;
            let most = Depth::of(mount as usize, set as usize).most;
            kept.tried = store::flatten(b, &self.cfg.root, most, stays)?;
        }
        Ok(kept)
    }
}

/// What the link said and heard of the results.
#[derive(Debug, Default)]
pub(super) struct Link {
    /// The hub's last whole set of needed results, until it is on record.
    needed: Option<Vec<Name>>,
    /// The set on record, as this `serve` wrote it last; none: it wrote none.
    on_record: Option<BTreeSet<Name>>,
    /// The last whole list that this link heard; none: it heard none.
    pub told: Option<Vec<HeldResult>>,
    /// Asked for again while a call ran.
    held_again: bool,
    keep_again: bool,
    /// The results whose flat folder failed: the next looks take the others first. Empty again when no other is owed one.
    stays: BTreeSet<Name>,
    /// What the last calls for the books of the ended builds could not do.
    pub stuck: Stuck,
}

/// What one call for the books of the ended builds found and did.
struct Kept {
    tried: Option<Tried>,
    /// The results that have more than one part.
    wide: BTreeSet<Name>,
    blind: BTreeSet<Part>,
}

/// Why a build here may start from an older result than the last one: the disk report says it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Stuck {
    /// The results whose parts did not become one folder, and why.
    failed: BTreeMap<Name, String>,
    /// The parts that no sync can make durable ([`store::blind`]).
    blind: BTreeSet<Part>,
    /// The last sync, or the look for a join, ended with this.
    error: Option<String>,
}

impl Stuck {
    /// A line for each thing that is still so in RESULTS.
    pub fn lines(&self, results: &Results) -> Vec<String> {
        let mut out: Vec<String> = self.error.iter().cloned().collect();
        out.extend(self.failed.iter().filter_map(|(name, why)| {
            let n = results.get(name)?.state.parts().count();
            (n > 1).then(|| {
                format!(
                    "{name}: its {n} parts did not become one folder, so a build may start from an older result: {why}"
                )
            })
        }));
        let here = results.parts();
        out.extend(self.blind.iter().filter(|p| here.contains(p)).map(|p| {
            format!(
                "{}: the runner cannot read all of its files, so it never becomes one folder with others, and a restart of the \
                 machine loses it",
                p.0
            )
        }));
        out
    }
}

impl<W: Write + 'static> Serve<W> {
    /// The hub's whole set of the results that its jobs NEED.
    pub(super) fn results_needed(&mut self, needed: Vec<Name>) -> Next {
        self.results.needed = Some(needed);
        self.results_needed_go()
    }

    /// The hub's last set goes on record: one call at a time, and the newest set wins. One that failed waits for the next
    /// look ([`Serve::look_at_ended`]).
    pub(super) fn results_needed_go(&mut self) -> Next {
        if self.running("results needed") {
            return Next::Go;
        }
        let Some(needed) = self.results.needed.take() else {
            return Next::Go;
        };
        let names: BTreeSet<Name> = needed.iter().cloned().collect();
        let (ctx, now) = (self.ctx(), names.clone());
        self.call(
            &calls::CONTROL,
            "results needed",
            None,
            move |b| {
                // a record alone: the file system is not probed
                Store::records(&ctx.cfg.root).needed(b, names)
            },
            move |s, _, done| {
                if let Err(e) = done.and_then(|r| r) {
                    annall::eline!("sleipnir serve: the results that jobs need: {e}");
                    s.results.needed.get_or_insert(needed);
                    return Next::Go;
                }
                let was = s.results.on_record.replace(now.clone());
                let let_go = was.is_none_or(|was| !was.is_subset(&now));
                // the pass at the job's end came before the hub's word: on a full disk this is the event that frees it
                if let_go && s.disk_event() == Next::Stop {
                    return Next::Stop;
                }
                s.results_needed_go()
            },
        )
    }

    /// The hub hears the results that a job may start from here, whole, when the list changed.
    pub(super) fn results_held(&mut self) -> Next {
        if self.running("results held") {
            self.results.held_again = true;
            return Next::Go;
        }
        self.results.held_again = false;
        let ctx = self.ctx();
        self.call(
            &calls::CONTROL,
            "results held",
            None,
            move |b| Register::open(b, &ctx.cfg.root).map(|reg| reg.results().held()),
            |s, _, done| {
                match done.and_then(|r| r) {
                    Ok(results) if s.results.told.as_ref() != Some(&results) => {
                        s.results.told = Some(results.clone());
                        if s.send(&Frame::Held { results }) == Next::Stop {
                            return Next::Stop;
                        }
                    }
                    Ok(_) => {}
                    Err(e) => annall::eline!("sleipnir serve: the results that are here: {e}"),
                }
                if s.results.held_again {
                    return s.results_held();
                }
                Next::Go
            },
        )
    }

    /// The books of the ended builds, on the class of the syncs, one call at a time; then the files that no result has go.
    pub(super) fn results_kept(&mut self) -> Next {
        if self.running("results kept") {
            self.results.keep_again = true;
            return Next::Go;
        }
        self.results.keep_again = false;
        let (ctx, stays) = (self.ctx(), self.results.stays.clone());
        self.call(
            &calls::DURABLE,
            "results kept",
            None,
            move |b| ctx.keep_results(b, &stays),
            |s, _, done| {
                let was = s.results.stuck.clone();
                match done.and_then(|r| r) {
                    Ok(kept) => s.kept(kept),
                    Err(e) => {
                        // the results can be read; the next look syncs them
                        annall::eline!("sleipnir serve: the results of builds: {e}");
                        s.results.stuck.error = Some(e.to_string());
                        s.look_later();
                    }
                }
                if s.results.stuck != was && s.disk_report() == Next::Stop {
                    return Next::Stop;
                }
                if s.results.keep_again && s.results_kept() == Next::Stop {
                    return Next::Stop;
                }
                s.remove_gone()
            },
        )
    }

    /// What one call for the books of the ended builds did.
    fn kept(&mut self, kept: Kept) {
        let stuck = &mut self.results.stuck;
        stuck.error = None;
        stuck.blind = kept.blind;
        stuck.failed.retain(|name, _| kept.wide.contains(name));
        let Some(Tried { name, flat, why }) = kept.tried else {
            self.results.stays.clear();
            return;
        };
        // a join that ended, well or not, changed what the sizes of its folders count
        self.disk.event_owed = true;
        match why {
            Some(why) => drop(stuck.failed.insert(name.clone(), why)),
            None => drop(stuck.failed.remove(&name)),
        }
        if flat.is_some() {
            // the next result has a call of its own, so a sync never waits for more than one flat folder
            self.results.keep_again = true;
        } else {
            // one that fails is not tried again in this look: the next look takes the next result
            self.results.stays.insert(name);
        }
    }
}
