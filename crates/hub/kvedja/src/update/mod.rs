//! `drgnx update` (design §6.2): one build of the hub and its runner bundle becomes `current` after a plan, a warning,
//! a stop, a copy of each store that changes into a new folder, one write of the state file, a start and a check; a failed
//! check rolls back. `update --back` makes the version before current again, with its own folders.
//!
//! The steps are [`run`]; what they need of the running system (the hub, the runners, the terminal, the build) is [`Host`],
//! so the steps are tested with the install and the store files real and the processes played. The user starts the
//! command; the hub, its timers and its start never ask (design §6.5).

pub mod busy;
pub mod clean;
pub mod editor;
pub mod entries;
pub mod folders;
pub mod gate;
pub mod guard;
pub mod host;
pub mod kits;
pub mod last;
pub mod links;
pub mod manifest;
pub mod phases;
pub mod plan;
pub mod record;
pub mod stage;
pub mod swap;
pub mod way_back;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::install::{self, Folder, State, Version};
use runstav::paths::{self, Env};
use runstav::stores::{Kind, SEAL_KEY, Stores};
use serde_json::Value;

use crate::lock::HoldError;
use busy::NotIdle;
use forseti::phase_row::name;
use plan::{Act, Row, StorePlan};
use swap::Layout;

/// A point of an update where a test stops it, as a crash or a loss of power does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// The stores' leases are held.
    Leased,
    /// This store is copied into its new folder.
    Copied(Kind),
    /// The new build's `store apply` ended.
    Applied,
    /// The state file names the new version, not checked; the links still name the old one.
    Written,
    /// The links are made and the file says so.
    Linked,
    /// The new hub started.
    Started,
    /// The new hub passed its checks; the file does not say so yet.
    Checked,
    /// The file says checked.
    Recorded,
    /// The state file is renamed into its place, and the flush of its folder fails (a fault, not a crash).
    WriteUnflushed,
    /// A way back raised the older stores' counters and carried the allow-lists.
    Prepared,
    /// A way back wrote the state file; the links still name the newer version.
    BackWritten,
    /// A way back made the links.
    BackLinked,
    /// A way back started the older hub.
    BackStarted,
}

/// The steps of an update, in order (design §6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    Lock,
    Choose,
    Build,
    Stage,
    Plan,
    Warn,
    WaitIdle,
    Stop,
    Backup,
    Swap,
    Start,
    Check,
    RollBack,
    Runners,
    Clean,
    Report,
}

/// How an update ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateEnd {
    Done {
        warnings: u32,
    },
    /// Stopped at AT with exit CODE: 2 refused (not green, or a loss without `--accept-loss`), 3 another update runs, 4
    /// the hub was not idle in time, 5 no room or a backup failed, 130 interrupted, 1 another failure.
    Refused {
        at: Step,
        code: i32,
        why: String,
    },
    /// The new build failed its check; the old one runs again (exit 6).
    RolledBack {
        why: String,
    },
}

impl UpdateEnd {
    pub fn code(&self) -> i32 {
        match self {
            UpdateEnd::Done { .. } => 0,
            UpdateEnd::Refused { code, .. } => *code,
            UpdateEnd::RolledBack { .. } => 6,
        }
    }
}

/// Whether the runners get the new bundle in this run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunnersMode {
    /// One at a time, each after its drain.
    Now,
    /// At each runner's next link.
    Later,
}

/// What the user asked of `update`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    /// `--commit C`; none: the tip of `main`.
    pub commit: Option<String>,
    /// `--from DIR`: a build a build step already made (`bin/`, `bundle/`, `manifest.json`).
    pub from: Option<PathBuf>,
    pub force: bool,
    pub accept_loss: bool,
    /// `--stop-unread`: a hub that runs and still does not say what is busy when `wait` has passed is stopped all the same.
    pub stop_unread: bool,
    pub wait: Duration,
    pub runners: RunnersMode,
    pub json: bool,
    /// `--back`: `previous` becomes current again.
    pub back: bool,
}

impl Default for Args {
    fn default() -> Args {
        Args {
            commit: None,
            from: None,
            force: false,
            accept_loss: false,
            stop_unread: false,
            wait: Duration::from_secs(30 * 60),
            runners: RunnersMode::Now,
            json: false,
            back: false,
        }
    }
}

/// `update [--commit C | --from DIR] [--force] [--accept-loss] [--wait MIN] [--stop-unread] [--runners now|later] [--json]`
/// and `update --back [--accept-loss] [--wait MIN] [--stop-unread] [--runners now|later] [--json]`.
pub fn parse(cwd: &Path, args: impl Iterator<Item = std::ffi::OsString>) -> villa::Result<Args> {
    use lexopt::prelude::*;
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let mut p = lexopt::Parser::from_args(args);
    let mut a = Args::default();
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("commit") => a.commit = Some(p.value().map_err(e)?.string().map_err(e)?),
            // as the user typed it, read from the folder the command runs in (eitri takes absolute paths only)
            Long("from") => a.from = Some(cwd.join(p.value().map_err(e)?)),
            Long("force") => a.force = true,
            Long("accept-loss") => a.accept_loss = true,
            Long("stop-unread") => a.stop_unread = true,
            Long("wait") => {
                let min: u64 = p.value().map_err(e)?.parse().map_err(e)?;
                a.wait = Duration::from_secs(min * 60);
            }
            Long("runners") => {
                a.runners = match p.value().map_err(e)?.string().map_err(e)?.as_str() {
                    "now" => RunnersMode::Now,
                    "later" => RunnersMode::Later,
                    other => {
                        return Err(villa::Error::invalid(format!(
                            "--runners takes now or later, not {other:?}"
                        )));
                    }
                };
            }
            Long("json") => a.json = true,
            Long("back") => a.back = true,
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    if a.back && (a.commit.is_some() || a.from.is_some() || a.force) {
        return Err(villa::Error::invalid(
            "--back takes no --commit, --from or --force: it returns to the previous version",
        ));
    }
    if a.commit.is_some() && a.from.is_some() {
        return Err(villa::Error::invalid(
            "--commit and --from exclude each other",
        ));
    }
    Ok(a)
}

/// DIR as the user typed it, read from the folder CWD the command runs in (eitri takes absolute paths only): a build
/// folder named `install-build` in a job's own folder is that folder's.
pub(crate) fn from_cwd(cwd: &Path, dir: &Path) -> PathBuf {
    cwd.join(dir)
}

/// `version --manifest DIR`: write DIR/manifest.json from this binary's numbers and the files under `DIR/bin` and
/// `DIR/bundle`. A relative DIR is the folder you run the command in's. BUILD_ID is the binary's. Exit 0, or 1 with the
/// reason.
pub fn run_manifest(b: &saman::Blocking, dir: &Path, build_id: &str) -> i32 {
    let dir = match std::env::current_dir() {
        Ok(cwd) => from_cwd(&cwd, dir),
        Err(e) => {
            annall::err_line(&format!(
                "drgnx version --manifest: the folder the command runs in: {e}"
            ));
            return 1;
        }
    };
    let dir = dir.as_path();
    match manifest::Manifest::compute(b, dir, build_id).and_then(|m| m.write(b, dir)) {
        Ok(()) => 0,
        Err(e) => {
            annall::err_line(&format!("drgnx version --manifest: {e}"));
            1
        }
    }
}

/// The running hub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubNow {
    pub commit: String,
    pub build_id: Option<String>,
    /// The sessions in a turn (or with a step still to write), by id.
    pub busy: Vec<String>,
}

/// What the check after the start found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checked {
    pub commit: String,
    pub build_id: Option<String>,
    /// A store outcome the plan did not show (a refusal, a rebuild).
    pub surprises: Vec<String>,
}

