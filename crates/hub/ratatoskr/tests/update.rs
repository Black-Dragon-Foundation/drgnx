//! `ratatoskr update`'s steps, `update --back`, the retention clean, the manifest and `store plan`: the install's files and
//! the store files are real (a temp data folder), the processes (hub, runners, terminal) are played by [`Fake`].

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::time::Duration;

use holl::lock::HoldError;
use holl::update::busy::NotIdle;
use holl::update::host::RealHost;
use holl::update::kits::KitDrift;
use holl::update::manifest::{self, Manifest};
use holl::update::plan::{self, Act, Applied, StorePlan};
use holl::update::swap::{Layout, swap, version_id};
use holl::update::{Args, Checked, Cut, Host, HubNow, RunnersMode, Step, UpdateEnd, clean, run};
use runstav::paths::{self, Env};
use runstav::stores::{Kind, Numbers, Stores};
use serde_json::{Value, json};
use urdr::schema::{Class, Place, Refill, Root, Schema, Step as SchemaStep, Up};

// ---- the stores: one file kind at several numbers

fn one_table() -> String {
    "create table t (a integer);".into()
}

fn two_columns() -> String {
    "create table t (a integer, b integer);".into()
}

fn three_columns() -> String {
    "create table t (a integer, b integer, c integer);".into()
}

static TO_2: [SchemaStep; 1] = [SchemaStep {
    to: 2,
    up: Up::Sql("alter table t add column b integer;"),
    foreign_keys_off: false,
}];

static TO_3: [SchemaStep; 2] = [
    SchemaStep {
        to: 2,
        up: Up::Sql("alter table t add column b integer;"),
        foreign_keys_off: false,
    },
    SchemaStep {
        to: 3,
        up: Up::Sql("alter table t add column c integer;"),
        foreign_keys_off: false,
    },
];

const fn schema(
    file: &'static str,
    base: u32,
    steps: &'static [SchemaStep],
    class: Class,
) -> Schema {
    // the target is the last step's number, else the base; `create` makes the table as that target has it
    let target = if steps.is_empty() {
        base
    } else {
        steps[steps.len() - 1].to
    };
    let create: fn() -> String = match target {
        1 => one_table,
        2 => two_columns,
        _ => three_columns,
    };
    Schema {
        file,
        place: Place::One(Root::Data, file),
        class,
        base,
        create,
        steps,
        refill: Refill::None,
        commit: None,
    }
}

/// `work.db` at 1: where the files of every test start.
static AT_1: Schema = schema("work.db", 1, &[], Class::Source);
/// `work.db` at 2: one step forward from 1.
static AT_2: Schema = schema("work.db", 1, &TO_2, Class::Source);
static BAD_STEP: [SchemaStep; 1] = [SchemaStep {
    to: 2,
    up: Up::Sql("alter table nosuch add column b integer;"),
    foreign_keys_off: false,
}];
/// `work.db` at 2 whose one step cannot run.
static FAILS: Schema = schema("work.db", 1, &BAD_STEP, Class::Source);
/// `work.db` at 2 with nothing older known: a file at 1 is too old, and a source store cannot be rebuilt unasked.
static TOO_OLD: Schema = schema("work.db", 2, &[], Class::Source);

fn env_in(dir: &Path) -> Env {
    let path = |p: &Path| p.to_string_lossy().into_owned();
    Env::new(
        &[
            ("DRGNX_DATA_DIR", &path(&dir.join("data"))),
            (stig::Xdg::State.var(), &path(&dir.join("state"))),
            (stig::Xdg::Cache.var(), &path(&dir.join("cache"))),
            (stig::HOME_VAR, &path(&dir.join("home"))),
            // the user's bin folder is on their PATH: an update that finds it so says nothing of it
            ("PATH", &path(&dir.join("home/.local/bin"))),
            ("DRGNX_CONFIG_DIR", &path(&dir.join("config"))),
            (stig::Xdg::Runtime.var(), &path(&dir.join("run"))),
        ],
        1000,
    )
}

fn install_of(env: &Env) -> urdr::schema::Install {
    urdr::schema::Install {
        commit: "c0",
        backup_root: paths::data_dir(env).join("scratch-backup"),
        by: urdr::schema::By::HubStart,
        log: urdr::schema::Log::default(),
    }
}

/// `work.db` made at number 1 with one row; its path.
fn old_file(b: &saman::Blocking, env: &Env) -> PathBuf {
    let path = plan::files_of(b, env, &AT_1).remove(0);
    eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
    let (conn, opened) = urdr::schema::open(b, &AT_1, &path, &install_of(env)).unwrap();
    conn.unwrap_or_else(|| panic!("{opened:?} at {}", path.display()))
        .execute_batch("insert into t values (7);")
        .unwrap();
    path
}

/// The schema number the file has, and its rows.
fn look(b: &saman::Blocking, path: &Path) -> (Option<u32>, i64) {
    let found = urdr::schema::plan(b, &AT_2, path).unwrap().found;
    let conn = urdr::open_readonly(path).unwrap();
    let rows = conn
        .query_row("select count(*) from t", [], |r| r.get::<_, i64>(0))
        .unwrap_or(-1);
    (found, rows)
}

// ---- the builds

/// A build folder for COMMIT: `bin/drgnx`, `bundle/x86_64/sleipnir` and a manifest naming the commit and build.
fn build(b2: &saman::Blocking, dir: &Path, commit: &str) -> PathBuf {
    build_named(b2, dir, commit, NEW)
}

/// The name of the hub's program in a build of today, and in one of before the rename.
const NEW: &str = "drgnx";
const OLD: &str = "ratatoskr";

/// [`build`] whose hub program is NAME.
fn build_named(b2: &saman::Blocking, dir: &Path, commit: &str, name: &str) -> PathBuf {
    let b = dir.join(format!("build-{commit}"));
    eitri::fs::create_dir_all(b2, b.join("bin")).unwrap();
    eitri::fs::create_dir_all(b2, b.join("bundle/x86_64")).unwrap();
    eitri::fs::write(b2, b.join("bin").join(name), format!("hub of {commit}")).unwrap();
    eitri::fs::write(
        b2,
        b.join("bundle/x86_64/sleipnir"),
        format!("sleipnir of {commit}"),
    )
    .unwrap();
    let mut m = Manifest::compute(b2, &b, &format!("b-{commit}")).unwrap();
    m.commit = commit.into();
    m.write(b2, &b).unwrap();
    b
}

// ---- the played system

/// What a test lets happen at a step of the played host.
type Happens = Box<dyn Fn(&saman::Blocking)>;

struct Fake {
    env: Env,
    schemas: RefCell<Vec<&'static Schema>>,
    green: Cell<bool>,
    running: Cell<bool>,
    /// The looks at the hub that still find sessions in a turn.
    busy_looks: Cell<u32>,
    /// The hub runs and never says what it is busy with, for this reason.
    unread: Cell<Option<&'static str>>,
    /// The looks at the lock that still find it held.
    lock_held: Cell<u32>,
    /// How long the lock stays held after `stop`.
    lock_after_stop: std::rc::Rc<Cell<u32>>,
    /// The update holds the hub's lock (`hold_lock` until the next `start`).
    holding: Cell<bool>,
    /// `hold_lock` takes the hub's lock of `env` as the real host does (and lets it go at once), not a played one.
    real_lock: Cell<bool>,
    paused: Cell<Duration>,
    said: RefCell<Vec<String>>,
    calls: RefCell<Vec<String>>,
    /// The commit the new hub says it is; none: the one `current` names.
    says_commit: RefCell<Option<String>>,
    /// The commit of a hub that another start ran in the update's window: the one that answers once the update starts.
    stray: RefCell<Option<String>>,
    runners: Vec<String>,
    /// The hub's runner system is down: `green` and `runners` fail with this text.
    runner_system_down: Cell<bool>,
    /// What the installed hub's pack lint says of the candidate's pack.
    pack_errors: RefCell<Vec<String>>,
    failing_runner: Option<String>,
    /// The runner whose canary ends with a failure (its bundle copied, its health check not passed), with the reason.
    failing_canary: Option<(String, String)>,
    terminal: Cell<bool>,
    interrupt_at: Cell<Option<Step>>,
    /// The commit of the build the last plan was asked of.
    staged: RefCell<String>,
    /// The folder `build` hands back (the build of the commit the user typed); none: there is no build.
    built: RefCell<Option<PathBuf>>,
    /// A `runtime.db` that the new hub writes an allow-list into while the check runs (the user's `jobs allow`).
    allow_in_check: RefCell<Option<PathBuf>>,
    /// The looks at a hub that starts and does not answer yet.
    silent_looks: Cell<u32>,
    /// What the new hub does while the check runs.
    on_check: RefCell<Option<Happens>>,
    /// What a hub does at its start.
    on_start: RefCell<Option<Happens>>,
    /// What happens while the update waits.
    on_pause: RefCell<Option<Box<dyn Fn()>>>,
    /// The agent kits the new version's `agents setup --check` finds out of date.
    kit_drift: RefCell<Vec<KitDrift>>,
    /// That check does not answer.
    kit_check_fails: Cell<bool>,
    /// The run stops here, as a kill of the updater stops it.
    cut_at: Cell<Option<Cut>>,
    /// The process dies at `cut_at`: no destructor runs. Only a child of the test binary sets it.
    dies: Cell<bool>,
    /// The process dies when it says a line that starts with this.
    die_on: Cell<Option<&'static str>>,
    layout: Layout,
}

impl Fake {
    fn new(dir: &Path) -> Fake {
        let env = env_in(dir);
        let layout = Layout::new(&paths::data_dir(&env));
        Fake {
            env,
            schemas: RefCell::new(vec![]),
            green: Cell::new(true),
            running: Cell::new(true),
            busy_looks: Cell::new(0),
            unread: Cell::new(None),
            lock_held: Cell::new(0),
            lock_after_stop: std::rc::Rc::default(),
            holding: Cell::new(false),
            real_lock: Cell::new(false),
            paused: Cell::new(Duration::ZERO),
            said: RefCell::new(vec![]),
            calls: RefCell::new(vec![]),
            says_commit: RefCell::new(None),
            stray: RefCell::new(None),
            runners: vec![],
            runner_system_down: Cell::new(false),
            pack_errors: RefCell::new(vec![]),
            failing_runner: None,
            failing_canary: None,
            terminal: Cell::new(false),
            interrupt_at: Cell::new(None),
            staged: RefCell::new(String::new()),
            built: RefCell::new(None),
            allow_in_check: RefCell::new(None),
            silent_looks: Cell::new(0),
            on_check: RefCell::new(None),
            on_start: RefCell::new(None),
            on_pause: RefCell::new(None),
            kit_drift: RefCell::new(vec![]),
            kit_check_fails: Cell::new(false),
            cut_at: Cell::new(None),
            dies: Cell::new(false),
            die_on: Cell::new(None),
            layout,
        }
    }

    fn update(&self, b: &saman::Blocking, args: &Args) -> UpdateEnd {
        run(b, self, &self.env, &self.layout, args)
    }

    fn from(&self, build: &Path) -> Args {
        Args {
            from: Some(build.to_path_buf()),
            ..Args::default()
        }
    }

    fn said(&self) -> String {
        self.said.borrow().join("\n")
    }

    fn called(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }

    fn note(&self, what: impl Into<String>) {
        self.calls.borrow_mut().push(what.into());
    }

    fn current_commit(&self, b: &saman::Blocking) -> String {
        self.layout
            .current_id(b)
            .and_then(|id| Manifest::read(b, &self.layout.version(&id)).ok())
            .map(|m| m.commit)
            .unwrap_or_default()
    }
}

impl Host for Fake {
    fn default_commit(&self) -> villa::Result<String> {
        Err(villa::Error::invalid("no repository"))
    }

    fn green(&self, _b: &saman::Blocking, _: &str) -> villa::Result<bool> {
        if self.runner_system_down.get() {
            return Err(villa::Error::invalid("the runner system does not answer"));
        }
        Ok(self.green.get())
    }

