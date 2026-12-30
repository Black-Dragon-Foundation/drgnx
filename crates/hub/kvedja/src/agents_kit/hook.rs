//! The search-and-edit rule for one shell command (docs/guide/agents.md, "The hook").
//!
//! Refuse a command only when a strictly better tool exists, and name the exact call:
//! - a definition found by grep (`fn X`, `struct X`, `a|b`): the `symbols` call that answers it;
//! - a body read through grep context (`-A`/`-B`/`-C`): `symbols` or `outline`, then Read;
//! - a regex search over files the hub serves: `search`;
//! - a markdown file's headings by grep: `outline`;
//! - a served file read through a pipe, sed/awk/perl on one, a heredoc written into one: Read, Edit, Write;
//! - exact strings and names stay allowed over docs, kb and plans: that is grep's job there;
//! - a name or an exact string grepped over code (`deny-name`): the `search` call that answers the same question, its
//!   arguments filled in. A list or a count (`-c`, `-l`) is refused only when there is such a call: with a flag, a
//!   path or a pattern that the search has no same form for, it goes through, and a refusal of lines then says so.
//!   `-L`, `-v` and a count of every line stay grep's;
//! - a wait by sleep loop and a build on a machine that lets none (`deny-wait`, `deny-build`, [`super::shell`]).
//!
//! The command is parsed once and every rule judges it; the refusal of the highest rank wins and the verdict names every
//! rule that fired ([`Verdict::fired`]). `agents.hook-search = "relaxed"` lets the search refusals through, named.
//!
//! Only files under a root the hub serves count (its registered projects and their git worktrees); the exempt
//! patterns (`agents.hook-exempt`) and anything else are allowed. A path the hook cannot know (`$VAR`) is allowed.
//!
//! The command is split as a POSIX shell lexer does (quotes, `\` escapes, `#` comments, `;&|()` runs as separators);
//! a quote left open is `allow-unparsed`.

use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

/// A root the hub serves and the MCP server an agent asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Served {
    pub root: PathBuf,
    /// The MCP server's name (`drgnx-search`, `drgnx-code`).
    pub server: String,
    /// ROOT is a git worktree of the server's repository: a call about it passes `worktree`.
    pub worktree: bool,
}

/// The paths a hook allows whatever the command does with them: globs over absolute paths (`agents.hook-exempt`).
#[derive(Clone, Debug, Default)]
pub struct Exempt {
    globs: Vec<String>,
    res: Vec<Regex>,
}

impl Exempt {
    /// The shipped default (`settings/defaults.toml`): the agent's scratch, git's own folder, logs and task output.
    /// (A path outside every served root is allowed anyway, so `/tmp` needs no entry.)
    pub fn defaults() -> Vec<String> {
        hattr::defaults().values.agents_hook_exempt.clone()
    }

    /// GLOBS as the setting holds them: a glob with no `/` matches a file or folder name at any depth, one starting
    /// with `/` an absolute path, any other a path's tail; `*` is any run within a name, `**` any run of names. A
    /// folder that matches covers everything in it.
    pub fn new(globs: &[String]) -> villa::Result<Exempt> {
        let res = globs
            .iter()
            .map(|g| {
                let (anchor, body) = match g.strip_prefix('/') {
                    Some(rest) => ("^/", rest),
                    None => ("(^|/)", g.as_str()),
                };
                Regex::new(&format!("{anchor}{}(/.*)?$", glob_regex(body))).map_err(|e| {
                    villa::Error::invalid(format!("the exempt pattern `{g}` does not read"))
                        .with_detail(e.to_string())
                })
            })
            .collect::<villa::Result<Vec<Regex>>>()?;
        Ok(Exempt {
            globs: globs.to_vec(),
            res,
        })
    }

    pub fn matches(&self, path: &Path) -> bool {
        let p = path.to_string_lossy();
        self.res.iter().any(|r| r.is_match(&p))
    }

    pub fn globs(&self) -> &[String] {
        &self.globs
    }
}

/// A glob's text as a regex: `**` any run, `*` a run within a name, `?` one character of a name, the rest plain.
fn glob_regex(g: &str) -> String {
    let mut out = String::new();
    let mut chars = g.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                out.push_str(".*");
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            c => out.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    out
}

/// What the hook knows when it judges a command.
#[derive(Clone, Debug, Default)]
pub struct Context {
    /// The home `~` stands for.
    pub home: PathBuf,
    /// The roots the hub serves and their git worktrees, each with its MCP server.
    pub served: Vec<Served>,
    pub exempt: Exempt,
    /// Files under a served root that Hrafn does not hold (git ignores them, they hold a secret, they are binary): the
    /// search rules leave them alone. The hook asks the hub before a refusal and fills this in ([`command_files`]).
    pub unheld: Vec<String>,
    /// The folders among the files of a refused grep: the call in its place says so in its globs.
    pub dirs: Vec<String>,
    /// The `worktree` and the path that `change` takes for the file of an edit refusal, as the hub named them; none:
    /// the path below the served root.
    pub writes: Option<(Option<String>, String)>,
    /// `change` does not answer for the file of a refused write: the edit hook lets the agent's own tools write it, so
    /// the refusal names them.
    pub edit_free: bool,
    /// The record's mirror that a refused read names: the refusal then names the tools of the record.
    pub mirror: Option<String>,
    /// How the agent names an MCP tool: `claude` (`mcp__S__T`) or `opencode` (`S_T`).
    pub kind: String,
    /// `agents.hook-search` is `relaxed`: the search verdicts allow (and the log says so); the edit ones still refuse.
    pub search_relaxed: bool,
    /// `agents.local-builds` is `deny`: a build, test or compiler run in the shell is refused.
    pub local_builds_denied: bool,
    /// `agents.check-command`: the project's check command, as a refusal names it (empty: none).
    pub check_command: String,
    /// `agents.remote-commands`: the commands (by file name) that run their work on another machine.
    pub remote: Vec<String>,
}

impl Context {
    /// The served root that holds P most closely.
    pub fn root_of(&self, p: &str) -> Option<&Served> {
        let p = Path::new(p);
        self.served
            .iter()
            .filter(|s| p.starts_with(&s.root))
            .max_by_key(|s| s.root.as_os_str().len())
    }

    /// Whether S holds code: a root inside the project does, and so does the project's own folder when the hub serves
    /// no root inside it.
    fn holds_code(&self, s: &Served) -> bool {
        s.server != "drgnx-search" || self.served.iter().all(|x| x.server == "drgnx-search")
    }

    /// A file the rule is about: under a served root, not exempt, and one Hrafn holds (not in [`Context::unheld`]).
    fn guarded(&self, p: &str) -> bool {
        self.root_of(p).is_some()
            && !self.exempt.matches(Path::new(p))
            && !self.unheld.iter().any(|u| u == p)
    }

    /// P as an absolute path from D (`~` is the home; `.` and `..` folded, as the shell's `cd` does).
    pub fn norm(&self, d: &str, p: &str) -> String {
        let p = if p == "~" {
            self.home.display().to_string()
        } else if let Some(rest) = p.strip_prefix("~/") {
            self.home.join(rest).display().to_string()
        } else {
            p.to_owned()
        };
        let joined = Path::new(d).join(&p);
        let mut out = PathBuf::from("/");
        for c in joined.components() {
            match c {
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(n) => out.push(n),
                _ => {}
            }
        }
        out.display().to_string()
    }
}

/// The hook's verdict on one command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    /// `allow`, `allow-literal`, `allow-unknown`, `allow-unparsed`, `relaxed-RULE` (a search refusal the setting
    /// relaxed), or a refusal: `deny-def`, `deny-body`, `deny-regex`, `deny-name`, `deny-headings`, `deny-pipe`,
    /// `deny-read`, `deny-read-file` (the native Read tool), `deny-edit`, `deny-heredoc`, `deny-wait`, `deny-build`, `deny-mirror`.
    pub rule: String,
    /// The names a definition lookup asked for, or the exact strings a name search asked for.
    pub names: Vec<String>,
    /// The files it was about.
    pub paths: Vec<PathBuf>,
    /// What a wait or build refusal found in the command.
    pub why: String,
    /// Every rule that fired on the command, the winner first (refusals by rank, then the relaxed ones).
    pub fired: Vec<String>,
    /// The options of a refused grep that the call in its place keeps.
    pub ask: GrepAsk,
    /// The arguments of the `search` call that asks the same as a refused grep; empty: there is none.
    pub call: Vec<(&'static str, String)>,
}

/// The options of a grep that the `search` call in its place keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GrepAsk {
    /// `count` (`-c`) or `files` (`-l`); none: the lines.
    pub answer: Option<&'static str>,
    /// `-i`.
    pub ignore_case: bool,
    /// `-w`.
    pub word: bool,
}

impl Verdict {
    pub fn denies(&self) -> bool {
        self.rule.starts_with("deny")
    }

    pub fn of(rule: &str) -> Verdict {
        Verdict {
            rule: rule.into(),
            ..Verdict::default()
        }
    }

    fn about(rule: &str, paths: &[String]) -> Verdict {
        Verdict {
            rule: rule.into(),
            paths: paths.iter().map(PathBuf::from).collect(),
            ..Verdict::default()
        }
    }