/// What the steps need of the running system. The real one is [`host::RealHost`].
pub trait Host {
    /// The tip of `main`, when there is a repository to ask.
    fn default_commit(&self) -> villa::Result<String>;
    /// Does `ratatoskr jobs green COMMIT` call it green?
    fn green(&self, b: &saman::Blocking, commit: &str) -> villa::Result<bool>;
    /// What the installed hub's pack lint says of the pack that COMMIT holds (one text for each refusal); empty: it reads
    /// the pack, or there is no pack to read here. The installed hub must read the pack of the commit that it builds.
    fn pack_errors(&self, _b: &saman::Blocking, _commit: &str) -> villa::Result<Vec<String>> {
        Ok(vec![])
    }
    /// A build of COMMIT made through the hub's runners, in the layout `--from` takes.
    fn build(&self, b: &saman::Blocking, commit: &str) -> villa::Result<PathBuf>;
    /// `BIN version --json`.
    fn version_of(&self, b: &saman::Blocking, bin: &Path) -> villa::Result<Value>;
    /// `BIN store plan --json`, EXTRA_BYTES being what the new version takes on the data folder.
    fn plan(&self, b: &saman::Blocking, bin: &Path, extra_bytes: u64) -> villa::Result<StorePlan>;
    /// `BIN store apply --json`: every store file opened by the new build, the user's answer being ACCEPT_LOSS. With
    /// COPIES, the kept stores that the update copied, each with its new folder number (`--copies`); none for a build
    /// that does not know the store folders.
    fn apply(
        &self,
        b: &saman::Blocking,
        bin: &Path,
        accept_loss: bool,
        copies: Option<&[(Kind, u32)]>,
    ) -> villa::Result<Vec<plan::Applied>>;
    /// The running hub; none when no hub runs.
    fn hub(&self, b: &saman::Blocking) -> Option<HubNow>;
    /// Take the hub's lock, once, with no wait, and keep it until the next [`Host::start`]: the update is the store files'
    /// one writer meanwhile, so no `ensure` starts a hub between the backup, the apply, the swap and a restore.
    /// [`Host::apply`] passes the held lock to the build's `store apply`.
    fn hold_lock(&self, b: &saman::Blocking) -> Result<(), HoldError>;
    /// Wait until the hub is idle: no session in a turn, no job that has not ended (`status.busy`). The wait is on the hub's
    /// events ([`busy`]), and WAIT is its one deadline. `Err` says why the hub was not idle when WAIT was used up: what it was
    /// busy with, or that a hub that runs did not say it. TOLD hears each reason once. No hub is idle.
    fn wait_idle(
        &self,
        b: &saman::Blocking,
        wait: Duration,
        told: &mut dyn FnMut(&NotIdle),
    ) -> Result<(), NotIdle>;
    /// Ask the hub to stop and wait until it serves no more.
    fn stop(&self, b: &saman::Blocking) -> villa::Result<()>;
    /// `ensure` through PROGRAM, the stable path of the version that `current` names. LEASES, the leases that the update
    /// holds, are let go first: the hub opens its stores at once.
    fn start(
        &self,
        b: &saman::Blocking,
        program: &Path,
        leases: Vec<urdr::Lease>,
    ) -> villa::Result<()>;
    /// The new hub's `status` and `doctor`, against the PLAN.
    fn check(
        &self,
        b: &saman::Blocking,
        layout: &Layout,
        plan: &StorePlan,
    ) -> villa::Result<Checked>;
    /// `drgnx --self-check` of the new version's editor, when it has one ([`editor::check`]): the error says that the new
    /// build is at fault, a line is the warning for an editor that this machine cannot run.
    fn editor_check(&self, b: &saman::Blocking, layout: &Layout) -> villa::Result<Option<String>>;
    /// The names of the registered runners.
    fn runners(&self, b: &saman::Blocking, layout: &Layout) -> villa::Result<Vec<String>>;
    /// `runner upgrade NAME`: the drain, the copy and the canary.
    fn upgrade_runner(&self, b: &saman::Blocking, layout: &Layout, name: &str)
    -> villa::Result<()>;
    /// The verdict of runner NAME's health check after its upgrade: Ok once the canary passed, the error says why not
    /// (the check failed, or it did not end in time).
    fn canary_verdict(&self, b: &saman::Blocking, layout: &Layout, name: &str)
    -> villa::Result<()>;
    /// The agent kits in the user's files that the new version's `agents setup --check` finds out of date ([`kits`]):
    /// asked, never written.
    fn kit_drift(&self, b: &saman::Blocking, layout: &Layout)
    -> villa::Result<Vec<kits::KitDrift>>;
    /// Can the user be asked (a terminal, and no `--json`)?
    fn terminal(&self) -> bool;
    /// The user's yes or no.
    fn ask(&self, question: &str) -> bool;
    /// Wait DURATION (the update's only clock: it adds up what it waited).
    fn pause(&self, duration: Duration);
    /// A line for the user.
    fn say(&self, line: &str);
    /// The store schemas of the build that runs the update (a snapshot is taken through the file kind's schema).
    fn schemas(&self) -> Vec<&'static urdr::schema::Schema>;
    /// Has the user interrupted the update? Looked at before each of the steps up to the stop.
    fn interrupted(&self, at: Step) -> bool;
    /// Stop here, as a crash does? Only a test says yes.
    fn cut(&self, _at: Cut) -> bool {
        false
    }
    /// The time of day, seconds since 1970.
    fn now(&self) -> u64 {
        eykt::clock::wall_secs() as u64
    }
}

/// How long the hub's lock may stay held after `stop` answered.
const LOCK_WAIT: Duration = Duration::from_secs(60);
/// How often the lock is looked at.
const LOCK_LOOK: Duration = Duration::from_millis(50);
/// Where, under the data folder, the stores that a new build made again are kept as they were.
const REPLACED: &str = "backup/replaced";

fn refused(at: Step, code: i32, why: impl Into<String>) -> UpdateEnd {
    UpdateEnd::Refused {
        at,
        code,
        why: why.into(),
    }
}

/// The first update's pid, from the lock file's text (`"PID START"`).
fn pid_in(b: &saman::Blocking, lock: &Path) -> String {
    eitri::fs::read_to_string(b, lock)
        .ok()
        .and_then(|t| t.split_whitespace().next().map(str::to_owned))
        .unwrap_or_else(|| "unknown".into())
}

/// The leases of each source and live store file that is there, under each of STORES, held until they are dropped.
fn leases(
    b: &saman::Blocking,
    env: &Env,
    host: &dyn Host,
    stores: &[&Stores],
) -> villa::Result<Vec<urdr::Lease>> {
    let mut files = BTreeSet::new();
    for s in host.schemas() {
        if s.class == urdr::schema::Class::Derived {
            continue;
        }
        for one in stores {
            files.extend(plan::files_at(b, env, one, s)?);
        }
    }
    files
        .into_iter()
        .filter(|file| eitri::fs::present(b, file))
        .map(|file| {
            urdr::take_lease(b, &file)
                .map_err(|e| villa::Error::io(format!("{}: {e}", file.display())))
        })
        .collect()
}

/// Whether KIND's store holds something under STORES: its file, and for the streams the key of the seals too.
fn made(b: &saman::Blocking, stores: &Stores, kind: Kind) -> bool {
    let key = (kind == Kind::Streams).then(|| stores.folder(kind).join(SEAL_KEY));
    std::iter::once(stores.file(kind))
        .chain(key)
        .all(|f| eitri::fs::metadata(b, f).is_ok_and(|m| m.len() > 0))
}

/// The version ID, whose program reads the state file up to FORM, with its stores in the folders of STORES. A store
/// that COPIED names was copied then; another keeps the time that BEFORE has for it.
fn version_of_stores(
    b: &saman::Blocking,
    id: &str,
    form: u32,
    stores: &Stores,
    copied: &BTreeMap<Kind, u64>,
    before: Option<&Version>,
) -> Version {
    Version::new(id, form, |kind| Folder {
        number: stores.numbers().number(kind),
        made: made(b, stores, kind),
        copied: copied
            .get(&kind)
            .copied()
            .or_else(|| before.and_then(|v| v.folder(kind).ok()?.copied)),
    })
}

/// The state file read, and the links made from it when it names a version that alone may serve: the file is the truth.
fn linked_state(b: &saman::Blocking, env: &Env, layout: &Layout) -> villa::Result<Option<State>> {
    let data = paths::data_dir(env);
    let Some(mut state) = install::read(b, &data)? else {
        return Ok(None);
    };
    if state.owner().is_some() {
        record::links(b, layout, &state)?;
        if !state.linked {
            state.linked = true;
            record::write(b, env, &state)?;
        }
    }
    Ok(Some(state))
}

/// STATE written, then the links made from it, then that they are made. CUTS are the points between.
fn write_and_link(
    b: &saman::Blocking,
    host: &dyn Host,
    env: &Env,
    layout: &Layout,
    mut state: State,
    cuts: [Cut; 2],
) -> Result<State, (Step, Option<villa::Error>)> {
    state.linked = false;
    record::write(b, env, &state).map_err(|e| (Step::Swap, Some(e)))?;
    if host.cut(Cut::WriteUnflushed) {
        let e = villa::Error::io("the state file's folder was not flushed");
        return Err((Step::Swap, Some(e)));
    }
    if host.cut(cuts[0]) {
        return Err((Step::Swap, None));
    }
    record::links(b, layout, &state).map_err(|e| (Step::Start, Some(e)))?;
    state.linked = true;
    record::write(b, env, &state).map_err(|e| (Step::Start, Some(e)))?;
    if host.cut(cuts[1]) {
        return Err((Step::Start, None));
    }
    Ok(state)
}

/// What a test's cut ends an update with: nothing is put back and nothing more is done, as after a crash.
fn cut_at(at: Step) -> UpdateEnd {
    refused(at, 1, "cut")
}

/// The update. Returns how it ended; the lines it said went to HOST.
pub fn run(
    b: &saman::Blocking,
    host: &dyn Host,
    env: &Env,
    layout: &Layout,
    args: &Args,
) -> UpdateEnd {
    run_timed(b, host, env, layout, args).0
}

/// [`run`], and the phase rows of the steps that ran ([`phases::Phases`]).
pub fn run_timed(
    b: &saman::Blocking,
    host: &dyn Host,
    env: &Env,
    layout: &Layout,
    args: &Args,
) -> (UpdateEnd, Vec<forseti::phase_row::PhaseRow>) {
    let ph = phases::Phases::default();
    let end = run_with(b, host, env, layout, args, &ph);
    (end, ph.rows())
}

