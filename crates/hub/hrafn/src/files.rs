//! The strict file list: which files of a project Hrafn indexes, with their git blob, class and language.
//!
//! Git is behind the [`Git`] trait (`GitCli` under the `host` feature), file bytes are read through `eitri` (pinned
//! fds, bounded, never following a link), and the hub's deny-list check is the `allow` closure.

use crate::chunk::Kinds;
use crate::rules::{
    Admit, Allow, Decision, Kept, Layer, List, RuleSet, Rules, Verdict, builtin_rules,
};
use crate::unread::{Found, Unread, read_or_why};
use skald::manifest::MAX_LANG_NAME;
use std::collections::HashSet;
use std::io;
use std::os::fd::AsFd;
use std::path::Path;
use std::sync::Arc;

/// Files over this size are not indexed.
pub const MAX_FILE_BYTES: u64 = 1 << 20;
/// A `.drgnx/search.toml` over this size cannot be read.
const SEARCH_TOML_MAX: u64 = 64 * 1024;
/// A file with a NUL byte among its first this-many bytes is binary.
pub(crate) const BINARY_PROBE: usize = 8000;
/// Generated-file markers are looked for in this many first lines.
const MARKER_LINES: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Code,
    Test,
    Docs,
}

/// A file's language: the name the index stores. A pack gives it (`[hrafn] lang`); Org, Markdown, notebooks and plain
/// text are the core's own readers. The name is held in the value, so that it needs no snapshot of the languages.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Lang {
    len: u8,
    name: [u8; MAX_LANG_NAME],
}

impl std::fmt::Debug for Lang {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Lang({:?})", self.as_str())
    }
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Code => "code",
            Class::Test => "test",
            Class::Docs => "docs",
        }
    }
}

impl Lang {
    /// The one language whose names drgnx resolves and whose code it moves.
    pub const RUST: Lang = Lang::named("rust");
    pub const ORG: Lang = Lang::named("org");
    pub const MARKDOWN: Lang = Lang::named("markdown");
    pub const NOTEBOOK: Lang = Lang::named("notebook");
    pub const TEXT: Lang = Lang::named("text");

    /// A name of the core. One that is too long stops the build.
    const fn named(name: &str) -> Lang {
        let bytes = name.as_bytes();
        assert!(bytes.len() <= MAX_LANG_NAME);
        let mut held = [0; MAX_LANG_NAME];
        let mut i = 0;
        while i < bytes.len() {
            held[i] = bytes[i];
            i += 1;
        }
        Lang {
            len: bytes.len() as u8,
            name: held,
        }
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.name[..usize::from(self.len)]).unwrap_or("text")
    }

    /// The language of the pack that gives this name (`[hrafn] lang`): only the registry calls it. None for a name
    /// that is too long, which the reader of manifests refuses; a name is never cut.
    pub(crate) fn of_pack(name: &str) -> Option<Lang> {
        (name.len() <= MAX_LANG_NAME).then(|| Lang::named(name))
    }

    /// [`crate::chunk::Kinds::lang`] of the set that a test build has.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn parse(name: &str) -> Lang {
        crate::chunk::registry::Kinds::opened().lang(name)
    }
}

/// The project's user layer (`search.rules`) and `search.off`, as the hub resolved them. The repo's layer is
/// `.drgnx/search.toml`, read at every listing ([`read_repo`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub user: RuleSet,
    pub off: bool,
}

/// One listed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub path: String,
    pub blob: String,
    pub class: Class,
    pub lang: Lang,
    pub generated: bool,
    /// False under a `no-embed` rule: its chunks are written with no vectors wanted.
    pub embed: bool,
    pub size: u64,
    /// The sha256 of the bytes the listing read (none: not known). Tier 1 stores the row only when the bytes it reads
    /// are these: a file written between the listing and the read stays dirty for the next pass.
    pub digest: Option<[u8; 32]>,
    /// Whether its content is parsed (symbols, chunks, vectors). False for a file listed for the exact modes alone: a
    /// dot path, a secret-looking name, one `.gitattributes` marks generated or vendored, a binary one or one over
    /// [`MAX_FILE_BYTES`] (see [`list`]).
    pub parsed: bool,
}

/// What the file list needs of git. Paths are relative to `root`, with `/` separators.
pub trait Git {
    /// Tracked files and untracked files that are not ignored; never a nested repository (see `nested`).
    fn ls_files(&self, b: &saman::Blocking, root: &Path) -> io::Result<Vec<String>>;
    /// The subset of `paths` that [`ls_files`](Self::ls_files) lists (tracked, or untracked and not ignored): what a save
    /// of a path no row names asks, without listing the tree.
    fn present(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> io::Result<Vec<String>> {
        let all: HashSet<String> = self.ls_files(b, root)?.into_iter().collect();
        Ok(paths.iter().filter(|p| all.contains(*p)).cloned().collect())
    }
    /// The files git ignores, sorted (what an exact query that includes ignored files reads besides the snapshot).
    fn ignored(&self, b: &saman::Blocking, root: &Path) -> io::Result<Vec<String>>;
    /// The git blob id of each path's working-tree content (so an uncommitted edit changes it).
    fn blobs(&self, b: &saman::Blocking, root: &Path, paths: &[String]) -> io::Result<Vec<String>>;
    fn head(&self, b: &saman::Blocking, root: &Path) -> io::Result<String>;
    /// Directories that are repositories of their own (untracked clones and submodules), without a trailing `/`.
    fn nested(&self, b: &saman::Blocking, root: &Path) -> io::Result<Vec<String>>;
    /// The subset of `paths` marked `linguist-generated` or `linguist-vendored` by `.gitattributes`.
    fn generated(
        &self,
        b: &saman::Blocking,
        root: &Path,
        paths: &[String],
    ) -> io::Result<Vec<String>>;
    /// The last `limit` commits reachable from HEAD that are not merges, newest first, with the lines each changed
    /// (the eval's source of questions).
    fn history(&self, b: &saman::Blocking, root: &Path, limit: usize) -> io::Result<Vec<Commit>>;
    /// A file's bytes as of `rev`.
    fn show(&self, b: &saman::Blocking, root: &Path, rev: &str, path: &str) -> io::Result<Vec<u8>>;
}

/// One commit of the history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub id: String,
    /// Committer time, seconds since the epoch.
    pub time: i64,
    pub subject: String,
    pub changes: Vec<Change>,
}

/// The lines one commit changed in one file (in the file as the commit left it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    /// The commit created the file.
    pub added: bool,
    /// First and last line (1-based, inclusive) of each hunk that adds or changes lines; a pure deletion has none.
    pub hunks: Vec<(u32, u32)>,
}