    /// A refusal that says what it found in the command (`deny-wait`, `deny-build`).
    pub fn because(rule: &str, why: &str) -> Verdict {
        Verdict {
            rule: rule.into(),
            why: why.into(),
            ..Verdict::default()
        }
    }

    /// A refusal of a file edit (`deny-mirror`): the path it was about.
    pub fn of_path(rule: &str, path: &Path) -> Verdict {
        Verdict {
            rule: rule.into(),
            paths: vec![path.to_path_buf()],
            ..Verdict::default()
        }
    }
}

/// The MCP servers of PROJECT and the ROOTS the hub serves: the project's own folder is `drgnx-search`; a root inside
/// it is `drgnx-code`, or `drgnx-code-NAME` (its folder's name) when there are several; a root outside it is none of
/// this project's. A root the hub lists twice (an index store per embedding fingerprint) is one repository.
pub fn served(project: &Path, roots: &[PathBuf]) -> Vec<Served> {
    let mut out = vec![Served {
        root: project.to_path_buf(),
        server: "drgnx-search".into(),
        worktree: false,
    }];
    let inner: std::collections::BTreeSet<&PathBuf> = roots
        .iter()
        .filter(|r| r.as_path() != project && r.starts_with(project))
        .collect();
    for r in &inner {
        let server = if inner.len() == 1 {
            "drgnx-code".to_owned()
        } else {
            let name = r
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!("drgnx-code-{name}")
        };
        out.push(Served {
            root: r.to_path_buf(),
            server,
            worktree: false,
        });
    }
    out
}

/// The git worktrees of ROOT (read from its common git folder; none for a folder that is no repository).
pub fn worktrees_of(b: &saman::Blocking, root: &Path) -> Vec<PathBuf> {
    let dot = root.join(".git");
    let common = if eitri::fs::is_dir(b, &dot) {
        dot
    } else {
        // a linked worktree: `.git` names its folder in the common one, whose `commondir` leads back
        let Some(own) = eitri::fs::read_to_string(b, &dot).ok().and_then(|t| {
            t.trim()
                .strip_prefix("gitdir:")
                .map(|g| root.join(g.trim()))
        }) else {
            return Vec::new();
        };
        match eitri::fs::read_to_string(b, own.join("commondir")) {
            Ok(c) => own.join(c.trim()),
            Err(_) => return Vec::new(),
        }
    };
    let Ok(entries) = eitri::fs::read_dir(b, common.join("worktrees")) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|e| eitri::fs::read_to_string(b, e.path().join("gitdir")).ok())
        .filter_map(|g| Path::new(g.trim()).parent().map(Path::to_path_buf))
        .collect();
    out.sort();
    out
}

// ---------------------------------------------------------------- the shell's words

const PUNCT: &str = ";&|()";

/// CMD's words as a POSIX shell lexer splits them; a run of `;&|()` is a word of its own. None when a quote or an
/// escape is left open.
pub(super) fn words(cmd: &str) -> Option<Vec<String>> {
    #[derive(PartialEq, Clone, Copy)]
    enum St {
        Space,
        Word,
        Punct,
        Quote(char),
        Escape(char),
    }
    let mut out = Vec::new();
    let mut tok = String::new();
    let mut quoted = false;
    let mut st = St::Space;
    let mut chars = cmd.chars().peekable();
    let end = |tok: &mut String, quoted: &mut bool, out: &mut Vec<String>| {
        if !tok.is_empty() || *quoted {
            out.push(std::mem::take(tok));
        }
        *quoted = false;
    };
    let space = |c: char| matches!(c, ' ' | '\t' | '\r' | '\n');
    while let Some(&c) = chars.peek() {
        match st {
            St::Space | St::Word | St::Punct if c == '#' => {
                // a comment runs to the end of the line
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
                end(&mut tok, &mut quoted, &mut out);
                st = St::Space;
                continue;
            }
            St::Space => {
                if space(c) {
                } else if c == '\\' {
                    st = St::Escape('a');
                } else if PUNCT.contains(c) {
                    tok.push(c);
                    st = St::Punct;
                } else if c == '\'' || c == '"' {
                    st = St::Quote(c);
                } else {
                    tok.push(c);
                    st = St::Word;
                }
            }
            St::Word => {
                if space(c) {
                    end(&mut tok, &mut quoted, &mut out);
                    st = St::Space;
                } else if c == '\'' || c == '"' {
                    st = St::Quote(c);
                } else if c == '\\' {
                    st = St::Escape('a');
                } else if PUNCT.contains(c) {
                    end(&mut tok, &mut quoted, &mut out);
                    st = St::Space;
                    continue;
                } else {
                    tok.push(c);
                }
            }
            St::Punct => {
                if PUNCT.contains(c) {
                    tok.push(c);
                } else {
                    end(&mut tok, &mut quoted, &mut out);
                    st = St::Space;
                    continue;
                }
            }
            St::Quote(q) => {
                quoted = true;
                if c == q {
                    st = St::Word;
                } else if c == '\\' && q == '"' {
                    st = St::Escape(q);
                } else {
                    tok.push(c);
                }
            }
            St::Escape(from) => {
                // inside double quotes a backslash escapes only `"` and itself
                if from == '"' && c != '"' && c != '\\' {
                    tok.push('\\');
                }
                tok.push(c);
                st = if from == 'a' {
                    St::Word
                } else {
                    St::Quote(from)
                };
            }
        }
        chars.next();
    }
    match st {
        St::Quote(_) | St::Escape(_) => None,
        _ => {
            end(&mut tok, &mut quoted, &mut out);
            Some(out)
        }
    }
}

/// One command of a line: its words, the folder it runs in, and whether it reads the pipe before it.
struct Segment {
    argv: Vec<String>,
    dir: String,
    piped: bool,
}

/// Every command of CMD; a `cd DIR` is followed.
fn segments(cmd: &str, cwd: &str, cx: &Context) -> Option<Vec<Segment>> {
    let mut d = cwd.to_owned();
    let mut cur: Vec<String> = Vec::new();
    let mut out = Vec::new();
    let mut piped = false;
    let mut close = |cur: &mut Vec<String>, d: &mut String, piped: bool| {
        if cur.len() >= 2 && cur[0] == "cd" {
            *d = cx.norm(d, &cur[1]);
        } else if !cur.is_empty() {
            let argv = strip_env(std::mem::take(cur));
            if !argv.is_empty() {
                out.push(Segment {
                    argv,
                    dir: d.clone(),
                    piped,
                });
            }
        }
        cur.clear();
    };
    for w in words(cmd)? {
        if !w.is_empty() && w.chars().all(|c| PUNCT.contains(c)) {
            close(&mut cur, &mut d, piped);
            piped = w == "|" || w == "|&";
            continue;
        }
        cur.push(w);
    }
    close(&mut cur, &mut d, piped);
    Some(out)
}

static ASSIGN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*=[^\n]*$").expect("a fixed pattern"));

static REDIRECTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]*(>>?|<|>&|&>)\S*$").expect("a fixed pattern"));

/// ARGV without its leading `NAME=value` words and its redirections (`2>/dev/null`, `>out`, `<in`): none of them is a
/// file the command reads or searches.
fn strip_env(argv: Vec<String>) -> Vec<String> {
    let skip = argv.iter().take_while(|a| ASSIGN.is_match(a)).count();
    argv.into_iter()
        .skip(skip)
        .filter(|a| !REDIRECTION.is_match(a))
        .collect()
}

/// A path the hook cannot know: it names a variable or a command's output.
fn unknown(p: &str) -> bool {
    p.contains('$') || p.contains('`')
}

// ---------------------------------------------------------------- grep

#[derive(Clone, Copy, PartialEq)]
enum Dialect {
    Basic,
    Extended,
    /// rg's and the native Grep's: the search's own engine.
    Rust,
    /// `-P`.
    Perl,
    Fixed,
}

struct Grep {
    pats: Vec<String>,
    dialect: Dialect,
    paths: Vec<String>,
    context: bool,
    from_file: bool,
    ask: GrepAsk,
    /// The grep asks what no `code` call answers: the files without a match (`-L`), the lines without one (`-v`).
    no_call: bool,
    /// A flag, a revision or a pathspec that the `search` call has no same form for.
    unsame: bool,
}

/// The options of grep, rg and git grep that take the next word.
const TAKES: &[&str] = &[
    "-e",
    "-f",
    "-m",
    "-A",
    "-B",
    "-C",
    "-d",
    "-D",
    "-g",
    "-t",
    "-T",
    "--include",
    "--exclude",
    "--exclude-dir",
    "--type",
    "--glob",
    "--max-count",
    "--regexp",
    "--file",
    "--after-context",
    "--before-context",
    "--context",
];

static SHORT_CONTEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(-[ABC][0-9]+|--(after-|before-)?context=[0-9]+)$").expect("a fixed pattern")
});
static SHORT_COUNT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-[ABCm][0-9]*$").expect("a fixed pattern"));
/// A word of `git grep` that names a revision, not a path.
static GIT_REV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^((HEAD|main|master|origin/[\w./-]+|rel/\d[\w.]*|[0-9a-f]{7,40})([~^]\d*)*|[\w./-]+([~^]\d*)+|.*@\{.*)$")
        .expect("a fixed pattern")
});