    fn pack_errors(&self, _b: &saman::Blocking, _: &str) -> villa::Result<Vec<String>> {
        self.note("pack_errors");
        Ok(self.pack_errors.borrow().clone())
    }

    fn build(&self, _: &saman::Blocking, _: &str) -> villa::Result<PathBuf> {
        self.note("build");
        self.built
            .borrow()
            .clone()
            .ok_or_else(|| villa::Error::invalid("no build"))
    }

    fn version_of(&self, b: &saman::Blocking, bin: &Path) -> villa::Result<Value> {
        let dir = bin.parent().and_then(Path::parent).unwrap();
        if dir == self.layout.root {
            // the flat layout's binary: an older build, with no manifest
            return Ok(json!({"commit": "old", "build_id": "b-old", "runner_proto": 1}));
        }
        let m = Manifest::read(b, dir)?;
        Ok(json!({"commit": m.commit, "build_id": m.build_id, "runner_proto": m.runner_proto}))
    }

    fn plan(&self, b: &saman::Blocking, bin: &Path, extra: u64) -> villa::Result<StorePlan> {
        self.note("plan");
        // the build being installed: its commit names the backups
        let dir = bin.parent().and_then(Path::parent).unwrap();
        *self.staged.borrow_mut() = Manifest::read(b, dir)?.commit;
        plan::plan_with(
            b,
            &self.env,
            &self.schemas.borrow(),
            &|at| plan::free_bytes(b, at),
            extra,
        )
    }

    fn apply(
        &self,
        b: &saman::Blocking,
        _: &Path,
        accept_loss: bool,
        copies: Option<&[(Kind, u32)]>,
    ) -> villa::Result<Vec<Applied>> {
        // which install is current while the new build migrates the stores
        self.note(format!("apply current={:?}", self.layout.current_id(b)));
        self.note(format!("apply-holding={}", self.holding.get()));
        let commit = leak(self.staged.borrow().clone());
        let schemas = self.schemas.borrow();
        plan::apply_with(b, &self.env, &schemas, commit, accept_loss, copies)
    }

    fn hub(&self, b: &saman::Blocking) -> Option<HubNow> {
        let silent = self
            .silent_looks
            .replace(self.silent_looks.get().saturating_sub(1));
        if !self.running.get() || silent > 0 {
            return None;
        }
        Some(HubNow {
            commit: self
                .stray
                .borrow()
                .clone()
                .unwrap_or_else(|| self.current_commit(b)),
            build_id: None,
            busy: if self.busy_looks.get() > 0 {
                vec!["s1".into(), "s2".into()]
            } else {
                vec![]
            },
        })
    }

    fn hold_lock(&self, b: &saman::Blocking) -> Result<(), HoldError> {
        let held = self.lock_held.get();
        if held > 0 {
            self.lock_held.set(held - 1);
            return Err(HoldError::Held);
        }
        if self.real_lock.get() {
            RealHost::new(&self.env, false).hold_lock(b)?;
        }
        // what was copied when the lock came free
        self.note(format!(
            "lock-free copied={}",
            eitri::fs::present(b, paths::data_dir(&self.env).join("stores"))
        ));
        self.note("hold-lock");
        self.holding.set(true);
        Ok(())
    }

    fn wait_idle(
        &self,
        _b: &saman::Blocking,
        _wait: Duration,
        told: &mut dyn FnMut(&NotIdle),
    ) -> Result<(), NotIdle> {
        if let Some(why) = self.unread.get().filter(|_| self.running.get()) {
            let why = NotIdle::Unread(why.into());
            told(&why);
            return Err(why);
        }
        // the played hub is busy with two sessions for as many events as `busy_looks` says: `u32::MAX` is a hub that never
        // goes idle (the deadline of `--wait` passes), any other number ends at an event, with no time passing
        if !self.running.get() || self.busy_looks.get() == 0 {
            return Ok(());
        }
        let busy = NotIdle::Busy(vec!["s1".to_string(), "s2".to_string()]);
        told(&busy);
        if self.busy_looks.get() == u32::MAX {
            return Err(busy);
        }
        self.busy_looks.set(0);
        Ok(())
    }

    fn stop(&self, _b: &saman::Blocking) -> villa::Result<()> {
        self.note("stop");
        self.running.set(false);
        self.lock_held.set(self.lock_after_stop.get());
        Ok(())
    }

    fn start(
        &self,
        b: &saman::Blocking,
        program: &Path,
        leases: Vec<urdr::Lease>,
    ) -> villa::Result<()> {
        self.note(format!(
            "start {}",
            self.layout.current_id(b).unwrap_or_default()
        ));
        self.note(format!("program {}", program.display()));
        self.note(format!("start-holding={}", self.holding.get()));
        drop(leases);
        self.holding.set(false);
        // a hub opens its stores at once: a lease that the update still holds refuses it. A store that the test holds as
        // another program is left out
        let stores = Stores::of(b, &self.env)?;
        for kind in Kind::ALL {
            let file = stores.file(kind);
            if eitri::fs::present(b, &file) && !in_use::held_by_a_left_over(b, &file) {
                drop(
                    urdr::take_lease(b, &file)
                        .map_err(|e| villa::Error::io(format!("{}: {e}", file.display())))?,
                );
            }
        }
        self.running.set(true);
        if let Some(f) = self.on_start.borrow().as_ref() {
            f(b);
        }
        Ok(())
    }

    fn check(&self, b: &saman::Blocking, _: &Layout, _: &StorePlan) -> villa::Result<Checked> {
        self.note("check");
        if let Some(f) = self.on_check.borrow().as_ref() {
            f(b);
        }
        if let Some(file) = self.allow_in_check.borrow().as_ref() {
            put_allow_row(file, "q", "host", &["make-docs"]);
        }
        Ok(Checked {
            commit: self
                .says_commit
                .borrow()
                .clone()
                .unwrap_or_else(|| self.current_commit(b)),
            build_id: None,
            surprises: vec![],
        })
    }

    fn editor_check(&self, b: &saman::Blocking, layout: &Layout) -> villa::Result<Option<String>> {
        self.note("editor-check");
        // the real check: runs the new version's `bin/drgnx` when it has one
        holl::update::editor::check(b, layout)
    }

    fn runners(&self, _b: &saman::Blocking, _: &Layout) -> villa::Result<Vec<String>> {
        self.note("runners");
        if self.runner_system_down.get() {
            return Err(villa::Error::invalid("the runner system does not answer"));
        }
        Ok(self.runners.clone())
    }

    fn upgrade_runner(&self, _b: &saman::Blocking, _: &Layout, name: &str) -> villa::Result<()> {
        self.note(format!("upgrade {name}"));
        if self.failing_runner.as_deref() == Some(name) {
            return Err(villa::Error::not_found("no link"));
        }
        Ok(())
    }

    fn canary_verdict(&self, _b: &saman::Blocking, _: &Layout, name: &str) -> villa::Result<()> {
        self.note(format!("canary {name}"));
        match &self.failing_canary {
            Some((n, why)) if n == name => Err(villa::Error::invalid(why.clone())),
            _ => Ok(()),
        }
    }

    fn kit_drift(&self, _b: &saman::Blocking, _: &Layout) -> villa::Result<Vec<KitDrift>> {
        self.note("kit-check");
        if self.kit_check_fails.get() {
            return Err(villa::Error::invalid("agents setup did not answer"));
        }
        Ok(self.kit_drift.borrow().clone())
    }

    fn terminal(&self) -> bool {
        self.terminal.get()
    }

    fn ask(&self, _: &str) -> bool {
        false
    }

    fn pause(&self, d: Duration) {
        if let Some(f) = self.on_pause.borrow().as_ref() {
            f();
        }
        self.paused.set(self.paused.get() + d);
        self.busy_looks.set(self.busy_looks.get().saturating_sub(1));
    }

    fn say(&self, line: &str) {
        self.said.borrow_mut().push(line.to_string());
        if self.die_on.get().is_some_and(|at| line.contains(at)) {
            std::process::abort();
        }
    }

    fn schemas(&self) -> Vec<&'static Schema> {
        self.schemas.borrow().clone()
    }

    fn interrupted(&self, at: Step) -> bool {
        self.interrupt_at.get() == Some(at)
    }

    fn cut(&self, at: Cut) -> bool {
        let here = self.cut_at.get() == Some(at);
        if here && self.dies.get() {
            std::process::abort();
        }
        here
    }
}

/// A commit text that lives as long as the process (the schema manager names a backup folder by a `&'static str`).
fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn ids(b: &saman::Blocking, layout: &Layout) -> (Option<String>, Option<String>) {
    (layout.current_id(b), layout.previous_id(b))
}

// ---- update

#[test]
fn a_second_update_exits_3_with_the_first_pid() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        eitri::fs::create_dir_all(b2, &fake.layout.root).unwrap();
        // the first update holds the lock
        let _first = holl::lock::acquire(b2, &fake.layout.lock()).unwrap();
        let b = build(b2, d.path(), "c1");
        match fake.update(b2, &fake.from(&b)) {
            UpdateEnd::Refused { at, code, why } => {
                assert_eq!((at, code), (Step::Lock, 3), "{why}");
                assert!(why.contains(&std::process::id().to_string()), "{why}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(fake.layout.current_id(b2), None);
    })
    .unwrap();
}

#[test]
fn a_commit_without_a_green_record_is_refused_unless_force() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        fake.green.set(false);
        let b = build(b2, d.path(), "c1");
        let end = fake.update(b2, &fake.from(&b));
        assert_eq!(end.code(), 2, "{end:?}");
        assert_eq!(fake.layout.current_id(b2), None, "nothing was installed");
        assert!(
            !eitri::fs::present(b2, fake.layout.versions()),
            "nothing was staged"
        );
        let mut forced = fake.from(&b);
        forced.force = true;
        let end = fake.update(b2, &forced);
        assert_eq!(end, UpdateEnd::Done { warnings: 1 }, "{}", fake.said());
        assert!(fake.said().contains("no green record"), "{}", fake.said());
        assert_eq!(fake.current_commit(b2), "c1");
    })
    .unwrap();
}

/// The permission bits of P itself.
fn mode_of(b: &saman::Blocking, p: &Path) -> u32 {
    let m = eitri::fs::symlink_metadata(b, p).unwrap();
    std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777
}

// [D] real files (the fleet's update row of 2026-12-23): the update's lock is in the data folder, and an `ensure` believes a
// lock only in a private folder. An update makes the folder so, on a first install and on one that is there
#[test]
fn an_update_keeps_its_lock_in_a_private_folder() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let root = fake.layout.root.clone();
        let from = fake.from(&build(b, d.path(), "c1"));
        // the folders above it are the user's
        eitri::fs::create_dir_all(b, root.parent().unwrap()).unwrap();
        let above = mode_of(b, root.parent().unwrap());
        assert!(!eitri::fs::present(b, &root), "a first install");
        let end = fake.update(b, &from);
        assert_eq!(end.code(), 0, "{end:?} {}", fake.said());
        assert_eq!(mode_of(b, &root), 0o700, "a first install");
        assert!(!fake.said().contains("is now private"), "{}", fake.said());
        eitri::fs::set_permissions(
            b,
            &root,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c2")));
        assert_eq!(end.code(), 0, "{end:?} {}", fake.said());
        assert_eq!(mode_of(b, &root), 0o700, "an install that is there");
        let line = "is now private (mode 700, it was 755)";
        assert_eq!(fake.said().matches(line).count(), 1, "{}", fake.said());
        assert_eq!(mode_of(b, root.parent().unwrap()), above);
    })
    .unwrap();
}