fn run_with(
    b: &saman::Blocking,
    host: &dyn Host,
    env: &Env,
    layout: &Layout,
    args: &Args,
    ph: &phases::Phases,
) -> UpdateEnd {
    if let Err(e) = layout.make_private(b, &|line| host.say(line)) {
        return refused(Step::Lock, 1, format!("{}: {e}", layout.root.display()));
    }
    // step 1: one update at a time; the kernel drops the lock with the process
    let _lock = match crate::lock::acquire(b, &layout.lock()) {
        Ok(l) => l,
        Err(crate::lock::LockError::Held) => {
            return refused(
                Step::Lock,
                3,
                format!("another update runs (pid {})", pid_in(b, &layout.lock())),
            );
        }
        Err(_) => return refused(Step::Lock, 1, "the update lock cannot be taken"),
    };
    // no hub start in the update's window: the starts under way end first, and none begins until the update ends
    // ([`gate`]; the update's own `ensure` takes no gate)
    let _gate = match gate::exclusive_waiting(b, &layout.gate()) {
        Ok(g) => g,
        Err(e) => {
            return refused(
                Step::Lock,
                1,
                format!("the update gate cannot be taken: {e}"),
            );
        }
    };
    if host.interrupted(Step::Lock) {
        return refused(Step::Lock, 130, "interrupted");
    }
    // no hub answers here, but a store is in use: it is a hub that this shell cannot see, or what one left
    if host.hub(b).is_none() {
        match guard::in_use(b, env, &host.schemas()) {
            Ok(None) => {}
            // asked once more: a hub that was at its start took its stores before it answered
            Ok(Some(_)) if host.hub(b).is_some() => {}
            Ok(Some(held)) => {
                return refused(
                    Step::Lock,
                    3,
                    format!("nothing changed: {held}. Then run this command again"),
                );
            }
            Err(e) => return refused(Step::Lock, 1, format!("{e}; nothing changed")),
        }
    }
    // the file is the truth: the links are made from it before anything else looks at them
    let state = match linked_state(b, env, layout) {
        Ok(state) => state,
        Err(e) => return refused(Step::Lock, 1, format!("{e}; nothing changed")),
    };
    let end = if args.back {
        way_back_asked(b, host, env, layout, args, ph, state)
    } else {
        forward(b, host, env, layout, args, ph, state)
    };
    record(b, host, env, args, &end);
    end
}

/// How this update ended, in `<data>/last-update.toml` for the editor to read. The one writer of that file; a file that
/// cannot be written is said, and changes nothing about the update.
fn record(b: &saman::Blocking, host: &dyn Host, env: &Env, args: &Args, end: &UpdateEnd) {
    let version = args
        .from
        .as_deref()
        .and_then(|d| manifest::Manifest::read(b, d).ok())
        .map(|m| m.commit)
        .or_else(|| args.commit.clone());
    let data = runstav::paths::data_dir(env);
    // a command that changed nothing does not hide that the current version did not pass its check
    let changed_nothing = matches!(end, UpdateEnd::Refused { at, .. } if *at != Step::RollBack);
    if changed_nothing && last::not_passed(b, &data).is_some() {
        return;
    }
    if let Err(e) = last::write(b, &data, version.as_deref(), end) {
        host.say(&format!("WARNING: {} was not written: {e}", last::FILE));
    }
}

/// The steps up to the stop leave the install as it was: an interrupt or a refusal there changes nothing.
fn early(host: &dyn Host, at: Step) -> Option<UpdateEnd> {
    host.interrupted(at)
        .then(|| refused(at, 130, "interrupted; nothing changed"))
}