/// The `-U0` log of `git log -p`, parsed. Commits start at a `\x01id\0time\0subject` line.
#[cfg(feature = "host")]
fn parse_history(text: &str) -> Vec<Commit> {
    let mut out: Vec<Commit> = Vec::new();
    let mut added = false;
    for line in text.lines() {
        if let Some(head) = line.strip_prefix('\u{1}') {
            let mut f = head.splitn(3, '\0');
            out.push(Commit {
                id: f.next().unwrap_or("").to_string(),
                time: f.next().and_then(|t| t.parse().ok()).unwrap_or(0),
                subject: f.next().unwrap_or("").to_string(),
                changes: Vec::new(),
            });
        } else if let Some(c) = out.last_mut() {
            if line.starts_with("--- ") {
                added = line == "--- /dev/null";
            } else if let Some(path) = line.strip_prefix("+++ b/") {
                c.changes.push(Change {
                    path: path.to_string(),
                    added,
                    hunks: Vec::new(),
                });
            } else if line.starts_with("+++ ") {
                // /dev/null: a deleted file
                c.changes.push(Change {
                    path: String::new(),
                    added: false,
                    hunks: Vec::new(),
                });
            } else if let Some(rest) = line.strip_prefix("@@ ")
                && let Some(new) = rest.split(' ').nth(1).and_then(|s| s.strip_prefix('+'))
                && let Some(ch) = c.changes.last_mut()
            {
                let (start, count) = new.split_once(',').unwrap_or((new, "1"));
                if let (Ok(s), Ok(n)) = (start.parse::<u32>(), count.parse::<u32>())
                    && n > 0
                {
                    ch.hunks.push((s, s + n - 1));
                }
            }
        }
    }
    for c in &mut out {
        c.changes.retain(|ch| !ch.path.is_empty());
    }
    out
}

#[cfg(feature = "host")]
pub use cli::{GitCli, ignored_dirs, is_ignored_dir};

#[cfg(feature = "host")]
pub(crate) mod cli {
    use super::Git;
    use crate::proc;
    use std::io;
    use std::path::Path;

    /// The `git` executable.
    pub struct GitCli;

    fn failed(args: &[&str], out: &draugr::Output) -> io::Error {
        io::Error::other(format!(
            "git {}: {}",
            args.join(" "),
            out.stderr_text().trim()
        ))
    }

    /// `git` with no input whose exit 1 means "no answer" (`symbolic-ref -q`, `rev-parse -q --verify`, `config`).
    pub(crate) fn try_run(
        b: &saman::Blocking,
        root: &Path,
        args: &[&str],
    ) -> io::Result<Option<Vec<u8>>> {
        let out = proc::git(b, root, args, Vec::new())?;
        match out.status.code() {
            Some(0) => Ok(Some(out.stdout)),
            Some(1) => Ok(None),
            _ => Err(failed(args, &out)),
        }
    }

    pub(crate) fn run(
        b: &saman::Blocking,
        root: &Path,
        args: &[&str],
        input: Vec<u8>,
    ) -> io::Result<Vec<u8>> {
        let out = proc::git(b, root, args, input)?;
        if !out.status.success() {
            return Err(failed(args, &out));
        }
        Ok(out.stdout)
    }

    /// The directories of ROOT git ignores as a whole (`dir/`, root-relative): what a watcher leaves unwatched.
    pub fn ignored_dirs(b: &saman::Blocking, root: &Path) -> io::Result<Vec<String>> {
        let out = run(
            b,
            root,
            &[
                "ls-files",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
            ],
            vec![],
        )?;
        Ok(nul_list(&out)
            .into_iter()
            .filter(|p| p.ends_with('/'))
            .collect())
    }

    /// The files of ROOT git ignores (root-relative), sorted; never inside a nested repository. `ls-files` runs no
    /// filter or hook, so both doors ask it.
    pub(crate) fn ignored_files(b: &saman::Blocking, root: &Path) -> io::Result<Vec<String>> {
        let out = run(
            b,
            root,
            &[
                "ls-files",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
            ],
            vec![],
        )?;
        let mut all: Vec<String> = nul_list(&out)
            .into_iter()
            .filter(|p| !p.ends_with('/'))
            .collect();
        all.sort();
        Ok(all)
    }

    /// Whether git ignores the directory REL (root-relative) of ROOT.
    pub fn is_ignored_dir(b: &saman::Blocking, root: &Path, rel: &Path) -> bool {
        let mut dir = rel.to_string_lossy().into_owned();
        dir.push('/');
        proc::git(b, root, &["check-ignore", "-q", "--", &dir], Vec::new())
            .is_ok_and(|o| o.status.success())
    }

    pub(crate) fn nul_list(bytes: &[u8]) -> Vec<String> {
        bytes
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect()
    }

    impl Git for GitCli {
        fn history(
            &self,
            b: &saman::Blocking,
            root: &Path,
            limit: usize,
        ) -> io::Result<Vec<super::Commit>> {
            let n = format!("-n{limit}");
            let out = run(
                b,
                root,
                &[
                    "log",
                    "--no-merges",
                    "--no-color",
                    "--no-ext-diff",
                    "-M",
                    "-U0",
                    "-p",
                    &n,
                    "--format=%x01%H%x00%ct%x00%s",
                ],
                vec![],
            )?;
            Ok(super::parse_history(&String::from_utf8_lossy(&out)))
        }

        fn show(
            &self,
            b: &saman::Blocking,
            root: &Path,
            rev: &str,
            path: &str,
        ) -> io::Result<Vec<u8>> {
            run(b, root, &["show", &format!("{rev}:{path}")], vec![])
        }

        fn ls_files(&self, b: &saman::Blocking, root: &Path) -> io::Result<Vec<String>> {
            let tracked = run(b, root, &["ls-files", "-z"], vec![])?;
            let others = run(
                b,
                root,
                &["ls-files", "-z", "--others", "--exclude-standard"],
                vec![],
            )?;
            let mut all: Vec<String> = nul_list(&tracked)
                .into_iter()
                .chain(nul_list(&others))
                .filter(|p| !p.ends_with('/'))
                .collect();
            all.sort();
            all.dedup();
            Ok(all)
        }

        fn present(
            &self,
            b: &saman::Blocking,
            root: &Path,
            paths: &[String],
        ) -> io::Result<Vec<String>> {
            if paths.is_empty() {
                return Ok(vec![]);
            }
            // literal pathspecs: a name with a glob character is that name
            let mut args = vec![
                "--literal-pathspecs",
                "ls-files",
                "-z",
                "--cached",
                "--others",
            ];
            args.extend(["--exclude-standard", "--"]);
            args.extend(paths.iter().map(String::as_str));
            let out = run(b, root, &args, vec![])?;
            let mut found: Vec<String> = nul_list(&out)
                .into_iter()
                .filter(|p| !p.ends_with('/'))
                .collect();
            found.sort();
            found.dedup();
            Ok(found)
        }