#[test]
fn a_data_loss_plan_without_accept_loss_exits_2_and_changes_nothing() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        assert!(matches!(
            fake.update(b2, &fake.from(&build(b2, d.path(), "c1"))),
            UpdateEnd::Done { .. }
        ));
        *fake.schemas.borrow_mut() = vec![&TOO_OLD];
        let file = old_file(b2, &fake.env);
        fake.calls.borrow_mut().clear();
        let b = build(b2, d.path(), "c2");
        let end = fake.update(b2, &fake.from(&b));
        match &end {
            UpdateEnd::Refused { at, code, why } => {
                assert_eq!((*at, *code), (Step::Warn, 2), "{why}");
            }
            other => panic!("{other:?}"),
        }
        assert!(fake.said().contains("WARNING"), "{}", fake.said());
        assert_eq!(look(b2, &file), (Some(1), 1), "the file is as it was");
        assert_eq!(fake.current_commit(b2), "c1");
        assert!(fake.running.get(), "the hub was never stopped");
        assert!(!fake.called().contains(&"stop".to_string()));
        assert!(
            !eitri::fs::present(b2, paths::data_dir(&fake.env).join("stores")),
            "no copy was made"
        );
        // with the user's answer the same plan goes through: the copy is made again, and the old folder keeps its row
        let mut accept = fake.from(&b);
        accept.accept_loss = true;
        let end = fake.update(b2, &accept);
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        assert_eq!(look(b2, &work_now(b2, &fake.env)).0, Some(2));
        assert_eq!(look(b2, &file), (Some(1), 1), "the way back has the row");
    })
    .unwrap();
}

#[test]
fn not_idle_within_wait_exits_4_and_names_the_busy_sessions() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        *fake.schemas.borrow_mut() = vec![&AT_2];
        let file = old_file(b2, &fake.env);
        fake.busy_looks.set(u32::MAX);
        let b = build(b2, d.path(), "c1");
        let mut args = fake.from(&b);
        args.wait = Duration::from_secs(10);
        match fake.update(b2, &args) {
            UpdateEnd::Refused { at, code, why } => {
                assert_eq!((at, code), (Step::WaitIdle, 4), "{why}");
                assert!(why.contains("s1") && why.contains("s2"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        assert!(
            fake.said().contains("waiting for 2 running"),
            "{}",
            fake.said()
        );
        assert!(fake.running.get());
        assert_eq!(look(b2, &file), (Some(1), 1));
        assert_eq!(fake.layout.current_id(b2), None);
    })
    .unwrap();
}

// [D] pure: a hub that runs and does not say whether jobs run is not stopped: the update ends with the reason, and the
// install is as it was. `--force`, which stands for the green record, does not change that
#[test]
fn a_hub_that_does_not_say_its_jobs_is_not_stopped() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        fake.unread.set(Some("the jobs service is away"));
        let b = build(b2, d.path(), "c1");
        let mut args = fake.from(&b);
        args.force = true;
        match fake.update(b2, &args) {
            UpdateEnd::Refused { at, code, why } => {
                assert_eq!((at, code), (Step::WaitIdle, 4), "{why}");
                assert!(why.contains("the jobs service is away"), "{why}");
                assert!(why.contains("nothing changed"), "{why}");
                assert!(why.contains("--stop-unread"), "{why}");
                assert!(why.contains("can be cut"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        assert!(fake.running.get());
        assert!(!fake.calls.borrow().iter().any(|c| c == "stop"));
        assert_eq!(fake.layout.current_id(b2), None);
    })
    .unwrap();
}

// [D] pure: `--stop-unread` replaces a hub that does not say whether jobs run, with a warning, and never one that names what
// it is busy with
#[test]
fn stop_unread_goes_on_only_with_a_hub_that_does_not_say_its_jobs() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        fake.unread.set(Some("the jobs service is away"));
        let b = build(b2, d.path(), "c1");
        let mut args = fake.from(&b);
        args.stop_unread = true;
        let end = fake.update(b2, &args);
        assert_eq!(end, UpdateEnd::Done { warnings: 1 }, "{}", fake.said());
        assert!(fake.said().contains("the jobs service is away"));
        assert_eq!(fake.current_commit(b2), "c1");

        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        fake.busy_looks.set(u32::MAX);
        let b = build(b2, d.path(), "c1");
        let mut args = fake.from(&b);
        args.stop_unread = true;
        let end = fake.update(b2, &args);
        assert_eq!(end.code(), 4, "{end:?}");
        assert!(fake.running.get());
    })
    .unwrap();
}

// [D] pure: a hub that is busy and then idle lets the update go on, the wait ending on the event and not on a deadline
#[test]
fn a_busy_hub_that_goes_idle_lets_the_update_go_on() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        fake.busy_looks.set(3);
        let b = build(b2, d.path(), "c1");
        let end = fake.update(b2, &fake.from(&b));
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        assert!(
            fake.said()
                .contains("waiting for 2 running turn(s) or job(s)"),
            "{}",
            fake.said()
        );
        assert_eq!(fake.current_commit(b2), "c1");
    })
    .unwrap();
}

/// A played host with no hub, whose lock is the real one: the runtime folder is there, and no hub has made its own
/// folder in it. The path is the hub's lock file.
fn with_the_real_lock(b: &saman::Blocking, dir: &Path) -> (Fake, PathBuf) {
    let fake = Fake::new(dir);
    fake.running.set(false);
    fake.real_lock.set(true);
    let run = dir.join("run");
    eitri::fs::create_dir_all(b, &run).unwrap();
    let lock = paths::lock_path(&paths::socket_path(b, &fake.env));
    assert_eq!(lock.parent(), Some(run.join("drgnx").as_path()));
    assert!(!eitri::fs::present(b, lock.parent().unwrap()));
    (fake, lock)
}

/// The words of an update that stopped at the hub's lock.
fn stopped_at_the_lock(b: &saman::Blocking, dir: &Path, fake: &Fake) -> String {
    let build = build(b, dir, "c1");
    match fake.update(b, &fake.from(&build)) {
        UpdateEnd::Refused { at, code, why } => {
            assert_eq!((at, code), (Step::Stop, 1), "{why}");
            assert_eq!(fake.layout.current_id(b), None, "nothing is installed");
            why
        }
        other => panic!("{other:?}: {}", fake.said()),
    }
}

// [D] the fleet's row `install` of 2026-12-23: the first install on a machine, and an update after the machine started
// again, find no folder of the hub in the runtime folder
#[test]
fn an_update_with_no_hub_folder_in_the_runtime_folder_makes_it() {
    saman::entry(|b2| {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (fake, lock) = with_the_real_lock(b2, d.path());
        let b = build(b2, d.path(), "c1");
        let end = fake.update(b2, &fake.from(&b));
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        assert_eq!(fake.current_commit(b2), "c1");
        let folder = eitri::fs::metadata(b2, lock.parent().unwrap()).unwrap();
        assert_eq!(folder.permissions().mode() & 0o777, 0o700);
    })
    .unwrap();
}

#[test]
fn an_update_that_cannot_make_the_locks_folder_says_so() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, lock) = with_the_real_lock(b, d.path());
        // a file stands where the folder goes
        let folder = lock.parent().unwrap();
        eitri::fs::write(b, folder, "x").unwrap();
        let why = stopped_at_the_lock(b, d.path(), &fake);
        assert!(!why.contains("still held"), "nobody holds it: {why}");
        assert!(why.contains("folder"), "{why}");
        assert!(why.contains(&folder.display().to_string()), "{why}");
    })
    .unwrap();
}

#[test]
fn an_update_that_cannot_open_the_lock_file_says_so() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, lock) = with_the_real_lock(b, d.path());
        // a folder stands where the lock file goes
        paths::private_dir(b, lock.parent().unwrap()).unwrap();
        eitri::fs::create_dir_all(b, &lock).unwrap();
        let why = stopped_at_the_lock(b, d.path(), &fake);
        assert!(!why.contains("still held"), "nobody holds it: {why}");
        assert!(why.contains("lock file"), "{why}");
        assert!(why.contains(&lock.display().to_string()), "{why}");
    })
    .unwrap();
}

#[test]
fn an_update_whose_hub_keeps_the_lock_says_that_it_is_still_held() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, lock) = with_the_real_lock(b, d.path());
        paths::private_dir(b, lock.parent().unwrap()).unwrap();
        let _hub = holl::lock::acquire(b, &lock).unwrap();
        let why = stopped_at_the_lock(b, d.path(), &fake);
        assert!(why.contains("the hub's lock is still held"), "{why}");
        assert!(
            fake.paused.get() >= Duration::from_secs(59),
            "the update waited for the hub first: {:?}",
            fake.paused
        );
    })
    .unwrap();
}

// [D] `update --back` has stopped the hub when it finds the lock held: nothing has changed, and the words name the command
// that starts the hub again. With no hub before it, there is none to start
#[test]
fn a_back_that_does_not_get_the_lock_names_the_command_that_starts_the_hub_again() {
    saman::entry(|b| {
        for was_running in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let (fake, _) = installed_twice(b, d.path());
            fake.running.set(was_running);
            // held now, and also after a `stop` (which sets it again)
            fake.lock_held.set(u32::MAX);
            fake.lock_after_stop.set(u32::MAX);
            let args = Args {
                back: true,
                accept_loss: true,
                ..Args::default()
            };
            match fake.update(b, &args) {
                UpdateEnd::Refused { at, code, why } => {
                    assert_eq!((at, code), (Step::Stop, 1), "{why}");
                    assert!(why.contains("the hub's lock is still held"), "{why}");
                    assert!(why.contains("nothing has changed"), "{why}");
                    assert_eq!(why.contains("`drgnx ensure`"), was_running, "{why}");
                }
                other => panic!("{other:?}: {}", fake.said()),
            }
            assert_eq!(fake.current_commit(b), "c2", "no version has changed");
        }
    })
    .unwrap();
}

#[test]
fn the_copy_waits_for_the_hub_lock_not_only_for_stop() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        assert!(matches!(
            fake.update(b2, &fake.from(&build(b2, d.path(), "c1"))),
            UpdateEnd::Done { .. }
        ));
        *fake.schemas.borrow_mut() = vec![&AT_2];
        let file = old_file(b2, &fake.env);
        fake.calls.borrow_mut().clear();
        // the hub answered `stop`, and its lock is held for three more looks (its store threads still write)
        fake.lock_after_stop.set(3);
        let end = fake.update(b2, &fake.from(&build(b2, d.path(), "c2")));
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        assert!(
            fake.paused.get() >= Duration::from_millis(150),
            "{:?}",
            fake.paused
        );
        // no store folder was there at the look that found the lock free
        assert!(
            fake.called()
                .contains(&"lock-free copied=false".to_string()),
            "{:?}",
            fake.called()
        );
        assert_eq!(look(b2, &file), (Some(1), 1), "the old folder");
        assert_eq!(look(b2, &work_now(b2, &fake.env)), (Some(2), 1));
    })
    .unwrap();
}

#[test]
fn swap_renames_current_and_keeps_previous() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let (b1, b2) = (build(b, d.path(), "c1"), build(b, d.path(), "c2"));
        assert!(matches!(
            fake.update(b, &fake.from(&b1)),
            UpdateEnd::Done { .. }
        ));
        assert_eq!(ids(b, &fake.layout), (Some(version_id("c1", "b-c1")), None));
        assert!(matches!(
            fake.update(b, &fake.from(&b2)),
            UpdateEnd::Done { .. }
        ));
        let (c2, c1) = (version_id("c2", "b-c2"), version_id("c1", "b-c1"));
        assert_eq!(ids(b, &fake.layout), (Some(c2.clone()), Some(c1)));
        // the links are relative and the stable path leads through `current`
        assert_eq!(
            eitri::fs::read_link(b, fake.layout.current()).unwrap(),
            PathBuf::from(format!("versions/{c2}"))
        );
        assert_eq!(
            eitri::fs::read_link(b, fake.layout.stable()).unwrap(),
            PathBuf::from("../current/bin/drgnx")
        );
        assert_eq!(
            eitri::fs::read_to_string(b, eitri::fs::canonicalize(b, fake.layout.stable()).unwrap())
                .unwrap(),
            "hub of c2"
        );
        // the hub was started from the new `current`, then checked, then the runners were looked at
        let calls = fake.called();
        let last = |s: &str| calls.iter().rposition(|c| c == s).unwrap_or(usize::MAX);
        assert!(
            last(&format!("start {c2}")) < last("check") && last("check") < last("runners"),
            "{calls:?}"
        );
    })
    .unwrap();
}