fn forward(
    b: &saman::Blocking,
    host: &dyn Host,
    env: &Env,
    layout: &Layout,
    args: &Args,
    ph: &phases::Phases,
    state: Option<State>,
) -> UpdateEnd {
    // step 2: choose
    if let Some(end) = early(host, Step::Choose) {
        return end;
    }
    let from_manifest = match &args.from {
        Some(dir) => match manifest::Manifest::read(b, dir) {
            Ok(m) => Some(m),
            Err(e) => return refused(Step::Choose, 2, e.to_string()),
        },
        None => None,
    };
    let commit = match (&from_manifest, &args.commit) {
        (Some(m), _) => m.commit.clone(),
        (None, Some(c)) => c.clone(),
        (None, None) => match host.default_commit() {
            Ok(c) => c,
            Err(e) => {
                return refused(
                    Step::Choose,
                    2,
                    format!("{e}; name a commit with --commit C, or a build with --from DIR"),
                );
            }
        },
    };
    let mut warnings = 0;
    match host.green(b, &commit) {
        Ok(true) => {}
        Ok(false) if args.force => {
            warnings += 1;
            host.say(&format!(
                "WARNING: {commit} has no green record; --force goes on"
            ));
        }
        Ok(false) => {
            return refused(
                Step::Choose,
                2,
                format!("{commit} has no green record (drgnx jobs green); --force goes on anyway"),
            );
        }
        Err(e) if args.force => {
            warnings += 1;
            host.say(&format!(
                "WARNING: the green record is unknown ({e}); --force goes on"
            ));
        }
        Err(e) => {
            return refused(
                Step::Choose,
                2,
                format!(
                    "cannot tell whether {commit} is green: {e}; {}",
                    without_the_hub(&commit)
                ),
            );
        }
    }
    // step 3: build
    if let Some(end) = early(host, Step::Build) {
        return end;
    }
    // the installed hub builds with the pack of the commit: a pack it cannot read (keys of another version, newer or
    // older) is refused here, with its refusals, and not at the build
    if args.from.is_none() {
        match host.pack_errors(b, &commit) {
            Ok(errors) if !errors.is_empty() => {
                let shown: Vec<&str> = errors.iter().take(3).map(String::as_str).collect();
                return refused(
                    Step::Build,
                    2,
                    format!(
                        "the installed hub cannot read the pack of {commit}: {}{}; {}",
                        shown.join("; "),
                        if errors.len() > 3 { "; …" } else { "" },
                        without_the_hub(&commit)
                    ),
                );
            }
            Ok(_) => {}
            // the build step says what is wrong when the pack cannot be looked at
            Err(e) => host.say(&format!(
                "WARNING: the pack of {commit} was not linted: {e}"
            )),
        }
    }
    let from = match &args.from {
        Some(d) => d.clone(),
        None => match host.build(b, &commit) {
            Ok(d) => d,
            Err(e) => {
                return refused(Step::Build, 1, format!("{e}; {}", without_the_hub(&commit)));
            }
        },
    };
    // step 4: stage
    if let Some(end) = early(host, Step::Stage) {
        return end;
    }
    // the commit as the user typed it only names the build; the build's manifest holds the object id in full, and that is
    // what the hub must say once it runs. A typed commit that is not the start of that id is another build.
    match manifest::Manifest::read(b, &from) {
        Ok(m) if !names_commit(&commit, &m.commit) => {
            return refused(
                Step::Stage,
                2,
                format!("the build is of {}, not of {commit}", m.commit),
            );
        }
        Ok(_) => {}
        Err(e) => return refused(Step::Stage, 1, e.to_string()),
    }
    let staged = match stage::stage(b, layout, &from, &|bin| host.version_of(b, bin)) {
        Ok(s) => s,
        Err(e) => return refused(Step::Stage, 1, e.to_string()),
    };
    // from here the commit is the build's own, in full: the check below and the record read the same
    let commit = staged.commit.clone();
    let old_id = layout.current_id(b);
    let new_bin = staged
        .dir
        .join("bin")
        .join(swap::program_of(b, layout, &staged.id));
    let data = paths::data_dir(env);
    // the record names the version that is current, or an older program turned the links since and it says nothing
    let known = state
        .as_ref()
        .filter(|s| old_id.as_deref() == Some(s.current.id.as_str()))
        .cloned();
    if old_id.as_deref() == Some(staged.id.as_str()) {
        if let Some(known) = known {
            return if known.checked {
                let mut marked = known.clone();
                let written = made_now(b, env, &mut marked).and_then(|changed| {
                    if changed {
                        record::write(b, env, &marked)
                    } else {
                        Ok(())
                    }
                });
                if let Err(e) = written {
                    warnings += 1;
                    host.say(&format!("WARNING: the record was not written: {e}"));
                }
                host.say(&format!("update: already at {commit}"));
                if host.hub(b).is_none() {
                    warnings += 1;
                    host.say(
                        "WARNING: no hub runs, and this command starts none: `drgnx ensure` starts it",
                    );
                }
                finish(b, host, env, layout, args, ph, warnings)
            } else {
                let cx = Cx {
                    host,
                    env,
                    layout,
                    args,
                    ph,
                };
                resume(b, &cx, known, &staged, warnings)
            };
        }
        host.say(&format!("update: already at {commit}"));
        // a stop between two links leaves them half made: a second run makes them whole
        if let Err(e) = swap::swap(b, layout, &staged.id) {
            return refused(Step::Swap, 1, e.to_string());
        }
        if last::not_passed(b, &data).is_some_and(|v| names_commit(&v, &commit)) {
            return refused(
                Step::RollBack,
                1,
                format!(
                    "{commit} is current, but it did not pass its check, and this command does not check it again. {}",
                    ways_on(layout.previous_id(b).is_some())
                ),
            );
        }
        let mut warnings = settle_entries(b, host, env, layout) + make_links(b, host, env, layout);
        if host.hub(b).is_none() {
            warnings += 1;
            host.say(
                "WARNING: no hub runs, and this command starts none: `drgnx ensure` starts it",
            );
        }
        return UpdateEnd::Done { warnings };
    }
    // step 5: the schema plan, made by the new binary
    if let Some(end) = early(host, Step::Plan) {
        return end;
    }
    let plan = match host.plan(b, &new_bin, staged.bytes) {
        Ok(p) => p,
        Err(e) => return refused(Step::Plan, 1, e.to_string()),
    };
    host.say(&format!(
        "update: {} -> {} ({})",
        old_id.as_deref().unwrap_or("none"),
        staged.id,
        commit
    ));
    host.say("  stores:");
    for line in plan::text(&plan).lines() {
        host.say(line);
    }
    if !plan.enough_space {
        return refused(
            Step::Plan,
            5,
            "the store copies and the new version do not fit on the disk; nothing changed",
        );
    }
    let new_form = match manifest::Manifest::read(b, &staged.dir) {
        Ok(m) => m.state_form,
        Err(e) => return refused(Step::Plan, 1, e.to_string()),
    };
    let stores = match Stores::of(b, env) {
        Ok(s) => s,
        Err(e) => return refused(Step::Plan, 1, format!("{e}; nothing changed")),
    };
    // the stores that the new version changes: each is copied, and the old folder stays as it is
    let moving: Vec<Kind> = Kind::ALL
        .into_iter()
        .filter(|k| {
            let file = stores.file(*k);
            plan.rows
                .iter()
                .any(|r| plan::moves(r.act) && r.path == file)
        })
        .collect();
    if new_form == 0
        && (!moving.is_empty() || Kind::ALL.iter().any(|k| stores.numbers().number(*k) != 0))
    {
        return refused(
            Step::Plan,
            2,
            format!(
                "{} is a version from before the store folders: it reads each store only at its first place, and this \
                 update would change a store or one is not at its first place. Nothing changed. To go back to the last \
                 version: `drgnx update --back`",
                staged.id
            ),
        );
    }
    // step 6: warn
    if let Some(end) = early(host, Step::Warn) {
        return end;
    }
    let warned: Vec<&Row> = plan.warnings().collect();
    if warned.is_empty() {
        host.say("WARNING: none of your data is lost by this update.");
    } else if !args.accept_loss
        && !(host.terminal() && host.ask("Go on with this update, as the warnings say?"))
    {
        return refused(
            Step::Warn,
            2,
            if host.terminal() {
                "declined; nothing changed"
            } else {
                "the plan has warnings and there is no --accept-loss and no terminal; nothing changed"
            },
        );
    }
    // step 7: wait for idle
    if let Some(end) = early(host, Step::WaitIdle) {
        return end;
    }
    match wait_idle(b, host, args) {
        Ok(n) => warnings += n,
        Err(end) => return end,
    }
    // from here the install changes: no more interrupts are taken
    // step 8: stop
    let was_running = host.hub(b).is_some();
    if was_running && let Err(e) = ph.time(name::HUB_STOP, || host.stop(b)) {
        return refused(Step::Stop, 1, format!("the hub did not stop: {e}"));
    }
    let after = After {
        host,
        env,
        layout,
        was_running,
    };
    if let Err(e) = take_lock(b, host, env) {
        return after.start_again(
            b,
            Vec::new(),
            Step::Stop,
            1,
            &format!("{e}. Nothing changed: run this command again after that"),
        );
    }
    // a build from before the store folders opens each store itself, so no lease is held for it
    let held = if new_form > 0 {
        match leases(b, env, host, &[&stores]) {
            Ok(held) => held,
            Err(e) => {
                return after.start_again(
                    b,
                    Vec::new(),
                    Step::Backup,
                    5,
                    &format!("{e}; nothing changed"),
                );
            }
        }
    } else {
        Vec::new()
    };
    if host.cut(Cut::Leased) {
        return cut_at(Step::Backup);
    }
    // what a roll back takes when the jobs store of the new version does not read
    let jobs_start = way_back::jobs_now(b, &stores.file(Kind::Jobs)).ok();
    // an install made before `versions/` first keeps its binary and bundle as a version, so that there is a way back
    // to it
    let old_id = match stage::adopt_flat(b, layout, &|bin| host.version_of(b, bin)) {
        Ok(Some(id)) => {
            host.say(&format!("  the install before this update is kept as {id}"));
            Some(id)
        }
        Ok(None) => old_id,
        Err(e) => {
            return after.start_again(b, held, Step::Backup, 1, &format!("{e}; nothing changed"));
        }
    };
    // with copies in numbered folders, only a record says which folder is current: so one is there before them
    if state.is_none() && !moving.is_empty() {
        let old = old_of(b, layout, &stores, None, old_id.as_deref(), &data);
        let (current, checked) = old.map_or_else(
            || {
                let none = BTreeMap::new();
                (
                    version_of_stores(b, &staged.id, 0, &stores, &none, None),
                    false,
                )
            },
            |old| (old.version, old.checked),
        );
        let base = State {
            form: install::FORM,
            needs: install::FORM,
            current,
            checked,
            before: None,
            left: None,
            held: Vec::new(),
            held_versions: Vec::new(),
            retired: Vec::new(),
            linked: true,
        };
        if let Err(e) = record::write(b, env, &base) {
            return after.start_again(b, held, Step::Backup, 5, &format!("{e}; nothing changed"));
        }
    }
    // step 9: copy each store that changes into a new folder, then let the new build open it there. A number is never
    // used again: not one that a folder has, and not one that the record names or lists
    let numbered = way_back::named(state.as_ref()).map(|mut taken| {
        taken.extend(
            state
                .iter()
                .flat_map(|s| &s.retired)
                .filter_map(|r| way_back::kind_of(&r.store).map(|kind| (kind, r.number))),
        );
        taken
    });
    let numbers = numbered.and_then(|taken| {
        moving
            .iter()
            .try_fold(stores.numbers().clone(), |numbers, kind| {
                folders::next_number(b, &stores, *kind, &taken).map(|n| numbers.in_folder(*kind, n))
            })
    });
    let next_stores = match numbers {
        Ok(numbers) => stores.renumbered(numbers),
        Err(e) => {
            return after.start_again(b, held, Step::Backup, 5, &format!("{e}; nothing changed"));
        }
    };
    let drop_copies = |why: &str| {
        for kind in &moving {
            let folder = next_stores.folder(*kind);
            if let Err(e) = eitri::fs::remove_dir_all(b, &folder)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                host.say(&format!(
                    "WARNING: the copy in {} was not removed ({e})",
                    folder.display()
                ));
            }
        }
        format!("{why}; nothing changed")
    };
    // whether a test stopped it here
    let copied = ph.time(name::STORE_KEEP, || {
        for kind in &moving {
            folders::copy(b, &stores, &next_stores, *kind)?;
            if host.cut(Cut::Copied(*kind)) {
                return Ok(true);
            }
        }
        Ok::<bool, villa::Error>(false)
    });
    match copied {
        Ok(false) => {}
        Ok(true) => return cut_at(Step::Backup),
        Err(e) => {
            let why = drop_copies(&e.to_string());
            return after.start_again(b, held, Step::Backup, 5, &why);
        }
    }
    let copies: Vec<(Kind, u32)> = moving
        .iter()
        .map(|k| (*k, next_stores.numbers().number(*k)))
        .collect();
    let applied = host.apply(
        b,
        &new_bin,
        args.accept_loss,
        (new_form > 0).then_some(copies.as_slice()),
    );
    let failed = match applied {
        Ok(done) => done
            .iter()
            .find(|a| a.outcome == "refused" && !refused_in_plan(&plan, a))
            .map(|bad| {
                format!(
                    "{} was refused by the new build ({})",
                    bad.file,
                    bad.why.clone().unwrap_or_default()
                )
            }),
        Err(e) => Some(e.to_string()),
    };
    if let Some(why) = failed {
        let why = drop_copies(&why);
        return after.start_again(b, held, Step::Backup, 5, &why);
    }
    // the migration wrote these folders again
    if let Err(e) = moving
        .iter()
        .try_for_each(|k| folders::flush(b, &next_stores.folder(*k)))
    {
        let why = drop_copies(&e.to_string());
        return after.start_again(b, held, Step::Backup, 5, &why);
    }
    // a store that the new build made again is kept: its older folder goes with a later clean-up
    for kind in &moving {
        let file = stores.file(*kind);
        if !plan
            .rows
            .iter()
            .any(|r| r.act == Act::RebuildLosesData && r.path == file)
        {
            continue;
        }
        let kept = data.join(REPLACED).join(format!(
            "{}.{}-{commit}-{}",
            kind.name(),
            stores.numbers().number(*kind),
            host.now()
        ));
        if let Err(e) = folders::copy_into(b, &stores, &kept, *kind) {
            let why = drop_copies(&e.to_string());
            return after.start_again(b, held, Step::Backup, 5, &why);
        }
        host.say(&format!(
            "  the {} store as it was is kept in {}",
            kind.name(),
            kept.display()
        ));
    }
    if host.cut(Cut::Applied) {
        return cut_at(Step::Backup);
    }
    // step 10: the one write
    let old = old_of(b, layout, &stores, known.as_ref(), old_id.as_deref(), &data);
    let before = old.as_ref().and_then(|o| {
        if o.checked {
            Some(o.version.clone())
        } else {
            o.before.clone()
        }
    });
    let now = host.now();
    let copied: BTreeMap<Kind, u64> = moving.iter().map(|k| (*k, now)).collect();
    let current = version_of_stores(
        b,
        &staged.id,
        new_form,
        &next_stores,
        &copied,
        old.as_ref().map(|o| &o.version),
    );
    let next = State {
        form: install::FORM,
        needs: install::FORM,
        current: current.clone(),
        checked: false,
        before,
        left: known.as_ref().and_then(|s| s.left.clone()),
        held: known.as_ref().map_or_else(Vec::new, |s| s.held.clone()),
        held_versions: known
            .as_ref()
            .map_or_else(Vec::new, |s| s.held_versions.clone()),
        retired: known.as_ref().map_or_else(Vec::new, |s| s.retired.clone()),
        linked: false,
    };
    let written = match write_and_link(b, host, env, layout, next, [Cut::Written, Cut::Linked]) {
        Ok(written) => written,
        Err((at, None)) => return cut_at(at),
        // the write can fail after its rename: then the record names the new folders, and they stay
        Err((Step::Swap, Some(e))) => match install::read(b, &data) {
            Ok(on_disk) if on_disk.as_ref().is_none_or(|s| s.current != current) => {
                let why = drop_copies(&e.to_string());
                return after.start_again(b, held, Step::Swap, 1, &why);
            }
            Ok(_) => {
                drop(held);
                return after.roll_back(
                    b,
                    old.as_ref(),
                    &current,
                    jobs_start.as_ref(),
                    &e.to_string(),
                );
            }
            Err(unread) => {
                let why = format!(
                    "{e}; and the record does not read ({unread}), so the copies stay. Nothing else changed"
                );
                return after.start_again(b, held, Step::Swap, 1, &why);
            }
        },
        Err((_, Some(e))) => {
            drop(held);
            return after.roll_back(
                b,
                old.as_ref(),
                &current,
                jobs_start.as_ref(),
                &e.to_string(),
            );
        }
    };
    // step 11: start
    if let Err(e) = ph.time(name::HUB_START, || {
        host.start(b, &layout.stable_of(b), held)
    }) {
        return after.roll_back(
            b,
            old.as_ref(),
            &current,
            jobs_start.as_ref(),
            &format!("the new hub did not start: {e}"),
        );
    }
    if host.cut(Cut::Started) {
        return cut_at(Step::Start);
    }
    // step 12: check
    match check_new(b, host, layout, ph, &plan, &commit, &staged.id) {
        Ok(said) => warnings += said,
        Err(why) => {
            return after.roll_back(b, old.as_ref(), &current, jobs_start.as_ref(), &why);
        }
    }
    if host.cut(Cut::Checked) {
        return cut_at(Step::Check);
    }
    if let Err(e) = record_checked(b, env, written) {
        return refused(
            Step::Check,
            1,
            format!(
                "{commit} passed its check, but the record was not written: {e}. Run this command again"
            ),
        );
    }
    if host.cut(Cut::Recorded) {
        return cut_at(Step::Check);
    }
    finish(b, host, env, layout, args, ph, warnings)
}