/// The options that change nothing of what a grep asks, or that the call in its place keeps.
const SAME_LONG: &[&str] = &[
    "--count",
    "--files-with-matches",
    "--files-without-match",
    "--invert-match",
    "--ignore-case",
    "--word-regexp",
    "--fixed-strings",
    "--extended-regexp",
    "--perl-regexp",
    "--line-number",
    "--recursive",
    "--dereference-recursive",
    "--with-filename",
    "--no-filename",
    "--no-messages",
    "--heading",
    "--no-heading",
    "--line-buffered",
    "--color",
    "--colour",
    "--regexp",
    "--context",
    "--after-context",
    "--before-context",
];
const SAME_SHORT: &str = "nHhrRiwFEGPclsILvea";

/// The folder `git -C DIR …` runs in.
fn git_dir(pre: &[String], d: &str, cx: &Context) -> String {
    match pre.iter().position(|a| a == "-C") {
        Some(i) if i + 1 < pre.len() => cx.norm(d, &pre[i + 1]),
        _ => d.to_owned(),
    }
}

/// A grep, rg or git grep command (also after `xargs`), or none.
fn parse_grep(argv: &[String], d: &str, cx: &Context) -> Option<Grep> {
    let mut a = argv;
    let mut d = d.to_owned();
    if a[0] == "xargs" {
        a = &a[1..];
        while a.first().is_some_and(|w| w.starts_with('-')) {
            a = &a[1..];
        }
        a.first()?;
    }
    let tool = a[0].as_str();
    let (mut dialect, mut rec);
    if tool == "git" {
        let at = a.iter().position(|w| w == "grep")?;
        d = git_dir(&a[..at], &d, cx);
        a = &a[at + 1..];
        dialect = Dialect::Basic;
        rec = true;
    } else if ["grep", "egrep", "fgrep", "rg"].contains(&tool) {
        dialect = match tool {
            "egrep" => Dialect::Extended,
            "rg" => Dialect::Rust,
            "fgrep" => Dialect::Fixed,
            _ => Dialect::Basic,
        };
        rec = tool == "rg";
        a = &a[1..];
    } else {
        return None;
    }
    let (mut pats, mut rest) = (Vec::new(), Vec::new());
    let (mut from_file, mut context, mut no_call) = (false, false, false);
    // `git grep` takes revisions and pathspecs; a flag the hook does not know may change what is asked
    let (mut unsame, mut dashes) = (false, None);
    let mut ask = GrepAsk::default();
    let mut i = 0;
    while i < a.len() {
        let t = a[i].as_str();
        if t == "--" {
            dashes = Some(rest.len());
            rest.extend(a[i + 1..].iter().cloned());
            break;
        }
        if t.starts_with('-') && t != "-" {
            let short = !t.starts_with("--") && !SHORT_COUNT.is_match(t);
            let has = |c: char| short && t[1..].contains(c);
            if t == "--count" || has('c') {
                ask.answer = Some("count");
            }
            if t == "--files-with-matches" || has('l') {
                ask.answer = Some("files");
            }
            ask.ignore_case = ask.ignore_case || t == "--ignore-case" || has('i');
            ask.word = ask.word || t == "--word-regexp" || has('w');
            no_call = no_call
                || t == "--files-without-match"
                || t == "--invert-match"
                || has('L')
                || has('v');
            unsame = unsame
                || !(SHORT_CONTEXT.is_match(t)
                    || if t.starts_with("--") {
                        let name = t.split('=').next().unwrap_or(t);
                        SAME_LONG.contains(&name)
                    } else if SHORT_COUNT.is_match(t) {
                        !t.starts_with("-m")
                    } else {
                        t[1..].chars().all(|c| SAME_SHORT.contains(c))
                    });
            if (t == "-e" || t == "--regexp") && i + 1 < a.len() {
                pats.push(a[i + 1].clone());
                i += 2;
                continue;
            }
            if let Some(p) = t.strip_prefix("--regexp=") {
                pats.push(p.to_owned());
            }
            if t == "-f" || t == "--file" || t.starts_with("--file=") {
                from_file = true;
            }
            if [
                "-A",
                "-B",
                "-C",
                "--after-context",
                "--before-context",
                "--context",
            ]
            .contains(&t)
                && i + 1 < a.len()
            {
                context = context || a[i + 1] != "0";
            }
            if SHORT_CONTEXT.is_match(t) {
                context = context || !["=0", "A0", "B0", "C0"].iter().any(|z| t.ends_with(z));
            }
            if !t.starts_with("--") {
                let flags = &t[1..];
                if flags.contains('F') {
                    dialect = Dialect::Fixed;
                } else if flags.contains('P') {
                    dialect = Dialect::Perl;
                } else if flags.contains('E') && dialect != Dialect::Rust {
                    dialect = Dialect::Extended;
                }
                if flags.contains('r') || flags.contains('R') {
                    rec = true;
                }
            } else if t == "--fixed-strings" {
                dialect = Dialect::Fixed;
            } else if t == "--perl-regexp" {
                dialect = Dialect::Perl;
            } else if t == "--extended-regexp" {
                dialect = Dialect::Extended;
            } else if t == "--recursive" || t == "--dereference-recursive" {
                rec = true;
            }
            if TAKES.contains(&t) {
                i += 1;
            }
            i += 1;
            continue;
        }
        rest.push(t.to_owned());
        i += 1;
    }
    if pats.is_empty() && !from_file && !rest.is_empty() {
        pats.push(rest.remove(0));
        dashes = dashes.map(|n| n.saturating_sub(1));
    }
    if tool == "git" {
        let revs = dashes.unwrap_or(rest.len());
        let mut at = 0;
        rest.retain(|r| {
            let other = r.starts_with(':') || (at < revs && GIT_REV.is_match(r));
            at += 1;
            unsame = unsame || other;
            !other
        });
    }
    let mut paths: Vec<String> = rest.iter().map(|p| cx.norm(&d, p)).collect();
    if paths.is_empty() && rec {
        paths.push(d);
    }
    Some(Grep {
        pats,
        dialect,
        paths,
        context,
        from_file,
        ask,
        no_call,
        unsame,
    })
}

/// A pattern's alternatives: `\|` in a basic regex, an unescaped `|` in an extended one.
fn alternatives(p: &str, dialect: Dialect) -> Vec<String> {
    match dialect {
        Dialect::Fixed => vec![p.to_owned()],
        Dialect::Basic => p.split("\\|").map(str::to_owned).collect(),
        Dialect::Extended | Dialect::Rust | Dialect::Perl => {
            let (mut out, mut cur, mut prev) = (Vec::new(), String::new(), None);
            for c in p.chars() {
                if c == '|' && prev != Some('\\') {
                    out.push(std::mem::take(&mut cur));
                } else {
                    cur.push(c);
                }
                prev = Some(c);
            }
            out.push(cur);
            out
        }
    }
}

static CLASS_ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\[A-Za-z<>]").expect("a fixed pattern"));

/// ALT has no regex meaning beyond its text: an escaped punctuation mark, a dot inside a name (`runners.image`, no
/// quantifier after it) and a leading `^` / trailing `$` count as plain; `\b`, `\w`, classes and quantifiers are regex.
fn literal(alt: &str, dialect: Dialect) -> bool {
    if dialect == Dialect::Fixed {
        return true;
    }
    if CLASS_ESCAPE.is_match(alt) {
        return false;
    }
    // drop each escaped character
    let mut s = String::new();
    let mut it = alt.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('\n') => s.push_str("\\\n"),
                Some(_) => {}
                None => s.push('\\'),
            }
        } else {
            s.push(c);
        }
    }
    // drop each dot no quantifier follows
    let cs: Vec<char> = s.chars().collect();
    let mut s: String = cs
        .iter()
        .enumerate()
        .filter(|&(i, &c)| c != '.' || cs.get(i + 1).is_some_and(|n| "*+?{".contains(*n)))
        .map(|(_, &c)| c)
        .collect();
    if s.starts_with('^') {
        s.remove(0);
    }
    if s.ends_with('$') {
        s.pop();
    }
    let metas = match dialect {
        Dialect::Basic => ".*[]^$",
        _ => ".*[]^$()+?{}",
    };
    !s.chars().any(|c| metas.contains(c))
}

static DEF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|[\s^(|])(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(fn|struct|enum|impl|trait|mod|const|static|type|union|macro_rules!)\s+(?:<[^>]*>\s*)?(\([A-Za-z0-9_|]+\)|[A-Za-z_][A-Za-z0-9_]*)",
    )
    .expect("a fixed pattern")
});
static IDENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_]*").expect("a fixed pattern"));

/// The names the patterns look up as definitions (`fn X`, `struct (A|B)`, `fn a\|fn b`), in order, each once.
fn def_names(pats: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for p in pats {
        for m in DEF.captures_iter(p) {
            let group = m[2].replace("\\|", "|");
            for n in IDENT.find_iter(&group) {
                if !names.iter().any(|x| x == n.as_str()) {
                    names.push(n.as_str().to_owned());
                }
            }
        }
    }
    names
}