/// The flat layout of the first installs: the old program a file in `bin/` and `bundle/` beside it, with the user's
/// own backups.
fn flat_install(b: &saman::Blocking, fake: &Fake) {
    let root = &fake.layout.root;
    let program = format!("bin/{OLD}");
    let backup = format!("{program}.bak-1");
    for (rel, text) in [
        (program.as_str(), "old hub"),
        ("bundle/x86_64/sleipnir", "old sleipnir"),
        (backup.as_str(), "older hub"),
        ("bundle/x86_64.bak-1/sleipnir", "older sleipnir"),
    ] {
        eitri::fs::create_dir_all(b, root.join(rel).parent().unwrap()).unwrap();
        eitri::fs::write(b, root.join(rel), text).unwrap();
    }
}

#[test]
fn the_first_update_from_the_flat_layout_keeps_the_old_binary_as_previous_and_back_works() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        flat_install(b, &fake);
        let b1 = build(b, d.path(), "c1");
        let end = fake.update(b, &fake.from(&b1));
        assert!(
            matches!(end, UpdateEnd::Done { .. }),
            "{end:?} {}",
            fake.said()
        );
        let prev = fake
            .layout
            .previous_id(b)
            .expect("the old binary is previous");
        let kept = fake.layout.version(&prev);
        assert_eq!(
            eitri::fs::read_to_string(b, kept.join("bin").join(OLD)).unwrap(),
            "old hub"
        );
        assert_eq!(
            eitri::fs::read_to_string(b, kept.join("bundle/x86_64/sleipnir")).unwrap(),
            "old sleipnir"
        );
        assert!(
            !eitri::fs::present(b, kept.join("bundle/x86_64.bak-1")),
            "the user's backups are not part of the version"
        );
        assert_eq!(Manifest::read(b, &kept).unwrap().commit, "old");
        // the user's backups stay where they were
        let backup = format!("bin/{OLD}.bak-1");
        for rel in [backup.as_str(), "bundle/x86_64.bak-1/sleipnir"] {
            assert!(eitri::fs::present(b, fake.layout.root.join(rel)), "{rel}");
        }
        // `--back` returns to the old build
        let back = Args {
            back: true,
            ..Args::default()
        };
        let end = fake.update(b, &back);
        assert!(
            matches!(end, UpdateEnd::Done { .. }),
            "{end:?} {}",
            fake.said()
        );
        assert_eq!(fake.current_commit(b), "old");
    })
    .unwrap();
}

#[test]
fn a_failed_first_update_from_the_flat_layout_rolls_back_to_the_old_binary() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        flat_install(b, &fake);
        let b1 = build(b, d.path(), "c1");
        *fake.says_commit.borrow_mut() = Some("not-c1".into());
        let end = fake.update(b, &fake.from(&b1));
        assert!(
            matches!(end, UpdateEnd::RolledBack { .. }),
            "{end:?} {}",
            fake.said()
        );
        assert_eq!(fake.current_commit(b), "old");
        assert_eq!(
            eitri::fs::read_to_string(
                b,
                eitri::fs::canonicalize(b, fake.layout.stable_of(b)).unwrap()
            )
            .unwrap(),
            "old hub"
        );
    })
    .unwrap();
}

#[test]
fn a_check_that_names_another_commit_rolls_back_with_exit_6() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let b1 = build(b, d.path(), "c1");
        assert!(matches!(
            fake.update(b, &fake.from(&b1)),
            UpdateEnd::Done { .. }
        ));
        *fake.schemas.borrow_mut() = vec![&AT_2];
        let file = old_file(b, &fake.env);
        let b2 = build(b, d.path(), "c2");
        *fake.says_commit.borrow_mut() = Some("not-c2".into());
        let end = fake.update(b, &fake.from(&b2));
        assert_eq!(end.code(), 6, "{end:?}");
        assert!(matches!(end, UpdateEnd::RolledBack { .. }));
        assert_eq!(
            fake.current_commit(b),
            "c1",
            "the old build is current again"
        );
        assert!(fake.running.get(), "and the old hub runs");
        // the store of the old build was never changed, and the user is told what the roll back costs
        assert_eq!(look(b, &file), (Some(1), 1));
        assert_eq!(work_now(b, &fake.env), first_work(&fake.env));
        assert!(
            fake.said().contains("the work store comes back"),
            "{}",
            fake.said()
        );
        assert!(fake.said().contains("rolling back"), "{}", fake.said());
    })
    .unwrap();
}

/// [D] (update design, rule 4) After a good start the update asks the new version about the agent kits in the user's
/// files and tells what differs with the command that writes it; it writes nothing, a kit that differs is no warning, a
/// check that does not answer is one, and a rolled-back update asks nothing.
#[test]
fn an_update_tells_the_agent_kits_that_differ_and_writes_none() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        *fake.kit_drift.borrow_mut() = vec![KitDrift {
            kind: "claude".into(),
            text: "/h/.claude.json\n  - update the MCP server drgnx".into(),
        }];
        let b1 = build(b, d.path(), "c1");
        let end = fake.update(b, &fake.from(&b1));
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        let said = fake.said();
        for part in [
            "nothing was written",
            "  - update the MCP server drgnx",
            "drgnx agents setup --kind claude --user",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        assert!(
            fake.called().iter().any(|c| c == "kit-check"),
            "{:?}",
            fake.called()
        );

        // a check that does not answer is a warning, and the update is still done
        fake.kit_check_fails.set(true);
        fake.said.borrow_mut().clear();
        let b2 = build(b, d.path(), "c2");
        let end = fake.update(b, &fake.from(&b2));
        assert_eq!(end, UpdateEnd::Done { warnings: 1 }, "{}", fake.said());
        assert!(fake.said().contains("agent kits"), "{}", fake.said());

        // a rolled-back update asks nothing of the kits
        fake.kit_check_fails.set(false);
        fake.calls.borrow_mut().clear();
        let b3 = build(b, d.path(), "c3");
        *fake.says_commit.borrow_mut() = Some("not-c3".into());
        let end = fake.update(b, &fake.from(&b3));
        assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
        assert!(
            !fake.called().iter().any(|c| c == "kit-check"),
            "{:?}",
            fake.called()
        );
    })
    .unwrap();
}

/// [D] (the c41 install of 2026-12-20) A start after which another build answers (a client's `ensure` ran the old build
/// in the update's window) is no start of the staged build: the update says so at its start step, checks no hub it did not
/// start, and rolls back.
#[test]
fn a_hub_that_answers_as_another_build_after_the_start_is_no_start() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let b1 = build(b, d.path(), "c1");
        assert!(matches!(
            fake.update(b, &fake.from(&b1)),
            UpdateEnd::Done { .. }
        ));
        let b2 = build(b, d.path(), "c2");
        *fake.stray.borrow_mut() = Some("c1".into());
        fake.calls.borrow_mut().clear();
        let end = fake.update(b, &fake.from(&b2));
        assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
        let told = format!("{end:?}\n{}", fake.said());
        assert!(told.contains("not the staged build"), "{told}");
        assert!(
            !fake.called().iter().any(|c| c == "check"),
            "the check ran on a hub the update did not start: {:?}",
            fake.called()
        );
    })
    .unwrap();
}

// ---- the editor in the install (viewer Task 27)

/// The shipped icons, as a build folder holds them: `share/icons/hicolor/NxN/apps/drgnx.png`.
fn shipped_icons() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../etc/images/icon/hicolor")
}

fn copy_tree(b: &saman::Blocking, from: &Path, to: &Path) {
    eitri::fs::create_dir_all(b, to).unwrap();
    for e in eitri::fs::read_dir(b, from).unwrap().flatten() {
        let dest = to.join(e.file_name());
        if eitri::fs::is_dir(b, e.path()) {
            copy_tree(b, &e.path(), &dest);
        } else {
            eitri::fs::write(b, &dest, eitri::fs::read(b, e.path()).unwrap()).unwrap();
        }
    }
}

/// A build of COMMIT that also holds the editor: `bin/drgnx-editor` is a script that says SAYS on stderr and exits CODE
/// for `--self-check`, and the shipped icons. Its manifest lists them.
fn build_with_editor(
    b2: &saman::Blocking,
    dir: &Path,
    commit: &str,
    code: i32,
    says: &str,
) -> PathBuf {
    let b = build(b2, dir, commit);
    let bin = b.join("bin/drgnx-editor");
    eitri::fs::write(
        b2,
        &bin,
        format!("#!/bin/sh\n[ \"$1\" = --self-check ] || exit 2\necho '{says}' >&2\nexit {code}\n"),
    )
    .unwrap();
    eitri::fs::set_permissions(
        b2,
        &bin,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    copy_tree(b2, &shipped_icons(), &b.join("share/icons/hicolor"));
    let mut m = Manifest::compute(b2, &b, &format!("b-{commit}")).unwrap();
    m.commit = commit.into();
    m.write(b2, &b).unwrap();
    b
}

/// The user's XDG data folder of the test's environment.
fn data_home(fake: &Fake) -> PathBuf {
    fake.env
        .home()
        .map(|h| Path::new(h).join(".local/share"))
        .unwrap()
}

#[test]
fn an_update_whose_editor_fails_its_self_check_rolls_back_and_keeps_the_session() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let b1 = build_with_editor(b, d.path(), "c1", 0, "fine");
        assert!(matches!(
            fake.update(b, &fake.from(&b1)),
            UpdateEnd::Done { .. }
        ));
        // a session file of the user: the update must not touch it
        let session = paths::data_dir(&fake.env).join("sessions/s1.json");
        eitri::fs::create_dir_all(b, session.parent().unwrap()).unwrap();
        eitri::fs::write(b, &session, r#"{"open":"notes.md"}"#).unwrap();
        let before = eitri::fs::read(b, &session).unwrap();
        let b2 = build_with_editor(b, d.path(), "c2", 1, "no font was found for the code role");
        let end = fake.update(b, &fake.from(&b2));
        assert_eq!(end.code(), 6, "{end:?}");
        let UpdateEnd::RolledBack { why } = &end else {
            panic!("{end:?}");
        };
        assert!(why.contains("no font was found for the code role"), "{why}");
        assert_eq!(
            fake.current_commit(b),
            "c1",
            "the old version is current again"
        );
        assert_eq!(eitri::fs::read(b, &session).unwrap(), before);
        // the editor reads how it ended: the version and the step
        let last =
            eitri::fs::read_to_string(b, holl::update::last::path(&paths::data_dir(&fake.env)))
                .unwrap();
        assert!(
            last.contains(r#"result = "rolled-back""#) && last.contains(r#"version = "c2""#),
            "{last}"
        );
        assert!(last.contains("step = "), "{last}");
    })
    .unwrap();
}

#[test]
fn the_desktop_entry_points_at_current_and_is_rewritten_only_when_changed() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let b1 = build_with_editor(b, d.path(), "c1", 0, "fine");
        assert!(matches!(
            fake.update(b, &fake.from(&b1)),
            UpdateEnd::Done { .. }
        ));
        let entry = data_home(&fake).join("applications/drgnx.desktop");
        let text = eitri::fs::read_to_string(b, &entry).unwrap();
        let current_bin = fake.layout.current().join("bin/drgnx-editor");
        assert!(
            text.contains(&format!("Exec={} ", current_bin.display())),
            "{text}"
        );
        assert!(text.contains("Icon=drgnx"), "{text}");
        // the same content again: nothing is written
        let settle = || holl::update::entries::settle(b, &fake.env, &fake.layout).unwrap();
        assert_eq!(settle(), holl::update::entries::Report::default());
        // a missing entry is written again, and only it
        eitri::fs::remove_file(b, &entry).unwrap();
        let fixed = settle();
        assert_eq!(fixed.written, vec![entry.clone()]);
        assert!(
            fixed.removed.is_empty() && fixed.foreign.is_empty(),
            "{fixed:?}"
        );
        assert_eq!(eitri::fs::read_to_string(b, &entry).unwrap(), text);
    })
    .unwrap();
}

