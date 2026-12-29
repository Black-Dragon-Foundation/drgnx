//! Running the commands that need no hub code: `run_client` runs every command `kvedja` owns and gives the others back
//! to the binary (`serve`, `status`, `doctor`, `restart`, the sandbox helpers, Hrafn's workers and the test-hooks mocks,
//! which need the hub's own crates). No trait object and no callback table: the binary matches what is left.

use crate::cli::Command;
use crate::{
    agents_cli, bridge, door_cli, embed_serve, eval, graph_cli, job_cli, jobs_cli, machines_cli,
    outside_cli, packs_cli, plugins_cli, recording_cli, runner_cli, search_cli, services_cli,
    settings_cli, setups_cli, stacks_cli, store_cli, supervise, transcripts_cli, trust_cli, update,
    version, workbench_cli,
};
use runstav::paths::Env;
use std::process::ExitCode;
use stofn::exit::Exit;

/// An exit status as the process's exit code.
fn code(c: i32) -> ExitCode {
    ExitCode::from(u8::try_from(c).unwrap_or(1))
}

/// Run COMMAND when `kvedja` owns it: its exit code. Any other command comes back untouched. BUILD_ID is the binary's
/// (`ratatoskr::version::BUILD_ID`): `version` and the update's manifest say it.
pub fn run_client(
    b2: &saman::Blocking,
    command: Command,
    build_id: &str,
) -> Result<ExitCode, Box<Command>> {
    let env = Env::process;
    Ok(match command {
        Command::Version { json: true } => {
            annall::out_line(&version::json(build_id).to_string());
            ExitCode::SUCCESS
        }
        Command::Version { json: false } => {
            annall::out_line(&version::text());
            ExitCode::SUCCESS
        }
        Command::VersionManifest { dir } => code(update::run_manifest(b2, &dir, build_id)),
        Command::VersionStamp {
            src,
            out,
            commit,
            build_id,
            checkout,
        } => code(crate::stamp::run(
            b2, &src, &out, &commit, &build_id, &checkout,
        )),
        // No runtime: the update drives the hub and the runners through the commands the user would type.
        Command::Update(args) => code(update::host::run(b2, &env(), &args)),
        Command::Methods { markdown: false } => {
            annall::out_text(&runstav::registry::methods_json_text());
            ExitCode::SUCCESS
        }
        Command::Methods { markdown: true } => {
            annall::out_text(&runstav::registry::markdown_table());
            ExitCode::SUCCESS
        }
        Command::Ensure { timeout } => code(supervise::ensure(b2, &env(), timeout)),
        Command::Stop { timeout } => code(supervise::stop(b2, &env(), timeout)),
        // No runtime, and never the hub's socket: a signal to the hub the lock names, then the file it writes.
        Command::DebugStacks => code(stacks_cli::run(b2, &env())),
        Command::DebugMemory { json } => code(crate::heap_cli::run(b2, &env(), json)),
        // No runtime: threads per started Chromium. It refuses to run outside the browser layer.
        Command::BrowserHost { args } => code(kanna::host_main(b2, args)),
        // Its own single-threaded runtime; it reads no environment variable but, outside, the data dir's.
        Command::McpBridge(args) => ExitCode::from(bridge::main(b2, args)),
        // No runtime: a blocking client of the running hub (started first when none runs).
        Command::Graph(g) => code(graph_cli::run(b2, &env(), g)),
        // The same: one call to the running hub.
        Command::Outside(o) => code(outside_cli::run(b2, &env(), o)),
        // The same: one call to the running hub.
        Command::Workbench(w) => code(workbench_cli::run(b2, &env(), w)),
        // A blocking client too; the hook never starts a hub.
        Command::Agents(a) => code(agents_cli::run(b2, &env(), a)),
        Command::Setups(s) => code(setups_cli::run(b2, &env(), s)),
        Command::Settings(s) => code(settings_cli::run(b2, &env(), s)),
        Command::Trust(t) => code(trust_cli::run(b2, &env(), t)),
        Command::Transcripts(t) => code(transcripts_cli::run(b2, &env(), t)),
        Command::Servers(s) => code(crate::servers_cli::run(b2, &env(), s)),
        Command::Door(d) => code(door_cli::run(b2, &env(), d)),
        // Its own current-thread runtime for the download; never started but by this command.
        Command::Browser(b) => code(kanna::run(b2, &env(), b, || {
            crate::client::hub_browser(b2, &env(), std::time::Duration::from_secs(8))
        })),
        // No runtime either: the job commands are one call each to the running hub.
        Command::Job(j) => code(job_cli::run(b2, &env(), j)),
        Command::Jobs(j) => code(jobs_cli::run(b2, &env(), j)),
        Command::Machines(m) => code(machines_cli::run(b2, &env(), &m)),
        Command::Runner(r) => code(runner_cli::run(b2, &env(), r)),
        Command::Packs(p) => code(packs_cli::run(b2, p)),
        Command::Plugins(p) => code(plugins_cli::run(b2, &env(), p)),
        Command::Services(s) => code(services_cli::run(b2, &env(), s)),
        // Hrafn from a terminal.
        Command::Search(s) => code(search_cli::run(b2, &env(), s)),
        // The vector server lives in the hub: one call to it.
        Command::Embed(c) => code(embed_serve::run(b2, &env(), c)),
        // No hub, no runtime: the lint reads files.
        Command::Recording(r) => code(recording_cli::run(b2, &r)),
        // No hub either: the file's one writer must not run, and the command backs the file up first.
        Command::Store(s) => code(store_cli::run(b2, &env(), s)),
        // No hub to reach for `tasks` and `report`; `claude --live` drives a running hub through a client.
        Command::Eval(args) => match eval::run(b2, &env(), args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                annall::err_line(&format!("drgnx: {e}"));
                ExitCode::from(Exit::Usage as u8)
            }
        },
        other => return Err(Box::new(other)),
    })
}
