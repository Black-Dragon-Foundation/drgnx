//! The search-and-edit rule for one shell command (docs/guide/agents.md, "The hook").
//!
//! Refuse a command only when a strictly better tool exists, and name the exact call:
//! - a definition found by grep (`fn X`, `struct X`, `a|b`): the `symbols` call that answers it;
//! - a body read through grep context (`-A`/`-B`/`-C`): `symbols` or `outline`, then Read;
//! - a regex search over files the hub serves: `search`;
//! - a markdown file's headings by grep: `outline`;
//! - a served file read through a pipe, sed/awk/perl on one, a heredoc written into one: Read, Edit, Write;
//! - exact strings and names stay allowed: that is grep's job.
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
    /// How the agent names an MCP tool: `claude` (`mcp__S__T`) or `opencode` (`S_T`).
    pub kind: String,
}

impl Context {
    /// The served root that holds P most closely.
    fn root_of(&self, p: &str) -> Option<&Served> {
        let p = Path::new(p);
        self.served
            .iter()
            .filter(|s| p.starts_with(&s.root))
            .max_by_key(|s| s.root.as_os_str().len())
    }

    /// A file the rule is about: under a served root, not exempt.
    fn guarded(&self, p: &str) -> bool {
        self.root_of(p).is_some() && !self.exempt.matches(Path::new(p))
    }

    /// P as an absolute path from D (`~` is the home; `.` and `..` folded, as the shell's `cd` does).
    fn norm(&self, d: &str, p: &str) -> String {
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
    /// `allow`, `allow-literal`, `allow-unknown`, `allow-unparsed`, or a refusal: `deny-def`, `deny-body`,
    /// `deny-regex`, `deny-headings`, `deny-pipe`, `deny-read`, `deny-edit`, `deny-heredoc`.
    pub rule: String,
    /// The names a definition lookup asked for.
    pub names: Vec<String>,
    /// The files it was about.
    pub paths: Vec<PathBuf>,
}

impl Verdict {
    pub fn denies(&self) -> bool {
        self.rule.starts_with("deny")
    }

    fn of(rule: &str) -> Verdict {
        Verdict {
            rule: rule.into(),
            ..Verdict::default()
        }
    }

    fn about(rule: &str, paths: &[String]) -> Verdict {
        Verdict {
            rule: rule.into(),
            names: Vec::new(),
            paths: paths.iter().map(PathBuf::from).collect(),
        }
    }
}

/// The MCP servers of PROJECT and the ROOTS the hub serves: the project's own folder is `drgnx-search`; a root inside
/// it is `drgnx-code`, or `drgnx-code-NAME` (its folder's name) when there are several; a root outside it is none of
/// this project's.
pub fn served(project: &Path, roots: &[PathBuf]) -> Vec<Served> {
    let mut out = vec![Served {
        root: project.to_path_buf(),
        server: "drgnx-search".into(),
        worktree: false,
    }];
    let inner: Vec<&PathBuf> = roots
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
pub fn worktrees_of(root: &Path) -> Vec<PathBuf> {
    let dot = root.join(".git");
    let common = if dot.is_dir() {
        dot
    } else {
        // a linked worktree: `.git` names its folder in the common one, whose `commondir` leads back
        let Some(own) = crate::fsio::read_to_string(&dot).ok().and_then(|t| {
            t.trim()
                .strip_prefix("gitdir:")
                .map(|g| root.join(g.trim()))
        }) else {
            return Vec::new();
        };
        match crate::fsio::read_to_string(own.join("commondir")) {
            Ok(c) => own.join(c.trim()),
            Err(_) => return Vec::new(),
        }
    };
    let Ok(entries) = std::fs::read_dir(common.join("worktrees")) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|e| crate::fsio::read_to_string(e.path().join("gitdir")).ok())
        .filter_map(|g| Path::new(g.trim()).parent().map(Path::to_path_buf))
        .collect();
    out.sort();
    out
}

// ---------------------------------------------------------------- the shell's words

const PUNCT: &str = ";&|()";

/// CMD's words as a POSIX shell lexer splits them; a run of `;&|()` is a word of its own. None when a quote or an
/// escape is left open.
fn words(cmd: &str) -> Option<Vec<String>> {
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

/// ARGV without its leading `NAME=value` words.
fn strip_env(argv: Vec<String>) -> Vec<String> {
    let skip = argv.iter().take_while(|a| ASSIGN.is_match(a)).count();
    argv.into_iter().skip(skip).collect()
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
    Fixed,
}

struct Grep {
    pats: Vec<String>,
    dialect: Dialect,
    paths: Vec<String>,
    context: bool,
    from_file: bool,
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
static GIT_REV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\w./-]*(HEAD|rel|main)[\w./~^-]*$").expect("a fixed pattern"));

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
            "egrep" | "rg" => Dialect::Extended,
            "fgrep" => Dialect::Fixed,
            _ => Dialect::Basic,
        };
        rec = tool == "rg";
        a = &a[1..];
    } else {
        return None;
    }
    let (mut pats, mut rest) = (Vec::new(), Vec::new());
    let (mut from_file, mut context) = (false, false);
    let mut i = 0;
    while i < a.len() {
        let t = a[i].as_str();
        if t == "--" {
            rest.extend(a[i + 1..].iter().cloned());
            break;
        }
        if t.starts_with('-') && t != "-" {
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
                } else if flags.contains('E') || flags.contains('P') {
                    dialect = Dialect::Extended;
                }
                if flags.contains('r') || flags.contains('R') {
                    rec = true;
                }
            } else if t == "--fixed-strings" {
                dialect = Dialect::Fixed;
            } else if t == "--extended-regexp" || t == "--perl-regexp" {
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
    }
    if tool == "git" {
        rest.retain(|r| !GIT_REV.is_match(r));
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
    })
}