        fn ignored(&self, b: &saman::Blocking, root: &Path) -> io::Result<Vec<String>> {
            ignored_files(b, root)
        }

        fn blobs(
            &self,
            b: &saman::Blocking,
            root: &Path,
            paths: &[String],
        ) -> io::Result<Vec<String>> {
            if paths.is_empty() {
                return Ok(vec![]);
            }
            let input = paths.join("\n") + "\n";
            let out = run(
                b,
                root,
                &["hash-object", "--stdin-paths"],
                input.into_bytes(),
            )?;
            let ids: Vec<String> = String::from_utf8_lossy(&out)
                .lines()
                .map(str::to_string)
                .collect();
            if ids.len() != paths.len() {
                return Err(io::Error::other(
                    "git hash-object answered a different count",
                ));
            }
            Ok(ids)
        }

        fn head(&self, b: &saman::Blocking, root: &Path) -> io::Result<String> {
            let out = run(b, root, &["rev-parse", "HEAD"], vec![])?;
            Ok(String::from_utf8_lossy(&out).trim().to_string())
        }

        fn nested(&self, b: &saman::Blocking, root: &Path) -> io::Result<Vec<String>> {
            // An untracked repository is listed as `dir/`; a submodule is a gitlink (mode 160000) in the index.
            let others = run(
                b,
                root,
                &["ls-files", "-z", "--others", "--exclude-standard"],
                vec![],
            )?;
            let mut out: Vec<String> = nul_list(&others)
                .into_iter()
                .filter(|p| p.ends_with('/'))
                .map(|p| p.trim_end_matches('/').to_string())
                .collect();
            let staged = run(b, root, &["ls-files", "-z", "-s"], vec![])?;
            for rec in nul_list(&staged) {
                // "<mode> <blob> <stage>\t<path>"
                if let Some((meta, path)) = rec.split_once('\t')
                    && meta.starts_with("160000")
                {
                    out.push(path.to_string());
                }
            }
            out.sort();
            out.dedup();
            Ok(out)
        }

        fn generated(
            &self,
            b: &saman::Blocking,
            root: &Path,
            paths: &[String],
        ) -> io::Result<Vec<String>> {
            if paths.is_empty() {
                return Ok(vec![]);
            }
            let mut input = Vec::new();
            for p in paths {
                input.extend_from_slice(p.as_bytes());
                input.push(0);
            }
            let out = run(
                b,
                root,
                &[
                    "check-attr",
                    "-z",
                    "--stdin",
                    "linguist-generated",
                    "linguist-vendored",
                ],
                input,
            )?;
            // path NUL attribute NUL value NUL, repeated
            let f = nul_list(&out);
            let mut hit = Vec::new();
            for rec in f.chunks(3) {
                if let [path, _attr, value] = rec
                    && (value == "set" || value == "true")
                {
                    hit.push(path.clone());
                }
            }
            hit.sort();
            hit.dedup();
            Ok(hit)
        }
    }
}

/// A `drgnx-search-config` glob as tokens: `*` and `?` stay within one path component, `**/` is any number of
/// directories, `**` anything; a glob without `/` matches at any depth, a trailing `/` means everything below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tok {
    Lit(char),
    Star,
    One,
    Dirs,
    Any,
}

fn glob_tokens(glob: &str) -> Vec<Tok> {
    let glob = if glob.ends_with('/') {
        format!("{glob}**")
    } else if glob.contains('/') {
        glob.to_string()
    } else {
        format!("**/{glob}")
    };
    tokens(&glob)
}

/// GLOB's tokens as written: no depth rule and no trailing-slash rule.
pub(crate) fn tokens(glob: &str) -> Vec<Tok> {
    let cs: Vec<char> = glob.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        match cs[i] {
            '*' if cs.get(i + 1) == Some(&'*') => {
                if cs.get(i + 2) == Some(&'/') {
                    out.push(Tok::Dirs);
                    i += 3;
                } else {
                    out.push(Tok::Any);
                    i += 2;
                }
            }
            '*' => {
                out.push(Tok::Star);
                i += 1;
            }
            '?' => {
                out.push(Tok::One);
                i += 1;
            }
            c => {
                out.push(Tok::Lit(c));
                i += 1;
            }
        }
    }
    out
}

pub(crate) fn tok_match(toks: &[Tok], text: &[char]) -> bool {
    let Some((first, rest)) = toks.split_first() else {
        return text.is_empty();
    };
    match first {
        Tok::Lit(c) => text.first() == Some(c) && tok_match(rest, &text[1..]),
        Tok::One => text.first().is_some_and(|c| *c != '/') && tok_match(rest, &text[1..]),
        Tok::Any => (0..=text.len()).any(|n| tok_match(rest, &text[n..])),
        Tok::Star => {
            let run = text.iter().take_while(|c| **c != '/').count();
            (0..=run).any(|n| tok_match(rest, &text[n..]))
        }
        // zero directories, or any prefix that ends in a `/`
        Tok::Dirs => {
            tok_match(rest, text)
                || text
                    .iter()
                    .enumerate()
                    .any(|(i, c)| *c == '/' && tok_match(rest, &text[i + 1..]))
        }
    }
}

/// A compiled glob: a configuration glob (the depth rules above) or one taken as written (a `.gitignore` pattern,
/// placed by its reader).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Glob(Vec<Tok>);

impl Glob {
    pub(crate) fn config(glob: &str) -> Glob {
        Glob(glob_tokens(glob))
    }

    pub(crate) fn exact(glob: &str) -> Glob {
        Glob(tokens(glob))
    }

    pub(crate) fn matches(&self, path: &str) -> bool {
        let text: Vec<char> = path.chars().collect();
        tok_match(&self.0, &text)
    }
}

/// The most globs that one string of a glob list stands for.
const ALTERNATIVES_MAX: usize = 256;

/// The globs that LIST, one string of a glob list, stands for. It may hold several, comma-separated, and `{a,b}` stands
/// for each of its alternatives, as a shell reads it: a comma inside braces separates no globs. A brace with no comma of
/// its own is itself. A string with more than [`ALTERNATIVES_MAX`] alternatives is kept as it is written.
pub fn globs_of(list: &str) -> Vec<String> {
    let mut todo = Vec::new();
    let (mut depth, mut from) = (0usize, 0);
    for (i, c) in list.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                todo.push(list[from..i].to_owned());
                from = i + 1;
            }
            _ => {}
        }
    }
    todo.push(list[from..].to_owned());
    todo.reverse();
    let mut out = Vec::new();
    while let Some(glob) = todo.pop() {
        match alternatives(&glob) {
            Some(all) if todo.len() + out.len() + all.len() <= ALTERNATIVES_MAX => {
                todo.extend(all.into_iter().rev());
            }
            Some(_) => return vec![list.trim().to_owned()],
            None => {
                let glob = glob.trim();
                if !glob.is_empty() {
                    out.push(glob.to_owned());
                }
            }
        }
    }
    out
}