/// P lists headings: after a leading `^` it is `#`s and then only the pattern's own syntax for "any heading" (spaces,
/// counts like `{1,3}`, `\+`, `.*`). A pattern with a word in it looks for one heading: an exact string.
fn heading_listing(p: &str) -> bool {
    let p = p.trim_start_matches('^');
    p.starts_with('#')
        && p.chars()
            .all(|c| "# \t{},0123456789+*.\\s$()|?".contains(c))
}

fn judge_grep(g: &Grep, cx: &Context) -> Verdict {
    if g.paths.is_empty() || !g.paths.iter().any(|p| cx.guarded(p)) {
        return Verdict::of("allow");
    }
    if g.paths.iter().any(|p| unknown(p)) {
        return Verdict::of("allow-unknown");
    }
    if g.paths.iter().all(|p| p.ends_with(".md"))
        && !g.pats.is_empty()
        && g.pats.iter().all(|p| heading_listing(p))
    {
        return Verdict::about("deny-headings", &g.paths);
    }
    let names = if g.dialect == Dialect::Fixed {
        Vec::new()
    } else {
        def_names(&g.pats)
    };
    if !names.is_empty() {
        return Verdict {
            names,
            ..Verdict::about("deny-def", &g.paths)
        };
    }
    if g.context {
        return Verdict::about("deny-body", &g.paths);
    }
    let listing = g.ask.answer.is_some();
    if g.from_file || g.pats.is_empty() {
        return if listing {
            Verdict::of("allow-literal")
        } else {
            Verdict::about("deny-regex", &g.paths)
        };
    }
    let plain = g.pats.iter().all(|p| {
        alternatives(p, g.dialect)
            .iter()
            .all(|alt| literal(alt, g.dialect))
    });
    let code = |p: &String| {
        cx.guarded(p) && !p.ends_with(".md") && cx.root_of(p).is_some_and(|s| cx.holds_code(s))
    };
    let over_code = g.paths.iter().any(code);
    // what no `code` call answers stays grep's: the files or lines without a match, a count of every line, and an
    // exact string in docs, kb and plans
    let every_line = g.pats.iter().all(|p| p.chars().count() < 2);
    if g.no_call || (plain && (!over_code || (every_line && listing))) {
        return Verdict::of("allow-literal");
    }
    let call = if over_code { same_call(g, cx) } else { None };
    // a list or a count that no call asks the same way goes through; lines are refused, with the way on
    if call.is_none() && listing {
        return Verdict::of("allow-literal");
    }
    let (rule, names) = if plain {
        let names = g
            .pats
            .iter()
            .flat_map(|p| alternatives(p, g.dialect))
            .collect();
        ("deny-name", names)
    } else {
        ("deny-regex", Vec::new())
    };
    Verdict {
        names,
        ask: g.ask,
        call: call.unwrap_or_default(),
        ..Verdict::about(rule, &g.paths)
    }
}

// ---------------------------------------------------------------- the other rules

const READERS: &[&str] = &["cat", "tac", "nl", "head", "tail", "less", "more", "bat"];
const FILTERS: &[&str] = &[
    "grep", "egrep", "fgrep", "rg", "sed", "awk", "gawk", "perl", "head", "tail", "cut",
];
const TEXT_TOOLS: &[&str] = &["sed", "awk", "gawk", "perl"];

/// The files a reader at the head of a pipe reads: `cat`/`head`/`tail FILE`, `git show|cat-file REV:PATH`.
fn reader_files(a: &[String], d: &str, cx: &Context) -> Vec<String> {
    if a[0] == "git" {
        let Some(at) = a.iter().position(|w| w == "show" || w == "cat-file") else {
            return Vec::new();
        };
        let d = git_dir(&a[..at], d, cx);
        return a[1..]
            .iter()
            .filter(|t| !t.starts_with('-'))
            .filter_map(|t| t.split_once(':'))
            .map(|(_, p)| cx.norm(&d, p))
            .collect();
    }
    if !READERS.contains(&a[0].as_str()) {
        return Vec::new();
    }
    let counted = a[0] == "head" || a[0] == "tail";
    let mut ops: Vec<&String> = Vec::new();
    let mut i = 1;
    while i < a.len() {
        let t = a[i].as_str();
        if t == "--" {
            ops.extend(&a[i + 1..]);
            break;
        }
        if t.starts_with('-') && t != "-" {
            let takes = counted && ["-n", "-c", "--lines", "--bytes", "-s"].contains(&t);
            i += if takes { 2 } else { 1 };
            continue;
        }
        ops.push(&a[i]);
        i += 1;
    }
    ops.into_iter()
        .filter(|p| *p != "-")
        .map(|p| cx.norm(d, p))
        .collect()
}

static SHORT_IN_PLACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-[a-zA-Z]*i[^\n]*$").expect("a fixed pattern"));
static SHORT_SCRIPT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^-[a-zA-Z]*e$").expect("a fixed pattern"));

/// sed, awk or perl at a pipeline's head: the script is the first operand unless `-e`/`-f` gave it.
fn judge_text(argv: &[String], d: &str, cx: &Context) -> Verdict {
    let tool = argv[0].as_str();
    let sed_like = tool == "sed" || tool == "perl";
    let awk = tool == "awk" || tool == "gawk";
    let a = &argv[1..];
    let (mut in_place, mut given) = (false, false);
    let mut ops: Vec<&String> = Vec::new();
    let mut i = 0;
    while i < a.len() {
        let t = a[i].as_str();
        if t == "--" {
            ops.extend(&a[i + 1..]);
            break;
        }
        if t.starts_with('-') && t != "-" {
            if t.starts_with("--in-place") || (sed_like && SHORT_IN_PLACE.is_match(t)) {
                in_place = true;
            }
            if ["--expression", "--file", "-f"].contains(&t)
                || (sed_like && SHORT_SCRIPT.is_match(t))
                || (awk && t == "-e")
            {
                given = true;
                i += 2;
                continue;
            }
            i += if awk && (t == "-v" || t == "-F") {
                2
            } else {
                1
            };
            continue;
        }
        ops.push(&a[i]);
        i += 1;
    }
    if !given && !ops.is_empty() {
        ops.remove(0);
    }
    let mut files: Vec<String> = ops.iter().map(|p| cx.norm(d, p)).collect();
    if !files.iter().any(|p| cx.guarded(p)) {
        return Verdict::of("allow");
    }
    if files.iter().any(|p| unknown(p)) {
        return Verdict::of("allow-unknown");
    }
    // the refusal is about the files that the rule guards, not about every operand
    files.retain(|p| cx.guarded(p));
    Verdict::about(if in_place { "deny-edit" } else { "deny-read" }, &files)
}

static REDIRECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:>>?|\btee(?:\s+-a)?)\s*([^\s;&|<>]+)").expect("a fixed pattern")
});

/// The files that a `cp`, `mv`, `install`, `ln` or `dd` of CMD writes. A destination that is not an md file is taken as
/// a folder too, so each source's name in it is one.
pub fn copied_files(cmd: &str, cwd: &str, cx: &Context) -> Vec<String> {
    let (code, _) = shell_code(cmd);
    let mut out = Vec::new();
    for seg in segments(&code, cwd, cx).unwrap_or_default() {
        let name = seg.argv[0].rsplit('/').next().unwrap_or_default();
        let args = &seg.argv[1..];
        if name == "dd" {
            out.extend(
                args.iter()
                    .filter_map(|a| a.strip_prefix("of="))
                    .filter(|p| !unknown(p))
                    .map(|p| cx.norm(&seg.dir, p)),
            );
        }
        if !matches!(name, "cp" | "mv" | "install" | "ln") {
            continue;
        }
        let mut to: Option<&str> = None;
        let mut plain: Vec<&str> = Vec::new();
        let mut rest = args.iter();
        while let Some(a) = rest.next() {
            if a == "-t" || a == "--target-directory" {
                to = rest.next().map(String::as_str);
            } else if let Some(dir) = a.strip_prefix("--target-directory=") {
                to = Some(dir);
            } else if name == "install" && matches!(a.as_str(), "-m" | "-o" | "-g") {
                rest.next();
            } else if !a.starts_with('-') {
                plain.push(a);
            }
        }
        let folder_only = to.is_some();
        let last = match to {
            Some(dir) => Some(dir),
            None if plain.len() > 1 => plain.pop(),
            None => None,
        };
        let Some(last) = last.filter(|p| !unknown(p)) else {
            continue;
        };
        if !folder_only && last.to_ascii_lowercase().ends_with(".md") {
            out.push(cx.norm(&seg.dir, last));
            continue;
        }
        for source in plain.iter().filter(|p| !unknown(p)) {
            if let Some(file) = source.trim_end_matches('/').rsplit('/').next() {
                let to = format!("{}/{file}", last.trim_end_matches('/'));
                out.push(cx.norm(&seg.dir, &to));
            }
        }
    }
    out
}

static CD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[;&|(\n])\s*cd\s+([^\s;&|<>()]+)").expect("a fixed pattern")
});