#[test]
fn every_icon_size_is_installed() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let b1 = build_with_editor(b, d.path(), "c1", 0, "fine");
        assert!(matches!(
            fake.update(b, &fake.from(&b1)),
            UpdateEnd::Done { .. }
        ));
        let sizes = [16, 24, 32, 48, 64, 128, 256, 512, 1024];
        for n in sizes {
            let rel = format!("{n}x{n}/apps/drgnx.png");
            let shipped = eitri::fs::read(b, shipped_icons().join(&rel)).unwrap();
            let put = eitri::fs::read(b, data_home(&fake).join("icons/hicolor").join(&rel))
                .unwrap_or_else(|e| panic!("{rel}: {e}"));
            assert_eq!(put, shipped, "{rel}");
        }
    })
    .unwrap();
}

#[test]
fn ratatoskr_update_installs_and_rolls_back_the_editor() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let (b1, b2) = (
            build_with_editor(b, d.path(), "c1", 0, "fine"),
            build_with_editor(b, d.path(), "c2", 1, "no font was found for the ui role"),
        );
        // the first build: the editor is checked, the entry and icons are made, the file says done
        assert!(matches!(
            fake.update(b, &fake.from(&b1)),
            UpdateEnd::Done { .. }
        ));
        assert!(fake.called().iter().any(|c| c == "editor-check"));
        let entry = data_home(&fake).join("applications/drgnx.desktop");
        assert!(eitri::fs::is_file(b, &entry));
        let last = |f: &Fake| {
            eitri::fs::read_to_string(b, holl::update::last::path(&paths::data_dir(&f.env)))
                .unwrap()
        };
        assert!(
            last(&fake).contains(r#"result = "done""#),
            "{}",
            last(&fake)
        );
        // the second fails its self-check: back to the first, and the entry still names `current`
        let end = fake.update(b, &fake.from(&b2));
        assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
        assert_eq!(fake.current_commit(b), "c1");
        assert!(fake.running.get(), "the old hub runs");
        assert!(
            eitri::fs::read_to_string(b, &entry)
                .unwrap()
                .contains("current/bin/drgnx")
        );
        assert!(
            last(&fake).contains(r#"result = "rolled-back""#),
            "{}",
            last(&fake)
        );
        // a build with no editor is a hub-only build: nothing is checked, nothing is written
        let b3 = build(b, d.path(), "c3");
        assert!(matches!(
            fake.update(b, &fake.from(&b3)),
            UpdateEnd::Done { .. }
        ));
    })
    .unwrap();
}

#[test]
fn every_step_before_stop_leaves_the_install_unchanged() {
    saman::entry(|b2| {
        for at in [
            Step::Choose,
            Step::Build,
            Step::Stage,
            Step::Plan,
            Step::Warn,
            Step::WaitIdle,
        ] {
            let d = tempfile::tempdir().unwrap();
            let fake = Fake::new(d.path());
            *fake.schemas.borrow_mut() = vec![&AT_2];
            let file = old_file(b2, &fake.env);
            let before = eitri::fs::read(b2, &file).unwrap();
            fake.interrupt_at.set(Some(at));
            let b = build(b2, d.path(), "c1");
            match fake.update(b2, &fake.from(&b)) {
                UpdateEnd::Refused {
                    at: stopped, code, ..
                } => {
                    assert_eq!((stopped, code), (at, 130), "{at:?}");
                }
                other => panic!("{at:?}: {other:?}"),
            }
            assert_eq!(fake.layout.current_id(b2), None, "{at:?}");
            assert!(!eitri::fs::present(b2, fake.layout.stable()), "{at:?}");
            assert_eq!(
                eitri::fs::read(b2, &file).unwrap(),
                before,
                "{at:?}: the store file"
            );
            assert!(fake.running.get(), "{at:?}: the hub");
            assert!(!fake.called().contains(&"stop".to_string()), "{at:?}");
            assert!(
                !eitri::fs::present(b2, paths::data_dir(&fake.env).join("stores")),
                "{at:?}: no copy"
            );
        }
    })
    .unwrap();
}

#[test]
fn store_apply_runs_before_the_swap() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, _) = installed_twice(b, d.path());
        // the second update migrated the stores while the first build was still current
        let applies: Vec<String> = fake
            .called()
            .into_iter()
            .filter(|c| c.starts_with("apply current"))
            .collect();
        assert_eq!(
            applies.last().map(String::as_str),
            Some(format!("apply current=Some({:?})", version_id("c1", "b-c1")).as_str()),
            "{applies:?}"
        );
    })
    .unwrap();
}

#[test]
fn the_update_holds_the_hub_lock_from_the_stop_to_the_start() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        *fake.schemas.borrow_mut() = vec![&AT_2];
        old_file(b, &fake.env);
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c1")));
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        let calls = fake.called();
        let at = |s: &str| calls.iter().position(|c| c == s).unwrap_or(usize::MAX);
        // stop, then the lock, then the apply under it, then the start still under it
        assert!(
            at("stop") < at("hold-lock")
                && at("hold-lock") < at("apply-holding=true")
                && at("apply-holding=true") < at("start-holding=true"),
            "{calls:?}"
        );
    })
    .unwrap();
}

#[test]
fn a_failed_apply_starts_the_old_hub_under_the_hub_lock() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        assert!(matches!(
            fake.update(b, &fake.from(&build(b, d.path(), "c1"))),
            UpdateEnd::Done { .. }
        ));
        *fake.schemas.borrow_mut() = vec![&FAILS];
        old_file(b, &fake.env);
        fake.calls.borrow_mut().clear();
        assert!(matches!(
            fake.update(b, &fake.from(&build(b, d.path(), "c2"))),
            UpdateEnd::Refused { .. }
        ));
        let calls = fake.called();
        let at = |s: &str| calls.iter().position(|c| c == s).unwrap_or(usize::MAX);
        assert!(
            at("hold-lock") < at("apply-holding=true")
                && at("apply-holding=true") < at("start-holding=true"),
            "the old hub starts with the lock still held: {calls:?}"
        );
    })
    .unwrap();
}

#[test]
fn a_failed_step_keeps_the_old_store_and_the_old_install() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        assert!(matches!(
            fake.update(b, &fake.from(&build(b, d.path(), "c1"))),
            UpdateEnd::Done { .. }
        ));
        *fake.schemas.borrow_mut() = vec![&FAILS];
        let file = old_file(b, &fake.env);
        match fake.update(b, &fake.from(&build(b, d.path(), "c2"))) {
            UpdateEnd::Refused { at, code, why } => {
                assert_eq!((at, code), (Step::Backup, 5), "{why}")
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(fake.current_commit(b), "c1", "the old build is current");
        assert!(fake.running.get(), "and its hub runs again");
        assert_eq!(look(b, &file), (Some(1), 1), "the store is as it was");
        let folders = paths::data_dir(&fake.env).join("stores");
        assert!(names(b, &folders).is_empty(), "the copy went again");
    })
    .unwrap();
}

// ---- update --back

/// The `work.db` that the install in ENV uses now.
fn work_now(b: &saman::Blocking, env: &Env) -> PathBuf {
    Stores::of(b, env).unwrap().file(Kind::Work)
}

/// The `work.db` of ENV at its first place, the one of an install with no record of the store folders.
fn first_work(env: &Env) -> PathBuf {
    paths::data_dir(env).join("work.db")
}

/// An install at c1, then updated to c2, which copies `work.db` into a new folder and migrates the copy from 1 to 2.
/// The path of the copy.
fn installed_twice(b: &saman::Blocking, d: &Path) -> (Fake, PathBuf) {
    let fake = Fake::new(d);
    assert!(matches!(
        fake.update(b, &fake.from(&build(b, d, "c1"))),
        UpdateEnd::Done { .. }
    ));
    *fake.schemas.borrow_mut() = vec![&AT_2];
    let first = old_file(b, &fake.env);
    let end = fake.update(b, &fake.from(&build(b, d, "c2")));
    assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
    let now = work_now(b, &fake.env);
    assert_ne!(now, first, "the copy is in a folder of its own");
    assert_eq!(
        look(b, &first),
        (Some(1), 1),
        "the folder it was copied from"
    );
    assert_eq!(look(b, &now), (Some(2), 1));
    (fake, now)
}

#[test]
fn the_way_back_serves_the_older_folder_and_names_the_lost_writes() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, newer) = installed_twice(b, d.path());
        // a write made after the update
        urdr::open_fixture(&newer)
            .unwrap()
            .execute_batch("insert into t (a, b) values (8, 9);")
            .unwrap();
        fake.said.borrow_mut().clear();
        let args = Args {
            back: true,
            accept_loss: true,
            ..Args::default()
        };
        let end = fake.update(b, &args);
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        assert_eq!(fake.current_commit(b), "c1");
        assert_eq!(
            ids(b, &fake.layout),
            (Some(version_id("c1", "b-c1")), None),
            "no `previous`: an older program's own `--back` has nothing to turn to"
        );
        assert_eq!(work_now(b, &fake.env), first_work(&fake.env));
        assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1));
        assert_eq!(
            look(b, &newer),
            (Some(2), 2),
            "the newer folder stays as it was"
        );
        let said = fake.said();
        for part in [
            "the work store comes back",
            "all writes to it since then are lost",
            "texts that you removed since then are there again",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        // a second `--back` changes nothing
        let (at, code, why) = in_use::refused_with(fake.update(b, &args), &fake);
        assert_eq!((at, code), (Step::Choose, 2), "{why}");
        assert_eq!(fake.current_commit(b), "c1");
    })
    .unwrap();
}

// ---- the allow-lists of now replace the older ones at a back and at a rollback

fn allow_table() -> String {
    "create table runner_allow(project text not null, class text not null, body text not null, \
     primary key (project, class));"
        .into()
}

fn allow_table_and_extra() -> String {
    format!("{} create table extra(a integer);", allow_table())
}

static ADD_EXTRA: [SchemaStep; 1] = [SchemaStep {
    to: 2,
    up: Up::Sql("create table extra(a integer);"),
    foreign_keys_off: false,
}];

/// `jobs.db`: the allow-lists table, at 1.
static JOBS_1: Schema = Schema {
    file: "jobs.db",
    place: Place::One(Root::State, "hub/jobs.db"),
    class: Class::Live,
    base: 1,
    create: allow_table,
    steps: &[],
    refill: Refill::None,
    commit: None,
};

/// `jobs.db` at 2: one step forward from 1.
static JOBS_2: Schema = Schema {
    file: "jobs.db",
    place: Place::One(Root::State, "hub/jobs.db"),
    class: Class::Live,
    base: 1,
    create: allow_table_and_extra,
    steps: &ADD_EXTRA,
    refill: Refill::None,
    commit: None,
};

fn put_allow_row(path: &Path, project: &str, class: &str, values: &[&str]) {
    let body = serde_json::to_string(values).unwrap();
    urdr::open_fixture(path)
        .unwrap()
        .execute(
            "insert or replace into runner_allow(project, class, body) values (?1, ?2, ?3)",
            (project, class, body),
        )
        .unwrap();
}