/// GLOB with its first braces that hold alternatives written out, one glob each. None when it has no such braces.
fn alternatives(glob: &str) -> Option<Vec<String>> {
    for (open, _) in glob.match_indices('{') {
        let (mut depth, mut from) = (0usize, open + 1);
        let mut parts = Vec::new();
        for (i, c) in glob[open + 1..].char_indices() {
            let i = open + 1 + i;
            match c {
                '{' => depth += 1,
                '}' if depth > 0 => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(&glob[from..i]);
                    from = i + 1;
                }
                '}' => {
                    if parts.is_empty() {
                        break;
                    }
                    parts.push(&glob[from..i]);
                    let (head, tail) = (&glob[..open], &glob[i + 1..]);
                    return Some(parts.iter().map(|p| format!("{head}{p}{tail}")).collect());
                }
                _ => {}
            }
        }
    }
    None
}

/// The globs a query narrows its files with: a path stays when it matches one of INCLUDE (any path when there is none)
/// and none of EXCLUDE. Each string may hold several globs ([`globs_of`]); a glob has the configuration's depth
/// rules (no `/`: any depth; a trailing `/`: everything below). With [`PathGlobs::only`] a path must also be one of a
/// fixed set of files (a git scope's).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathGlobs {
    include: Vec<Glob>,
    exclude: Vec<Glob>,
    files: Option<std::collections::HashSet<String>>,
}

impl PathGlobs {
    pub fn new(include: &[String], exclude: &[String]) -> PathGlobs {
        let globs = |list: &[String]| -> Vec<Glob> {
            list.iter()
                .flat_map(|s| globs_of(s))
                .map(|g| Glob::config(&g))
                .collect()
        };
        PathGlobs {
            include: globs(include),
            exclude: globs(exclude),
            files: None,
        }
    }

    /// These globs, and only the paths in FILES.
    pub fn only(mut self, files: std::collections::HashSet<String>) -> PathGlobs {
        self.files = Some(files);
        self
    }

    /// Whether nothing narrows the paths (every path stays).
    pub fn is_empty(&self) -> bool {
        self.include.is_empty() && self.exclude.is_empty() && self.files.is_none()
    }

    /// Whether PATH (relative to the root, `/`-separated) stays.
    pub fn allows(&self, path: &str) -> bool {
        (self.include.is_empty() || self.include.iter().any(|g| g.matches(path)))
            && !self.exclude.iter().any(|g| g.matches(path))
            && self.files.as_ref().is_none_or(|f| f.contains(path))
    }
}

/// The dot folders of the project's own tools: their files are code and docs of the project, and are indexed.
const TOOL_DOT_FOLDERS: [&str; 3] = [".drgnx", ".githooks", ".cargo"];

/// The path has a component that starts with a dot, and is not one of the [`TOOL_DOT_FOLDERS`].
pub(crate) fn dot_path(path: &str) -> bool {
    path.split('/')
        .any(|c| c.starts_with('.') && !TOOL_DOT_FOLDERS.contains(&c))
}

/// Who asks a query: the user, from the editor's own UI, or an agent (the MCP tools, a job, the CLI an agent runs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Caller {
    User,
    #[default]
    Agent,
}

/// The one admission's rule on a path's name, the same for every mode (one-engine design §3a.1, §3a.2): a dot path is
/// out unless the query includes ignored files; a secret-looking name is out for an agent whatever it asks, and for the
/// user unless the query includes ignored files.
pub fn visible_name(path: &str, include_ignored: bool, caller: Caller) -> bool {
    visible_flags(name_flags(path), include_ignored, caller)
}

/// The path's name looks like a secret.
pub(crate) const NAME_SENSITIVE: u8 = 1;
/// The path has a component that starts with a dot.
pub(crate) const NAME_DOT: u8 = 2;

/// The bits of PATH's name that [`visible_name`] reads (a snapshot keeps them per file, so a scan does not look at names).
pub(crate) fn name_flags(path: &str) -> u8 {
    u8::from(stig::secret::named(path)) * NAME_SENSITIVE + u8::from(dot_path(path)) * NAME_DOT
}

/// [`visible_name`] from a name's [`name_flags`].
pub(crate) fn visible_flags(flags: u8, include_ignored: bool, caller: Caller) -> bool {
    if flags & NAME_SENSITIVE != 0 {
        return include_ignored && caller == Caller::User;
    }
    include_ignored || flags & NAME_DOT == 0
}

/// Whether BYTES hold a secret: the file is not listed, whatever its name. The rule is [`stig::secret::content`].
pub use stig::secret::content as secret_content;

fn is_test(kinds: &Kinds, path: &str) -> bool {
    let mut comps: Vec<&str> = path.split('/').collect();
    let name = comps.pop().unwrap_or("");
    comps.iter().any(|c| *c == "test" || *c == "tests") || kinds.is_test_name(name)
}

pub(crate) fn lang_of(kinds: &Kinds, path: &str, head: &[u8]) -> Lang {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.').map(|(_, e)| e) {
        Some("org") => Lang::ORG,
        Some("md" | "markdown") => Lang::MARKDOWN,
        Some("ipynb") => Lang::NOTEBOOK,
        Some(ext) => {
            let lang = kinds.of_extension(ext);
            // a `.h` is C's, unless its text is C++
            if ext == "h" && lang.as_str() == "c" && looks_cpp(head) {
                kinds.lang("cpp")
            } else {
                lang
            }
        }
        None => shebang_lang(kinds, head),
    }
}