/// CMD without its heredoc bodies and comments, twice: as written, and with each quoted or escaped byte as `_`. A
/// redirect is a word of the shell, so a body, a quoted text or a comment only shows one. `$(` in double quotes is
/// shell again.
fn shell_code(cmd: &str) -> (String, String) {
    let (mut code, mut mask) = (String::new(), String::new());
    // the quote that is open, and the one around each open `(`
    let mut quote = None;
    let mut around: Vec<Option<char>> = Vec::new();
    let mut bodies: Vec<String> = Vec::new();
    let mut word_start = true;
    let mut rest = cmd;
    while let Some(c) = rest.chars().next() {
        let mut take = c.len_utf8();
        let mut hidden = quote.is_some();
        let mut ends_word = false;
        match (quote, c) {
            (None, '#') if word_start => {
                rest = &rest[rest.find('\n').unwrap_or(rest.len())..];
                continue;
            }
            (None, '\'' | '"') => {
                quote = Some(c);
                hidden = true;
            }
            (Some(q), _) if c == q => quote = None,
            (None | Some('"'), '\\') => {
                take += rest[take..].chars().next().map_or(0, char::len_utf8);
                hidden = true;
            }
            (Some('"'), '$') if rest.starts_with("$(") => {
                around.push(quote.take());
                take = 2;
                hidden = false;
                ends_word = true;
            }
            (None, '(') => {
                around.push(None);
                ends_word = true;
            }
            (None, ')') => {
                quote = around.pop().flatten();
                ends_word = true;
            }
            (None, '<') if rest.starts_with("<<<") => take = 3,
            (None, '<') if rest.starts_with("<<") => {
                let line = rest.lines().next().unwrap_or_default();
                // the shift of `$((1<<2))` opens no heredoc
                bodies.extend(
                    super::shell::heredoc_delimiter(line)
                        .filter(|d| !d.starts_with(|c: char| c.is_ascii_digit())),
                );
                take = 2;
            }
            (None, ' ' | '\t' | '\n' | ';' | '&' | '|') => ends_word = true,
            _ => {}
        }
        let (now, after) = rest.split_at(take);
        code.push_str(now);
        if hidden {
            mask.extend(std::iter::repeat_n('_', now.len()));
        } else {
            mask.push_str(now);
        }
        word_start = ends_word;
        rest = after;
        if c == '\n' && quote.is_none() {
            for delim in bodies.drain(..) {
                while !rest.is_empty() {
                    let end = rest.find('\n').map_or(rest.len(), |at| at + 1);
                    let (line, after) = rest.split_at(end);
                    rest = after;
                    if line.trim() == delim {
                        break;
                    }
                }
            }
        }
    }
    (code, mask)
}

/// The served files that a heredoc is written into.
fn heredoc_writes(cmd: &str, cwd: &str, cx: &Context) -> Vec<String> {
    if !cmd.contains("<<") {
        return Vec::new();
    }
    let mut files = written_files(cmd, cwd, cx);
    files.retain(|p| cx.guarded(p));
    files
}

/// The files that CMD (run in CWD) writes by a redirect or `tee`, as absolute paths; a path the hook cannot know is left
/// out.
pub fn written_files(cmd: &str, cwd: &str, cx: &Context) -> Vec<String> {
    let (code, mask) = shell_code(cmd);
    let word =
        |r: std::ops::Range<usize>| code[r].trim_matches(|c| c == '"' || c == '\'').to_owned();
    // where the shell is at each redirect: the `cd`s before it in the same command (none: a folder the hook cannot
    // know, so a relative file of it is not judged)
    let moves: Vec<(usize, String)> = CD
        .captures_iter(&mask)
        .filter_map(|m| m.get(1).map(|to| (to.start(), word(to.range()))))
        .collect();
    REDIRECT
        .captures_iter(&mask)
        .filter_map(|m| {
            let to = m.get(1)?;
            let p = word(to.range());
            if p.starts_with("/dev/") || p.starts_with('&') || unknown(&p) {
                return None;
            }
            let dir = moves
                .iter()
                .take_while(|(at, _)| *at < to.start())
                .try_fold(cwd.to_owned(), |dir, (_, cd)| {
                    (!unknown(cd)).then(|| cx.norm(&dir, cd))
                });
            match dir {
                Some(dir) => Some(cx.norm(&dir, &p)),
                None if p.starts_with('/') || p.starts_with('~') => Some(cx.norm(cwd, &p)),
                None => None,
            }
        })
        .collect()
}

/// The order refusals rank in when a command holds several: the first named wins.
const ORDER: &[&str] = &[
    "deny-overlay",
    "deny-heredoc",
    "deny-pipe",
    "deny-def",
    "deny-body",
    "deny-headings",
    "deny-regex",
    "deny-name",
    "deny-edit",
    "deny-read",
    "deny-read-file",
    "deny-edit-file",
    "deny-wait",
    "deny-build",
];

/// The refusals `agents.hook-search = "relaxed"` lets through: the ones a drgnx tool answers better. The refusal of a
/// shell's in-place edit, the overlay rule, the wait rule and the build rule never relax.
const SEARCH_RULES: &[&str] = &[
    "deny-pipe",
    "deny-def",
    "deny-body",
    "deny-headings",
    "deny-regex",
    "deny-name",
    "deny-read",
    "deny-read-file",
    "deny-edit-file",
];

fn rank(rule: &str) -> usize {
    ORDER.iter().position(|r| *r == rule).unwrap_or(ORDER.len())
}

/// Every verdict of the search-and-edit rule on CMD run in CWD: the heredoc, each pipe and each command of the line.
fn search_verdicts(cmd: &str, cwd: &str, cx: &Context) -> Vec<Verdict> {
    let mut out = Vec::new();
    let written = heredoc_writes(cmd, cwd, cx);
    if !written.is_empty() {
        out.push(Verdict::about("deny-heredoc", &written));
    }
    let Some(segs) = segments(cmd, cwd, cx) else {
        out.push(Verdict::of("allow-unparsed"));
        return out;
    };
    for pair in segs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if b.piped && FILTERS.contains(&b.argv[0].as_str()) {
            let files = reader_files(&a.argv, &a.dir, cx);
            if files.iter().any(|f| cx.guarded(f) && !unknown(f)) {
                out.push(Verdict::about("deny-pipe", &files));
            }
        }
    }
    for s in segs.iter().filter(|s| !s.piped) {
        out.push(if TEXT_TOOLS.contains(&s.argv[0].as_str()) {
            judge_text(&s.argv, &s.dir, cx)
        } else {
            match parse_grep(&s.argv, &s.dir, cx) {
                Some(g) => judge_grep(&g, cx),
                None => Verdict::of("allow"),
            }
        });
    }
    out
}

/// The one verdict of ALL: the refusal of the highest rank (the relaxed search ones are allowed and named), else the
/// last allow that said something. `fired` names every rule that fired.
fn settle(all: Vec<Verdict>, cx: &Context) -> Verdict {
    let mut denies: Vec<Verdict> = Vec::new();
    let mut relaxed: Vec<String> = Vec::new();
    let mut soft = Verdict::of("allow");
    for v in all {
        if v.denies() {
            if cx.search_relaxed && SEARCH_RULES.contains(&v.rule.as_str()) {
                relaxed.push(format!("relaxed-{}", v.rule));
            } else {
                denies.push(v);
            }
        } else if v.rule != "allow" {
            soft = v;
        }
    }
    denies.sort_by_key(|v| rank(&v.rule));
    let mut fired: Vec<String> = Vec::new();
    for r in denies
        .iter()
        .map(|v| v.rule.clone())
        .chain(relaxed.iter().cloned())
    {
        if !fired.contains(&r) {
            fired.push(r);
        }
    }
    let mut win = match denies.into_iter().next() {
        Some(v) => v,
        None => match relaxed.first() {
            Some(r) => Verdict::of(r),
            None => soft,
        },
    };
    if fired.is_empty() && win.rule != "allow" {
        fired.push(win.rule.clone());
    }
    win.fired = fired;
    win
}

/// The verdict on CMD run in CWD, a foreground command: [`judge_run`].
pub fn judge(cmd: &str, cwd: &Path, cx: &Context) -> Verdict {
    judge_run(cmd, cwd, false, cx)
}

/// The verdict on CMD run in CWD (BACKGROUND: the agent runs it in the background): the command is parsed once and
/// every rule judges it (search and edit, wait, local builds); the refusal of the highest rank wins.
pub fn judge_run(cmd: &str, cwd: &Path, background: bool, cx: &Context) -> Verdict {
    let mut all = search_verdicts(cmd, &cwd.display().to_string(), cx);
    let via = if background {
        super::shell::Via::Background
    } else {
        super::shell::Via::Foreground
    };
    if let Some(why) = super::shell::wait(cmd, via, cx) {
        all.push(Verdict::because("deny-wait", &why));
    }
    if let Some(why) = super::shell::build(cmd, cx) {
        all.push(Verdict::because("deny-build", &why));
    }
    settle(all, cx)
}