/// The version that the update started from, with the folders its stores are in now; none when no version was current.
fn old_of(
    b: &saman::Blocking,
    layout: &Layout,
    stores: &Stores,
    known: Option<&State>,
    old_id: Option<&str>,
    data: &Path,
) -> Option<Old> {
    if let Some(known) = known {
        return Some(Old {
            version: known.current.clone(),
            checked: known.checked,
            before: known.before.clone(),
        });
    }
    let id = old_id?;
    let form = manifest::Manifest::read(b, &layout.version(id)).map_or(0, |m| m.state_form);
    let commit = id.split('-').next().unwrap_or(id);
    let not_passed = last::not_passed(b, data).is_some_and(|v| names_commit(&v, commit));
    Some(Old {
        version: version_of_stores(b, id, form, stores, &BTreeMap::new(), None),
        checked: !not_passed,
        before: None,
    })
}

/// Each store that is there now is marked made in STATE's current version: the new hub makes some at its first start.
/// Whether a mark changed.
fn made_now(b: &saman::Blocking, env: &Env, state: &mut State) -> villa::Result<bool> {
    let stores = Stores::of(b, env)?.renumbered(state.current.numbers()?);
    let mut changed = false;
    for (name, folder) in &mut state.current.stores {
        if let Some(kind) = way_back::kind_of(name)
            && !folder.made
            && made(b, &stores, kind)
        {
            folder.made = true;
            changed = true;
        }
    }
    Ok(changed)
}

/// The record says that the current version passed its check; what a way back left is no more.
fn record_checked(b: &saman::Blocking, env: &Env, mut state: State) -> villa::Result<()> {
    made_now(b, env, &mut state)?;
    state.checked = true;
    state.left = None;
    state.held = Vec::new();
    state.held_versions = Vec::new();
    record::write(b, env, &state)
}

/// The check of the new hub, which the start of this run started: its build, its status and doctor, and the editor's
/// own check. The warnings that were said, or why it is not the build that was installed.
fn check_new(
    b: &saman::Blocking,
    host: &dyn Host,
    layout: &Layout,
    ph: &phases::Phases,
    plan: &StorePlan,
    commit: &str,
    id: &str,
) -> Result<u32, String> {
    // another start in the update's window runs the old build, and a check of that hub would judge a build this update
    // never started
    if let Some(why) = not_the_staged(host.hub(b), commit, id) {
        return Err(why);
    }
    let line = judged(
        ph.time(name::BUNDLE_CHECK, || host.check(b, layout, plan)),
        commit,
        id,
    )?;
    host.say(&line);
    // the editor of the new version runs its own check after the hub's: a failure rolls back as a hub's does
    match host.editor_check(b, layout) {
        Ok(None) => Ok(0),
        Ok(Some(why)) => {
            host.say(&why);
            Ok(1)
        }
        Err(e) => Err(e.to_string()),
    }
}

/// What an update works with.
struct Cx<'a> {
    host: &'a dyn Host,
    env: &'a Env,
    layout: &'a Layout,
    args: &'a Args,
    ph: &'a phases::Phases,
}

/// The current version did not get as far as its check in an earlier run: this run of the same build starts it and
/// checks it. No way back is taken without the user.
fn resume(
    b: &saman::Blocking,
    cx: &Cx<'_>,
    known: State,
    staged: &stage::Staged,
    warnings: u32,
) -> UpdateEnd {
    let Cx {
        host,
        env,
        layout,
        args,
        ph,
    } = *cx;
    let commit = staged.commit.as_str();
    let failed = |why: String| {
        refused(
            Step::Check,
            1,
            format!(
                "{commit} is current, but it did not pass its check ({why}). {}",
                ways_on(known.before.is_some())
            ),
        )
    };
    let new_bin = staged
        .dir
        .join("bin")
        .join(swap::program_of(b, layout, &staged.id));
    let plan = match host.plan(b, &new_bin, 0) {
        Ok(p) => p,
        Err(e) => return refused(Step::Plan, 1, e.to_string()),
    };
    host.say(&format!(
        "update: {commit} is current and was not checked: checking it"
    ));
    if let Err(e) = ph.time(name::HUB_START, || {
        host.start(b, &layout.stable_of(b), Vec::new())
    }) {
        return failed(format!("the new hub did not start: {e}"));
    }
    let warnings = match check_new(b, host, layout, ph, &plan, commit, &staged.id) {
        Ok(n) => warnings + n,
        Err(why) => return failed(why),
    };
    if host.cut(Cut::Checked) {
        return cut_at(Step::Check);
    }
    if let Err(e) = record_checked(b, env, known.clone()) {
        return refused(Step::Check, 1, e.to_string());
    }
    finish(b, host, env, layout, args, ph, warnings)
}

/// The way to an update that needs neither the installed hub's pack nor its runner system: a build that a maintainer made
/// with the script, in a clean worktree at COMMIT on a machine that can build, taken with `--from`. `--force` stands for
/// the green record that the hub cannot give then, and `--runners later` for the runners that it cannot reach.
fn without_the_hub(commit: &str) -> String {
    format!(
        "without the installed hub's runners: in a clean worktree at {commit}, run `bash xtask/runner-bundle.sh --install DIR`, then `drgnx update --from DIR --force --runners later`"
    )
}

/// Does TYPED, a commit as the user typed it, name the build whose manifest holds FULL? A hex text of four or more
/// characters names the object ids it starts (a short sha, or the whole one, in any case); any other text is a ref or a
/// tag, which the build step has already resolved: the manifest is then the only truth, and nothing here can say more.
fn names_commit(typed: &str, full: &str) -> bool {
    let hex = typed.len() >= 4 && typed.bytes().all(|c| c.is_ascii_hexdigit());
    !hex || full
        .to_ascii_lowercase()
        .starts_with(&typed.to_ascii_lowercase())
}

/// Why the hub that answers after the start (NOW) is not the staged build of COMMIT (version ID); none: it is.
fn not_the_staged(now: Option<HubNow>, commit: &str, id: &str) -> Option<String> {
    let staged = |h: &HubNow| {
        h.commit == commit
            && h.build_id
                .as_deref()
                .is_none_or(|b| id.ends_with(&format!("-{b}")))
    };
    match now {
        Some(h) if staged(&h) => None,
        Some(h) => Some(format!(
            "the hub that answers after the start is {} (build {}), not the staged build {commit}",
            if h.commit.is_empty() {
                "of an unknown commit"
            } else {
                &h.commit
            },
            h.build_id.as_deref().unwrap_or("unknown")
        )),
        None => Some(format!(
            "no hub answers after the start, so it is not the staged build {commit}"
        )),
    }
}

