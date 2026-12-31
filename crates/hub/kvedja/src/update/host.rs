//! The real [`Host`]: the update's ports to the running system. The hub is asked through its socket; the new build, the
//! runners and the green record are asked through the commands the user would type (the stable path `bin/ratatoskr`), so
//! the update uses no door that the user has not.

use std::path::{Path, PathBuf};
use std::time::Duration;

use runstav::methods::hub::StoreOutcome;
use runstav::paths::{self, Env};
use serde::Deserialize;
use serde_json::{Value, json};
use straumr::Cursor;

use super::busy::NotIdle;
use super::plan::{Act, Applied, StorePlan};
use super::swap::Layout;
use super::{Args, Checked, Host, HubNow, Step, UpdateEnd};
use crate::client::{Client, Process, Wait, moves_services};
use crate::lock::HoldError;
use runstav::stores::Kind;

/// How long one quick call to the hub may take.
const CALL: Duration = Duration::from_secs(10);
/// How long `ensure` may take for the new hub.
const START: Duration = Duration::from_secs(60);
/// A start of the new hub that took this long says what it waited for.
const SLOW_START: Duration = Duration::from_secs(5);
/// How long `runner upgrade NAME` may take: the drain, the copy and the canary.
const UPGRADE: Duration = Duration::from_secs(3600);
/// How long one `agents setup --check` may take: it reads a few files of the user's.
const KIT_CHECK: Duration = Duration::from_secs(60);

/// How long the build of a commit may take on the runners (a cold build of the hub and both bundles): the check waits on
/// the hub's events, so this only bounds a check that never ends.
const BUILD: Duration = Duration::from_secs(7200);

/// The descriptor number the hub's lock has in the `store apply` child ([`Host::hold_lock`]).
const LOCK_FD: i32 = 3;

pub struct RealHost<'a> {
    env: &'a Env,
    json: bool,
    /// The hub's lock, from [`Host::hold_lock`] to the `start` of a hub: the update is the files' one writer until then.
    held: std::sync::Mutex<Option<crate::lock::Lock>>,
}

/// What an `ensure` SAID on stderr, apart: its lines on what it waited for, and the rest.
fn waits_of(said: &str) -> (Vec<&str>, String) {
    let (waits, rest): (Vec<&str>, Vec<&str>) = said
        .lines()
        .partition(|l| l.starts_with(crate::supervise::WAITED));
    (waits, rest.join("\n").trim().to_owned())
}