/// The files the search rules of CMD (run in CWD) are about: each path of a grep that is under a served root and not
/// exempt, as the rules judge it. The caller drops the folders and asks Hrafn about the files.
pub fn command_files(cmd: &str, cwd: &str, cx: &Context) -> Vec<String> {
    let Some(segs) = segments(cmd, cwd, cx) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for s in segs.iter().filter(|s| !s.piped) {
        if let Some(g) = parse_grep(&s.argv, &s.dir, cx) {
            for p in g.paths {
                if cx.guarded(&p) && !unknown(&p) && !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// The grep a native Grep call INPUT stands for: its pattern, its path (the call's folder when none), and what the
/// output mode says (`files_with_matches`, the default, and `count` only list; `content` shows lines).
fn native_grep(input: &Value, cx: &Context) -> Grep {
    let ti = &input["tool_input"];
    let cwd = input["cwd"].as_str().unwrap_or("/");
    let path = ti["path"].as_str().filter(|p| !p.is_empty()).unwrap_or(cwd);
    let answer = match ti["output_mode"].as_str() {
        Some("content") => None,
        Some("count") => Some("count"),
        _ => Some("files"),
    };
    let lines = |k: &str| ti[k].as_u64().unwrap_or(0) > 0;
    // a narrowing that the search has no same form for
    let unsame = ["glob", "type", "multiline", "-o"]
        .iter()
        .any(|k| !matches!(&ti[*k], Value::Null | Value::Bool(false)));
    Grep {
        pats: ti["pattern"]
            .as_str()
            .map(|p| vec![p.to_owned()])
            .unwrap_or_default(),
        dialect: Dialect::Rust,
        paths: vec![cx.norm(cwd, path)],
        context: lines("-A") || lines("-B") || lines("-C") || lines("context"),
        from_file: false,
        ask: GrepAsk {
            answer,
            ignore_case: ti["-i"].as_bool().unwrap_or(false),
            word: false,
        },
        no_call: false,
        unsame,
    }
}

/// The file a native Read call INPUT reads, as an absolute path (none: the call names no file).
fn native_read(input: &Value, cx: &Context) -> Option<String> {
    let file = input["tool_input"]["file_path"]
        .as_str()
        .filter(|p| !p.is_empty())?;
    Some(cx.norm(input["cwd"].as_str().unwrap_or("/"), file))
}

/// The lines a native Read call asks for, as `code op=read` names them (`A-B`, both in): the Read tool's `offset` is the
/// first line (1-based) and `limit` the count. None: the whole file.
fn read_lines(input: &Value) -> Option<String> {
    let ti = &input["tool_input"];
    let (offset, limit) = (
        ti["offset"].as_u64(),
        ti["limit"].as_u64().filter(|l| *l > 0),
    );
    match (offset, limit) {
        (None, None) => None,
        (Some(o), Some(l)) => Some(format!("{}-{}", o.max(1), o.max(1) + l - 1)),
        (None, Some(l)) => Some(format!("1-{l}")),
        (Some(o), None) => Some(format!("{}-", o.max(1))),
    }
}

/// The files a native Grep call INPUT searches, or the one a native Read call reads, as [`command_files`].
pub fn grep_files(input: &Value, cx: &Context) -> Vec<String> {
    if input["tool_name"].as_str() == Some("Read") {
        return native_read(input, cx)
            .filter(|p| cx.guarded(p) && !unknown(p))
            .into_iter()
            .collect();
    }
    let g = native_grep(input, cx);
    g.paths
        .into_iter()
        .filter(|p| cx.guarded(p) && !unknown(p))
        .collect()
}

/// The hook's answer to the agent's native Grep, Glob or Read tool: a Glob is allowed (`allow-glob`); a Grep is judged as
/// the shell's grep is; a Read of a file under a served root that the hub holds is
/// refused (`deny-read-file`), the refusal naming the `code op=read` call with the same lines.
pub fn decide_grep(input: &Value, cx: &Context) -> (Verdict, Option<String>) {
    let tool = input["tool_name"].as_str();
    if tool == Some("Glob") {
        return (Verdict::of("allow-glob"), None);
    }
    let first = if tool == Some("Read") {
        match native_read(input, cx).filter(|p| cx.guarded(p) && !unknown(p)) {
            Some(p) => Verdict {
                why: read_lines(input).unwrap_or_default(),
                ..Verdict::about("deny-read-file", &[p])
            },
            None => Verdict::of("allow"),
        }
    } else {
        judge_grep(&native_grep(input, cx), cx)
    };
    let v = settle(vec![first], cx);
    if !v.denies() {
        return (v, None);
    }
    let out = deny_output(&message(&v, cx));
    (v, Some(out))
}

/// `pre-edit` of a file that the index holds: refused (`deny-edit-file`), the refusal naming `change op=edit`, which
/// changes many places in one call and keeps the disk until `tx commit`.
pub fn decide_edit(input: &Value, cx: &Context) -> (Verdict, Option<String>) {
    let file = super::events::edited_path(input)
        .map(|f| cx.norm(input["cwd"].as_str().unwrap_or("/"), &f))
        .filter(|p| cx.guarded(p) && !unknown(p));
    let Some(file) = file else {
        return (Verdict::of("allow"), None);
    };
    let v = settle(vec![Verdict::about("deny-edit-file", &[file])], cx);
    if !v.denies() {
        return (v, None);
    }
    let out = deny_output(&message(&v, cx));
    (v, Some(out))
}

/// The refusal of an edit of PATH that is in the agent's overlay (`deny-overlay`): it outranks every other verdict.
pub fn overlay_refusal(path: &str, cx: &Context) -> (Verdict, Option<String>) {
    let v = Verdict {
        fired: vec!["deny-overlay".into()],
        ..Verdict::about("deny-overlay", &[path.to_owned()])
    };
    let out = deny_output(&message(&v, cx));
    (v, Some(out))
}

// ---------------------------------------------------------------- messages

/// The op OP of the tool `code` (the one server `drgnx`), as the agent names it, with its ARGS (a JSON object, see
/// [`args`]): `mcp__drgnx__code op=symbols args={"name":"x"}`.
fn code_call(cx: &Context, op: &str, args: &str) -> String {
    match cx.kind.as_str() {
        "opencode" => format!("drgnx_code op={op} args={args}"),
        _ => format!("mcp__drgnx__code op={op} args={args}"),
    }
}

/// The JSON object of PAIRS (each value as JSON text), in the given order, and the worktree WT when the root is one.
fn args(pairs: &[(&str, String)], wt: Option<&str>) -> String {
    let mut parts: Vec<String> = pairs.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect();
    if let Some(w) = wt {
        parts.push(format!("\"worktree\":{}", json!(w)));
    }
    format!("{{{}}}", parts.join(","))
}

/// A string as JSON text.
fn jstr(s: &str) -> String {
    json!(s).to_string()
}

/// A shell variable or a command's output in a pattern: the hook does not know its value.
static VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`|\$[A-Za-z0-9_{(@*#?!]").expect("a fixed pattern"));

/// A grep pattern as the search asks it.
struct Asked {
    regex: String,
    /// The pattern's plain text, when it has no regex meaning.
    text: Option<String>,
}

impl Asked {
    fn plain(&mut self, c: char) {
        self.regex
            .push_str(&regex::escape(c.encode_utf8(&mut [0; 4])));
        if let Some(t) = &mut self.text {
            t.push(c);
        }
    }

    fn meta(&mut self, s: &str) {
        self.regex.push_str(s);
        self.text = None;
    }
}

/// PAT of DIALECT as the search's engine takes it, with the same meaning; none when it has no such form.
fn translate(pat: &str, dialect: Dialect) -> Option<Asked> {
    if pat.contains('\n') || VARIABLE.is_match(pat) {
        return None;
    }
    if dialect == Dialect::Fixed {
        return Some(Asked {
            regex: regex::escape(pat),
            text: Some(pat.to_owned()),
        });
    }
    let ere = dialect != Dialect::Basic;
    let cs: Vec<char> = pat.chars().collect();
    let mut out = Asked {
        regex: String::new(),
        text: Some(String::new()),
    };
    let (mut i, mut start) = (0, true);
    while i < cs.len() {
        let at_start = std::mem::replace(&mut start, false);
        match cs[i] {
            '\\' => {
                i += 1;
                match *cs.get(i)? {
                    n @ ('|' | '(') if !ere => {
                        out.meta(&n.to_string());
                        start = true;
                    }
                    n @ (')' | '+' | '?' | '{' | '}') if !ere => out.meta(&n.to_string()),
                    n @ ('b' | 'B' | 'w' | 'W' | 's' | 'S') => out.meta(&format!("\\{n}")),
                    n @ ('d' | 'D') if dialect == Dialect::Rust => out.meta(&format!("\\{n}")),
                    '<' | '>' | '`' | '\'' => return None,
                    n if n.is_ascii_punctuation() => out.plain(n),
                    _ => return None,
                }
            }
            '.' => out.meta("."),
            // a `*` with nothing before it: itself in a basic regex, an error or a guess elsewhere
            '*' if at_start && !ere => out.plain('*'),
            '*' if at_start => return None,
            '*' => out.meta("*"),
            '[' => {
                let (class, end) = bracket(&cs, i, dialect)?;
                out.meta(&class);
                i = end;
            }
            '^' if ere || at_start => {
                out.meta("^");
                start = true;
            }
            '$' if ere
                || i + 1 == cs.len()
                || (cs[i + 1] == '\\' && matches!(cs.get(i + 2), Some('|' | ')'))) =>
            {
                out.meta("$");
            }
            c @ ('|' | '(') if ere => {
                out.meta(&c.to_string());
                start = true;
            }
            c @ (')' | '+' | '?' | '{' | '}') if ere => out.meta(&c.to_string()),
            c => out.plain(c),
        }
        i += 1;
    }
    // `(?` sets flags in the search's engine and is no group of grep's; PCRE is not the search's engine
    if (dialect != Dialect::Rust && out.regex.contains("(?"))
        || (dialect == Dialect::Perl && out.text.is_none())
    {
        return None;
    }
    Regex::new(&out.regex).ok()?;
    Some(out)
}