/// What the check says of the new hub: the line for the user, or why it is not the build that was installed.
fn judged(checked: villa::Result<Checked>, commit: &str, id: &str) -> Result<String, String> {
    let c = checked.map_err(|e| format!("the check failed: {e}"))?;
    if c.commit != commit {
        return Err(format!("the hub says it is {}, not {commit}", c.commit));
    }
    if !c.surprises.is_empty() {
        return Err(format!(
            "the doctor shows what the plan did not: {}",
            c.surprises.join("; ")
        ));
    }
    if !build_ok(&c, id) {
        return Err("the hub is another build of that commit".into());
    }
    Ok(format!("  hub restarted: {}, doctor clean", c.commit))
}

/// Did the plan say that FILE would be refused (a newer source store, a foreign file)?
fn refused_in_plan(plan: &StorePlan, a: &plan::Applied) -> bool {
    plan.rows
        .iter()
        .any(|r| r.path == a.path && matches!(r.act, Act::RefusedNewer | Act::RefusedForeign))
}

/// The hub says the build of the version ID (`<commit>-<build_id>`), when it says a build id at all.
fn build_ok(c: &Checked, id: &str) -> bool {
    c.build_id
        .as_deref()
        .is_none_or(|b| id.ends_with(&format!("-{b}")))
}

/// Wait until the hub is idle (no session in a turn, no job that has not ended), at most WAIT ([`Host::wait_idle`]: on
/// the hub's events): the warnings said, or the end when the wait ran out. `--stop-unread` goes on with a hub that does not
/// say what is busy, never with one that names it.
fn wait_idle(b: &saman::Blocking, host: &dyn Host, args: &Args) -> Result<u32, UpdateEnd> {
    let min = args.wait.as_secs() / 60;
    let mut say = |why: &NotIdle| {
        host.say(&match why {
            NotIdle::Busy(busy) => format!(
                "  waiting for {} running turn(s) or job(s) to finish (up to {min} min): {}",
                busy.len(),
                busy.join(", ")
            ),
            NotIdle::Unread(why) => format!(
                "  the hub runs and does not say whether jobs run; it is asked again (up to {min} min): {why}"
            ),
        });
    };
    let why = match host.wait_idle(b, args.wait, &mut say) {
        Ok(()) => return Ok(0),
        Err(NotIdle::Busy(busy)) => format!(
            "the hub is not idle after {min} min; busy: {}; nothing changed",
            busy.join(", ")
        ),
        Err(NotIdle::Unread(why)) if args.stop_unread => {
            host.say(&format!(
                "WARNING: the hub does not say whether jobs run ({why}); --stop-unread goes on, and jobs that run can be cut"
            ));
            return Ok(1);
        }
        Err(NotIdle::Unread(why)) => format!(
            "the hub runs, and after {min} min it still does not say whether jobs run ({why}); nothing changed. `--stop-unread` goes on all the same: jobs that run can be cut then"
        ),
    };
    Err(refused(Step::WaitIdle, 4, why))
}

/// Why the update is not the one writer of the stores.
struct StillHeld {
    why: String,
    /// The update has the hub's lock, so no hub runs that this shell can reach.
    no_hub: bool,
}

impl std::fmt::Display for StillHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

/// What the user can do when the version that is current did not pass its check. GO_BACK: there is a version before it.
fn ways_on(go_back: bool) -> String {
    let back = "`drgnx update --back` goes back to the version before, with its own stores, and starts it, or ";
    format!(
        "{}`drgnx ensure` starts the new version, which did not pass its check",
        if go_back { back } else { "" }
    )
}

/// Take the hub's lock when it comes free ([`Host::hold_lock`]; it stays held until the next `start`): `stop` returns
/// when the hub serves no more, but the hub holds the lock while its store threads write what is queued, and a backup of
/// a file that is still written is no backup. Then no store may be in use ([`guard::in_use`]): the hub's own processes may
/// end a moment after it, and one that does not end still writes. Only what is held is waited for: a lock that cannot be
/// taken for another reason ends the wait at once, with that reason.
fn take_lock(b: &saman::Blocking, host: &dyn Host, env: &Env) -> Result<(), StillHeld> {
    let mut waited = Duration::ZERO;
    let mut locked = false;
    let held = |why, no_hub| StillHeld { why, no_hub };
    loop {
        let why = if locked {
            match guard::in_use(b, env, &host.schemas()) {
                Ok(None) => return Ok(()),
                Ok(Some(in_use)) => in_use.to_string(),
                Err(e) => return Err(held(e.to_string(), true)),
            }
        } else {
            match host.hold_lock(b) {
                Ok(()) => {
                    locked = true;
                    continue;
                }
                Err(HoldError::Held) => HoldError::Held.to_string(),
                Err(e) => return Err(held(e.to_string(), false)),
            }
        };
        if waited >= LOCK_WAIT {
            return Err(held(why, locked));
        }
        host.pause(LOCK_LOOK);
        waited += LOCK_LOOK;
    }
}

/// What a failure after the stop needs to put things back.
struct After<'a> {
    host: &'a dyn Host,
    env: &'a Env,
    layout: &'a Layout,
    was_running: bool,
}

/// The version that an update started from: what a roll back makes current again.
struct Old {
    version: Version,
    /// It passed its checks.
    checked: bool,
    /// What the record had before it, which stays when it did not pass.
    before: Option<Version>,
}

impl After<'_> {
    /// The old hub started again when it ran; no store is touched. HELD, the leases, go before the start.
    fn start_again(
        &self,
        b: &saman::Blocking,
        held: Vec<urdr::Lease>,
        at: Step,
        code: i32,
        why: &str,
    ) -> UpdateEnd {
        if self.was_running
            && let Err(e) = self.host.start(b, &self.layout.stable_of(b), held)
        {
            self.host
                .say(&format!("WARNING: the old hub did not start again: {e}"));
        }
        refused(at, code, why)
    }

    /// The new build failed after the record named it: the new hub stopped, the version that the update started from
    /// made current again with its own store folders, its hub started. FROM is the new version, and JOBS what the jobs
    /// store held when the update started.
    fn roll_back(
        &self,
        b: &saman::Blocking,
        old: Option<&Old>,
        from: &Version,
        jobs: Option<&way_back::JobsNow>,
        why: &str,
    ) -> UpdateEnd {
        let host = self.host;
        host.say(&format!(
            "update: the new build failed ({why}); rolling back"
        ));
        if host.hub(b).is_some()
            && let Err(e) = host.stop(b)
        {
            host.say(&format!("WARNING: the new hub did not stop: {e}"));
        }
        if let Err(e) = take_lock(b, host, self.env) {
            return refused(
                Step::RollBack,
                1,
                format!(
                    "{why}; and {e}. {} The new version stays current, and nothing else is changed. After that, {}",
                    if e.no_hub {
                        "The hub is stopped."
                    } else {
                        "A hub can still run: end it with `drgnx stop`."
                    },
                    ways_on(old.is_some())
                ),
            );
        }
        let Some(old) = old else {
            return refused(
                Step::RollBack,
                1,
                format!("{why}; there was no earlier version to go back to"),
            );
        };
        let cannot = |e: villa::Error| {
            refused(
                Step::RollBack,
                1,
                format!(
                    "{why}; and the old version cannot be made current: {e}. {}",
                    ways_on(true)
                ),
            )
        };
        let made_ready = Stores::of(b, self.env).and_then(|stores| {
            let newer = way_back::stores_of(&stores, from)?;
            let held = leases(b, self.env, host, &[&newer])?;
            let target = way_back::target(b, &stores, from, &old.version)?;
            // what the way back costs, said before what it does
            let mut lines = way_back::texts(&stores, from, &target, host.now())?;
            lines.extend(way_back::prepare(b, &stores, from, &target, jobs)?);
            let moved = way_back::moved(from, &target.version)?;
            let older = older_leases(b, &stores, &target.version, &moved)?;
            // the record that names the new version keeps what an earlier way back left
            let prior = install::read(b, &paths::data_dir(self.env))?;
            let next = way_back::state_after(from, &target, old.checked, prior.as_ref())?;
            Ok((held, older, next, lines))
        });
        let (held, older, mut next, lines) = match made_ready {
            Ok(m) => m,
            Err(e) => return cannot(e),
        };
        if host.cut(Cut::Prepared) {
            return cut_at(Step::RollBack);
        }
        if !old.checked {
            next.before = old.before.clone();
        }
        match write_and_link(
            b,
            host,
            self.env,
            self.layout,
            next,
            [Cut::BackWritten, Cut::BackLinked],
        ) {
            Ok(_) => {}
            Err((at, None)) => return cut_at(at),
            Err((_, Some(e))) => return cannot(e),
        }
        let held = held.into_iter().chain(older).collect();
        lines.iter().for_each(|l| host.say(l));
        if let Err(e) = host.start(b, &self.layout.stable_of(b), held) {
            host.say(&format!("WARNING: the old hub did not start again: {e}"));
        }
        if host.cut(Cut::BackStarted) {
            return cut_at(Step::RollBack);
        }
        UpdateEnd::RolledBack {
            why: why.to_string(),
        }
    }
}