/// Whether the text of a `.h` is C++: a `namespace`, a `template <`, a `class NAME`, an access label (`public:`), a `::`
/// between names, or a standard include with no `.h` (`<vector>`), outside comments and preprocessor lines. One rule for
/// every reader of the file (the index, the debugger's inline values, search): a `.h` of a pure C project has none of
/// these and stays C; a header of a mixed project is judged on its own text. At most [`CPP_PROBE`] bytes are read.
fn looks_cpp(text: &[u8]) -> bool {
    let text = &text[..text.len().min(CPP_PROBE)];
    let text = String::from_utf8_lossy(text);
    let mut in_block = false;
    for raw in text.lines() {
        let mut line = raw.trim();
        if in_block {
            match line.find("*/") {
                Some(i) => {
                    line = line[i + 2..].trim();
                    in_block = false;
                }
                None => continue,
            }
        }
        if line.starts_with("/*") {
            if !line.contains("*/") {
                in_block = true;
            }
            continue;
        }
        if line.starts_with("//") || line.starts_with('*') {
            continue;
        }
        if let Some(inc) = line.strip_prefix('#') {
            let inc = inc.trim_start();
            if let Some(rest) = inc.strip_prefix("include") {
                let name = rest.trim().trim_start_matches(['<', '"']);
                let name = name.split(['>', '"']).next().unwrap_or("");
                if rest.trim().starts_with('<') && !name.is_empty() && !name.contains('.') {
                    return true;
                }
            }
            continue;
        }
        let code = line.split("//").next().unwrap_or(line);
        let word = |w: &str| {
            code.strip_prefix(w)
                .is_some_and(|r| r.starts_with(|c: char| c.is_whitespace() || c == '{' || c == '<'))
        };
        if word("namespace") || word("template") || word("class") || word("extern \"C++\"") {
            return true;
        }
        if matches!(code, "public:" | "private:" | "protected:") {
            return true;
        }
        let b = code.as_bytes();
        if (0..b.len().saturating_sub(2)).any(|i| {
            &b[i..i + 2] == b"::"
                && i > 0
                && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')
                && (b[i + 2].is_ascii_alphabetic() || b[i + 2] == b'_' || b[i + 2] == b'~')
        }) {
            return true;
        }
    }
    false
}

/// The version of the rules that give a file its language (`lang_of`): part of the index's language stamp, so a change to
/// those rules (an extension, the `.h` test) re-parses the files that were classified under the old ones. Bump it with them.
pub const LANG_RULES: u32 = 4;

/// How much of a `.h` the C++ test reads.
const CPP_PROBE: usize = 64 * 1024;

/// An extensionless file's language from its `#!` line: the first word whose base name a pack claims.
fn shebang_lang(kinds: &Kinds, head: &[u8]) -> Lang {
    if !head.starts_with(b"#!") {
        return Lang::TEXT;
    }
    let line = head.split(|b| *b == b'\n').next().unwrap_or(&[]);
    String::from_utf8_lossy(line)
        .split_whitespace()
        .find_map(|w| kinds.of_interpreter(w.rsplit('/').next().unwrap_or(w)))
        .unwrap_or(Lang::TEXT)
}

/// [`Kinds::classify`] of the set that a test build has.
#[cfg(any(test, feature = "test-hooks"))]
pub fn classify(path: &str, head: &[u8]) -> (Lang, Class) {
    Kinds::opened().classify(path, head)
}

pub(crate) fn class_of(kinds: &Kinds, path: &str, lang: Lang) -> Class {
    if is_test(kinds, path) {
        Class::Test
    } else if matches!(lang, Lang::ORG | Lang::MARKDOWN)
        || path.ends_with(".txt")
        || path.ends_with(".rst")
        || path.starts_with("docs/")
    {
        Class::Docs
    } else {
        Class::Code
    }
}

fn generated_by_name(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.ends_with("-autoloads.el")
        || name == "loaddefs.el"
        || name.ends_with(".lock")
        || name.contains(".min.")
}

fn generated_by_marker(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(BINARY_PROBE)];
    String::from_utf8_lossy(head)
        .lines()
        .take(MARKER_LINES)
        .any(|l| {
            let l = l.to_lowercase();
            l.contains("generated") || l.contains("do not edit")
        })
}

/// The repo's layer: `.drgnx/search.toml` of the checkout ROOT_FD pins. No file is an empty layer; one that is there but
/// cannot be read (not a regular file, empty, over 64 KiB, not TOML of the three lists) is an error, never the defaults.
pub(crate) fn read_repo_fd(b2: &saman::Blocking, root_fd: &eitri::Pinned) -> io::Result<RuleSet> {
    let bad = |why: String| io::Error::other(format!(".drgnx/search.toml cannot be read: {why}"));
    let dir = match eitri::open_beneath(
        b2,
        root_fd.fd.as_fd(),
        Path::new(".drgnx"),
        eitri::Kind::Dir,
    ) {
        Ok(d) => d,
        Err(eitri::FsError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(RuleSet::default());
        }
        Err(e) => return Err(bad(e.to_string())),
    };
    let bytes = match eitri::read_regular(
        b2,
        dir.fd.as_fd(),
        Path::new("search.toml"),
        SEARCH_TOML_MAX,
    ) {
        Ok(b) => b,
        Err(eitri::FsError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(RuleSet::default());
        }
        Err(e) => return Err(bad(e.to_string())),
    };
    if bytes.is_empty() {
        return Err(bad("it is empty".into()));
    }
    let text = String::from_utf8(bytes).map_err(|_| bad("it is not UTF-8".into()))?;
    crate::rules::parse_toml(&text).map_err(|e| bad(e.to_string()))
}

/// The repository's own rules, a file of its base checkout.
pub const REPO_FILE: &str = ".drgnx/search.toml";

/// [`read_repo_fd`] for the checkout at ROOT.
pub fn read_repo(b: &saman::Blocking, root: &Path) -> io::Result<RuleSet> {
    let root_fd = eitri::open_path(b, root, eitri::Kind::Dir)
        .map_err(|e| io::Error::other(format!("project root: {e}")))?;
    read_repo_fd(b, &root_fd)
}

/// What the rules say of PATH of the checkout ROOT, and why: the three layers, then `.gitattributes` (a file it marks
/// `linguist-generated` or `linguist-vendored` is ignored by default), then what a read refuses (not a regular file,
/// over 1 MiB, binary).
pub fn why(
    b: &saman::Blocking,
    root: &Path,
    git: &dyn Git,
    config: &Config,
    allow: &Allow<'_>,
    path: &str,
) -> io::Result<Decision> {
    let root_fd = eitri::open_path(b, root, eitri::Kind::Dir)
        .map_err(|e| io::Error::other(format!("project root: {e}")))?;
    let repo = read_repo_fd(b, &root_fd)?;
    let rules = Rules::new(&builtin_rules(), &repo, &config.user, &git.nested(b, root)?);
    let d = if config.off {
        refusal("search is off for this project")
    } else {
        rules.decide(b, path, allow)
    };
    if d.verdict == Verdict::Ignored {
        return Ok(d);
    }
    if !git.generated(b, root, &[path.to_string()])?.is_empty() {
        return Ok(Decision {
            verdict: Verdict::Ignored,
            layer: Layer::Builtin,
            rule: Some(".gitattributes linguist-generated or linguist-vendored".into()),
            list: List::Ignore,
        });
    }
    // the rules above do not know git: a file that `.gitignore` or `.git/info/exclude` hides is not in the file list
    if git.present(b, root, &[path.to_string()])?.is_empty() {
        return Ok(refusal(
            "git does not list it (it ignores the file, or the file is not there)",
        ));
    }
    match probe(b, &root_fd, path) {
        Probe::Text(_) => Ok(d),
        Probe::Secret => Ok(refusal(
            "its content is a secret (a private key, a token): never indexed",
        )),
        Probe::Unparsed | Probe::Gone => Ok(refusal(
            "not a regular file of at most 1 MiB without NUL bytes",
        )),
        Probe::Unread(_) => Ok(refusal(
            "it cannot be read now: its last text stays in the index",
        )),
    }
}