fn allow_rows(path: &Path) -> Vec<(String, String, String)> {
    let conn = urdr::open_readonly(path).unwrap();
    let mut st = conn
        .prepare("select project, class, body from runner_allow order by project, class")
        .unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn row(project: &str, class: &str, body: &str) -> (String, String, String) {
    (project.into(), class.into(), body.into())
}

/// An install at c1 whose `jobs.db` is at 1 and holds `p`'s `net` list (old.test); the file's path.
fn jobs_at_c1(b: &saman::Blocking, d: &Path) -> (Fake, PathBuf) {
    let fake = Fake::new(d);
    assert!(matches!(
        fake.update(b, &fake.from(&build(b, d, "c1"))),
        UpdateEnd::Done { .. }
    ));
    *fake.schemas.borrow_mut() = vec![&JOBS_2];
    let file = plan::files_of(b, &fake.env, &JOBS_1).remove(0);
    eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
    let (conn, opened) = urdr::schema::open(b, &JOBS_1, &file, &install_of(&fake.env)).unwrap();
    drop(conn.unwrap_or_else(|| panic!("{opened:?}")));
    // a jobs store that a hub ran on has the counter of its starts
    urdr::set_meta(&urdr::open_fixture(&file).unwrap(), "epoch", "1").unwrap();
    put_allow_row(&file, "p", "net", &["old.test:443"]);
    (fake, file)
}

/// [`jobs_at_c1`] with a `tool` list too, then updated to c2, which migrates a copy of `jobs.db`. After it the user
/// changes `p`'s `net` list, adds one for `q` and removes `p`'s `tool` list. The older file and the newer one.
fn jobs_installed_twice(b: &saman::Blocking, d: &Path) -> (Fake, PathBuf, PathBuf) {
    let (fake, older) = jobs_at_c1(b, d);
    put_allow_row(&older, "p", "tool", &["t1"]);
    let end = fake.update(b, &fake.from(&build(b, d, "c2")));
    assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
    let newer = Stores::of(b, &fake.env).unwrap().file(Kind::Jobs);
    assert_ne!(newer, older);
    put_allow_row(&newer, "p", "net", &["new.test:443"]);
    put_allow_row(&newer, "q", "host", &["make-docs"]);
    urdr::open_fixture(&newer)
        .unwrap()
        .execute("delete from runner_allow where class = 'tool'", [])
        .unwrap();
    (fake, older, newer)
}

#[test]
fn update_back_gives_the_older_jobs_store_the_allow_lists_of_now() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, older, newer) = jobs_installed_twice(b, d.path());
        let end = fake.update(b, &in_use::back_args());
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        assert_eq!(fake.current_commit(b), "c1");
        assert_eq!(
            urdr::schema::plan(b, &JOBS_2, &older).unwrap().found,
            Some(1)
        );
        let now = vec![
            row("p", "net", r#"["new.test:443"]"#),
            row("q", "host", r#"["make-docs"]"#),
        ];
        assert_eq!(
            allow_rows(&older),
            now,
            "a list that the user removed stays removed: {}",
            fake.said()
        );
        assert_eq!(allow_rows(&newer), now, "the newer file is as it was");
        assert!(
            fake.said()
                .contains("the allow-lists of now replace the older ones"),
            "{}",
            fake.said()
        );
    })
    .unwrap();
}

// no runner and no open view takes the older queue for the newer one
#[test]
fn update_back_raises_the_epoch_of_the_older_jobs_store() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, older, newer) = jobs_installed_twice(b, d.path());
        in_use::done(fake.update(b, &in_use::back_args()), &fake);
        let epoch = |file: &Path| -> u64 {
            let c = urdr::open_fixture(file).unwrap();
            urdr::meta(&c, "epoch")
                .unwrap()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0)
        };
        assert!(epoch(&older) > epoch(&newer), "{}", fake.said());
    })
    .unwrap();
}

// [D] a list of the current file that cannot be read does not take the others with it, and nothing on it is allowed:
// what the user took out of the older list since cannot be known
#[test]
fn update_back_names_a_bad_allow_list_and_allows_nothing_on_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, older, newer) = jobs_installed_twice(b, d.path());
        urdr::open_fixture(&newer)
            .unwrap()
            .execute(
                "update runner_allow set body = '{' where project = 'p' and class = 'net'",
                [],
            )
            .unwrap();
        let end = fake.update(b, &in_use::back_args());
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        assert_eq!(
            allow_rows(&older),
            vec![row("q", "host", r#"["make-docs"]"#)],
            "{}",
            fake.said()
        );
        let said = fake.said();
        assert!(
            said.lines().any(|l| l.contains("WARNING")
                && l.contains("`runner_allow`")
                && l.contains("p/net")
                && l.contains("drgnx jobs allow")),
            "{said}"
        );
    })
    .unwrap();
}

#[test]
fn a_rollback_keeps_the_allow_lists_that_the_new_hub_took() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, older) = jobs_at_c1(b, d.path());
        // the check of the update names another commit; the new hub, while it runs, takes an allow from the user
        *fake.says_commit.borrow_mut() = Some("not-c2".into());
        *fake.allow_in_check.borrow_mut() =
            Some(paths::state_dir(&fake.env).join("hub/stores/jobs.1/jobs.db"));
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c2")));
        assert_eq!(end.code(), 6, "{end:?}");
        assert_eq!(fake.current_commit(b), "c1");
        assert_eq!(
            urdr::schema::plan(b, &JOBS_2, &older).unwrap().found,
            Some(1)
        );
        assert_eq!(
            allow_rows(&older),
            vec![
                row("p", "net", r#"["old.test:443"]"#),
                row("q", "host", r#"["make-docs"]"#)
            ],
            "{}",
            fake.said()
        );
    })
    .unwrap();
}

// [D] `jobs.db` is a registered store file of the hub's build: the store command and the update read the registry, so
// both list it
#[test]
fn store_cli_and_update_know_jobs_db() {
    saman::entry(|b| {
        let jobs = urdr::schema::all()
            .find(|s| s.file == "jobs.db")
            .expect("jobs.db is in the registry");
        assert!(matches!(jobs.class, Class::Live), "a live store");
        assert_eq!(holl::version::schemas()["jobs.db"], jobs.target());
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let file = plan::files_of(b, &fake.env, jobs).remove(0);
        assert!(
            file.ends_with("hub/jobs.db"),
            "jobs.db lives beside runtime.db: {}",
            file.display()
        );
        assert!(
            holl::version::schemas()["runtime.db"] >= 12,
            "runtime.db is past step 12"
        );
    })
    .unwrap();
}

#[test]
fn update_back_needs_accept_loss_without_a_terminal() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, file) = installed_twice(b, d.path());
        let args = Args {
            back: true,
            ..Args::default()
        };
        let end = fake.update(b, &args);
        assert_eq!(end.code(), 2, "{end:?}");
        assert_eq!(fake.current_commit(b), "c2");
        assert_eq!(look(b, &file).0, Some(2), "nothing was put back");
        assert!(fake.running.get());
    })
    .unwrap();
}

// ---- the arguments

/// `--from` names a folder as the user typed it: a relative one is read from the folder the command runs in, so the
/// stage never meets a path `eitri` refuses ("open_path needs an absolute path").
#[test]
fn a_relative_from_is_resolved_against_the_current_folder() {
    let args = |words: &[&str]| {
        words
            .iter()
            .map(std::ffi::OsString::from)
            .collect::<Vec<_>>()
    };
    let cwd = Path::new("/work/tree");
    let a = holl::update::parse(
        cwd,
        args(&["--from", ".claude/tmp/hub-install-X", "--force"]).into_iter(),
    )
    .unwrap();
    assert_eq!(
        a.from.as_deref(),
        Some(Path::new("/work/tree/.claude/tmp/hub-install-X"))
    );
    assert!(a.force);
    // an absolute one stays as it is
    let a = holl::update::parse(cwd, args(&["--from", "/opt/build"]).into_iter()).unwrap();
    assert_eq!(a.from.as_deref(), Some(Path::new("/opt/build")));
}

// ---- the runners

#[test]
fn runners_upgrade_one_at_a_time_in_the_same_run() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(d.path());
        fake.runners = vec!["a".into(), "b".into()];
        let b = build(b2, d.path(), "c1");
        let end = fake.update(b2, &fake.from(&b));
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        let calls = fake.called();
        let at = |s: &str| calls.iter().position(|c| c == s).unwrap_or(usize::MAX);
        assert!(at("check") < at("upgrade a"), "after the check: {calls:?}");
        assert!(at("upgrade a") < at("upgrade b"), "{calls:?}");
    })
    .unwrap();
}

/// [D] (phase times) an update that goes through keeps a row for each step that takes time, in the order the steps ran: the
/// bundle check, the store keep, the hub's stop and start, and for each runner its copy and its canary. A row has a start
/// and a length that is not negative.
#[test]
fn an_update_keeps_a_phase_row_for_each_step_that_takes_time() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(d.path());
        fake.runners = vec!["a".into(), "b".into()];
        let b = build(b2, d.path(), "c1");
        let (end, rows) =
            holl::update::run_timed(b2, &fake, &fake.env, &fake.layout, &fake.from(&b));
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        let names: Vec<&str> = rows.iter().map(|r| r.phase.as_str()).collect();
        assert_eq!(
            names,
            [
                "hub-stop",
                "store-keep",
                "hub-start",
                "bundle-check",
                "runner-copy",
                "canary",
                "runner-copy",
                "canary"
            ],
            "{rows:?}"
        );
        assert!(rows.iter().all(|r| r.secs >= 0.0), "{rows:?}");
    })
    .unwrap();
}

/// The text that names the way out when the hub cannot build or judge a commit.
const WAY_OUT: &str = "update --from DIR";

/// [D] pure (the user, 2026-12-18, install gaps): the installed hub reads the candidate's pack before anything is built.
/// A pack it refuses (keys of another version) stops the update at the build step with the refusals and the way that needs
/// no pack of the installed hub (`--from DIR`); nothing is built. The same check covers a downgrade: any pack the installed
/// hub cannot read stops it, whichever way the versions differ. A pack it reads goes on to the build.
#[test]
fn a_pack_the_installed_hub_refuses_stops_the_update_before_the_build() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let b = build(b2, d.path(), "c1");
        *fake.built.borrow_mut() = Some(b);
        let args = Args {
            commit: Some("c1".into()),
            ..Args::default()
        };
        *fake.pack_errors.borrow_mut() =
            vec![".drgnx/jobs.toml:12: unknown key `key-whole-tree` in a stage".into()];
        let end = fake.update(b2, &args);
        let UpdateEnd::Refused { at, code, why } = &end else {
            panic!("{end:?}");
        };
        assert_eq!((*at, *code), (Step::Build, 2), "{end:?}");
        assert!(why.contains("key-whole-tree"), "{why}");
        assert!(why.contains(WAY_OUT), "{why}");
        assert!(
            !fake.called().iter().any(|c| c == "build"),
            "nothing was built: {:?}",
            fake.called()
        );
        // a pack the hub reads goes on to the build
        fake.pack_errors.borrow_mut().clear();
        let end = fake.update(b2, &args);
        assert_eq!(end.code(), 0, "{end:?} {}", fake.said());
        assert!(fake.called().iter().any(|c| c == "build"));
    })
    .unwrap();
}

/// [D] pure (the user, 2026-12-18, install gaps): with the hub's runner system down, the update that needs a build or an
/// answer from it names the way out (`update --from DIR`, a build made with the old script), and that way works: a build
/// from `--from`, with `--force` and `--runners later`, installs without one call of the runner system.
#[test]
fn an_update_without_the_runner_system_names_its_way_out_and_that_way_works() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        fake.runner_system_down.set(true);
        let b = build(b2, d.path(), "c1");
        // no --force: the green record cannot be read, and the refusal names the way out
        let end = fake.update(b2, &fake.from(&b));
        let UpdateEnd::Refused { code, why, .. } = &end else {
            panic!("{end:?}");
        };
        assert_eq!(*code, 2, "{end:?}");
        assert!(why.contains(WAY_OUT), "{why}");
        assert!(why.contains("--force"), "{why}");
        assert_eq!(fake.layout.current_id(b2), None, "nothing was installed");
        // a failed build says the same
        let args = Args {
            commit: Some("c1".into()),
            force: true,
            ..Args::default()
        };
        let end = fake.update(b2, &args);
        let UpdateEnd::Refused { why, .. } = &end else {
            panic!("{end:?}");
        };
        assert!(why.contains(WAY_OUT), "{why}");
        // the way out
        let mut out = fake.from(&b);
        out.force = true;
        out.runners = RunnersMode::Later;
        let end = fake.update(b2, &out);
        assert!(
            matches!(end, UpdateEnd::Done { .. }),
            "{end:?} {}",
            fake.said()
        );
        assert_eq!(fake.current_commit(b2), "c1");
    })
    .unwrap();
}

