//! The two shell-text rules of the agent hook (docs/guide/agents.md, "The hook"): the wait rule and the local-builds
//! rule. Each reads the command's words as the lexer of [`super::hook`] split them (quotes gone, comments gone, a run of
//! `;&|()` a word of its own), joined by single spaces, and answers what it found in the command, or none.
//!
//! - **wait:** a loop that sleeps (polling), a loop on `pgrep -f`, a `timeout N tail` re-run in rounds, a wait on a PID
//!   looked up by name, a check started detached, `sleep N` chained to a command and `watch`, the last two only in
//!   the foreground. The run itself as ONE background command, and the Monitor tool, are the ways to wait.
//! - **build:** a build, test or compiler run on a machine whose `agents.local-builds` is `deny`: cargo (but `cargo
//!   fmt` and `--version`), rustc and its tools, npm/pnpm/yarn installs and runs, go, make and its kin, cc, a local
//!   container. A command that forwards its work to another machine (`agents.remote-commands`, `ssh`) is allowed.
//!
//! Both are pure: policy comes in through the [`Context`] (settings), never from a literal path or tool name of one
//! project.

use std::sync::LazyLock;

use regex::Regex;

use super::hook::{Context, words};

/// CMD's words joined by single spaces; the raw text, newlines as spaces, when a quote is left open.
fn flat(cmd: &str) -> String {
    match words(cmd) {
        Some(w) => w.join(" "),
        None => cmd.replace('\n', " "),
    }
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern")
}

static PGREP_LOOP: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(while|until)\b[^|]*\bpgrep +-[a-z]*f"));
static SLEEP_LOOP: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(while|until|for)\b.*\bdo\b.*\bsleep +[0-9]"));
static TIMED_TAIL: LazyLock<Regex> =
    LazyLock::new(|| re(r"\btimeout +(-[a-zA-Z]+ +)*[0-9.]+[smh]? +tail\b"));
static PID_BY_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r#"tail +--pid[= ]*"?\$ *\( *(pgrep|pidof|ps)\b"#));
static DETACHED: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(\bnohup\b|\bsetsid\b|\bdisown\b|[^&]&[[:space:]]*(\)|$)|[^&>]&[[:space:]]*(echo|wait)\b)")
});
static SLEEP_CHAIN: LazyLock<Regex> =
    LazyLock::new(|| re(r"(^|[;&|(]|\bdo|\bthen) *sleep +[0-9.]+[smhd]? *(&&|;|\|\|)"));
static WATCH: LazyLock<Regex> =
    LazyLock::new(|| re(r"(^|[;&|(]) *watch( +-[a-zA-Z]+( +[0-9.]+)?)* "));

/// The file name of the first word of COMMAND_LINE (a setting's command, with its arguments).
fn program(command_line: &str) -> Option<String> {
    let first = command_line.split_whitespace().next()?;
    Some(first.rsplit('/').next().unwrap_or(first).to_owned())
}

/// The commands that run a check or a build elsewhere, by file name, `ssh` apart: the setting's list and the check
/// command's own program.
fn remote_names(cx: &Context) -> Vec<String> {
    let mut names: Vec<String> = cx
        .remote
        .iter()
        .map(|r| r.rsplit('/').next().unwrap_or(r).to_owned())
        .filter(|r| r != "ssh" && !r.is_empty())
        .collect();
    if let Some(p) = program(&cx.check_command)
        && !names.contains(&p)
        && p != "ssh"
    {
        names.push(p);
    }
    names
}

/// A regex over the names: each as a whole word, the dots plain.
fn names_regex(names: &[String]) -> Option<Regex> {
    if names.is_empty() {
        return None;
    }
    let alt: Vec<String> = names.iter().map(|n| regex::escape(n)).collect();
    Some(re(&format!(r"(^|[^A-Za-z0-9_.-])({})\b", alt.join("|"))))
}

/// Whether CMD runs one of the remote or check commands: what it writes is the check's, never an agent's edit.
pub fn runs_check(cmd: &str, cx: &Context) -> bool {
    names_regex(&remote_names(cx)).is_some_and(|r| r.is_match(&flat(cmd)))
}

