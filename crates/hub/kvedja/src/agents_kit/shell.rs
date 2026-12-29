//! The two shell-text rules of the agent hook (docs/guide/agents.md, "The hook"): the wait rule and the local-builds
//! rule. Each reads the command's words as the lexer of [`super::hook`] split them (quotes gone, comments gone, a run of
//! `;&|()` a word of its own), joined by single spaces, and answers what it found in the command, or none.
//!
//! - **wait:** a loop that sleeps (polling), a loop on `pgrep -f`, an `until` loop, a `while` loop that reads no
//!   stream, `read -t` as a timer, an interpreter's sleep or wait loop, a `timeout N tail` re-run in rounds, a wait on a
//!   PID looked up by name, a check started detached, `gh run watch` outside the Monitor tool, `sleep N` chained to a
//!   command and `watch`, the last two only in the foreground. Prose (a heredoc's body, a `-m` text) is not read. The
//!   run itself as ONE background command, and the Monitor tool, are the ways to wait.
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
static MESSAGE: LazyLock<Regex> = LazyLock::new(|| re(r#"\s-m\s+("(?:[^"\\]|\\.)*"|'[^']*')"#));
/// A loop's start: the line's, or after a separator, `then`, `do`, `else` or `sh -c`.
const LOOP_AT: &str = r"(^|[;&|({]|\bthen|\bdo|\belse|sh +-c +)\s*";
static UNTIL_LOOP: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"{LOOP_AT}until\s[^;]*;\s*do\b")));
static WHILE_LOOP: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"{LOOP_AT}while\s[^;]*;\s*do\b")));
static WHILE_READ: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\bwhile +(IFS=[^ ]* +)?read( +-[a-z]+)*( +-d +[^ ]+)?( +-[a-z]+)* +[A-Za-z_]")
});
static READ_TIMER: LazyLock<Regex> =
    LazyLock::new(|| re(r"(^|[;&|(]|\bdo|\bthen)\s*read +(-[a-zA-Z_]+ +)*-[a-zA-Z]*t *[0-9]"));
static INTERPRETER: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(python3?|perl|node|ruby)( +-[A-Za-z]+)* +-[ce]\b"));
static INTERPRETER_WAIT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(time\.sleep|asyncio\.sleep|Time::HiRes|\bsleep *\(|setTimeout|setInterval|select *\( *undef|until +-[esf] |while +not +os\.path)",
    )
});
static GH_WATCH: LazyLock<Regex> = LazyLock::new(|| re(r"\bgh +run +watch\b"));

/// How the agent runs a command: the wait rule differs for a background run and for the Monitor tool.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Via {
    Foreground,
    Background,
    Monitor,
}

/// CMD without its prose: each heredoc's body and each `-m` text (a commit message) gone. Prose says "while … do" or
/// "sleep 5" without running it; a loop inside `bash -c '…'` or `python3 -c '…'` is kept.
fn without_prose(cmd: &str) -> String {
    let cmd = MESSAGE.replace_all(cmd, " -m MSG");
    let mut out = String::with_capacity(cmd.len());
    let mut lines = cmd.split_inclusive('\n');
    while let Some(line) = lines.next() {
        out.push_str(line);
        let Some(delim) = heredoc_delimiter(line) else {
            continue;
        };
        // the body: every line up to the one that is the delimiter alone
        for body in lines.by_ref() {
            if body.trim() == delim {
                break;
            }
        }
    }
    out
}

/// The delimiter of the heredoc that LINE opens (`<<WORD`, `<<-WORD`, `<<'WORD'`, `<<"WORD"`), or none; a here-string
/// (`<<<`) opens none.
pub(super) fn heredoc_delimiter(line: &str) -> Option<String> {
    let mut rest = line;
    while let Some(at) = rest.find("<<") {
        let after = &rest[at + 2..];
        if let Some(more) = after.strip_prefix('<') {
            rest = more;
            continue;
        }
        let after = after.strip_prefix('-').unwrap_or(after).trim_start();
        let after = after.trim_start_matches(['\'', '"', '\\']);
        let word: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !word.is_empty() {
            return Some(word);
        }
        rest = after;
    }
    None
}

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

/// What the wait rule found in CMD, run VIA the foreground, the background or the Monitor tool, or none.
pub fn wait(cmd: &str, via: Via, cx: &Context) -> Option<String> {
    let flat = flat(&without_prose(cmd));
    let background = via == Via::Background;
    if PGREP_LOOP.is_match(&flat) {
        return Some(
            "a loop on pgrep -f matches its own shell's command line and never ends".into(),
        );
    }
    if SLEEP_LOOP.is_match(&flat) {
        return Some("a loop that sleeps (polling), in the foreground or the background".into());
    }
    if UNTIL_LOOP.is_match(&flat) {
        return Some(
            "an until loop (waiting for a file, a marker or a process, with or without a delay; a busy spin burns a \
             whole core)"
                .into(),
        );
    }
    if READ_TIMER.is_match(&flat) {
        return Some("read -t used as a timer (a sleep by another name)".into());
    }
    if INTERPRETER.is_match(&flat) && INTERPRETER_WAIT.is_match(&flat) {
        return Some(
            "an interpreter's sleep, timer or wait loop (python, perl, node): polling by another name".into(),
        );
    }
    if WHILE_LOOP.is_match(&flat) && !WHILE_READ.is_match(&flat) {
        return Some(
            "a while loop that doesn't read a stream (waiting on a condition, or a spin)".into(),
        );
    }
    if via != Via::Monitor && GH_WATCH.is_match(&flat) {
        return Some(
            "gh run watch outside a Monitor (it re-asks GitHub every few seconds until the run ends: polling)"
                .into(),
        );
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