fn refusal(why: &str) -> Decision {
    Decision {
        verdict: Verdict::Ignored,
        layer: Layer::Builtin,
        rule: Some(why.into()),
        list: List::Default,
    }
}

/// PATH's bytes when its content can be indexed: a regular file (a link, a FIFO or a missing file is refused by the
/// read, which never follows a link), at most [`MAX_FILE_BYTES`], with no NUL among its first bytes.
pub(crate) fn read_admitted(
    b: &saman::Blocking,
    root_fd: &eitri::Pinned,
    path: &str,
) -> Option<Vec<u8>> {
    match probe(b, root_fd, path) {
        Probe::Text(bytes) => Some(bytes),
        Probe::Unparsed | Probe::Gone | Probe::Unread(_) | Probe::Secret => None,
    }
}

/// What a read of an admitted file gave.
pub(crate) enum Probe {
    /// A text file of at most [`MAX_FILE_BYTES`]: its bytes.
    Text(Vec<u8>),
    /// A regular file that is binary (a NUL among its first bytes) or larger: listed unparsed.
    Unparsed,
    /// No regular file is there (a link, a FIFO, nothing): not listed.
    Gone,
    /// It is there and cannot be read: not listed, and not a deletion ([`Found::unread`]).
    Unread(Unread),
    /// A text file whose content is a secret ([`secret_content`]): not listed, not read again.
    Secret,
}

/// PATH read as [`read_admitted`] reads it, saying why when it gives no bytes.
pub(crate) fn probe(b: &saman::Blocking, root_fd: &eitri::Pinned, path: &str) -> Probe {
    let read = || eitri::read_regular(b, root_fd.fd.as_fd(), Path::new(path), MAX_FILE_BYTES);
    match read_or_why(b, root_fd, path, read) {
        Ok(bytes) if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0) => Probe::Unparsed,
        Ok(bytes) if secret_content(&bytes) => Probe::Secret,
        Ok(bytes) => Probe::Text(bytes),
        Err((eitri::FsError::TooLarge { .. }, _)) => Probe::Unparsed,
        Err((_, why)) => why.map_or(Probe::Gone, Probe::Unread),
    }
}

/// The listed row of an admitted file: its BLOB, BYTES and whether its chunks are embedded (EMBED).
pub(crate) fn listed(
    kinds: &Kinds,
    path: String,
    blob: String,
    bytes: &[u8],
    embed: bool,
) -> Listed {
    Read::of(kinds, &path, blob, bytes).row(kinds, path, embed)
}

/// The listed row of a file listed unparsed: its BLOB and SIZE.
pub(crate) fn listed_unparsed(kinds: &Kinds, path: String, blob: String, size: u64) -> Listed {
    Read::unparsed(kinds, &path, blob, size).row(kinds, path, false)
}

/// The listed rows of FILES (a path and its bytes each), as the listing would give them for files git does not convert:
/// the rules' verdict, `.gitattributes`' marks and the read's refusals applied, the blob the bytes' own id. None for a
/// file the listing would leave out or list unparsed (and so a save leaves to the pass). The rules' inputs are read once
/// for the whole slice.
pub(crate) fn judge(
    b: &saman::Blocking,
    root: &Path,
    git: &dyn Git,
    config: &Config,
    allow: &Allow<'_>,
    files: &[(&str, &[u8])],
) -> io::Result<Vec<Option<Listed>>> {
    let mut out: Vec<Option<Listed>> = files.iter().map(|_| None).collect();
    if config.off || files.is_empty() {
        return Ok(out);
    }
    let root_fd = eitri::open_path(b, root, eitri::Kind::Dir)
        .map_err(|e| io::Error::other(format!("project root: {e}")))?;
    let repo = read_repo_fd(b, &root_fd)?;
    let rules = Rules::new(&builtin_rules(), &repo, &config.user, &git.nested(b, root)?);
    let mut parse: Vec<(usize, bool)> = Vec::new();
    for (i, (path, bytes)) in files.iter().enumerate() {
        if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0) || secret_content(bytes) {
            continue;
        }
        if let Admit::Parse { embed } = rules.admit(b, path, allow) {
            parse.push((i, embed));
        }
    }
    let names: Vec<String> = parse.iter().map(|(i, _)| files[*i].0.to_string()).collect();
    let attr: HashSet<String> = git.generated(b, root, &names)?.into_iter().collect();
    for (i, embed) in parse {
        let (path, bytes) = files[i];
        if !attr.contains(path) {
            out[i] = Some(listed(
                Kinds::opened(),
                path.to_string(),
                crate::exact::blob_id(bytes),
                bytes,
                embed,
            ));
        }
    }
    Ok(out)
}

/// What a file's content gives its listed row: everything but the rules' say on vectors.
#[derive(Clone)]
struct Read {
    blob: String,
    lang: Lang,
    /// A generated-file marker among its first lines.
    marked: bool,
    size: u64,
    /// The sha256 of the bytes read (none: not read, the file is listed unparsed).
    digest: Option<[u8; 32]>,
}

impl Read {
    /// A file listed unparsed: its BLOB and SIZE, its language from its name alone; its bytes are not read.
    fn unparsed(kinds: &Kinds, path: &str, blob: String, size: u64) -> Read {
        Read {
            blob,
            lang: lang_of(kinds, path, &[]),
            marked: false,
            size,
            digest: None,
        }
    }

    fn of(kinds: &Kinds, path: &str, blob: String, bytes: &[u8]) -> Read {
        use sha2::Digest;
        Read {
            digest: Some(sha2::Sha256::digest(bytes).into()),
            blob,
            // a `.h` is judged on its text, the others on a `#!` line at most
            lang: lang_of(
                kinds,
                path,
                &bytes[..bytes
                    .len()
                    .min(if path.ends_with(".h") { CPP_PROBE } else { 256 })],
            ),
            marked: generated_by_marker(bytes),
            size: bytes.len() as u64,
        }
    }