#[test]
fn runners_later_leaves_them_to_their_next_link() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(d.path());
        fake.runners = vec!["a".into()];
        let b = build(b2, d.path(), "c1");
        let mut args = fake.from(&b);
        args.runners = RunnersMode::Later;
        assert!(matches!(
            fake.update(b2, &args),
            UpdateEnd::Done { warnings: 0 }
        ));
        assert!(
            !fake.called().iter().any(|c| c.starts_with("upgrade")),
            "{:?}",
            fake.called()
        );
    })
    .unwrap();
}

/// [D] pure (audit A4, 2026-12-18): "canary passed" is said only after the runner's verdict is known; a canary that
/// failed is a warning that names the reason and the command to run again, and the runner is not said to pass.
#[test]
fn an_update_waits_for_each_runners_canary_and_says_its_verdict() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(d.path());
        fake.runners = vec!["a".into(), "b".into()];
        fake.failing_canary = Some((
            "a".into(),
            "the canary `true` was refused: no drgnx-njosn".into(),
        ));
        let b = build(b2, d.path(), "c1");
        let end = fake.update(b2, &fake.from(&b));
        assert_eq!(end, UpdateEnd::Done { warnings: 1 }, "{}", fake.said());
        let calls = fake.called();
        let at = |s: &str| calls.iter().position(|c| c == s).unwrap_or(usize::MAX);
        assert!(at("upgrade a") < at("canary a"), "{calls:?}");
        let said = fake.said();
        assert!(
            said.contains("runner a:")
                && said.contains("no drgnx-njosn")
                && said.contains("drgnx runner upgrade a"),
            "{said}"
        );
        assert!(
            !said.contains("runner a: bundle copied, canary passed"),
            "{said}"
        );
        assert!(
            said.contains("runner b: bundle copied, canary passed"),
            "{said}"
        );
    })
    .unwrap();
}

/// [D] pure (audit A5): `--runners later` says what it left undone, by runner name and with the command.
#[test]
fn runners_later_says_which_runners_it_left_and_the_command() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(d.path());
        fake.runners = vec!["a".into(), "b".into()];
        let b = build(b2, d.path(), "c1");
        let mut args = fake.from(&b);
        args.runners = RunnersMode::Later;
        fake.update(b2, &args);
        let said = fake.said();
        assert!(
            said.contains("runners not upgraded: a, b")
                && said.contains("drgnx runner upgrade NAME"),
            "{said}"
        );
    })
    .unwrap();
}

#[test]
fn an_offline_runner_is_named_and_gets_no_job_until_upgraded() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(d.path());
        fake.runners = vec!["desk".into(), "mac".into()];
        fake.failing_runner = Some("desk".into());
        let b = build(b2, d.path(), "c1");
        let end = fake.update(b2, &fake.from(&b));
        assert_eq!(end, UpdateEnd::Done { warnings: 1 }, "{}", fake.said());
        let said = fake.said();
        assert!(
            said.contains("runner desk: FAILED")
                && said.contains("takes no jobs")
                && said.contains("drgnx runner upgrade desk"),
            "{said}"
        );
        assert!(said.contains("runner mac: bundle copied"), "{said}");
        assert!(said.contains("update: done (1 warning)"), "{said}");
    })
    .unwrap();
}

// [D] pure (the user, 2026-12-14: no update path names a machine): the runners are what `runner list` says, any number
// and any names; with none, the update asks nothing of a runner and says nothing of it
#[test]
fn an_update_with_no_runner_upgrades_none_and_warns_of_none() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let b = build(b2, d.path(), "c1");
        let end = fake.update(b2, &fake.from(&b));
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        let calls = fake.called();
        assert!(calls.contains(&"runners".to_string()), "{calls:?}");
        assert!(!calls.iter().any(|c| c.starts_with("upgrade")), "{calls:?}");
        assert!(!fake.said().contains("runner "), "{}", fake.said());
    })
    .unwrap();
}

#[test]
fn an_update_with_two_runners_of_other_names_upgrades_each_by_its_name() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(d.path());
        fake.runners = vec!["quartz-7".into(), "mac-mini.local".into()];
        let b = build(b2, d.path(), "c1");
        let end = fake.update(b2, &fake.from(&b));
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        let upgrades: Vec<String> = fake
            .called()
            .into_iter()
            .filter(|c| c.starts_with("upgrade"))
            .collect();
        assert_eq!(upgrades, ["upgrade quartz-7", "upgrade mac-mini.local"]);
        let said = fake.said();
        assert!(said.contains("runner quartz-7: bundle copied"), "{said}");
        assert!(
            said.contains("runner mac-mini.local: bundle copied"),
            "{said}"
        );
    })
    .unwrap();
}

// ---- the commit the hub says

/// The build of FULL, as `update --commit SHORT` gets it from the runners: the manifest names the full commit.
const FULL: &str = "c1ce9b4650123456789012345678901234567890";

// [D] pure (the update of 2026-12-14 rolled back: the hub said the full sha, the user had typed `c1ce9b465`): the
// commit as typed is only a name for the build; the check compares the hub's with the build's own, by object id
#[test]
fn a_commit_typed_short_is_the_build_the_hub_says_in_full() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        *fake.built.borrow_mut() = Some(build(b2, d.path(), FULL));
        let args = Args {
            commit: Some(FULL[..9].to_string()),
            ..Args::default()
        };
        let end = fake.update(b2, &args);
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        assert_eq!(fake.current_commit(b2), FULL);
    })
    .unwrap();
}

#[test]
fn a_commit_typed_in_full_is_the_same_build() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        *fake.built.borrow_mut() = Some(build(b2, d.path(), FULL));
        let args = Args {
            commit: Some(FULL.to_string()),
            ..Args::default()
        };
        let end = fake.update(b2, &args);
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
    })
    .unwrap();
}

// [D] pure: a build that is of another commit than the one typed is refused at the stage, before the hub is touched
#[test]
fn a_build_of_another_commit_than_the_typed_one_is_refused_before_the_hub_stops() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        *fake.built.borrow_mut() = Some(build(b2, d.path(), FULL));
        let args = Args {
            commit: Some("deadbee".to_string()),
            ..Args::default()
        };
        match fake.update(b2, &args) {
            UpdateEnd::Refused { at, code, why } => {
                assert_eq!((at, code), (Step::Stage, 2), "{why}");
                assert!(why.contains("deadbee") && why.contains(FULL), "{why}");
            }
            other => panic!("{other:?}"),
        }
        assert!(fake.running.get(), "the hub was never stopped");
        assert!(!fake.called().contains(&"stop".to_string()));
        assert_eq!(fake.layout.current_id(b2), None);
    })
    .unwrap();
}

// ---- clean

fn version_dir(b: &saman::Blocking, layout: &Layout, id: &str, age: u64) {
    let dir = layout.version(id);
    eitri::fs::create_dir_all(b, dir.join("bin")).unwrap();
    eitri::fs::write(b, dir.join("bin").join(OLD), id).unwrap();
    aged(b, &dir, age);
}

/// DIR's modification time, AGE seconds after a fixed start.
fn aged(b: &saman::Blocking, dir: &Path, age: u64) {
    let when = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + age);
    eitri::fs::open(b, dir).unwrap().set_modified(when).unwrap();
}

fn names(b: &saman::Blocking, dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = eitri::fs::read_dir(b, dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// [`clean::clean`] of an install under `layout` that has no record of the store folders.
fn tidy(b: &saman::Blocking, layout: &Layout, say: &mut dyn FnMut(&str)) -> clean::Cleaned {
    let state = layout.root.parent().unwrap().join("state");
    let stores = Stores::at(&layout.root, state.join("hub"), Numbers::WITHOUT_STATE_FILE);
    clean::clean(b, layout, &state, &stores, None, say).unwrap()
}

#[test]
fn clean_keeps_current_previous_the_newest_four_older_and_three_backup_sets() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(&d.path().join("data"));
        for i in 1..=8u64 {
            version_dir(b, &layout, &format!("v{i}"), i);
            let set = layout.backup_root().join(format!("pre-c{i}"));
            eitri::fs::create_dir_all(b, &set).unwrap();
            eitri::fs::write(b, set.join("t.db"), "x").unwrap();
            aged(b, &set, i);
        }
        swap(b, &layout, "v7").unwrap();
        swap(b, &layout, "v8").unwrap();
        let mut said = Vec::new();
        let out = tidy(b, &layout, &mut |l| said.push(l.to_string()));
        // current v8, previous v7 (held), and of the older ones the newest four: v6, v5, v4, v3
        assert_eq!(
            names(b, &layout.versions()),
            ["v3", "v4", "v5", "v6", "v7", "v8"].map(String::from)
        );
        assert_eq!(out.versions.len(), 2);
        assert_eq!(
            names(b, &layout.backup_root()),
            ["pre-c6", "pre-c7", "pre-c8"].map(String::from)
        );
        assert!(said.iter().any(|l| l.contains("v1")), "{said:?}");
    })
    .unwrap();
}

/// [D] a temp install (runner disk spec §12): the versions go by `forseti`'s version rule, the one the runners' bundles
/// follow: the running one, every newer one (an update about to serve) and the `previous` one stay; of the older ones
/// the newest four stay (the hub keeps `previous` and three more). A staging folder goes.
#[test]
fn update_clean_uses_the_version_rule() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(&d.path().join("data"));
        for i in 1..=9u64 {
            version_dir(b, &layout, &format!("v{i}"), i);
        }
        version_dir(b, &layout, "v10.new", 10);
        // the rollback target is an older version than the newest four
        swap(b, &layout, "v2").unwrap();
        swap(b, &layout, "v8").unwrap();
        let out = tidy(b, &layout, &mut |_| {});
        // current v8; previous v2 (held); v9 is newer, so it stays; the older ones keep their newest four: v7 v6 v5 v4
        assert_eq!(
            names(b, &layout.versions()),
            ["v2", "v4", "v5", "v6", "v7", "v8", "v9"].map(String::from)
        );
        assert_eq!(out.versions, ["v1", "v3"].map(String::from));
    })
    .unwrap();
}

/// A backup set of BYTES apparent bytes (a sparse file), AGE seconds old.
fn big_set(b: &saman::Blocking, layout: &Layout, name: &str, bytes: u64, age: u64) {
    let set = layout.backup_root().join(name);
    eitri::fs::create_dir_all(b, &set).unwrap();
    let f = eitri::fs::append(b, set.join("t.db"), true).unwrap();
    f.set_len(bytes).unwrap();
    aged(b, &set, age);
}

#[test]
fn clean_deletes_the_oldest_backup_set_while_sets_use_more_than_5_gib() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(&d.path().join("data"));
        let gib = 1u64 << 30;
        // 2 + 2 + 2 GiB use more than 5: the oldest goes; the 4 left are within the cap
        for (i, name) in ["pre-c1", "pre-c2", "pre-c3"].iter().enumerate() {
            big_set(b, &layout, name, 2 * gib, i as u64 + 1);
        }
        tidy(b, &layout, &mut |_| {});
        assert_eq!(
            names(b, &layout.backup_root()),
            ["pre-c2", "pre-c3"].map(String::from)
        );
        // one set that alone is over the cap stays: the newest is never deleted
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(&d.path().join("data"));
        big_set(b, &layout, "pre-c1", 6 * gib, 1);
        tidy(b, &layout, &mut |_| {});
        assert_eq!(names(b, &layout.backup_root()), ["pre-c1".to_string()]);
    })
    .unwrap();
}