/// A pattern's alternatives: `\|` in a basic regex, an unescaped `|` in an extended one.
fn alternatives(p: &str, dialect: Dialect) -> Vec<String> {
    match dialect {
        Dialect::Fixed => vec![p.to_owned()],
        Dialect::Basic => p.split("\\|").map(str::to_owned).collect(),
        Dialect::Extended => {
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

fn judge_grep(g: &Grep, cx: &Context) -> Verdict {
    if g.paths.is_empty() || !g.paths.iter().any(|p| cx.guarded(p)) {
        return Verdict::of("allow");
    }
    if g.paths.iter().any(|p| unknown(p)) {
        return Verdict::of("allow-unknown");
    }
    if g.paths.iter().all(|p| p.ends_with(".md"))
        && !g.pats.is_empty()
        && g.pats
            .iter()
            .all(|p| p.trim_start_matches('^').starts_with('#'))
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
    if g.from_file || g.pats.is_empty() {
        return Verdict::about("deny-regex", &g.paths);
    }
    let plain = g.pats.iter().all(|p| {
        alternatives(p, g.dialect)
            .iter()
            .all(|alt| literal(alt, g.dialect))
    });
    if plain {
        return Verdict::of("allow-literal");
    }
    Verdict::about("deny-regex", &g.paths)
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
    let files: Vec<String> = ops.iter().map(|p| cx.norm(d, p)).collect();
    if !files.iter().any(|p| cx.guarded(p)) {
        return Verdict::of("allow");
    }
    if files.iter().any(|p| unknown(p)) {
        return Verdict::of("allow-unknown");
    }
    Verdict::about(if in_place { "deny-edit" } else { "deny-read" }, &files)
}

static REDIRECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:>>?|\btee(?:\s+-a)?)\s*([^\s;&|<>]+)").expect("a fixed pattern")
});

/// The served file a heredoc is written into, if any.
fn heredoc_write(cmd: &str, cwd: &str, cx: &Context) -> Option<String> {
    if !cmd.contains("<<") {
        return None;
    }
    REDIRECT.captures_iter(cmd).find_map(|m| {
        let p = m[1].trim_matches(|c| c == '"' || c == '\'');
        if p.starts_with("/dev/") || p.starts_with('&') || unknown(p) {
            return None;
        }
        let p = cx.norm(cwd, p);
        cx.guarded(&p).then_some(p)
    })
}

/// The order refusals rank in when a line holds several: the first named wins.
const ORDER: &[&str] = &[
    "deny-def",
    "deny-body",
    "deny-headings",
    "deny-regex",
    "deny-edit",
    "deny-read",
];

fn rank(rule: &str) -> usize {
    ORDER.iter().position(|r| *r == rule).unwrap_or(ORDER.len())
}