    /// Its listed row; EMBED: the rules want its chunks' vectors. A file whose bytes were not read is unparsed.
    fn row(self, kinds: &Kinds, path: String, embed: bool) -> Listed {
        let parsed = self.digest.is_some();
        Listed {
            class: class_of(kinds, &path, self.lang),
            generated: self.marked || generated_by_name(&path),
            embed: embed && parsed,
            lang: self.lang,
            size: self.size,
            digest: self.digest,
            blob: self.blob,
            path,
            parsed,
        }
    }
}

/// A file modified less than this before a listing began is read again by the next one: a write later in the same
/// timestamp tick would leave its status as it was (a 2-second tick on FAT, 1 on HFS+ and ext3, a jiffy on others).
const RACY: std::time::Duration = std::time::Duration::from_secs(2);

/// What one listing read, for the next to reuse: per admitted path, the file's status when it was read and what the
/// read gave (an unparsed file's blob and size alone), and the status of every `.gitattributes`. The next listing reads and
/// hashes again only the files whose status moved, and all of them when a `.gitattributes` did (its attributes and
/// clean filters go into every blob).
#[derive(Default)]
pub struct Snapshot {
    files: std::collections::HashMap<String, (eitri::Meta, Read)>,
    attributes: Vec<(String, Option<eitri::Meta>)>,
    /// The kinds that the reads of `files` were made with: with another, each file is read again.
    kinds: Option<Arc<Kinds>>,
}

/// What a listing read of a file now: its bytes, or, for a file listed unparsed, its size.
enum Fresh {
    Bytes(Vec<u8>),
    Unparsed(u64),
}

/// The files git ignores in the checkout ROOT that `include_ignored` may bring in: every one the one admission's
/// refusal lets through ([`Rules::out_whatever`]: no newline in the name, not inside a nested repository, not on the
/// hub's deny-list ALLOW). The rules' layers do not apply (the file is ignored already); names are still shown per
/// caller ([`visible_name`]).
pub fn ignored_admitted(
    b: &saman::Blocking,
    root: &Path,
    git: &dyn Git,
    allow: &Allow<'_>,
) -> io::Result<Vec<String>> {
    let none = RuleSet::default();
    let rules = Rules::new(&none, &none, &none, &git.nested(b, root)?);
    let mut paths = git.ignored(b, root)?;
    paths.retain(|p| !rules.out_whatever(b, p, allow));
    Ok(paths)
}

/// What a search of a checkout did not read, of what its caller asked about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// Files that the rules keep out of the index: no argument of a search brings them in.
    pub rules: bool,
    /// Dot paths and files that git ignores: `include_ignored` brings them in.
    pub ignored: bool,
}

/// The question of [`left_out`].
pub struct Looked<'a> {
    /// The files that the search was narrowed to.
    pub paths: &'a PathGlobs,
    /// The names that the caller wrote out, with no wildcard: each is looked at whatever the search found.
    pub named: &'a [String],
    /// The search found nothing: every file that `paths` keeps is looked at, else the `named` ones alone.
    pub nothing: bool,
    pub include_ignored: bool,
    /// Whether git ignores the folder of this name (none where plain git may not run).
    pub ignored_dir: &'a dyn Fn(&saman::Blocking, &str) -> bool,
}

/// Whether a search of the checkout ROOT left files out that Q asks about. It says nothing of a private file
/// ([`Rules::left_out`]): not of one on the deny-list (ALLOW), of one with a secret-looking name or of one in a nested
/// repository, so the answer is the same with and without such a file.
pub fn left_out(
    b: &saman::Blocking,
    root: &Path,
    git: &dyn Git,
    config: &Config,
    allow: &Allow<'_>,
    q: &Looked<'_>,
) -> io::Result<LeftOut> {
    let mut out = LeftOut::default();
    if config.off || (!q.nothing && q.named.is_empty()) {
        return Ok(out);
    }
    let root_fd = eitri::open_path(b, root, eitri::Kind::Dir)
        .map_err(|e| io::Error::other(format!("project root: {e}")))?;
    let repo = read_repo_fd(b, &root_fd)?;
    let rules = Rules::new(&builtin_rules(), &repo, &config.user, &git.nested(b, root)?);
    // a folder or a file that the caller chose: its dot paths are worth a word, the whole project's are not
    let narrowed = !q.paths.is_empty();
    if q.nothing {
        for path in git.ls_files(b, root)? {
            if !q.paths.allows(&path) {
                continue;
            }
            match rules.left_out(b, &path, allow) {
                Some(Kept::Rule) => out.rules = true,
                Some(Kept::Dot) if narrowed && !q.include_ignored => out.ignored = true,
                _ => {}
            }
            if out.rules && (out.ignored || q.include_ignored || !narrowed) {
                break;
            }
        }
    }
    for name in q.named {
        let at = root.join(name);
        if !q.paths.allows(name) || !eitri::fs::present(b, &at) {
            continue;
        }
        if eitri::fs::is_dir(b, &at) {
            out.ignored |=
                !q.include_ignored && !rules.private(b, name, allow) && (q.ignored_dir)(b, name);
            continue;
        }
        match rules.left_out(b, name, allow) {
            Some(Kept::Rule) => out.rules = true,
            Some(Kept::Dot) => out.ignored |= !q.include_ignored,
            None => {
                out.ignored |= !q.include_ignored
                    && !rules.private(b, name, allow)
                    && git.present(b, root, std::slice::from_ref(name))?.is_empty();
            }
        }
    }
    Ok(out)
}

/// The files of the project at `root` that Hrafn lists, sorted by path: the ones it parses, and the ones it lists
/// unparsed for the exact modes (`Listed::parsed`: a dot path, a secret-looking name, a file `.gitattributes` marks
/// generated or vendored, a binary one or one over [`MAX_FILE_BYTES`]). `allow` is the hub's deny-list check on a path
/// relative to `root`; the rules (`crate::rules`: the built-in defaults, the checkout's `.drgnx/search.toml` and
/// `config`'s user layer) decide the rest ([`Rules::admit`]). A file that cannot be read is left out: [`list_with`] names it.
pub fn list(
    b: &saman::Blocking,
    root: &Path,
    git: &dyn Git,
    config: &Config,
    allow: &Allow<'_>,
) -> io::Result<Vec<Listed>> {
    let (kinds, snap) = (Kinds::opened(), &mut Snapshot::default());
    list_with(b, root, git, config, allow, kinds, snap).map(|found| found.files)
}