/// The bracket expression that starts at AT of CS, and where it ends.
fn bracket(cs: &[char], at: usize, dialect: Dialect) -> Option<(String, usize)> {
    let mut i = at + 1;
    let mut out = String::from("[");
    if cs.get(i) == Some(&'^') {
        out.push('^');
        i += 1;
    }
    if cs.get(i) == Some(&']') {
        out.push_str("\\]");
        i += 1;
    }
    loop {
        match *cs.get(i)? {
            ']' => {
                out.push(']');
                return Some((out, i));
            }
            '\\' if dialect == Dialect::Rust => {
                out.push('\\');
                i += 1;
                out.push(*cs.get(i)?);
            }
            '\\' | '[' => return None,
            c @ ('&' | '~' | '-') if cs.get(i + 1) == Some(&c) => return None,
            c => out.push(c),
        }
        i += 1;
    }
}

/// The arguments of the one `search` call that asks what G asks, over the same files; none when a flag, a path or a
/// pattern has no form there.
fn same_call(g: &Grep, cx: &Context) -> Option<Vec<(&'static str, String)>> {
    if g.unsame || g.no_call {
        return None;
    }
    let root = &cx.root_of(g.paths.first()?)?.root;
    let mut paths = Vec::new();
    for p in &g.paths {
        if !cx.guarded(p) || p.contains(['*', '?', '[', '{', ',']) || &cx.root_of(p)?.root != root {
            return None;
        }
        let rel = Path::new(p).strip_prefix(root).ok()?.display().to_string();
        paths.push((rel, cx.dirs.contains(p)));
    }
    let words: Option<Vec<String>> = g
        .pats
        .iter()
        .flat_map(|p| alternatives(p, g.dialect))
        .map(|a| translate(&a, g.dialect).and_then(|a| a.text))
        .collect();
    // several words are a list of up to 20; a count of them is one count, as grep's, so they are one regex
    let words = words.filter(|w| {
        (w.len() == 1 || (w.len() <= 20 && g.ask.answer != Some("count")))
            && w.iter().all(|w| (1..=200).contains(&w.chars().count()))
    });
    let (asked, mode, said) = match words {
        Some(words) => {
            let asked = match words.as_slice() {
                [one] => ("query", jstr(one)),
                many => ("any", json!(many).to_string()),
            };
            (asked, "text", words.concat())
        }
        None => {
            let each: Option<Vec<String>> = g
                .pats
                .iter()
                .map(|p| translate(p, g.dialect).map(|a| a.regex))
                .collect();
            let regex = each?.join("|");
            if regex.is_empty() {
                return None;
            }
            // an escape such as `\S` is no capital letter
            let mut said = String::new();
            let mut chars = regex.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    chars.next();
                } else {
                    said.push(c);
                }
            }
            (("query", jstr(&regex)), "regex", said)
        }
    };
    let mut pairs = vec![asked, ("mode", jstr(mode))];
    match g.ask.answer {
        // grep counts each file: one number for one file, a count per file for more
        Some("count") => {
            let one =
                matches!(paths.as_slice(), [(p, false)] if Path::new(p).extension().is_some());
            pairs.push(("answer", jstr(if one { "count" } else { "files" })));
        }
        Some(a) => pairs.push(("answer", jstr(a))),
        None => {}
    }
    // grep's case: the search's own is any case for a pattern with no upper-case letter
    if g.ask.ignore_case {
        pairs.push(("case", jstr("insensitive")));
    } else if !said.chars().any(char::is_uppercase) {
        pairs.push(("case", jstr("sensitive")));
    }
    if g.ask.word {
        pairs.push(("word", "true".to_owned()));
    }
    // the root itself keeps to nothing
    if paths.iter().any(|(p, _)| p.is_empty()) {
        return Some(pairs);
    }
    match paths.as_slice() {
        [(p, false)] if p.contains('/') => pairs.push(("path", jstr(p))),
        [(p, true)] => {
            let p = if p.contains('/') {
                p.clone()
            } else {
                format!("{p}/")
            };
            pairs.push(("path", jstr(&p)));
        }
        several => {
            let (mut include, mut exclude) = (Vec::new(), Vec::new());
            for (p, folder) in several {
                if *folder {
                    include.push(format!("{p}/"));
                    continue;
                }
                include.push(p.clone());
                // a name with no `/` is that name at any depth: below the root, it is left out
                if !p.contains('/') {
                    include.push(format!("{p}/"));
                    exclude.push(format!("*/**/{p}"));
                }
            }
            if include.len() > 20 {
                return None;
            }
            pairs.push(("include", json!(include).to_string()));
            if !exclude.is_empty() {
                pairs.push(("exclude", json!(exclude).to_string()));
            }
        }
    }
    Some(pairs)
}

/// The served root the verdict's files are about: a worktree first, then a repository, then the project's folder.
fn target<'a>(v: &Verdict, cx: &'a Context) -> Option<&'a Served> {
    let roots: Vec<&Served> = v
        .paths
        .iter()
        .filter_map(|p| cx.root_of(&p.to_string_lossy()))
        .collect();
    roots
        .iter()
        .find(|s| s.worktree)
        .or_else(|| roots.iter().find(|s| s.server != "drgnx-search"))
        .or_else(|| roots.first())
        .copied()
}

impl Context {
    /// What a call passes as `worktree` for ROOT: its folder name when no other served root has it, else its path.
    fn worktree_name(&self, root: &Path) -> String {
        let name = root.file_name();
        match name.and_then(|n| n.to_str()) {
            Some(n)
                if self
                    .served
                    .iter()
                    .all(|o| o.root == root || o.root.file_name() != name) =>
            {
                n.to_owned()
            }
            _ => root.display().to_string(),
        }
    }
}

const RULE: &str =
    " Rule: the search-and-edit hook (`drgnx agents setup` installed it; docs/guide/agents.md).";