/// The editor's desktop entry and icons made to fit the version that `current` names; the number of warnings said.
fn settle_entries(b: &saman::Blocking, host: &dyn Host, env: &Env, layout: &Layout) -> u32 {
    match entries::settle(b, env, layout) {
        Ok(report) => {
            for (n, what) in [
                (report.written.len(), "written"),
                (report.removed.len(), "removed"),
            ] {
                if n > 0 {
                    host.say(&format!(
                        "  the editor's desktop entry and icons: {n} file(s) {what}"
                    ));
                }
            }
            let lines = report.warnings();
            lines.iter().for_each(|l| host.say(l));
            u32::try_from(lines.len()).unwrap_or(u32::MAX)
        }
        Err(e) => {
            host.say(&format!(
                "WARNING: the editor's desktop entry and icons are not all in place: {e}"
            ));
            1
        }
    }
}

/// The user's command links made to fit the version that `current` names; the number of warnings said.
fn make_links(b: &saman::Blocking, host: &dyn Host, env: &Env, layout: &Layout) -> u32 {
    let mut warnings = 0;
    match links::ensure(b, env, layout) {
        Ok(report) => {
            if !report.made.is_empty() {
                host.say(&format!(
                    "  your commands: {} link(s) made in {}",
                    report.made.len(),
                    report
                        .dir
                        .as_deref()
                        .map_or_else(String::new, |d| d.display().to_string())
                ));
            }
            for line in report.warnings() {
                warnings += 1;
                host.say(&line);
            }
        }
        Err(e) => {
            warnings += 1;
            host.say(&format!("WARNING: your command links were not made: {e}"));
        }
    }
    warnings
}

/// The agents' user files that name the other program of the install made to name the one of `current`, each file and
/// entry said. A file that cannot be read or written is a warning with the command that does it, never an end of the
/// update. The number of warnings said.
fn repoint_agents(b: &saman::Blocking, host: &dyn Host, env: &Env, layout: &Layout) -> u32 {
    use crate::agents_kit::setup;
    let Some(home) = env.home().filter(|h| h.starts_with('/')) else {
        return 0;
    };
    let to = layout.stable_of(b);
    let (name, other) = if to.ends_with(swap::OLD_PROGRAM) {
        (swap::OLD_PROGRAM, swap::PROGRAM)
    } else {
        (swap::PROGRAM, swap::OLD_PROGRAM)
    };
    let from = layout.root.join("bin").join(other);
    let mut warnings = 0;
    for (kind, changes) in setup::repoint(b, Path::new(home), &from, &to) {
        let kind = kind.name();
        let command = format!("{name} agents setup --kind {kind} --user");
        let written = changes.and_then(|changes| {
            let (by_hand, ours): (Vec<_>, Vec<_>) = changes.into_iter().partition(|c| c.by_hand);
            let kept = setup::apply(b, &ours)?;
            Ok((ours, by_hand, kept))
        });
        match written {
            Ok((ours, by_hand, kept)) => {
                for line in setup::render(&ours).lines() {
                    host.say(&format!("  {line}"));
                }
                for note in kept {
                    host.say(&format!("  {note}"));
                }
                for c in by_hand {
                    warnings += 1;
                    host.say(&format!(
                        "WARNING: {} holds comments, so it was not written. To change it: {command}",
                        c.path.display()
                    ));
                }
            }
            Err(e) => {
                warnings += 1;
                host.say(&format!(
                    "WARNING: the {kind} entries were not changed ({e}). To write them: {command}"
                ));
            }
        }
    }
    warnings
}

/// Steps 14 to 16: the runners, the clean-up, the report.
fn finish(
    b: &saman::Blocking,
    host: &dyn Host,
    env: &Env,
    layout: &Layout,
    args: &Args,
    ph: &phases::Phases,
    mut warnings: u32,
) -> UpdateEnd {
    // the desktop entry and the icons point at `current`: written once the new version has passed its checks
    warnings += settle_entries(b, host, env, layout);
    // the user's commands are links in their bin folder to the install's stable paths
    warnings += make_links(b, host, env, layout);
    // the agents' entries run the program of the version that is current now: only its path in them changes
    warnings += repoint_agents(b, host, env, layout);
    if args.runners == RunnersMode::Now {
        match host.runners(b, layout) {
            Ok(names) => {
                for name in names {
                    match ph.time(name::RUNNER_COPY, || host.upgrade_runner(b, layout, &name)) {
                        // the copy is done; the canary's verdict is asked and waited for, never taken as given
                        Ok(()) => {
                            match ph.time(name::CANARY, || host.canary_verdict(b, layout, &name)) {
                                Ok(()) => host
                                    .say(&format!("  runner {name}: bundle copied, canary passed")),
                                Err(e) => {
                                    warnings += 1;
                                    host.say(&format!(
                                    "WARNING: runner {name}: bundle copied, canary NOT passed ({e}); it takes no jobs. Fix it, then: drgnx runner upgrade {name}"
                                ));
                                }
                            }
                        }
                        Err(e) => {
                            warnings += 1;
                            host.say(&format!(
                                "WARNING: runner {name}: FAILED ({e}); it runs the old bundle and takes no jobs. Fix it, then: drgnx runner upgrade {name}"
                            ));
                        }
                    }
                }
            }
            Err(e) => {
                warnings += 1;
                host.say(&format!(
                    "WARNING: the runners cannot be listed ({e}): drgnx runner list"
                ));
            }
        }
    } else if let Ok(names) = host.runners(b, layout)
        && !names.is_empty()
    {
        // `--runners later`: what is left undone is said, with the command that does it
        host.say(&format!(
            "  runners not upgraded: {}; each runs its old bundle until: drgnx runner upgrade NAME",
            names.join(", ")
        ));
    }
    // the agent kits: the new version is asked what it would write, and nothing is written (rule 4)
    match host.kit_drift(b, layout) {
        Ok(drifts) => kits::lines(&drifts).iter().for_each(|l| host.say(l)),
        Err(e) => {
            warnings += 1;
            host.say(&format!(
                "WARNING: the agent kits were not checked ({e}): drgnx agents setup --kind K --user --check"
            ));
        }
    }
    let state_dir = runstav::paths::state_dir(env);
    let mut say = |l: &str| host.say(&format!("  {l}"));
    let cleaned = linked_state(b, env, layout).and_then(|state| {
        let stores = Stores::of(b, env)?;
        clean::clean(b, layout, &state_dir, &stores, state.as_ref(), &mut say)
    });
    if let Err(e) = cleaned {
        warnings += 1;
        host.say(&format!("WARNING: the clean-up failed: {e}"));
    }
    match warnings {
        0 => host.say("update: done"),
        1 => host.say("update: done (1 warning)"),
        n => host.say(&format!("update: done ({n} warnings)")),
    }
    UpdateEnd::Done { warnings }
}