/// [`list`], reusing what SNAP holds of an earlier listing of the same `root` and leaving this one's there: a file
/// whose status (device, inode, size, both times) is what it was, and was modified at least [`RACY`] before that
/// listing began, is neither read nor hashed again. The paths, the rules, `.gitattributes`' marks and the nested
/// repositories are asked anew every time. With the files, those that are there and cannot be read.
pub fn list_with(
    b2: &saman::Blocking,
    root: &Path,
    git: &dyn Git,
    config: &Config,
    allow: &Allow<'_>,
    kinds: &Arc<Kinds>,
    snap: &mut Snapshot,
) -> io::Result<Found> {
    let began = stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_sub(RACY)
        .as_nanos() as i128;
    let root_fd = eitri::open_path(b2, root, eitri::Kind::Dir)
        .map_err(|e| io::Error::other(format!("project root: {e}")))?;
    let repo = read_repo_fd(b2, &root_fd)?;
    if config.off {
        return Ok(Found::default());
    }
    let rules = Rules::new(
        &builtin_rules(),
        &repo,
        &config.user,
        &git.nested(b2, root)?,
    );
    let paths = git.ls_files(b2, root)?;
    // a file's status: its directory pinned once for the files in it (ls-files lists them together), then one
    // `fstatat` each. With no status, why the file cannot be reached (none: it is not there)
    let mut dir: Option<(String, Result<eitri::Pinned, Option<Unread>>)> = None;
    let mut stat = |p: &str| -> Result<eitri::Meta, Option<Unread>> {
        let of = |fd: std::os::fd::BorrowedFd<'_>, name: &str| {
            eitri::stat_in(b2, fd, Path::new(name)).map_err(|e| Unread::of(&e))
        };
        let Some((parent, name)) = p.rsplit_once('/') else {
            return of(root_fd.fd.as_fd(), p);
        };
        if dir.as_ref().is_none_or(|d| d.0 != parent) {
            dir = None;
        }
        let (_, pinned) = dir.get_or_insert_with(|| {
            let pinned =
                eitri::open_beneath(b2, root_fd.fd.as_fd(), Path::new(parent), eitri::Kind::Dir)
                    .map_err(|e| Unread::of(&e));
            (parent.to_string(), pinned)
        });
        match pinned {
            Ok(pinned) => of(pinned.fd.as_fd(), name),
            Err(why) => Err(*why),
        }
    };
    let attributes: Vec<(String, Option<eitri::Meta>)> = paths
        .iter()
        .filter(|p| p.rsplit('/').next() == Some(".gitattributes"))
        .map(|p| (p.clone(), stat(p).ok()))
        .collect();
    let mut was = std::mem::take(&mut snap.files);
    let same = snap.kinds.as_ref().is_some_and(|k| Arc::ptr_eq(k, kinds));
    if attributes != snap.attributes || !same {
        was.clear();
    }
    snap.attributes = attributes;
    snap.kinds = Some(kinds.clone());
    // per admitted path: its status when it is not racy, and what an earlier listing read, or the bytes read now (none:
    // listed unparsed, of this size)
    type Cand = (String, Option<eitri::Meta>, Result<Read, Fresh>);
    let mut cands: Vec<Cand> = Vec::new();
    let mut seen = HashSet::new();
    // what the one admission lets in; then what `.gitattributes` marks generated or vendored is listed unparsed
    let mut admitted: Vec<(String, Admit)> = Vec::new();
    for path in paths {
        if !seen.insert(path.clone()) {
            continue;
        }
        match rules.admit(b2, &path, allow) {
            Admit::Out => {}
            a => admitted.push((path, a)),
        }
    }
    let names: Vec<String> = admitted
        .iter()
        .filter(|a| a.1 != Admit::Unparsed)
        .map(|a| a.0.clone())
        .collect();
    let attr: HashSet<String> = git.generated(b2, root, &names)?.into_iter().collect();
    let mut embedded: HashSet<String> = HashSet::new();
    let mut unread: Vec<(String, Unread)> = Vec::new();
    for (path, admit) in admitted {
        let parse = match admit {
            Admit::Parse { embed } if !attr.contains(&path) => Some(embed),
            _ => None,
        };
        if parse == Some(true) {
            embedded.insert(path.clone());
        }
        let m = match stat(&path) {
            Ok(m) if m.regular => m,
            Err(Some(why)) => {
                unread.push((path, why));
                continue;
            }
            // a link, a FIFO or a missing file is neither read nor listed
            Ok(_) | Err(None) => continue,
        };
        let kept = match was.remove(&path) {
            Some((old, read)) if m == old => Some(read),
            _ => None,
        };
        let read = match kept {
            Some(read) => Ok(read),
            // a text file of at most the parse cap is parsed; any other readable one is listed by its blob alone
            None => Err(match (parse, probe(b2, &root_fd, &path)) {
                (_, Probe::Gone | Probe::Secret) => continue,
                (_, Probe::Unread(why)) => {
                    unread.push((path, why));
                    continue;
                }
                (Some(_), Probe::Text(bytes)) => Fresh::Bytes(bytes),
                _ => Fresh::Unparsed(m.size),
            }),
        };
        cands.push((path, Some(m).filter(|m| m.mtime_ns < began), read));
    }
    let fresh: Vec<String> = cands
        .iter()
        .filter(|c| c.2.is_err())
        .map(|c| c.0.clone())
        .collect();
    let mut blobs = git.blobs(b2, root, &fresh)?.into_iter();
    let mut out = Vec::with_capacity(cands.len());
    for (path, meta, read) in cands {
        let read = match read {
            Ok(r) => r,
            Err(fresh) => {
                let blob = blobs.next().ok_or_else(|| {
                    io::Error::other("git hash-object answered a different count")
                })?;
                match fresh {
                    Fresh::Bytes(bytes) => Read::of(kinds, &path, blob, &bytes),
                    Fresh::Unparsed(size) => Read::unparsed(kinds, &path, blob, size),
                }
            }
        };
        if let Some(m) = meta {
            snap.files.insert(path.clone(), (m, read.clone()));
        }
        let embed = embedded.contains(&path);
        out.push(read.row(kinds, path, embed));
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Found { files: out, unread })
}

/// The listings of one project: the one [`Snapshot`] they reuse and leave, and one listing at a time on it. The snapshot
/// is locked to take it out and to put it back, never across the listing (git and a read of every changed file), so
/// nothing that asks for the snapshot's state waits for a listing; a listing that begins while another runs waits for it
/// and reuses what it read.
#[derive(Default)]
pub struct Listing {
    snap: std::sync::Mutex<Snapshot>,
    step: saman::Serial,
}

impl Listing {
    /// [`list_with`] on the project's snapshot.
    pub fn list(
        &self,
        b: &saman::Blocking,
        root: &Path,
        git: &dyn Git,
        config: &Config,
        allow: &Allow<'_>,
        kinds: &Arc<Kinds>,
    ) -> io::Result<Found> {
        let _turn = self.step.enter(b);
        let mut snap = std::mem::take(&mut *saman::lock(&self.snap));
        let listed = list_with(b, root, git, config, allow, kinds, &mut snap);
        *saman::lock(&self.snap) = snap;
        listed
    }
}