/// The refusal's text: what to call instead. Empty for an allow.
pub fn message(v: &Verdict, cx: &Context) -> String {
    if !v.denies() {
        return String::new();
    }
    let t = target(v, cx);
    let code = t.is_some_and(|s| cx.holds_code(s));
    // a repository inside the project is not the session's own: `code` asks it by its root as the `worktree` (the project's
    // own folder is the session's, and takes none)
    let wt_path = match t {
        Some(s) if s.worktree || s.server != "drgnx-search" => Some(cx.worktree_name(&s.root)),
        _ => None,
    };
    let wt = wt_path.as_deref();
    // never the native Read tool: the hook refuses it for these files
    let read = format!(
        "then {} with the line range it gives",
        code_call(cx, "read", &args(&[("path", jstr("FILE:A-B"))], wt))
    );
    let path = v
        .paths
        .first()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    // `code` takes a path from the root of the checkout it answers about, never an absolute one
    let rel = t
        .and_then(|s| Path::new(&path).strip_prefix(&s.root).ok())
        .map_or_else(|| path.clone(), |p| p.display().to_string());
    let text = match v.rule.as_str() {
        "deny-def" => {
            let call = match v.names.as_slice() {
                [one] => code_call(
                    cx,
                    "symbols",
                    &args(&[("name", jstr(one)), ("match", jstr("exact"))], wt),
                ),
                several => code_call(
                    cx,
                    "symbols",
                    &args(
                        &[(
                            "names",
                            format!(
                                "[{}]",
                                several
                                    .iter()
                                    .map(|n| jstr(n))
                                    .collect::<Vec<_>>()
                                    .join(",")
                            ),
                        )],
                        wt,
                    ),
                ),
            };
            format!(
                "Refused: a definition lookup by grep. One call answers it: {call} (file, line range, \
                 signature); {read}."
            )
        }
        "deny-body" => format!(
            "Refused: reading code through grep context lines. Get the range from {} or {}, {read}.",
            code_call(cx, "symbols", &args(&[("name", jstr("..."))], wt)),
            code_call(cx, "outline", &args(&[("path", jstr("..."))], wt)),
        ),
        "deny-headings" => format!(
            "Refused: a document's headings by grep. One call lists them with their line ranges: {}; {read}.",
            code_call(cx, "outline", &args(&[("path", jstr(&rel))], wt)),
        ),
        "deny-regex" if !v.call.is_empty() => format!(
            "Refused: a regex search over code. The same question, one call: {}.",
            code_call(cx, "search", &args(&v.call, wt)),
        ),
        "deny-regex" => format!(
            "Refused: a regex search over {}. Ask {}. Where `code` has no answer, use grep -l to go on.",
            if code { "code" } else { "the project's files" },
            code_call(
                cx,
                "search",
                &args(&[("query", jstr("<your question or the name>"))], wt)
            ),
        ),
        "deny-pipe" => format!(
            "Refused: a project file read through a pipe (cat/head/tail/git show FILE | grep/sed/awk). Read its \
             lines with {}; for its sections use {}; to find something in it use {}.",
            code_call(
                cx,
                "read",
                &args(&[("path", jstr(&format!("{rel}:A-B")))], wt)
            ),
            code_call(cx, "outline", &args(&[("path", jstr(&rel))], wt)),
            code_call(
                cx,
                "search",
                &args(
                    &[
                        ("query", jstr("<the exact string>")),
                        ("mode", jstr("text")),
                        ("path", jstr(&rel))
                    ],
                    wt
                )
            ),
        ),
        "deny-read" => format!(
            "Refused: sed/awk/perl reading a project file. Read its lines with {}. To change it: {}",
            code_call(
                cx,
                "read",
                &args(&[("path", jstr(&format!("{rel}:A-B")))], wt)
            ),
            write_words(cx, &rel)
        ),
        "deny-read-file" => {
            let mut pairs = vec![("path", jstr(&rel))];
            if !v.why.is_empty() {
                pairs.push(("lines", jstr(&v.why)));
            }
            format!(
                "Refused: a project file read by the Read tool. One call gives the same lines (a large range comes \
                 folded; `full: true` sends all of it): {}.",
                code_call(cx, "read", &args(&pairs, wt)),
            )
        }
        "deny-edit" => format!(
            "Refused: an in-place sed/perl edit of a project file. {}",
            write_words(cx, &rel)
        ),
        "deny-edit-file" => format!(
            "Refused: a project file edited by your edit tool. {}",
            change_words(cx, &rel)
        ),
        "deny-overlay" => {
            let own = args(&[("paths", json!([rel]).to_string())], wt);
            format!(
                "Refused: {path} is in your overlay. Act on this file only: tx op=check args={own}, then tx op=commit \
                 with its token and the same args; or tx op=discard args={own}. A discard drops each unwritten change \
                 of the file, also another agent's: when a change is not yours, leave it and wait or ask."
            )
        }
        "deny-name" => {
            let name = v
                .names
                .first()
                .map_or("", |n| n.trim_matches(|c| c == '^' || c == '$'));
            let identifier = IDENT
                .find(name)
                .is_some_and(|m| m.start() == 0 && m.end() == name.len());
            let definition = if identifier && v.ask.answer.is_none() {
                format!(
                    " Its definition: {}.",
                    code_call(
                        cx,
                        "symbols",
                        &args(&[("name", jstr(name)), ("match", jstr("exact"))], wt)
                    )
                )
            } else {
                String::new()
            };
            if v.call.is_empty() {
                format!(
                    "Refused: grep over code. `code` has no call that asks exactly this: ask {} or use grep -l to go \
                     on.{definition}",
                    code_call(cx, "search", &args(&[("query", jstr(name))], wt)),
                )
            } else {
                format!(
                    "Refused: grep over code. The same question, one call: {}.{definition} If Hrafn misses it, \
                     report that as a Hrafn bug.",
                    code_call(cx, "search", &args(&v.call, wt)),
                )
            }
        }
        "deny-wait" => return wait_message(v, cx),
        "deny-build" => return build_message(v, cx),
        "deny-mirror" => return mirror_message(v),
        _ => format!(
            "Refused: a heredoc written into a project file. {}",
            write_words(cx, &rel)
        ),
    };
    text + RULE
}

/// The tool that writes a project file, for each refusal that ends in a write: what the edit hook ([`decide_edit`]) lets
/// this agent use for it. This is the one place of these words.
fn write_words(cx: &Context, rel: &str) -> String {
    if let Some(file) = &cx.mirror {
        mirror_message(&Verdict::of_path("deny-mirror", Path::new(file)))
    } else if cx.search_relaxed || cx.edit_free {
        "Edit to add to a file, Write for a new one.".into()
    } else {
        change_words(cx, rel)
    }
}

/// The `change` call for the file REL.
fn change_words(cx: &Context, rel: &str) -> String {
    let (worktree, rel) = match &cx.writes {
        Some((w, p)) => (w.as_deref(), p.clone()),
        None => (None, rel.to_owned()),
    };
    // the hook knows the file and no line of it: the form it proposes first needs no read
    let small = args(
        &[
            ("path", jstr(rel.as_str())),
            ("old", jstr("…")),
            ("new", jstr("…")),
        ],
        worktree,
    );
    let tool = match cx.kind.as_str() {
        "opencode" => "drgnx_change",
        _ => "mcp__drgnx__change",
    };
    format!(
        "One call edits, checks and writes: {tool} op=edit args={small}, for a small change of a text that you know \
         (`old` once in the file). Else read ({}) and send `at` (PATH@A-B PROOF, the path and the last line of the \
         read) with `old`, or `from` and `to`. A new file is {{\"path\":…,\"create\":true,\"new\":…}}. Several places \
         or files go in `changes`, a list of these, with `commit: true`.",
        code_call(cx, "read", &args(&[("path", jstr(rel.as_str()))], worktree)),
    )
}

/// The check command a refusal offers as the example, or the plain words when the project names none.
fn check_example(cx: &Context) -> String {
    if cx.check_command.is_empty() {
        "the project's check command".into()
    } else {
        format!("`{}`", cx.check_command)
    }
}

fn wait_message(v: &Verdict, cx: &Context) -> String {
    format!(
        "Blocked: {}. Rule for every agent: never wait with sleep loops. Instead: start the long work itself as ONE \
         command with run_in_background: true and NOT detached (for example {} > out.log 2>&1; echo RC=$? >> out.log), \
         then end your turn; that one call is the wait, and you are notified when it exits. Never look a PID up by \
         name. For progress on a run, or one already going, use the Monitor tool with a command that streams only \
         the lines you would act on and exits with the run (`tail --pid=PID -n +1 -f LOG | grep --line-buffered -E \
         'FAIL|error|panicked|Summary'`); match failure lines too, since silence is not success. A bare wait on a \
         detached run is ONE run_in_background `tail --pid=PID -f /dev/null; tail -20 LOG`. One waiter per agent: \
         stop your own earlier waiters first. Rule: the wait hook (`drgnx agents setup` installed it; \
         docs/guide/agents.md).",
        v.why,
        check_example(cx),
    )
}

fn build_message(v: &Verdict, cx: &Context) -> String {
    format!(
        "Blocked: {}. This machine lets no agent run a build, test or compiler itself (`agents.local-builds` is \
         deny): run it where the project builds, with {}. Start it with run_in_background: true and end your turn \
         until notified. Light commands (git, gh, grep, reading files, `cargo fmt`) are fine here. Rule: the \
         local-builds hook (docs/guide/agents.md).",
        v.why,
        check_example(cx),
    )
}

fn mirror_message(v: &Verdict) -> String {
    let path = v
        .paths
        .first()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    format!(
        "{path} is a mirror of the hub's records: use `work op=task_update` (status, fields), `work op=records_write` \
         (spec sections) or `work op=plan_write` (tasks) instead. Only the user edits a mirror by hand (the hub applies the user's edit); an \
         agent's change goes through the tools, which render the file again."
    )
}

/// The agent CLI's deny answer to a PreToolUse hook, REASON as the refusal's text.
pub fn deny_output(reason: &str) -> String {
    json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason,
    }})
    .to_string()
}

/// The hook's answer to INPUT (the agent's hook JSON: `tool_input.command`, `cwd`, `run_in_background`): the verdict
/// and what to print (Claude Code's `hookSpecificOutput` deny, none for an allow).
pub fn decide(input: &Value, cx: &Context) -> (Verdict, Option<String>) {
    let cmd = input["tool_input"]["command"].as_str().unwrap_or_default();
    if cmd.is_empty() {
        return (Verdict::of("allow"), None);
    }
    let cwd = input["cwd"].as_str().unwrap_or("/");
    let background = input["tool_input"]["run_in_background"]
        .as_bool()
        .unwrap_or(false);
    let v = judge_run(cmd, Path::new(cwd), background, cx);
    if !v.denies() {
        return (v, None);
    }
    let out = deny_output(&message(&v, cx));
    (v, Some(out))
}

/// The hook's answer to the agent's Monitor tool: its command is judged by the wait rule alone (a monitor streams a
/// command's lines, so a loop that sleeps in it is the polling the rule is about).
pub fn decide_monitor(input: &Value, cx: &Context) -> (Verdict, Option<String>) {
    let cmd = input["tool_input"]["command"].as_str().unwrap_or_default();
    let Some(why) = super::shell::wait(cmd, super::shell::Via::Monitor, cx) else {
        return (Verdict::of("allow"), None);
    };
    let v = Verdict {
        fired: vec!["deny-wait".into()],
        ..Verdict::because("deny-wait", &why)
    };
    let out = deny_output(&message(&v, cx));
    (v, Some(out))
}