impl<'a> RealHost<'a> {
    /// The host of ENV's hub, that holds no lock yet.
    pub fn new(env: &'a Env, json: bool) -> RealHost<'a> {
        RealHost {
            env,
            json,
            held: Default::default(),
        }
    }

    /// Whether the hub's lock stands free (no hub process holds it).
    fn lock_free(&self, b: &saman::Blocking) -> bool {
        let lock = paths::lock_path(&paths::socket_path(b, self.env));
        matches!(
            crate::lock::holder(b, &lock),
            Ok(crate::lock::Holder::Nobody)
        )
    }

    /// The binary that asks the hub things: the install's stable path when it is there, else this one.
    fn me(&self, b: &saman::Blocking, layout: Option<&Layout>) -> PathBuf {
        layout
            .map(|l| l.stable_of(b))
            .filter(|p| eitri::fs::present(b, p))
            .or_else(|| std::env::current_exe().ok())
            .unwrap_or_else(|| PathBuf::from(super::swap::PROGRAM))
    }

    fn output(
        &self,
        b: &saman::Blocking,
        bin: &Path,
        args: &[&str],
        deadline: Duration,
    ) -> villa::Result<draugr::Output> {
        stofn::proc::Command::new(bin)
            .args(args)
            .deadline(deadline)
            .output(b)
            .map_err(|e| villa::Error::io(format!("{}: {e}", bin.display())))
    }

    fn json_of(
        &self,
        b: &saman::Blocking,
        bin: &Path,
        args: &[&str],
        deadline: Duration,
        ok: &[i32],
    ) -> villa::Result<Value> {
        let out = self.output(b, bin, args, deadline)?;
        if !out.status.code().is_some_and(|c| ok.contains(&c)) {
            return Err(villa::Error::invalid(format!(
                "{} {} failed: {}",
                bin.display(),
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        serde_json::from_slice(&out.stdout).map_err(|e| {
            villa::Error::invalid(format!("{} {}: {e}", bin.display(), args.join(" ")))
        })
    }

    /// The `(os, arch)` of every runner the hub keeps (`runner list --json`): what its registry holds, not a guess.
    fn runner_targets(&self, b: &saman::Blocking) -> villa::Result<Vec<(String, String)>> {
        let v = self.json_of(
            b,
            &self.me(b, None),
            &["runner", "list", "--json"],
            Duration::from_secs(60),
            &[0],
        )?;
        let text = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).map(str::to_owned);
        Ok(v.get("runners")
            .and_then(Value::as_array)
            .map(|rs| {
                rs.iter()
                    .filter_map(|r| Some((text(r, "os")?, text(r, "arch")?)))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// `ratatoskr jobs green TARGET` (a commit or a worktree folder): the answer, or why the hub could not say.
    fn ask_green(&self, b: &saman::Blocking, target: &str) -> villa::Result<bool> {
        let out = self.output(
            b,
            &self.me(b, None),
            &["jobs", "green", target],
            Duration::from_secs(120),
        )?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(villa::Error::invalid(format!(
                "the hub could not say: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))),
        }
    }

    /// The hub's `status` now, or why it did not give one (no cap, no socket, no challenge in time, a refused call, a
    /// shape that is not read).
    fn status(&self, b: &saman::Blocking) -> villa::Result<Answer> {
        let mut c = Client::user(b, self.env, Duration::from_secs(2))?;
        let v = c.call("status", json!({}), CALL)?;
        serde_json::from_value(v)
            .map_err(|e| villa::Error::invalid(format!("the hub's status is not read: {e}")))
    }

    /// The `status` of a hub that was just started: asked again until START has passed, as the hub binds its socket
    /// before it serves, so the first tries can wait on a start that is still running. The error is the last try's.
    fn status_of_new_hub(&self, b: &saman::Blocking) -> villa::Result<Answer> {
        let end = eykt::clock::real_now() + START;
        answered_within(
            &mut || self.status(b),
            &mut || eykt::clock::real_now() < end,
            &mut || stund::real::sleep_blocking(Duration::from_millis(100)),
        )
        .map_err(|e| {
            villa::Error::unavailable(format!(
                "the hub did not answer `status` within {} s: {e}",
                START.as_secs()
            ))
        })
    }
}

impl Host for RealHost<'_> {
    fn default_commit(&self) -> villa::Result<String> {
        Err(villa::Error::invalid(
            "there is no repository to read the tip of main from",
        ))
    }

    fn green(&self, b: &saman::Blocking, commit: &str) -> villa::Result<bool> {
        let first = match self.ask_green(b, commit) {
            Ok(green) => return Ok(green),
            Err(e) => e,
        };
        // A hub older than this build cannot freeze a commit: it answers for a worktree only. The folder the update
        // runs in answers for the commit when it holds exactly that commit.
        let Some(top) = std::env::current_dir()
            .ok()
            .and_then(|cwd| clean_worktree_at(b, &cwd, commit))
        else {
            return Err(villa::Error::invalid(format!(
                "{first}; an older hub answers for a worktree only: run the update in a clean worktree at {commit}"
            )));
        };
        self.ask_green(b, &top.to_string_lossy())
    }

    fn pack_errors(&self, b: &saman::Blocking, commit: &str) -> villa::Result<Vec<String>> {
        let cwd = std::env::current_dir()
            .map_err(|e| villa::Error::io(format!("the folder the update runs in: {e}")))?;
        pack_errors_in(b, &cwd, commit)
    }

    /// The build of COMMIT: the runners' `install-bundle` stage, run as the `jobs check` the user would type in the worktree
    /// that holds exactly COMMIT (the same one `green` asks about). The check waits on the hub's events and writes the
    /// stage's output folder into the product's own state folder; `stage` then checks every file against its manifest.
    fn build(&self, b: &saman::Blocking, commit: &str) -> villa::Result<PathBuf> {
        let top = std::env::current_dir()
            .ok()
            .and_then(|cwd| clean_worktree_at(b, &cwd, commit))
            .ok_or_else(|| {
                villa::Error::invalid(format!(
                    "a build of {commit} needs a clean worktree at that commit: run the update in one, or name a finished build with --from DIR"
                ))
            })?;
        // only the targets in use are built: this hub's own, and the architecture of each runner the hub keeps
        let arches = bundle_arches(std::env::consts::ARCH, &self.runner_targets(b)?);
        let plan = build_check(&top, commit, &paths::state_dir(self.env), &arches);
        let args: Vec<&str> = plan.args.iter().map(String::as_str).collect();
        let out = self.output(b, &self.me(b, None), &args, BUILD)?;
        if !out.status.success() {
            return Err(villa::Error::invalid(format!(
                "the build of {commit} did not pass (`ratatoskr {}`, exit {}): see {}\n{}",
                plan.args.join(" "),
                out.status
                    .code()
                    .map_or("none".to_string(), |c| c.to_string()),
                plan.out.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(plan.built)
    }

    fn version_of(&self, b: &saman::Blocking, bin: &Path) -> villa::Result<Value> {
        self.json_of(
            b,
            bin,
            &["version", "--json"],
            Duration::from_secs(10),
            &[0],
        )
    }

    fn plan(&self, b: &saman::Blocking, bin: &Path, extra_bytes: u64) -> villa::Result<StorePlan> {
        let v = self.json_of(
            b,
            bin,
            &["store", "plan", "--json"],
            Duration::from_secs(120),
            &[0, 5],
        )?;
        let mut plan: StorePlan = serde_json::from_value(v)
            .map_err(|e| villa::Error::invalid(format!("store plan: {e}")))?;
        // the new version takes room too
        let data = paths::data_dir(self.env);
        if super::plan::free_bytes(b, &data) < plan.backup_bytes.saturating_add(extra_bytes) {
            plan.enough_space = false;
        }
        Ok(plan)
    }

    fn apply(
        &self,
        b: &saman::Blocking,
        bin: &Path,
        accept_loss: bool,
        copies: Option<&[(Kind, u32)]>,
    ) -> villa::Result<Vec<Applied>> {
        let lock_fd = LOCK_FD.to_string();
        let list = copies.map(|copies| {
            copies
                .iter()
                .map(|(kind, number)| format!("{}={number}", kind.name()))
                .collect::<Vec<_>>()
                .join(",")
        });
        let mut args = vec!["store", "apply", "--json", "--held-lock-fd", &lock_fd];
        if accept_loss {
            args.push("--accept-loss");
        }
        if let Some(list) = &list {
            args.extend(["--copies", list]);
        }
        // the child gets the update's lock as it is, and takes none: no hub can start between the backup and the swap
        let held = {
            let held = saman::lock(&self.held);
            let lock = held
                .as_ref()
                .ok_or_else(|| villa::Error::invalid("the update does not hold the hub's lock"))?;
            lock.share()
                .map_err(|e| villa::Error::io(format!("the hub's lock: {e}")))?
        };
        let mut cmd = stofn::proc::Command::new(bin);
        cmd.args(&args)
            .deadline(Duration::from_secs(3600))
            .pass_fd(std::sync::Arc::new(held), LOCK_FD);
        let out = cmd
            .output(b)
            .map_err(|e| villa::Error::io(format!("{}: {e}", bin.display())))?;
        if !out.status.success() {
            return Err(villa::Error::invalid(format!(
                "{} {} failed: {}",
                bin.display(),
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
            villa::Error::invalid(format!("{} {}: {e}", bin.display(), args.join(" ")))
        })?;
        serde_json::from_value(v).map_err(|e| villa::Error::invalid(format!("store apply: {e}")))
    }

    fn hold_lock(&self, b: &saman::Blocking) -> Result<(), HoldError> {
        // the one that holds it takes it again: a roll back after the links failed
        if saman::lock(&self.held).is_some() {
            return Ok(());
        }
        let lock = crate::lock::hold(b, self.env)?;
        *saman::lock(&self.held) = Some(lock);
        Ok(())
    }

    fn hub(&self, b: &saman::Blocking) -> Option<HubNow> {
        hub_from(self.status(b).ok(), self.lock_free(b))
    }

    /// The wait is on the hub's events: this connection hears the hub's events (`subscribe`: sessions), the job store's
    /// commits and the moves of the hub's services (`bus/subscribe`), and reads `status.busy` once at the start and once
    /// after each event.
    fn wait_idle(
        &self,
        b: &saman::Blocking,
        wait: Duration,
        told: &mut dyn FnMut(&NotIdle),
    ) -> Result<(), NotIdle> {
        let mut wire = BusyWire {
            host: self,
            b,
            client: None,
            heard: false,
        };
        super::busy::until_idle(&mut wire, wait, &mut eykt::clock::real_now, told)
    }

    fn stop(&self, b: &saman::Blocking) -> villa::Result<()> {
        match crate::supervise::stop(b, self.env, crate::supervise::STOP_TIMEOUT) {
            0 => Ok(()),
            n => Err(villa::Error::invalid(format!("stop exited {n}"))),
        }
    }

    fn start(
        &self,
        b: &saman::Blocking,
        program: &Path,
        leases: Vec<urdr::Lease>,
    ) -> villa::Result<()> {
        // the files are final: the leases and the lock go, so the hub that starts can take them
        drop(leases);
        saman::lock(&self.held).take();
        // the update holds its lock through this `ensure`: it says whose it is, so that it does not wait for itself, while
        // every other `ensure` waits for the update to end (`supervise::wait_update`)
        let bin = program;
        let begun = eykt::clock::real_now();
        let out = stofn::proc::Command::new(bin)
            .args(["ensure", "--timeout", &START.as_secs().to_string()])
            .env(
                crate::supervise::UPDATE_PID_VAR,
                std::process::id().to_string(),
            )
            .deadline(START + Duration::from_secs(10))
            .output(b)
            .map_err(|e| villa::Error::io(format!("{}: {e}", bin.display())))?;
        let said = String::from_utf8_lossy(&out.stderr);
        let (waits, rest) = waits_of(&said);
        let ok = out.status.success();
        if !ok || begun.elapsed() >= SLOW_START {
            for line in waits {
                self.say(line);
            }
        }
        if ok {
            Ok(())
        } else {
            Err(villa::Error::invalid(format!("ensure: {rest}")))
        }
    }

    fn check(
        &self,
        b: &saman::Blocking,
        _layout: &Layout,
        plan: &StorePlan,
    ) -> villa::Result<Checked> {
        let st = self.status_of_new_hub(b)?;
        let commit = st.runtime.map(|r| r.commit).unwrap_or_default();
        let stores = st.store.map(|s| s.stores).unwrap_or_default();
        Ok(Checked {
            commit,
            build_id: None,
            surprises: surprises(plan, &stores),
        })
    }

    fn editor_check(&self, b: &saman::Blocking, layout: &Layout) -> villa::Result<Option<String>> {
        super::editor::check(b, layout)
    }

    fn runners(&self, b: &saman::Blocking, layout: &Layout) -> villa::Result<Vec<String>> {
        let v = self.json_of(
            b,
            &self.me(b, Some(layout)),
            &["runner", "list", "--json"],
            Duration::from_secs(60),
            &[0],
        )?;
        Ok(v.get("runners")
            .and_then(Value::as_array)
            .map(|rs| {
                rs.iter()
                    .filter_map(|r| r.get("name").and_then(Value::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    fn upgrade_runner(
        &self,
        b: &saman::Blocking,
        layout: &Layout,
        name: &str,
    ) -> villa::Result<()> {
        let out = self.output(
            b,
            &self.me(b, Some(layout)),
            &["runner", "upgrade", name],
            UPGRADE,
        )?;
        if out.status.success() {
            Ok(())
        } else {
            Err(villa::Error::invalid(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ))
        }
    }

    fn canary_verdict(
        &self,
        b: &saman::Blocking,
        _layout: &Layout,
        name: &str,
    ) -> villa::Result<()> {
        // the connection hears the hub's events once it asked for them; the row is read after that, so that a check
        // that ended before is seen in the row and one that ends later is the event (no gap between the two)
        let mut client = Client::user(b, self.env, CALL)?;
        client.call("subscribe", json!({}), CALL)?;
        let mut wait = Wait::Until(eykt::clock::real_now() + CALL);
        let process = client.follow_process("runners/list", &[], &mut wait)?;
        let list = client.call("runners/list", json!({}), CALL)?;
        let row = list
            .get("runners")
            .and_then(Value::as_array)
            .and_then(|rs| {
                rs.iter()
                    .find(|r| r.get("name").and_then(Value::as_str) == Some(name))
            });
        let Some(row) = row else {
            return Err(villa::Error::not_found(format!("no runner {name}")));
        };
        let state = row.get("state").cloned().unwrap_or(Value::Null);
        let kind = state
            .as_str()
            .or_else(|| state.get("kind").and_then(Value::as_str))
            .unwrap_or("");
        if kind == "ready" {
            return Ok(());
        }
        ended_check(&mut client, name, process, kind, CHECK)
    }

    fn kit_drift(
        &self,
        b: &saman::Blocking,
        layout: &Layout,
    ) -> villa::Result<Vec<super::kits::KitDrift>> {
        use crate::agents_kit::setup::{Scope, kinds_set_up};
        let Some(home) = self.env.home().filter(|h| h.starts_with('/')) else {
            return Ok(vec![]);
        };
        // the kits whose user files hold drgnx's server: one that the user took out is not asked about
        let kinds = kinds_set_up(b, Path::new(home), &Scope::User, &layout.stable_of(b))?;
        // the new version's own setup answers: its texts and entries are the ones to compare with
        let bin = self.me(b, Some(layout));
        let mut out = vec![];
        for kind in kinds {
            let answer = self.output(
                b,
                &bin,
                &[
                    "agents",
                    "setup",
                    "--kind",
                    kind.name(),
                    "--user",
                    "--check",
                ],
                KIT_CHECK,
            )?;
            out.extend(super::kits::drift_of(
                kind.name(),
                answer.status.code(),
                &String::from_utf8_lossy(&answer.stdout),
                &String::from_utf8_lossy(&answer.stderr),
            )?);
        }
        Ok(out)
    }

    fn terminal(&self) -> bool {
        !self.json && std::io::IsTerminal::is_terminal(&std::io::stdin())
    }

    fn ask(&self, question: &str) -> bool {
        spurn::terminal::ask(
            question,
            &mut std::io::stdin().lock(),
            &mut annall::raw_out(),
        )
    }

    fn pause(&self, duration: Duration) {
        stund::real::sleep_blocking(duration);
    }

    fn say(&self, line: &str) {
        // with `--json` stdout holds the one result; the lines go to stderr
        if self.json {
            annall::err_line(line);
        } else {
            annall::out_line(line);
        }
    }

    fn schemas(&self) -> Vec<&'static urdr::schema::Schema> {
        urdr::schema::all().collect()
    }

    /// A signal stops the process; no step before the stop has written anything, and the later steps are not left
    /// half done by one (the lock and the links are renamed whole). So no step looks.
    fn interrupted(&self, _at: Step) -> bool {
        false
    }
}

/// The hub's connection for the wait for idle ([`Host::wait_idle`]).
struct BusyWire<'a> {
    host: &'a RealHost<'a>,
    b: &'a saman::Blocking,
    /// None: not made yet, or the hub could not be read by the last one.
    client: Option<Client>,
    /// An event came while a call waited for its answer: the next wait for a change returns at once, so that no event
    /// that raced with the `status` read is lost.
    heard: bool,
}

impl BusyWire<'_> {
    fn connect(&self) -> villa::Result<Client> {
        let mut client = Client::user(self.b, self.host.env, Duration::from_secs(2))?;
        // the connection hears the hub's events only once it asked for them; a hub that has no change bus (an older one)
        // still tells its sessions' events
        annall::done(
            client.call("subscribe", json!({}), CALL).map(drop),
            "wait for idle: subscribe",
        );
        // the end and the return of the jobs service change what it can say of its jobs
        let from = [
            Cursor::start("jobs".into()),
            Cursor::start("services".into()),
        ];
        annall::done(
            client
                .call("bus/subscribe", json!({"cursors": from}), CALL)
                .map(drop),
            "wait for idle: bus/subscribe",
        );
        Ok(client)
    }

    /// What the hub's `status` names as busy.
    fn read(&mut self, client: &mut Client) -> villa::Result<Vec<String>> {
        // what comes while the read is under way is read again: the next `changed` says so
        self.heard = false;
        let heard = &mut self.heard;
        busy_of(&client.call_keeping("status", json!({}), CALL, &mut |_, _| *heard = true)?)
    }
}

/// What the `status` ANSWER of a hub names as busy. Only the part that every version writes in the same way is read, so a
/// hub of another version, whose `status` has other fields, still says it.
fn busy_of(answer: &Value) -> villa::Result<Vec<String>> {
    let unread =
        |why: String| villa::Error::invalid(format!("the hub's status is not read: {why}"));
    if !answer.get("pid").is_some_and(Value::is_u64) {
        return Err(unread("it names no pid".into()));
    }
    match answer.get("busy") {
        // nothing busy is written as no field
        None => Ok(vec![]),
        Some(busy) => Vec::deserialize(busy).map_err(|e| unread(format!("`busy`: {e}"))),
    }
}

impl super::busy::BusyHub for BusyWire<'_> {
    fn busy(&mut self) -> villa::Result<Vec<String>> {
        let mut client = match self.client.take() {
            Some(client) => client,
            None if self.host.lock_free(self.b) => return Ok(vec![]),
            None => self.connect()?,
        };
        let busy = self.read(&mut client)?;
        self.client = Some(client);
        Ok(busy)
    }

    fn changed(&mut self, within: Duration) -> bool {
        if std::mem::take(&mut self.heard) {
            return true;
        }
        let Some(client) = &mut self.client else {
            stund::real::sleep_blocking(within);
            return false;
        };
        match client.event(within) {
            Ok(event) => event.is_some(),
            // the hub closed the connection: it is looked for again
            Err(_) => {
                self.client = None;
                true
            }
        }
    }
}

/// ASK until it answers, while MORE says there is time left (PAUSE between two tries): the answer, or the reason of the last
/// try.
fn answered_within<T>(
    ask: &mut dyn FnMut() -> villa::Result<T>,
    more: &mut dyn FnMut() -> bool,
    pause: &mut dyn FnMut(),
) -> villa::Result<T> {
    loop {
        match ask() {
            Ok(v) => return Ok(v),
            Err(e) if !more() => return Err(e),
            Err(_) => pause(),
        }
    }
}

/// How long a runner's health check may take, for the update that waits for its verdict: the check's own limit, and a
/// little. (The runner may also wait for a canary that it refused for its battery: that wait has no limit of its own, and
/// the update reports it as a missing verdict.)
const CHECK: Duration = Duration::from_secs(leidangr::runners::health::CHECK_WAIT_S + 30);

/// The end of runner NAME's health check, as CLIENT hears it in WITHIN. PROCESS made the check: when that process of the jobs
/// service ends, the verdict comes no more. KIND is the runner's state now.
fn ended_check(
    client: &mut Client,
    name: &str,
    process: Option<Process>,
    kind: &str,
    within: Duration,
) -> villa::Result<()> {
    let end = eykt::clock::real_now() + within;
    loop {
        let left = end.saturating_duration_since(eykt::clock::real_now());
        let Some((event, data)) = client.event(left)? else {
            return Err(villa::Error::timeout(format!(
                "no canary verdict in {} s (its state is {kind})",
                within.as_secs()
            )));
        };
        if let Some(answer) = health_end(name, &event, &data) {
            return answer;
        }
        if moves_services(&event, &data)
            && let Some(process) = process
        {
            let mut ended = None;
            let mut wait = Wait::Until(eykt::clock::real_now() + CALL);
            client.still(process, &mut wait, &mut |event, data| {
                ended = ended.take().or_else(|| health_end(name, &event, &data));
            })?;
            if let Some(answer) = ended {
                return answer;
            }
        }
    }
}

/// What the event EVENT with DATA says of runner NAME's health check: none when it is another event or another runner's;
/// Ok on a pass; an error with the reason on a failure or an unknown.
fn health_end(name: &str, event: &str, data: &Value) -> Option<villa::Result<()>> {
    if event != "runners/health-ended" {
        return None;
    }
    let ended: runstav::methods::runners::HealthEnded =
        serde_json::from_value(data.clone()).ok()?;
    if ended.name != name {
        return None;
    }
    use runstav::methods::runners::HealthVerdict;
    Some(match ended.verdict {
        HealthVerdict::Pass => Ok(()),
        HealthVerdict::Fail => Err(villa::Error::invalid(ended.reason)),
        HealthVerdict::Unknown => Err(villa::Error::invalid(format!(
            "the check could not tell: {}",
            ended.reason
        ))),
    })
}

/// What the update reads of a hub's `status`, and no more: the hub that answers can be of a newer build than the program
/// that updates it, so a field that this build does not know is passed over.
#[derive(Clone, Debug, Deserialize)]
pub struct Answer {
    /// An answer that names no process is no status.
    #[serde(rename = "pid")]
    _pid: u64,
    runtime: Option<Ran>,
    store: Option<Opened>,
    #[serde(default)]
    busy: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct Ran {
    commit: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Opened {
    #[serde(default)]
    stores: Vec<StoreOutcome>,
}

/// The running hub, from what its `status` said and whether its lock stands free. The lock is the truth about a running
/// hub: an older hub answers a `status` this build cannot read (another shape, no `runtime`), and that is still a hub
/// that has to be stopped. Its commit is then unknown (empty) and no session is known to be busy.
pub fn hub_from(status: Option<Answer>, lock_free: bool) -> Option<HubNow> {
    if lock_free {
        return None;
    }
    let (commit, busy) = match status {
        Some(st) => (st.runtime.map(|r| r.commit).unwrap_or_default(), st.busy),
        None => (String::new(), Vec::new()),
    };
    Some(HubNow {
        commit,
        build_id: None,
        busy,
    })
}

/// What the new hub's opens of STORES did that PLAN did not say. A store that the plan showed as refused is none: the user
/// said yes to it (`streams.db` of a newer version, after a roll back).
fn surprises(plan: &StorePlan, stores: &[StoreOutcome]) -> Vec<String> {
    let planned = |s: &StoreOutcome, as_said: &dyn Fn(Act) -> bool| {
        plan.rows
            .iter()
            .any(|r| (r.file == s.file || s.file.ends_with(&r.file)) && as_said(r.act))
    };
    let refused = |a: Act| matches!(a, Act::RefusedNewer | Act::RefusedForeign);
    stores
        .iter()
        .filter(|s| match s.outcome.as_str() {
            "refused" => !planned(s, &refused),
            "rebuilt" => !planned(s, &|a| !a.warns()),
            _ => false,
        })
        .map(|s| format!("{} {}", s.file, s.outcome))
        .collect()
}

/// Why this binary cannot read the project file that the clean worktree CWD holds at COMMIT (`.drgnx/jobs.toml`): it is the
/// installed hub's, so it reads the file as the hub would. A stage that no job can run stops no install; the check of that
/// stage is refused, and `jobs pack lint` names it. Empty: the pack is read, or there is no clean worktree at COMMIT here or
/// no project file in it (the build step then says what is missing).
pub fn pack_errors_in(b: &saman::Blocking, cwd: &Path, commit: &str) -> villa::Result<Vec<String>> {
    let Some(top) = clean_worktree_at(b, cwd, commit) else {
        return Ok(vec![]);
    };
    let file = ".drgnx/jobs.toml";
    let path = top.join(file);
    if !eitri::fs::present(b, &path) {
        return Ok(vec![]);
    }
    let text = eitri::fs::read_to_string(b, &path)
        .map_err(|e| villa::Error::io(format!("{}: {e}", path.display())))?;
    let errs = vordr::jobs::load(&text, file).err().unwrap_or_default();
    Ok(errs.iter().map(ToString::to_string).collect())
}

/// The worktree that holds exactly COMMIT, found from CWD: CWD's repository top, when its HEAD is COMMIT and no file
/// differs from it. A hub older than the by-commit answer of `jobs green` freezes a worktree only, and a worktree
/// that holds exactly the commit says the same thing about it.
pub fn clean_worktree_at(b: &saman::Blocking, cwd: &Path, commit: &str) -> Option<PathBuf> {
    let git = |args: &[&str]| {
        stofn::git::git(
            b,
            cwd,
            stofn::git::As::Reader,
            args,
            None,
            Some(stofn::git::LOCAL),
            None,
        )
        .ok()
        .map(|out| String::from_utf8_lossy(&out).trim().to_string())
    };
    let top = git(&["rev-parse", "--show-toplevel"])?;
    let wanted = git(&["rev-parse", "--verify", &format!("{commit}^{{commit}}")])?;
    let head = git(&["rev-parse", "HEAD"])?;
    let changed = git(&["status", "--porcelain"])?;
    (wanted == head && changed.is_empty()).then(|| PathBuf::from(top))
}

/// The name of the pack stage that builds the hub and the runner bundle into one folder (`xtask/runner-bundle.sh
/// --install`): `update --commit C` runs it on the runners.
pub const BUILD_STAGE: &str = "install-bundle";

/// What the pack stage's check leaves: the folder the stage's `outputs` entry names, as `update --from` takes it.
pub const BUILD_OUTPUT: &str = "install-build";

/// The `jobs check` that builds COMMIT in the worktree TOP: its arguments, the folder it writes to (the product's own,
/// under STATE, never the folder the command runs in) and the build folder inside it.
#[derive(Debug, PartialEq, Eq)]
pub struct BuildCheck {
    pub args: Vec<String>,
    pub out: PathBuf,
    pub built: PathBuf,
}

/// The architectures whose bundle an install needs: the hub's own (HOST) first, then the architecture of every runner of
/// RUNNERS (`(os, arch)` as `runner list` says them) that takes the Linux bundle, each once, in the order they come. An
/// architecture the bundle is not built for (a Mac runner has no musl bundle) names no build.
pub fn bundle_arches(host: &str, runners: &[(String, String)]) -> Vec<String> {
    let norm = |a: &str| match a {
        "arm64" => "aarch64".to_string(),
        other => other.to_string(),
    };
    let mut out: Vec<String> = vec![];
    for arch in std::iter::once(norm(host)).chain(
        runners
            .iter()
            .filter(|(os, _)| os == "linux")
            .map(|(_, a)| norm(a)),
    ) {
        if matches!(arch.as_str(), "x86_64" | "aarch64") && !out.contains(&arch) {
            out.push(arch);
        }
    }
    out
}

/// [`BuildCheck`] of COMMIT in TOP, with the product's state folder STATE, building the bundles of ARCHES (the stage's
/// rows: the stage builds no other architecture).
pub fn build_check(top: &Path, commit: &str, state: &Path, arches: &[String]) -> BuildCheck {
    let out = state.join("build").join(commit);
    let tag: String = commit.chars().take(12).collect();
    BuildCheck {
        args: [
            "jobs".to_string(),
            "check".into(),
            top.to_string_lossy().into_owned(),
            format!("tag=install-{tag}"),
            "--out".into(),
            out.to_string_lossy().into_owned(),
            format!("{BUILD_STAGE}={}", arches.join(",")),
        ]
        .to_vec(),
        built: out.join(BUILD_STAGE).join(BUILD_OUTPUT),
        out,
    }
}

/// `update`: the exit code.
pub fn run(b: &saman::Blocking, env: &Env, args: &Args) -> i32 {
    let layout = Layout::new(&paths::data_dir(env));
    let host = RealHost::new(env, args.json);
    let (end, phases) = super::run_timed(b, &host, env, &layout, args);
    if args.json {
        let mut doc = match &end {
            UpdateEnd::Done { warnings } => json!({"ok": true, "warnings": warnings}),
            UpdateEnd::Refused { at, code, why } => {
                json!({"ok": false, "code": code, "at": format!("{at:?}"), "why": why})
            }
            UpdateEnd::RolledBack { why } => json!({"ok": false, "code": 6, "rolled_back": why}),
        };
        doc["phases"] = json!(phases);
        annall::out_line(&doc.to_string());
    } else {
        for r in &phases {
            annall::out_line(&format!("  phase {}", r.line()));
        }
        match &end {
            UpdateEnd::Refused { at, why, .. } => {
                annall::err_line(&format!("drgnx update: stopped at {at:?}: {why}"));
            }
            UpdateEnd::RolledBack { why } => {
                annall::err_line(&format!("drgnx update: rolled back: {why}"));
            }
            UpdateEnd::Done { .. } => {}
        }
    }
    end.code()
}

#[cfg(test)]
mod tests;