#[test]
fn clean_lists_then_removes_the_old_debris_once() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(&d.path().join("data"));
        let debris = [layout.root.join("aside-1")];
        // the user's own backups of the flat layout: update did not make them, so it never removes them
        let theirs = [
            layout.root.join("ratatoskr.bak-20261101"),
            layout.root.join("bin").join(format!("{OLD}.bak-20261101")),
            layout.root.join("bundle/x86_64.bak-20261101"),
        ];
        for p in debris.iter().chain(&theirs) {
            eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
            eitri::fs::write(b, p, "old").unwrap();
        }
        let mut said = Vec::new();
        let out = tidy(b, &layout, &mut |l| said.push(l.to_string()));
        assert_eq!(out.debris.len(), debris.len(), "{out:?}");
        for p in &debris {
            assert!(!eitri::fs::present(b, p), "{}", p.display());
            assert!(
                said.iter().any(|l| l.contains(&p.display().to_string())),
                "{} was listed: {said:?}",
                p.display()
            );
        }
        for p in &theirs {
            assert!(
                eitri::fs::present(b, p),
                "{} is the user's own backup",
                p.display()
            );
        }
        // once: a file of that kind made later stays
        let later = layout.root.join("aside-2");
        eitri::fs::write(b, &later, "again").unwrap();
        let out = tidy(b, &layout, &mut |_| {});
        assert!(out.debris.is_empty());
        assert!(eitri::fs::present(b, &later));
    })
    .unwrap();
}

// ---- the manifest

#[test]
fn version_json_names_runner_proto_and_schemas() {
    let v = holl::version::json();
    assert_eq!(v["runner_proto"], hofr::PROTO_VERSION);
    let schemas = v["schemas"].as_object().expect("a map");
    for kind in ["work.db", "runtime.db"] {
        assert!(schemas.get(kind).is_some_and(Value::is_u64), "{kind}: {v}");
    }
    assert_eq!(schemas.len(), urdr::schema::all().count());
}

#[test]
fn bundles_follows_a_symlinked_current() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(&d.path().join("data"));
        eitri::fs::create_dir_all(b, layout.version("v1").join("bin")).unwrap();
        eitri::fs::create_dir_all(b, layout.version("v1").join("bundle")).unwrap();
        eitri::fs::write(b, layout.version("v1").join("bin").join(OLD), "x").unwrap();
        swap(b, &layout, "v1").unwrap();
        // the stable path is a link through `current`: the bundle is the version's, not one beside the link
        let found = manifest::bundle_set(b, &layout.stable_of(b), "c1", 2).dir;
        assert_eq!(
            found,
            eitri::fs::canonicalize(b, layout.version("v1").join("bundle")).unwrap()
        );
    })
    .unwrap();
}

#[test]
fn a_bundle_of_another_build_is_foreign_to_the_hub() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let layout = Layout::new(&d.path().join("data"));
        // the version `current` names was built at c1 (a manifest beside its bin and bundle)
        let built = build(b, d.path(), "c1");
        eitri::fs::create_dir_all(b, layout.versions()).unwrap();
        eitri::fs::rename(b, &built, layout.version("v1")).unwrap();
        swap(b, &layout, "v1").unwrap();
        let proto = Manifest::read(b, &layout.version("v1"))
            .unwrap()
            .runner_proto;
        // the hub that runs c1 has its own bundle; one that runs c2, or another runner protocol, has not
        assert_eq!(
            manifest::bundle_set(b, &layout.stable_of(b), "c1", proto).foreign,
            None
        );
        for (commit, proto) in [("c2", proto), ("c1", proto + 1)] {
            let why = manifest::bundle_set(b, &layout.stable_of(b), commit, proto)
                .foreign
                .unwrap_or_default();
            assert!(why.contains("run drgnx update"), "{commit} {proto}: {why}");
        }
    })
    .unwrap();
}

#[test]
fn a_hub_started_by_ensure_runs_the_stable_path() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(d.path());
        let layout = Layout::new(&paths::data_dir(&env));
        eitri::fs::create_dir_all(b, layout.version("v1").join("bin")).unwrap();
        eitri::fs::write(b, layout.version("v1").join("bin").join(OLD), "x").unwrap();
        swap(b, &layout, "v1").unwrap();
        // the supervisor's unit names the stable path, so a swap of `current` is what its restart starts
        let exe = eitri::fs::canonicalize(b, layout.stable_of(b)).unwrap();
        assert_eq!(
            holl::supervise::unit_exe(b, &env, &exe),
            layout.stable_of(b)
        );
        // a binary outside the install gets the stable path too, whatever binary asked; only a data folder with no install
        // keeps the path of the binary that runs (a development tree)
        let dev = d.path().join("target/drgnx");
        assert_eq!(
            holl::supervise::unit_exe(b, &env, &dev),
            layout.stable_of(b)
        );
        let bare = tempfile::tempdir().unwrap();
        assert_eq!(
            holl::supervise::unit_exe(b, &env_in(bare.path()), &dev),
            dev
        );
    })
    .unwrap();
}

// ---- the user's commands: links in the XDG bin folder to the install's stable paths

fn user_bin(d: &Path) -> PathBuf {
    d.join("home/.local/bin")
}

#[test]
fn a_fresh_home_gets_a_link_for_every_command_the_build_ships() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let b1 = build_with_editor(b, d.path(), "c1", 0, "fine");
        let end = fake.update(b, &fake.from(&b1));
        assert!(matches!(end, UpdateEnd::Done { warnings: 0 }), "{end:?}");
        for name in ["drgnx", "drgnx-editor"] {
            let link = user_bin(d.path()).join(name);
            assert_eq!(
                eitri::fs::read_link(b, &link).unwrap(),
                layout_bin(&fake, name),
                "{name} leads to the install's stable path"
            );
            // and that path leads through `current`
            assert_eq!(
                eitri::fs::read_link(b, layout_bin(&fake, name)).unwrap(),
                Path::new(&format!("../current/bin/{name}"))
            );
        }
        // a second update keeps them: nothing is made, nothing is said of them
        let b2 = build_with_editor(b, d.path(), "c2", 0, "fine");
        fake.update(b, &fake.from(&b2));
        assert_eq!(
            fake.said().matches("link(s) made").count(),
            1,
            "{}",
            fake.said()
        );
    })
    .unwrap();
}

fn layout_bin(fake: &Fake, name: &str) -> PathBuf {
    fake.layout.root.join("bin").join(name)
}

#[test]
fn a_file_that_is_not_ours_in_the_bin_folder_is_kept_and_named() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let mine = user_bin(d.path()).join("drgnx");
        eitri::fs::create_dir_all(b, mine.parent().unwrap()).unwrap();
        eitri::fs::write(b, &mine, "#!/bin/sh\necho mine\n").unwrap();
        let b1 = build_with_editor(b, d.path(), "c1", 0, "fine");
        let end = fake.update(b, &fake.from(&b1));
        // the file stays as it was
        assert_eq!(
            eitri::fs::read_to_string(b, &mine).unwrap(),
            "#!/bin/sh\necho mine\n"
        );
        // it is named with the one command that fixes it, and the update counts a warning
        let said = fake.said();
        let fix = format!(
            "ln -sfn {} {}",
            layout_bin(&fake, "drgnx").display(),
            mine.display()
        );
        assert!(said.contains(&fix), "{said}");
        assert!(matches!(end, UpdateEnd::Done { warnings: 1 }), "{end:?}");
        // the other command is still linked
        assert!(eitri::fs::read_link(b, user_bin(d.path()).join("drgnx-editor")).is_ok());
        // a link to another place is foreign too
        let other = user_bin(d.path()).join("drgnx-editor");
        eitri::fs::remove_file(b, &other).unwrap();
        eitri::fs::symlink(b, "/usr/bin/true", &other).unwrap();
        let b2 = build_with_editor(b, d.path(), "c2", 0, "fine");
        fake.update(b, &fake.from(&b2));
        assert_eq!(
            eitri::fs::read_link(b, &other).unwrap(),
            Path::new("/usr/bin/true")
        );
        assert!(
            fake.said().contains("a link to /usr/bin/true"),
            "{}",
            fake.said()
        );
    })
    .unwrap();
}

#[test]
fn a_bin_folder_outside_path_is_said_with_the_line_that_adds_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(d.path());
        fake.env.vars.insert("PATH".into(), "/usr/bin".into());
        let b1 = build_with_editor(b, d.path(), "c1", 0, "fine");
        let end = fake.update(b, &fake.from(&b1));
        let line = format!("export PATH=\"{}:$PATH\"", user_bin(d.path()).display());
        assert!(fake.said().contains(&line), "{}", fake.said());
        assert!(matches!(end, UpdateEnd::Done { warnings: 1 }), "{end:?}");
        // the doctor says the same, and reads only
        let report = holl::update::links::inspect(b, &fake.env, &fake.layout);
        assert!(
            report.warnings().iter().any(|w| w.contains(&line)),
            "{report:?}"
        );
        // a shell profile is never edited
        assert!(!eitri::fs::present(b, d.path().join("home/.profile")));
        let system = stig::places::system(b);
        let places = stig::places::Places::resolve(&[], system, &fake.env);
        for shell in ["bash", "zsh"] {
            let rc = places.user_rc(shell, None).unwrap();
            assert!(rc.starts_with(d.path().join("home")), "{}", rc.display());
            assert!(!eitri::fs::present(b, &rc), "{}", rc.display());
        }
    })
    .unwrap();
}

#[test]
fn the_command_links_survive_update_back() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let (b1, b2) = (
            build_with_editor(b, d.path(), "c1", 0, "fine"),
            build_with_editor(b, d.path(), "c2", 0, "fine"),
        );
        fake.update(b, &fake.from(&b1));
        fake.update(b, &fake.from(&b2));
        assert_eq!(fake.current_commit(b), "c2");
        let end = fake.update(
            b,
            &Args {
                back: true,
                accept_loss: true,
                ..Args::default()
            },
        );
        assert!(matches!(end, UpdateEnd::Done { .. }), "{end:?}");
        assert_eq!(fake.current_commit(b), "c1");
        for name in ["drgnx", "drgnx-editor"] {
            let link = user_bin(d.path()).join(name);
            assert_eq!(
                eitri::fs::read_link(b, &link).unwrap(),
                layout_bin(&fake, name)
            );
            // the path they lead to runs the version `current` names now
            let version = eitri::fs::canonicalize(b, &link).unwrap();
            assert_eq!(
                version,
                eitri::fs::canonicalize(
                    b,
                    fake.layout.version(&fake.layout.current_id(b).unwrap())
                )
                .unwrap()
                .join("bin")
                .join(name)
            );
        }
    })
    .unwrap();
}

#[test]
fn verify_fails_on_one_changed_byte() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().unwrap();
        let b = build(b2, d.path(), "c1");
        let m = Manifest::read(b2, &b).unwrap();
        m.verify(b2, &b).unwrap();
        let file = b.join("bundle/x86_64/sleipnir");
        let mut bytes = eitri::fs::read(b2, &file).unwrap();
        bytes[0] ^= 1;
        eitri::fs::write(b2, &file, bytes).unwrap();
        let err = m.verify(b2, &b).unwrap_err().to_string();
        assert!(err.contains("sleipnir"), "{err}");
        // a file that is gone is named too
        eitri::fs::remove_file(b2, &file).unwrap();
        assert!(
            m.verify(b2, &b)
                .unwrap_err()
                .to_string()
                .contains("sleipnir")
        );
    })
    .unwrap();
}

#[test]
fn a_foreign_manifest_is_named() {
    let m = |commit: &str, proto: u32| Manifest {
        commit: commit.into(),
        build_id: "b".into(),
        hub_proto: 1,
        runner_proto: proto,
        records: 2,
        schemas: Default::default(),
        state_form: 0,
        sha256: Default::default(),
    };
    assert_eq!(
        manifest::foreign_reason(None, "c1", 1),
        None,
        "a development hub"
    );
    assert_eq!(manifest::foreign_reason(Some(&m("c1", 1)), "c1", 1), None);
    for other in [m("c0", 1), m("c1", 0)] {
        let why = manifest::foreign_reason(Some(&other), "c1", 1).unwrap();
        assert!(why.contains("run drgnx update"), "{why}");
    }
}

mod crash;
mod editor;
mod in_use;
mod killed;
#[cfg(feature = "test-hooks")]
mod log_kept;
mod rename;
#[cfg(feature = "test-hooks")]
mod review;
mod sets;
mod store_plan;