/// `update --back`: the last checked version before the current one serves again, with its own store folders. Nothing is
/// copied back.
fn way_back_asked(
    b: &saman::Blocking,
    host: &dyn Host,
    env: &Env,
    layout: &Layout,
    args: &Args,
    ph: &phases::Phases,
    state: Option<State>,
) -> UpdateEnd {
    if let Some(end) = early(host, Step::Choose) {
        return end;
    }
    let current = layout.current_id(b);
    let Some(state) = state.filter(|s| current.as_deref() == Some(s.current.id.as_str())) else {
        return back_without_record(b, host, env, layout, args, ph);
    };
    let from = state.current.clone();
    let Some(before) = state.before.clone() else {
        return refused(
            Step::Choose,
            2,
            match &state.left {
                Some(left) => format!(
                    "there is no previous version to go back to: this install came back from {}. Nothing changed. To \
                     install it again: `drgnx update --from {}` (add --force when it has no green record)",
                    left.id,
                    layout.version(&left.id).display()
                ),
                None => "there is no previous version to go back to".to_string(),
            },
        );
    };
    let prev_m = match manifest::Manifest::read(b, &layout.version(&before.id)) {
        Ok(m) => m,
        Err(e) => {
            return refused(
                Step::Choose,
                2,
                format!(
                    "the version {} cannot be read: {e}; nothing changed",
                    before.id
                ),
            );
        }
    };
    let chosen = Stores::of(b, env).and_then(|stores| {
        let older = way_back::stores_of(&stores, &before)?;
        for kind in Kind::ALL {
            if before.folder(kind)?.made && !made(b, &older, kind) {
                return Err(villa::Error::invalid(format!(
                    "the {} store of version {} is gone: {}",
                    kind.name(),
                    before.id,
                    older.file(kind).display()
                )));
            }
        }
        let target = way_back::target(b, &stores, &from, &before)?;
        let texts = way_back::texts(&stores, &from, &target, host.now())?;
        let moved = way_back::moved(&from, &target.version)?;
        let older_jobs = older.file(Kind::Jobs);
        // read now: it stands in when the store does not read after the hub's stop
        let mut jobs = None;
        if moved.contains(&Kind::Jobs) && eitri::fs::present(b, &older_jobs) {
            let newer = way_back::stores_of(&stores, &from)?.file(Kind::Jobs);
            match way_back::jobs_now(b, &newer) {
                Ok(read) => jobs = Some(read),
                Err(e) => {
                    return Err(villa::Error::invalid(format!(
                        "{e}. A way back would bring back the older permissions of the runners, with nothing to replace \
                         them. Make the jobs store of this version readable first (`drgnx store restore jobs.db <file>`, \
                         then `drgnx store apply`), from your own backup or from the older copy {}",
                        older_jobs.display()
                    )));
                }
            }
        }
        Ok((stores, target, texts, moved, jobs))
    });
    let (stores, target, texts, moved, jobs) = match chosen {
        Ok(c) => c,
        Err(e) => return refused(Step::Choose, 2, format!("{e}; nothing changed")),
    };
    host.say(&format!("update --back: {} -> {}", from.id, before.id));
    texts.iter().for_each(|l| host.say(l));
    if !moved.is_empty()
        && !args.accept_loss
        && !(host.terminal() && host.ask("Go back, and lose those writes?"))
    {
        return refused(
            Step::Warn,
            2,
            if host.terminal() {
                "declined; nothing changed"
            } else {
                "going back loses writes and there is no --accept-loss and no terminal; nothing changed"
            },
        );
    }
    if let Some(end) = early(host, Step::WaitIdle) {
        return end;
    }
    let warnings = match wait_idle(b, host, args) {
        Ok(n) => n,
        Err(end) => return end,
    };
    let was_running = host.hub(b).is_some();
    if was_running && let Err(e) = ph.time(name::HUB_STOP, || host.stop(b)) {
        return refused(Step::Stop, 1, format!("the hub did not stop: {e}"));
    }
    if let Err(e) = take_lock(b, host, env) {
        // the hub was stopped and is not started here: who holds the lock may still write the store files
        let next = if was_running {
            "; the hub is stopped and nothing has changed: `drgnx ensure` starts it again when the lock can be taken"
        } else {
            "; nothing has changed"
        };
        return refused(Step::Stop, 1, format!("{e}{next}"));
    }
    let after = After {
        host,
        env,
        layout,
        was_running,
    };
    let held =
        way_back::stores_of(&stores, &from).and_then(|newer| leases(b, env, host, &[&newer]));
    let held = match held {
        Ok(held) => held,
        Err(e) => {
            return after.start_again(
                b,
                Vec::new(),
                Step::Backup,
                5,
                &format!("{e}; nothing changed"),
            );
        }
    };
    let lines = match way_back::prepare(b, &stores, &from, &target, jobs.as_ref()) {
        Ok(lines) => lines,
        Err(e) => {
            return after.start_again(b, held, Step::Backup, 5, &format!("{e}; nothing changed"));
        }
    };
    if host.cut(Cut::Prepared) {
        return cut_at(Step::Backup);
    }
    let older = older_leases(b, &stores, &target.version, &moved);
    let older = match older {
        Ok(older) => older,
        Err(e) => {
            return after.start_again(b, held, Step::Backup, 5, &format!("{e}; nothing changed"));
        }
    };
    let next = match way_back::state_after(&from, &target, true, Some(&state)) {
        Ok(next) => next,
        Err(e) => {
            return after.start_again(b, held, Step::Backup, 5, &format!("{e}; nothing changed"));
        }
    };
    match write_and_link(
        b,
        host,
        env,
        layout,
        next,
        [Cut::BackWritten, Cut::BackLinked],
    ) {
        Ok(_) => {}
        Err((at, None)) => return cut_at(at),
        Err((at, Some(e))) => return refused(at, 1, format!("{e}; {}", ways_on(true))),
    }
    let held = held.into_iter().chain(older).collect();
    lines.iter().for_each(|l| host.say(l));
    if let Err(e) = ph.time(name::HUB_START, || {
        host.start(b, &layout.stable_of(b), held)
    }) {
        return refused(Step::Start, 1, format!("the old hub did not start: {e}"));
    }
    if host.cut(Cut::BackStarted) {
        return cut_at(Step::Start);
    }
    if let Some(end) = gone_back_check(b, host, layout, ph, &prev_m.commit) {
        return end;
    }
    let end = finish(b, host, env, layout, args, ph, warnings);
    say_forward_again(b, host, layout, &from.id, &before.id);
    end
}

/// The leases of the files that come back with a way back: those under TARGET's folders of the stores that MOVED.
fn older_leases(
    b: &saman::Blocking,
    stores: &Stores,
    target: &Version,
    moved: &[Kind],
) -> villa::Result<Vec<urdr::Lease>> {
    let older = way_back::stores_of(stores, target)?;
    moved
        .iter()
        .map(|kind| older.file(*kind))
        .filter(|file| eitri::fs::present(b, file))
        .map(|file| {
            urdr::take_lease(b, &file)
                .map_err(|e| villa::Error::io(format!("{}: {e}", file.display())))
        })
        .collect()
}

/// The check of the hub after a way back: the older build answers.
fn gone_back_check(
    b: &saman::Blocking,
    host: &dyn Host,
    layout: &Layout,
    ph: &phases::Phases,
    commit: &str,
) -> Option<UpdateEnd> {
    let plan = StorePlan {
        rows: Vec::new(),
        backup_bytes: 0,
        free: Default::default(),
        enough_space: true,
        old_backup_sets: 0,
    };
    match ph.time(name::BUNDLE_CHECK, || host.check(b, layout, &plan)) {
        Ok(c) if c.commit == commit => {
            host.say(&format!("  hub restarted: {}", c.commit));
            None
        }
        Ok(c) => Some(refused(
            Step::Check,
            1,
            format!("the hub says it is {}, not {commit}", c.commit),
        )),
        Err(e) => Some(refused(Step::Check, 1, format!("the check failed: {e}"))),
    }
}

/// The command that installs LEFT again, when the program now current does not run it under its own name.
fn say_forward_again(b: &saman::Blocking, host: &dyn Host, layout: &Layout, left: &str, now: &str) {
    let (program, current) = (
        swap::program_of(b, layout, left),
        swap::program_of(b, layout, now),
    );
    if program != current && current == swap::OLD_PROGRAM {
        let version = layout.version(left);
        host.say(&format!(
            "to go forward again: {} update --from {}",
            version.join("bin").join(program).display(),
            version.display()
        ));
    }
}

/// `update --back` with no record of the store folders: an older program made the update to the current version, so
/// the stores were changed where they are and that program keeps the way back. When no store's number differs between
/// the two versions, only the links turn.
fn back_without_record(
    b: &saman::Blocking,
    host: &dyn Host,
    env: &Env,
    layout: &Layout,
    args: &Args,
    ph: &phases::Phases,
) -> UpdateEnd {
    // with a numbered folder and no record, a version would read a store that is not the current one
    if let Err(e) = Stores::of(b, env) {
        return refused(Step::Choose, 2, format!("{e}; nothing changed"));
    }
    let (Some(cur), Some(prev)) = (layout.current_id(b), layout.previous_id(b)) else {
        return refused(
            Step::Choose,
            2,
            "there is no previous version to go back to",
        );
    };
    let (cur_m, prev_m) = (
        manifest::Manifest::read(b, &layout.version(&cur)),
        manifest::Manifest::read(b, &layout.version(&prev)),
    );
    let (Ok(cur_m), Ok(prev_m)) = (cur_m, prev_m) else {
        return refused(Step::Choose, 2, "a version has no readable manifest.json");
    };
    if cur_m.schemas != prev_m.schemas {
        return refused(
            Step::Choose,
            2,
            format!(
                "the update to {cur} was made by an older program, which changed the stores where they are. Nothing \
                 changed. Its way back puts back the copies that it made: `{} update --back`",
                layout
                    .version(&prev)
                    .join("bin")
                    .join(swap::program_of(b, layout, &prev))
                    .display()
            ),
        );
    }
    host.say(&format!("update --back: {cur} -> {prev}"));
    host.say("  no store changes: none of your data is lost");
    if let Some(end) = early(host, Step::WaitIdle) {
        return end;
    }
    let warnings = match wait_idle(b, host, args) {
        Ok(n) => n,
        Err(end) => return end,
    };
    let was_running = host.hub(b).is_some();
    if was_running && let Err(e) = ph.time(name::HUB_STOP, || host.stop(b)) {
        return refused(Step::Stop, 1, format!("the hub did not stop: {e}"));
    }
    if let Err(e) = take_lock(b, host, env) {
        let next = if was_running {
            "; the hub is stopped and nothing has changed: `drgnx ensure` starts it again when the lock can be taken"
        } else {
            "; nothing has changed"
        };
        return refused(Step::Stop, 1, format!("{e}{next}"));
    }
    if let Err(e) = swap::swap_back(b, layout) {
        return refused(Step::Swap, 1, e.to_string());
    }
    if let Err(e) = ph.time(name::HUB_START, || {
        host.start(b, &layout.stable_of(b), Vec::new())
    }) {
        return refused(Step::Start, 1, format!("the old hub did not start: {e}"));
    }
    if let Some(end) = gone_back_check(b, host, layout, ph, &prev_m.commit) {
        return end;
    }
    let end = finish(b, host, env, layout, args, ph, warnings);
    say_forward_again(b, host, layout, &cur, &prev);
    end
}

#[cfg(test)]
mod manifest_dir {
    use super::*;

    // [D] pure (the install proof run of 2026-12-14: the stage passes `--install install-build`, and `version --manifest`
    // refused "open_path needs an absolute path"): a relative DIR is read from the folder the command runs in, an absolute
    // one is kept
    #[test]
    fn a_relative_manifest_folder_is_the_folder_the_command_runs_ins() {
        let cwd = Path::new("/work");
        assert_eq!(
            from_cwd(cwd, Path::new("install-build")),
            Path::new("/work/install-build")
        );
        assert_eq!(
            from_cwd(cwd, Path::new("/elsewhere/dir")),
            Path::new("/elsewhere/dir")
        );
    }
}