/// The verdict on CMD run in CWD.
pub fn judge(cmd: &str, cwd: &Path, cx: &Context) -> Verdict {
    let cwd = cwd.display().to_string();
    if let Some(p) = heredoc_write(cmd, &cwd, cx) {
        return Verdict::about("deny-heredoc", &[p]);
    }
    let Some(segs) = segments(cmd, &cwd, cx) else {
        return Verdict::of("allow-unparsed");
    };
    for pair in segs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if b.piped && FILTERS.contains(&b.argv[0].as_str()) {
            let files = reader_files(&a.argv, &a.dir, cx);
            if files.iter().any(|f| cx.guarded(f) && !unknown(f)) {
                return Verdict::about("deny-pipe", &files);
            }
        }
    }
    let mut worst = Verdict::of("allow");
    for s in segs.iter().filter(|s| !s.piped) {
        let v = if TEXT_TOOLS.contains(&s.argv[0].as_str()) {
            judge_text(&s.argv, &s.dir, cx)
        } else {
            match parse_grep(&s.argv, &s.dir, cx) {
                Some(g) => judge_grep(&g, cx),
                None => Verdict::of("allow"),
            }
        };
        if v.denies() {
            if !worst.denies() || rank(&v.rule) < rank(&worst.rule) {
                worst = v;
            }
        } else if !worst.denies() && v.rule != "allow" {
            worst = v;
        }
    }
    worst
}

// ---------------------------------------------------------------- messages

/// The MCP tool TOOL of SERVER as the agent names it.
fn tool(cx: &Context, server: &str, tool: &str) -> String {
    match cx.kind.as_str() {
        "opencode" => format!("{server}_{tool}"),
        _ => format!("mcp__{server}__{tool}"),
    }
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

const RULE: &str = " Rule: the search-and-edit hook (`ratatoskr agents setup` installed it; docs/guide/agents.md).";

/// The refusal's text: what to call instead. Empty for an allow.
pub fn message(v: &Verdict, cx: &Context) -> String {
    if !v.denies() {
        return String::new();
    }
    let t = target(v, cx);
    let server = t.map_or("drgnx-search", |s| s.server.as_str());
    let code = server != "drgnx-search";
    let wt = match t {
        Some(s) if s.worktree => format!(" worktree=\"{}\"", s.root.display()),
        _ => String::new(),
    };
    let read = "then Read with offset and limit at the line range it gives";
    let path = v
        .paths
        .first()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let text = match v.rule.as_str() {
        "deny-def" => {
            let call = match v.names.as_slice() {
                [one] => format!("{} name=\"{one}\" match=exact", tool(cx, server, "symbols")),
                several => format!(
                    "{} names=[{}]",
                    tool(cx, server, "symbols"),
                    several
                        .iter()
                        .map(|n| format!("\"{n}\""))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            };
            format!(
                "Refused: a definition lookup by grep. One call answers it: {call}{wt} (file, line range, \
                 signature); {read}."
            )
        }
        "deny-body" => format!(
            "Refused: reading code through grep context lines. Get the range from {} (name=...{wt}) or {} \
             (path=...{wt}), {read}.",
            tool(cx, server, "symbols"),
            tool(cx, server, "outline"),
        ),
        "deny-headings" => format!(
            "Refused: a document's headings by grep. One call lists them with their line ranges: {} \
             path=\"{path}\"{wt}; {read}.",
            tool(cx, server, "outline"),
        ),
        "deny-regex" => format!(
            "Refused: a regex search over {}. Ask {}{wt} query=\"<your question or the name>\". grep stays allowed \
             for exact strings and names: -F, plain words, or several as a\\|b.",
            if code { "code" } else { "the project's files" },
            tool(cx, server, "search"),
        ),
        "deny-pipe" => format!(
            "Refused: a project file read through a pipe (cat/head/tail/git show FILE | grep/sed/awk). Read it with \
             offset and limit; for its sections use {}{wt}; to find something in it, grep the file itself for the \
             exact string.",
            tool(cx, server, "outline"),
        ),
        "deny-read" => {
            "Refused: sed/awk/perl reading a project file. Read it (offset and limit); change it with Edit.".into()
        }
        "deny-edit" => {
            "Refused: an in-place sed/perl edit of a project file. Read, then Edit (or Write for a new file).".into()
        }
        _ => "Refused: a heredoc written into a project file. Edit to add to a file, Write for a new one.".into(),
    };
    text + RULE
}

/// The hook's answer to INPUT (the agent's hook JSON: `tool_input.command`, `cwd`): the verdict and what to print
/// (Claude Code's `hookSpecificOutput` deny, none for an allow).
pub fn decide(input: &Value, cx: &Context) -> (Verdict, Option<String>) {
    let cmd = input["tool_input"]["command"].as_str().unwrap_or_default();
    if cmd.is_empty() {
        return (Verdict::of("allow"), None);
    }
    let cwd = input["cwd"].as_str().unwrap_or("/");
    let v = judge(cmd, Path::new(cwd), cx);
    if !v.denies() {
        return (v, None);
    }
    let out = json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": message(&v, cx),
    }});
    (v, Some(out.to_string()))
}
