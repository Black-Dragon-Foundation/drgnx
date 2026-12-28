//! `ratatoskr update` (design §6.2): one build of the hub and its runner bundle becomes `current` after a plan, a warning,
//! a stop, a backup, a swap, a start and a check; a failed check rolls back. `update --back` makes `previous` current again.
//!
//! The steps are [`run`]; what they need of the running system (the hub, the runners, the terminal, the build) is [`Host`],
//! so the steps are tested with the install and the store files real and the processes played. The user starts the
//! command; the hub, its timers and its start never ask (design §6.5).

pub mod busy;
pub mod clean;
pub mod editor;
pub mod entries;
pub mod gate;
pub mod guard;
pub mod host;
pub mod kits;
pub mod last;
pub mod links;
pub mod manifest;
pub mod phases;
pub mod plan;
pub mod sets;
pub mod stage;
pub mod swap;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::paths::Env;
use serde_json::Value;

use crate::lock::HoldError;
use busy::NotIdle;
use forseti::phase_row::name;
use plan::{Act, Row, StorePlan};
use swap::Layout;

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
fn from_cwd(cwd: &Path, dir: &Path) -> PathBuf {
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
    /// `BIN store apply --json`: every store file opened by the new build, the user's answer being ACCEPT_LOSS.
    fn apply(
        &self,
        b: &saman::Blocking,
        bin: &Path,
        accept_loss: bool,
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
    /// `ensure` through PROGRAM, the stable path of the version that `current` names.
    fn start(&self, b: &saman::Blocking, program: &Path) -> villa::Result<()>;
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
}

/// How long the hub's lock may stay held after `stop` answered.
const LOCK_WAIT: Duration = Duration::from_secs(60);
/// How often the lock is looked at.
const LOCK_LOOK: Duration = Duration::from_millis(50);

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

/// A snapshot of every backed up row's file in `backup/pre-COMMIT/`, which is not there yet. The set names FROM, the version
/// that is current.
fn back_up(
    b: &saman::Blocking,
    host: &dyn Host,
    plan: &StorePlan,
    layout: &Layout,
    commit: &str,
    from: Option<&str>,
) -> villa::Result<u32> {
    let schemas = host.schemas();
    let mut n = 0;
    for r in plan.backups() {
        if !eitri::fs::present(b, &r.path) {
            continue;
        }
        if !schemas.iter().any(|s| s.file == r.file) {
            return Err(villa::Error::invalid(format!(
                "{} cannot be backed up: this binary does not know the kind {}",
                r.path.display(),
                r.file
            )));
        }
        let conn = urdr::open_probe(&r.path)
            .map_err(|e| villa::Error::io(format!("{}: {e}", r.path.display())))?;
        urdr::schema::backup_at(b, &conn, &r.path, &layout.backup_root(), commit)
            .map_err(|e| villa::Error::io(format!("{}: {e}", r.path.display())))?;
        n += 1;
    }
    if n > 0
        && let Some(from) = from
    {
        sets::came_from(b, layout, commit, from)?;
    }
    Ok(n)
}

/// The allow-lists the current files of kind FILE at PATH hold, to carry over a restore: the file's own table, and for
/// `runtime.db` those of the `jobs.db` beside it too (the lists live there since runtime.db's step 12; a list in both is
/// jobs.db's). A list that cannot be read is carried empty and is among the bad rows: nothing on it counts, so the
/// restored file does not get an older list of its key for it. A file of another kind holds none.
fn allow_to_carry(b: &saman::Blocking, file: &str, path: &Path) -> Option<villa::Result<Carried>> {
    use leidangr::runners::job::Store;
    let runtime = file == vitni::runtime_db::SCHEMA.file;
    if !runtime && file != leidangr::jobs_db::SCHEMA.file {
        return None;
    }
    let read = || -> villa::Result<Carried> {
        let mut files = vec![path.to_path_buf()];
        if runtime {
            files.push(path.with_file_name(leidangr::jobs_db::SCHEMA.file));
        }
        let mut all = Carried::default();
        for file in files {
            let (rows, lost) = Store::allow_rows_at(b, &file)?;
            for (project, class, values) in rows {
                all.lost.retain(|b| b.keys != [&*project, &*class]);
                all.rows.insert((project, class), values);
            }
            for bad in lost {
                if let [project, class] = bad.keys.as_slice() {
                    all.rows.insert((project.clone(), class.clone()), vec![]);
                }
                all.lost.push(bad);
            }
        }
        Ok(all)
    };
    Some(read())
}

/// The allow-lists of the current files, for the file that comes back.
#[derive(Default)]
struct Carried {
    /// By project and class; an empty one takes the list out of the file.
    rows: BTreeMap<(String, String), Vec<String>>,
    lost: Vec<leidangr::runners::job::rows::BadRow>,
}

/// What [`restore_all`] has to say.
#[derive(Default)]
struct PutBack {
    lines: Vec<String>,
    /// The allow-lists that could not be read: only the user can set one again, so `--back` says them as its last lines too.
    lost: Vec<String>,
}

impl PutBack {
    fn say(&self, host: &dyn Host) {
        self.lines
            .iter()
            .chain(&self.lost)
            .for_each(|l| host.say(l));
    }
}

/// Every backed up file of PLAN put back from `backup/pre-COMMIT/`; the WARNING lines name what that loses. The user's
/// allow-lists are not lost: the rows of the current files are read before one is put back and written into the file
/// that comes back, when that file has the table ([`carry_allow`]; `runtime.db`'s own table went to `jobs.db` at its
/// step 12, and a `runtime.db` put back at a number below it has the table again). With KEEP_LOG a `streams.db` whose copy
/// would cut the event log ([`guard::cuts_the_log`]) stays as it is: an older build refuses it and runs without the streams,
/// and the next build that knows its number reads the whole log.
fn restore_all(
    b: &saman::Blocking,
    plan: &StorePlan,
    layout: &Layout,
    commit: &str,
    keep_log: bool,
) -> villa::Result<PutBack> {
    let mut said = PutBack::default();
    for r in plan.backups() {
        let snap = urdr::schema::snapshot_path(&r.path, &layout.backup_root(), commit);
        if !eitri::fs::present(b, &snap) {
            continue;
        }
        if keep_log && guard::cuts_the_log(b, &r.path, &snap) {
            said.lines.push(format!("WARNING: {}", guard::STREAMS_OFF));
            continue;
        }
        let kept = allow_to_carry(b, &r.file, &r.path);
        urdr::schema::restore(b, &snap, &r.path)
            .map_err(|e| villa::Error::io(format!("{}: {e}", r.path.display())))?;
        said.lines.push(format!(
            "WARNING: {} is put back from {}: every write made to it since the update is lost",
            r.file,
            snap.display()
        ));
        if let Some(kept) = kept
            && leidangr::runners::job::Store::holds_allow_at(b, &r.path)
            && let Some(schema) = urdr::schema::all().find(|s| s.file == r.file)
        {
            carry_allow(b, &r.path, &snap, schema, kept, &mut said);
        }
    }
    Ok(said)
}

/// The allow-lists KEPT (read from the current `runtime.db` before it was put back) written into the restored file at
/// PATH, whatever number it has. A list in both wins from KEPT; a list only in the backup stays. Each list that is not
/// written is named in a WARNING line, and so is each one that could not be read, by its table and key, with SNAP, the
/// backup that may hold an older list for it. SCHEMA is the file's kind.
fn carry_allow(
    b: &saman::Blocking,
    path: &Path,
    snap: &Path,
    schema: &'static urdr::Schema,
    kept: villa::Result<Carried>,
    said: &mut PutBack,
) {
    let lines = &mut said.lines;
    let rows: Vec<leidangr::runners::job::tables::AllowRow> = match kept {
        Ok(Carried { rows, lost }) => {
            said.lost.extend(lost.iter().map(|bad| {
                format!(
                    "WARNING: {} could not be read before {} was put back ({}): nothing on that allow-list is allowed until you set it again (`drgnx jobs allow`); the backup {} still holds the older list, if there was one",
                    bad.name(),
                    schema.file,
                    bad.why,
                    snap.display()
                )
            }));
            rows.into_iter()
                .map(|((project, class), values)| (project, class, values))
                .collect()
        }
        Err(e) => {
            lines.push(format!(
                "WARNING: the allow-lists could not be read before runtime.db was put back ({e}): the lists written since the update are lost"
            ));
            return;
        }
    };
    if rows.is_empty() {
        return;
    }
    match leidangr::runners::job::Store::carry_allow_at(b, path, schema, &rows) {
        Ok(failed) => {
            for (project, class, e) in &failed {
                lines.push(format!(
                    "WARNING: the {class} allow-list of project {project} was not written into the restored runtime.db: {e}"
                ));
            }
            let kept = rows
                .iter()
                .filter(|(p, c, v)| {
                    !v.is_empty() && !failed.iter().any(|(fp, fc, _)| fp == p && fc == c)
                })
                .count();
            lines.push(format!(
                "  allow-lists kept: {kept} written into the restored runtime.db"
            ));
        }
        Err(e) => {
            for (project, class, _) in &rows {
                lines.push(format!(
                    "WARNING: the {class} allow-list of project {project} was not written into the restored runtime.db: {e}"
                ));
            }
        }
    }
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
    let end = if args.back {
        back(b, host, env, layout, args, ph)
    } else {
        forward(b, host, env, layout, args, ph)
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
    // from here the commit is the build's own, in full: the check below, the backups' folder and `--back` read the same
    let commit = staged.commit.clone();
    let old_id = layout.current_id(b);
    if old_id.as_deref() == Some(staged.id.as_str()) {
        host.say(&format!("update: already at {commit}"));
        // a stop between two links leaves them half made: a second run makes them whole
        if let Err(e) = swap::swap(b, layout, &staged.id) {
            return refused(Step::Swap, 1, e.to_string());
        }
        if last::not_passed(b, &runstav::paths::data_dir(env))
            .is_some_and(|v| names_commit(&v, &commit))
        {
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
    let new_bin = staged
        .dir
        .join("bin")
        .join(swap::program_of(b, layout, &staged.id));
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
            "the backups and the new version do not fit on the data folder",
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
    let mut after = After {
        host,
        env,
        layout,
        plan: &plan,
        commit: &commit,
        was_running,
        earlier: None,
    };
    if let Err(e) = take_lock(b, host, env) {
        // nothing is copied yet: a copy that is there is of an earlier update, and it is not put back
        return after.start_again(
            b,
            Step::Stop,
            1,
            &format!("{e}. Nothing changed: run this command again after that"),
        );
    }
    // each update has its own copies: the set of an earlier try of this commit is not the state now
    match sets::set_aside(b, layout, &commit) {
        Ok(earlier) => after.earlier = earlier,
        Err(e) => {
            return after.start_again(b, Step::Backup, 5, &format!("{e}; nothing changed"));
        }
    }
    // step 9: back up, then let the new build open every file (a migration, or the rebuild the user accepted)
    match ph.time(name::STORE_KEEP, || {
        back_up(b, host, &plan, layout, &commit, old_id.as_deref())
    }) {
        Ok(n) if n > 0 => host.say(&format!(
            "  backed up {n} store(s) to {}",
            layout.backup_root().join(format!("pre-{commit}")).display()
        )),
        Ok(_) => {}
        Err(e) => return after.unwind(b, Step::Backup, 5, &e.to_string()),
    }
    match host.apply(b, &new_bin, args.accept_loss) {
        Ok(done) => {
            if let Some(bad) = done
                .iter()
                .find(|a| a.outcome == "refused" && !refused_in_plan(&plan, a))
            {
                let why = format!(
                    "{} was refused by the new build ({})",
                    bad.file,
                    bad.why.clone().unwrap_or_default()
                );
                return after.unwind(b, Step::Backup, 5, &why);
            }
        }
        Err(e) => return after.unwind(b, Step::Backup, 5, &e.to_string()),
    }
    // step 10: swap; an install made before `versions/` first keeps its binary and bundle as a version, so that the
    // swap makes it `previous` (`--back` and a roll back need one)
    let old_id = match stage::adopt_flat(b, layout, &|bin| host.version_of(b, bin)) {
        Ok(Some(id)) => {
            host.say(&format!("  the install before this update is kept as {id}"));
            Some(id)
        }
        Ok(None) => old_id,
        Err(e) => return after.unwind(b, Step::Swap, 1, &e.to_string()),
    };
    if let Err(e) = swap::swap(b, layout, &staged.id) {
        return after.unwind(b, Step::Swap, 1, &e.to_string());
    }
    // step 11: start
    if let Err(e) = ph.time(name::HUB_START, || host.start(b, &layout.stable_of(b))) {
        return after.roll_back(
            b,
            old_id.as_deref(),
            &format!("the new hub did not start: {e}"),
        );
    }
    // the hub that answers is the one this start ran: another start in the update's window runs the old build, and a check
    // of that hub would judge a build this update never started
    if let Some(why) = not_the_staged(host.hub(b), &commit, &staged.id) {
        return after.roll_back(b, old_id.as_deref(), &why);
    }
    // step 12: check
    match judged(
        ph.time(name::BUNDLE_CHECK, || host.check(b, layout, &plan)),
        &commit,
        &staged.id,
    ) {
        Ok(line) => host.say(&line),
        Err(why) => return after.roll_back(b, old_id.as_deref(), &why),
    }
    // the editor of the new version runs its own check after the hub's: a failure rolls back as a hub's does
    match host.editor_check(b, layout) {
        Ok(None) => {}
        Ok(Some(why)) => {
            warnings += 1;
            host.say(&why);
        }
        Err(e) => return after.roll_back(b, old_id.as_deref(), &e.to_string()),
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
    let back = "`drgnx update --back` puts the stores back and starts the old version, or ";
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
    plan: &'a StorePlan,
    commit: &'a str,
    was_running: bool,
    /// The set of an earlier update to the same commit, moved aside before this one made its copies.
    earlier: Option<PathBuf>,
}

impl After<'_> {
    /// A failure after the stop and before the swap: the files put back (when a backup was made), the old hub started
    /// again.
    fn unwind(&self, b: &saman::Blocking, at: Step, code: i32, why: &str) -> UpdateEnd {
        // no hub ran since this update's own copy, so the event log is still the one that the copy names
        match restore_all(b, self.plan, self.layout, self.commit, false) {
            Ok(said) => said.say(self.host),
            Err(e) => self
                .host
                .say(&format!("WARNING: the files could not be put back: {e}")),
        }
        if let Err(e) = sets::give_back(b, self.layout, self.commit, self.earlier.as_deref()) {
            self.host.say(&format!(
                "WARNING: the earlier backup set has not its name again: {e}"
            ));
        }
        self.start_again(b, at, code, why)
    }

    /// The old hub started again when it ran; no store is touched.
    fn start_again(&self, b: &saman::Blocking, at: Step, code: i32, why: &str) -> UpdateEnd {
        if self.was_running
            && let Err(e) = self.host.start(b, &self.layout.stable_of(b))
        {
            self.host
                .say(&format!("WARNING: the old hub did not start again: {e}"));
        }
        refused(at, code, why)
    }

    /// The new build failed after the swap: the new hub stopped, `previous` made current again, the files put back, the
    /// old hub started (step 13). OLD_ID is the version that was current before the update.
    fn roll_back(&self, b: &saman::Blocking, old_id: Option<&str>, why: &str) -> UpdateEnd {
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
                    "{why}; and {e}. {} The new version stays current, and no store is put back. After that, {}",
                    if e.no_hub {
                        "The hub is stopped."
                    } else {
                        "A hub can still run: end it with `drgnx stop`."
                    },
                    ways_on(old_id.is_some())
                ),
            );
        }
        if old_id.is_none() {
            return refused(
                Step::RollBack,
                1,
                format!("{why}; there was no earlier version to go back to"),
            );
        }
        if let Err(e) = swap::swap_back(b, self.layout) {
            return refused(
                Step::RollBack,
                1,
                format!("{why}; and the old version cannot be made current: {e}"),
            );
        }
        match restore_all(b, self.plan, self.layout, self.commit, true) {
            Ok(said) => said.say(host),
            Err(e) => host.say(&format!("WARNING: the files could not be put back: {e}")),
        }
        spend_set(b, host, self.layout);
        if let Err(e) = host.start(b, &self.layout.stable_of(b)) {
            host.say(&format!("WARNING: the old hub did not start again: {e}"));
        }
        UpdateEnd::RolledBack {
            why: why.to_string(),
        }
    }
}

/// After a way back, `previous` is the newer version, so the set of the version that is current leads to it no more: it is
/// moved aside, and a second `--back` does not put it over the stores of now.
fn spend_set(b: &saman::Blocking, host: &dyn Host, layout: &Layout) {
    let spent = layout
        .current_id(b)
        .ok_or_else(|| villa::Error::invalid("no version is current"))
        .and_then(|id| manifest::Manifest::read(b, &layout.version(&id)))
        .and_then(|m| sets::set_aside(b, layout, &m.commit));
    if let Err(e) = spent {
        host.say(&format!(
            "WARNING: do not run `drgnx update --back` again: an old backup set is still in its place ({e})"
        ));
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
    let state = runstav::paths::state_dir(env);
    let mut say = |l: &str| host.say(&format!("  {l}"));
    if let Err(e) = clean::clean(b, layout, &state, &mut say) {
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

/// `update --back`: `previous` becomes current, the files the update migrated are put back from its backups.
fn back(
    b: &saman::Blocking,
    host: &dyn Host,
    env: &Env,
    layout: &Layout,
    args: &Args,
    ph: &phases::Phases,
) -> UpdateEnd {
    if let Some(end) = early(host, Step::Choose) {
        return end;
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
    // the files the update to the current version backed up, found through the files of this binary's kinds
    let rows: Vec<Row> = host
        .schemas()
        .into_iter()
        .flat_map(|s| {
            plan::files_of(b, env, s)
                .into_iter()
                .map(move |path| (s, path))
        })
        .filter(|(s, path)| {
            s.class != urdr::schema::Class::Derived
                && eitri::fs::present(
                    b,
                    urdr::schema::snapshot_path(path, &layout.backup_root(), &cur_m.commit),
                )
        })
        .map(|(s, path)| Row {
            file: s.file.to_string(),
            path,
            found: None,
            target: s.target(),
            act: Act::Keep,
            steps: 0,
            backup: true,
            refill: String::new(),
            bytes: 0,
            class: String::new(),
        })
        .collect();
    let plan = StorePlan {
        rows,
        backup_bytes: 0,
        free: Default::default(),
        enough_space: true,
    };
    // this install came back from PREV, whose update changed stores: PREV would change them again at its start, with no
    // backup of what is in them now. An install of it makes one
    if plan.rows.is_empty()
        && sets::from_of(b, layout, &prev_m.commit).as_deref() == Some(cur.as_str())
    {
        return refused(
            Step::Choose,
            2,
            format!(
                "{prev} is the newer version: this install came back from it. Nothing changed. To install it again: \
                 `drgnx update --from {}` (add --force when it has no green record)",
                layout.version(&prev).display()
            ),
        );
    }
    host.say(&format!("update --back: {cur} -> {prev}"));
    for r in &plan.rows {
        let snap = urdr::schema::snapshot_path(&r.path, &layout.backup_root(), &cur_m.commit);
        host.say(&if guard::cuts_the_log(b, &r.path, &snap) {
            format!("WARNING: {}", guard::STREAMS_OFF)
        } else {
            format!(
                "WARNING: {} is put back from the backup of the update: every write made to it since is lost",
                r.file
            )
        });
    }
    if !plan.rows.is_empty()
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
    let said = match restore_all(b, &plan, layout, &cur_m.commit, true) {
        Ok(said) => said,
        Err(e) => {
            if was_running {
                annall::done(host.start(b, &layout.stable_of(b)), "start again");
            }
            return refused(Step::Backup, 5, e.to_string());
        }
    };
    said.say(host);
    if let Err(e) = swap::swap_back(b, layout) {
        return refused(Step::Swap, 1, e.to_string());
    }
    spend_set(b, host, layout);
    if let Err(e) = ph.time(name::HUB_START, || host.start(b, &layout.stable_of(b))) {
        return refused(Step::Start, 1, format!("the old hub did not start: {e}"));
    }
    match ph.time(name::BUNDLE_CHECK, || host.check(b, layout, &plan)) {
        Ok(c) if c.commit == prev_m.commit => {
            host.say(&format!("  hub restarted: {}", c.commit));
        }
        Ok(c) => {
            return refused(
                Step::Check,
                1,
                format!("the hub says it is {}, not {}", c.commit, prev_m.commit),
            );
        }
        Err(e) => return refused(Step::Check, 1, format!("the check failed: {e}")),
    }
    let end = finish(b, host, env, layout, args, ph, warnings);
    said.lost.iter().for_each(|l| host.say(l));
    let (left, now) = (
        swap::program_of(b, layout, &cur),
        swap::program_of(b, layout, &prev),
    );
    if left != now && now == swap::OLD_PROGRAM {
        let version = layout.version(&cur);
        host.say(&format!(
            "to go forward again: {} update --from {}",
            version.join("bin").join(left).display(),
            version.display()
        ));
    }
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