/// What the wait rule found in CMD (BACKGROUND: the agent runs it in the background), or none.
pub fn wait(cmd: &str, background: bool, cx: &Context) -> Option<String> {
    let flat = flat(cmd);
    if PGREP_LOOP.is_match(&flat) {
        return Some(
            "a loop on pgrep -f matches its own shell's command line and never ends".into(),
        );
    }
    if SLEEP_LOOP.is_match(&flat) {
        return Some("a loop that sleeps (polling), in the foreground or the background".into());
    }
    if TIMED_TAIL.is_match(&flat) {
        return Some(
            "a time-boxed wait (timeout … tail, with --pid or -F) that is re-run until the run ends: polling by \
             another name"
                .into(),
        );
    }
    if PID_BY_NAME.is_match(&flat) {
        return Some(
            "a wait on a PID looked up by name (tail --pid=$(pgrep …)): it matches your own shell or nothing, \
             returns at once and you re-arm it in a loop"
                .into(),
        );
    }
    if names_regex(&remote_names(cx)).is_some_and(|r| r.is_match(&flat)) && DETACHED.is_match(&flat)
    {
        return Some(
            "a check or builder run started detached (nohup, setsid, disown or a trailing &), which leaves you \
             waiting on it by polling"
                .into(),
        );
    }
    if !background {
        if SLEEP_CHAIN.is_match(&flat) {
            return Some("sleep chained to a check (waiting by guesswork)".into());
        }
        if WATCH.is_match(&flat) {
            return Some("watch (a polling loop)".into());
        }
    }
    None
}

/// The start of a command in a line: after a separator, `then`, `do` or `$(`, past env words and prefixes.
const PRE: &str = r"(^|[;&|(`]|\bthen\b|\bdo\b|\$\() *((env|sudo|time|nice|nohup|timeout [0-9]+[smh]?|systemd-run [^;&|]*--) +)*([A-Za-z_][A-Za-z0-9_]*=[^ ]* +)*";

static LIGHT_CARGO: LazyLock<Regex> =
    LazyLock::new(|| re(r"\bcargo( +\+[^ ]+)? +(fmt|--version|-V)\b"));
static CARGO: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"{PRE}(cargo|cargo-nextest|~/\.cargo/bin/cargo)( +\+[^ ]+)? +([a-z-]+)"
    ))
});
static COMPILER: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"{PRE}(rustc|rust-analyzer|clippy-driver|cargo-clippy)\b"
    ))
});
static RUSTC_VERSION: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"{PRE}rustc +(-V|--version)\b")));
static NODE: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"{PRE}(npm|pnpm|yarn) +(i|install|ci|test|t|run|exec|build)\b|{PRE}npx +[^ ]*(jest|vitest|mocha|playwright +test|tsc)\b"
    ))
});
static NATIVE: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"{PRE}go +(build|test|install|run)\b|{PRE}(make|cmake|ninja|meson|bazel)\b|{PRE}(cc|gcc|g\+\+|clang|clang\+\+) +"
    ))
});
static CONTAINER: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"{PRE}(podman|docker) +(build|run|create|compose|start)\b"
    ))
});
static SSH: LazyLock<Regex> = LazyLock::new(|| re(r"(^|[;&|(]) *ssh "));

/// What the build rule found in CMD, or none: nothing when the machine allows builds, or when the command runs its
/// work elsewhere.
pub fn build(cmd: &str, cx: &Context) -> Option<String> {
    if !cx.local_builds_denied {
        return None;
    }
    let flat = flat(cmd);
    if SSH.is_match(&flat) || names_regex(&remote_names(cx)).is_some_and(|r| r.is_match(&flat)) {
        return None;
    }
    // the light cargo commands are taken out first, so `cargo fmt && cargo build` is still caught
    let rest = LIGHT_CARGO.replace_all(&flat, "LIGHT");
    if CARGO.is_match(&rest) {
        return Some("cargo on this machine".into());
    }
    if COMPILER.is_match(&flat) && !RUSTC_VERSION.is_match(&flat) {
        return Some("a Rust compiler or analyzer on this machine".into());
    }
    if NODE.is_match(&flat) {
        return Some("a Node install, build or test on this machine".into());
    }
    if NATIVE.is_match(&flat) {
        return Some("a native build on this machine".into());
    }
    if CONTAINER.is_match(&flat) {
        return Some("a local container on this machine".into());
    }
    None
}
