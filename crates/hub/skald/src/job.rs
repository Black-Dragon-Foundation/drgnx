//! The pack job's grammar half (design §5.2, Task 2a): for each pinned grammar, fetch it at its commit (shallow, then
//! full), check the tree hash, build `parser.c` (and a scanner) into a shared library with the `cc` crate configured
//! for runtime, check that it loads and reports an ABI at or above the floor, hash the library, and compile the
//! pack's queries against it. Everything happens in a work folder under the staging folder; only when every unit
//! passed are the libraries moved into `grammars/NAME/COMMIT/`, so a failure leaves the staging folder as it was.
//!
//! The library is loaded to check it (dlopen runs its constructors), and a fetched library is untrusted code: it is
//! loaded only in a child that a launcher the caller gives ([`CheckLaunch`]) started, and no path of this crate loads it
//! in the caller's own process. The launcher of the shipped commands runs the child in the sandbox (muninn's
//! `Sandboxed`, the one policy for a fetched grammar's library). The compiler runs in a child too ([`BuildLaunch`]):
//! a source may include any file that it names. Sync (Task 2b) owns the lock and the move out of staging.

use crate::fetch::{self, FetchJob};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tree_sitter::Language;
use tree_sitter_language::LanguageFn;

/// The shared library extension on this platform.
pub const LIB_EXT: &str = if cfg!(target_vendor = "apple") {
    "dylib"
} else {
    "so"
};

/// A grammar to fetch and build: a manifest's owned `:grammars` entry.
#[derive(Clone, Debug)]
pub struct Unit {
    pub name: String,
    pub repo: String,
    pub commit: String,
    pub tree_sha256: String,
    /// The folder holding `parser.c`, relative to the repository root (`src`, `tsx/src`).
    pub src: String,
    /// The longest text, in bytes, that this grammar reads at once: the parser test gives it no longer text.
    pub part_bytes_most: Option<usize>,
}

/// A query file to compile against a grammar.
#[derive(Clone, Debug)]
pub struct Query {
    pub grammar: String,
    /// Shown in an error (`queries/tags.scm`).
    pub file: String,
    pub text: String,
}

/// The word of the load check's command line that names a row of the parser test (no query file has this name).
const STRESS: &str = "stress";

/// One library's load check, as a launcher needs to know it.
#[derive(Clone, Debug)]
pub struct CheckJob {
    pub lib: PathBuf,
    pub name: String,
    pub min_abi: u32,
    /// The queries to compile against it: the file's name for an error, and where the text is.
    pub queries: Vec<(String, PathBuf)>,
    /// A row of the parser test ([`STRESS_ROWS`]) that the child parses after the load, as `ROW`, or `ROW@MOST` for a
    /// grammar with a bound on its texts.
    pub stress: Option<String>,
}

/// The rows of the parser test of a grammar (`drgnx packs check DIR`): a broken text, the cuts of it, and 200 KB of
/// each mark that is opened and never closed. Each row has a child of its own, so a grammar that crashes or never ends
/// is named with its row.
pub const STRESS_ROWS: [(&str, &str); 10] = [
    ("broken", ""),
    ("cut", ""),
    ("open-square", "["),
    ("open-brace", "{"),
    ("open-paren", "("),
    ("open-angle", "<"),
    ("double-quote", "\""),
    ("single-quote", "'"),
    ("dash", "- "),
    ("star", "*a "),
];

/// Marks of many languages that are opened and never closed, and bytes that no grammar expects.
const BROKEN: &str = "\"'`([{<<~\n/* --[[ <!-- \"\"\" ''' #| {{ $( ${ <?php \\\n\t- : = -> => | &\n)]}>\n\0\u{feff}\u{e9}\r\n*/ ]] -->\n";

/// The most calls of the parser's progress callback for one text of the test. A parse that passes it is cancelled, as
/// the editor cancels one; a scanner that loops gives no call, and the deadline of the child ends it.
const PARSE_WORK_MOST: u32 = 100_000;

/// The word before a row's name for its short run: the same marks in 25 KB, asked for when our time limit ended the
/// 200 KB. The parse then has to end by itself: a grammar whose time grows fast with the text passes, one that loops
/// does not.
const SHORT: &str = "short:";

/// The most calls of the progress callback for one text of a short run. Measured at 25 KB: the grammars that pass make
/// at most 3001 calls (markdown-inline), and this cap leaves three times that.
const SHORT_CALLS_MOST: u32 = 10_000;

/// The texts of the row ROW, each cut to at most MOST bytes when the grammar has such a bound, or none for a row that
/// is not in [`STRESS_ROWS`].
fn stress_texts(row: &str, most: Option<usize>) -> Option<Vec<String>> {
    let (row, bytes, lines) = match row.strip_prefix(SHORT) {
        Some(row) => (row, 25_000, 12_500),
        None => (row, 200_000, 100_000),
    };
    let (_, unit) = STRESS_ROWS.iter().find(|r| r.0 == row)?;
    let mut texts = match row {
        "broken" => vec![BROKEN.to_owned(), BROKEN.repeat(200)],
        "cut" => BROKEN
            .char_indices()
            .flat_map(|(at, _)| [BROKEN[..at].to_owned(), BROKEN[at..].to_owned()])
            .collect(),
        _ => vec![
            unit.repeat(bytes / unit.len()),
            format!("{}\n", unit.trim_end()).repeat(lines),
        ],
    };
    if let Some(most) = most {
        for text in &mut texts {
            let mut end = text.len().min(most);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
    }
    Some(texts)
}

/// Parses the texts of the row ROW with LANGUAGE. It returns unless the grammar crashes or loops; a short run also ends
/// with an error when a text needs more than [`SHORT_CALLS_MOST`] calls.
fn stress(language: &Language, row: &str) -> Result<(), JobError> {
    // `ROW` or `ROW@MOST`, the bound of the grammar's parts
    let (name, most) = match row.split_once('@') {
        Some((name, most)) => (name, most.parse().ok()),
        None => (row, None),
    };
    let texts =
        stress_texts(name, most).ok_or_else(|| JobError::Load(format!("there is no row {row}")))?;
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(language)
        .map_err(|e| JobError::Load(e.to_string()))?;
    let short = row.starts_with(SHORT);
    let most = if short {
        SHORT_CALLS_MOST
    } else {
        PARSE_WORK_MOST
    };
    for text in texts {
        let bytes = text.as_bytes();
        let mut calls = 0;
        let mut ask = |_: &tree_sitter::ParseState| {
            calls += 1;
            if calls > most {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        };
        parser.parse_with_options(
            &mut |at, _| bytes.get(at..).unwrap_or_default(),
            None,
            Some(tree_sitter::ParseOptions::new().progress_callback(&mut ask)),
        );
        // a cancelled parse is not gone on with
        parser.reset();
        if short && calls > most {
            return Err(JobError::Load(format!(
                "at 25 KB the parse needs more than {most} calls of its progress callback"
            )));
        }
    }
    Ok(())
}

impl CheckJob {
    /// The arguments of the check's program, `packs load-check LIB NAME MIN_ABI [FILE=PATH]…` ([`load_check_main`] is
    /// the program's body; the one place that says the command line).
    pub fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![
            "packs".into(),
            "load-check".into(),
            self.lib.clone().into(),
            self.name.clone().into(),
            self.min_abi.to_string().into(),
        ];
        for (file, path) in &self.queries {
            args.push(format!("{file}={}", path.display()).into());
        }
        if let Some(row) = &self.stress {
            args.push(format!("{STRESS}={row}").into());
        }
        args
    }
}

/// One grammar's compile, as a launcher needs to know it: the whole source TREE (the compiler may read any file of it),
/// the folder SRC of `parser.c` in it, and the folder OUT that gets `libtree-sitter-NAME` ([`LIB_EXT`]).
#[derive(Clone, Debug)]
pub struct BuildJob {
    pub name: String,
    pub tree: PathBuf,
    pub src: String,
    pub out: PathBuf,
}

impl BuildJob {
    /// The arguments of the build's program, `packs build NAME TREE SRC OUT` ([`build_main`] is the program's body).
    pub fn args(&self) -> Vec<OsString> {
        vec![
            "packs".into(),
            "build".into(),
            self.name.clone().into(),
            self.tree.clone().into(),
            self.src.clone().into(),
            self.out.clone().into(),
        ]
    }

    /// The library's file name.
    pub fn lib_name(&self) -> String {
        format!("libtree-sitter-{}.{LIB_EXT}", self.name)
    }
}

/// What to call once a job's child has ended. It gives why the sandbox stopped the child's work, when it knows (a refused
/// host, the size limit).
pub type JobEnd = Box<dyn FnOnce(&saman::Blocking) -> Option<String> + Send>;

/// The child a [`CheckLaunch`] or a [`BuildLaunch`] made ready: the spec to run, and what to call once the child has
/// ended. `end` owns what must stay while it runs (a sandbox's status pipe, the copies of its files) and lets go of it.
pub struct JobStart {
    pub spec: draugr::Spec,
    pub end: JobEnd,
}

/// How the check's child is started, the caller's: the program, and the sandbox it runs in. Required: there is no way to
/// load a fetched library without one. An `Err` is why this machine cannot run the check (no sandbox here).
pub type CheckLaunch =
    Arc<dyn Fn(&saman::Blocking, &CheckJob) -> Result<JobStart, String> + Send + Sync>;

/// How the compiler's child is started. A grammar's source is somebody's code and the compiler reads any file that it
/// names, so it runs in the sandbox too.
pub type BuildLaunch =
    Arc<dyn Fn(&saman::Blocking, &BuildJob) -> Result<JobStart, String> + Send + Sync>;

/// How git's child is started. Its server is somebody's, so it runs in the sandbox, with a network that reaches the
/// repository's host alone.
pub type FetchLaunch =
    Arc<dyn Fn(&saman::Blocking, &FetchJob) -> Result<JobStart, String> + Send + Sync>;

/// A launcher that runs PROG as it is, with no sandbox. For skald's own tests and the callers' tests of the checks'
/// answers, with a stand-in program: a shipped command never takes it (it has no sandbox, and so no business with a
/// library it did not build itself).
#[cfg(feature = "test-support")]
pub fn plain_launch_for_tests(prog: PathBuf) -> CheckLaunch {
    Arc::new(move |_, job| Ok(plain_start(&prog, job.args())))
}

/// [`plain_launch_for_tests`] for git's child.
#[cfg(feature = "test-support")]
pub fn plain_fetch_for_tests(prog: PathBuf) -> FetchLaunch {
    Arc::new(move |_, job| Ok(plain_start(&prog, job.args())))
}

/// [`plain_launch_for_tests`] for the compiler's child.
#[cfg(feature = "test-support")]
pub fn plain_build_for_tests(prog: PathBuf) -> BuildLaunch {
    Arc::new(move |_, job| Ok(plain_start(&prog, job.args())))
}

#[cfg(feature = "test-support")]
fn plain_start(prog: &Path, args: Vec<OsString>) -> JobStart {
    JobStart {
        spec: draugr::Spec {
            program: prog.into(),
            args,
            env: draugr::env::build(&["PATH", "LANG", "TMPDIR"], &[], &[]),
            cwd: None,
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        },
        end: Box::new(|_| None),
    }
}

#[derive(Clone)]
pub struct Options {
    /// Where results land: `STAGING/grammars/NAME/COMMIT/`. Work files live in a folder of it that is always removed.
    pub staging: PathBuf,
    /// The lowest tree-sitter ABI a grammar may report (the design's one ABI is 15).
    pub min_abi: u32,
    /// Starts the child that loads a fetched grammar (which runs its initialisers) and compiles its queries, so that it
    /// may crash, loop or misbehave without taking the caller down, and in the sandbox where the caller has one.
    pub check_launch: CheckLaunch,
    /// How long the checker may take before it is killed.
    pub check_timeout: Duration,
    /// Starts the child that compiles a grammar's source, in the sandbox where the caller has one.
    pub build_launch: BuildLaunch,
    /// How long a compile may take before its process group is ended.
    pub build_timeout: Duration,
    /// Starts the child that fetches a grammar's source.
    pub fetch_launch: FetchLaunch,
    /// A folder of the grammars' sources, `SOURCES/NAME/COMMIT/` each (a checkout, its `.git` or none): read instead of
    /// fetching from the repository, and checked by the same tree hash. `None` fetches. The pack job of a CI run reads
    /// the sources its fetch step made, so the job itself needs no network.
    pub sources: Option<PathBuf>,
    /// Whether each library also takes the parser test ([`STRESS_ROWS`]), as the check of an extension folder asks.
    pub stress: bool,
    /// Ends a fetch or a compile that runs: the caller keeps a clone and says stop.
    pub stop: draugr::run::Stop,
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Options")
            .field("staging", &self.staging)
            .field("min_abi", &self.min_abi)
            .field("check_timeout", &self.check_timeout)
            .field("sources", &self.sources)
            .finish_non_exhaustive()
    }
}

impl Options {
    pub fn new(
        staging: PathBuf,
        min_abi: u32,
        check_launch: CheckLaunch,
        build_launch: BuildLaunch,
        fetch_launch: FetchLaunch,
    ) -> Options {
        Options {
            staging,
            min_abi,
            check_launch,
            check_timeout: Duration::from_secs(60),
            fetch_launch,
            build_launch,
            // the largest shipped grammars compile in well under this; a source that never ends is what it stops
            build_timeout: Duration::from_secs(600),
            sources: None,
            stress: false,
            stop: draugr::run::Stop::default(),
        }
    }
}

/// A grammar that passed every check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Staged {
    pub name: String,
    pub commit: String,
    pub tree_sha256: String,
    pub lib: PathBuf,
    pub lib_sha256: String,
    pub abi: u32,
}

#[derive(Debug)]
pub enum JobError {
    Fetch(String),
    /// A file the tree hash cannot cover (a symlink, a device).
    Tree(String),
    TreeHash {
        name: String,
        expected: String,
        got: String,
    },
    Build(String),
    Load(String),
    /// The load check did not finish in time (it was ended): nothing is known of whether the library loads.
    Late(String),
    Abi {
        name: String,
        found: u32,
        min: u32,
    },
    Query {
        file: String,
        message: String,
    },
    Io(String),
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            JobError::Fetch(m) => write!(f, "fetch failed: {m}"),
            JobError::Tree(m) => write!(f, "the tree cannot be hashed: {m}"),
            JobError::TreeHash {
                name,
                expected,
                got,
            } => {
                write!(f, "the {name} tree hash is {got}, the pack pins {expected}")
            }
            JobError::Build(m) => write!(f, "build failed: {m}"),
            JobError::Load(m) => write!(f, "the library does not load: {m}"),
            JobError::Late(m) => write!(f, "not decided: {m}"),
            JobError::Abi { name, found, min } => {
                write!(
                    f,
                    "the {name} grammar is ABI {found}, below the floor {min}"
                )
            }
            JobError::Query { file, message } => write!(f, "{file}: {message}"),
            JobError::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for JobError {}

fn io(what: &str, e: std::io::Error) -> JobError {
    JobError::Io(format!("{what}: {e}"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The sha256 of a file, in hex.
pub fn file_sha256(b: &saman::Blocking, path: &Path) -> Result<String, JobError> {
    let bytes = eitri::fs::read(b, path).map_err(|e| io(&path.display().to_string(), e))?;
    Ok(sha256(&bytes))
}

/// The sha256 of BYTES, in hex.
pub fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// The tree hash (design §3.3): sha256 over the sorted lines `MODE PATH sha256(blob)` of the files under DIR, one
/// line each ending in a newline, MODE `100644` or `100755`. A top-level `.git` is not part of the tree; a symlink
/// or any file that is not a regular file is refused. It depends on neither git's SHA-1 nor `git archive`.
pub fn tree_hash(b2: &saman::Blocking, dir: &Path) -> Result<String, JobError> {
    fn walk(
        b: &saman::Blocking,
        root: &Path,
        dir: &Path,
        out: &mut Vec<(String, bool, String)>,
    ) -> Result<(), JobError> {
        for entry in eitri::fs::read_dir(b, dir).map_err(|e| io(&dir.display().to_string(), e))? {
            let entry = entry.map_err(|e| io("reading a folder", e))?;
            let path = entry.path();
            // the hash's lines must say one tree only, and the same one where names fold case
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let rel = rel
                .to_str()
                .filter(|r| !r.contains(['\n', '\\']))
                .ok_or_else(|| JobError::Tree(format!("{rel:?}: a name that is refused")))?
                .to_owned();
            if dir == root && rel == ".git" {
                continue;
            }
            let meta = eitri::fs::symlink_metadata(b, &path).map_err(|e| io(&rel, e))?;
            if meta.is_dir() {
                walk(b, root, &path, out)?;
            } else if meta.is_file() {
                use std::os::unix::fs::PermissionsExt;
                let exec = meta.permissions().mode() & 0o111 != 0;
                out.push((rel, exec, file_sha256(b, &path)?));
            } else {
                return Err(JobError::Tree(format!("{rel} is not a regular file")));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(b2, dir, dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut folded = std::collections::HashSet::new();
    if let Some((twice, ..)) = files
        .iter()
        .find(|(p, ..)| !folded.insert(p.to_lowercase()))
    {
        return Err(JobError::Tree(format!(
            "{twice}: two names that differ only in case"
        )));
    }
    let mut h = Sha256::new();
    for (path, exec, sha) in files {
        h.update(format!(
            "{} {path} {sha}\n",
            if exec { "100755" } else { "100644" }
        ));
    }
    Ok(hex(&h.finalize()))
}

/// Removes the folder PATH and all under it; a folder that is not there is already as wanted.
fn remove_tree(b: &saman::Blocking, path: &Path) {
    if let Err(e) = eitri::fs::remove_dir_all(b, path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), error = %e, "could not remove a work folder");
    }
}

fn fs_err(what: &str, e: eitri::FsError) -> JobError {
    JobError::Io(format!("{what}: {e}"))
}

/// What a pack author needs to pin a grammar: fetches REPO at COMMIT, and gives the tree hash, whether SRC has a
/// `parser.c` and the language version it declares (`#define LANGUAGE_VERSION N`, the ABI), without building.
pub fn pin(
    b: &saman::Blocking,
    repo: &str,
    commit: &str,
    src: &str,
    opts: &Options,
) -> Result<(String, Option<u32>), JobError> {
    if !safe_rel(src) {
        return Err(JobError::Build(format!(
            "{src:?} is not a folder inside the repository"
        )));
    }
    let work = opts.staging.join(format!(".pin-{}", std::process::id()));
    remove_tree(b, &work);
    let pinned = pin_in(b, repo, commit, src, opts, &work);
    // the folder goes whatever the pin gave: the end is explicit, not a drop's
    remove_tree(b, &work);
    pinned
}

/// [`pin`] in the work folder WORK.
fn pin_in(
    b: &saman::Blocking,
    repo: &str,
    commit: &str,
    src: &str,
    opts: &Options,
    work: &Path,
) -> Result<(String, Option<u32>), JobError> {
    let job = FetchJob {
        repo: repo.to_owned(),
        commit: commit.to_owned(),
        dest: work.to_path_buf(),
    };
    child_fetch(b, &job, opts)?;
    let tree = tree_hash(b, work)?;
    let parser =
        eitri::read_string(b, &work.join(src).join("parser.c"), 256 << 20).map_err(|_| {
            JobError::Build(format!(
                "no src/parser.c at {commit} in {src}: a commit with generated files is needed"
            ))
        })?;
    let abi = parser
        .lines()
        .find_map(|l| l.strip_prefix("#define LANGUAGE_VERSION "))
        .and_then(|n| n.trim().parse().ok());
    Ok((tree, abi))
}

/// Copies the folder FROM to TO, which must not exist: folders and regular files (their modes with them), no top-level
/// `.git`; anything else (a link) is refused, as [`tree_hash`] refuses it.
pub fn copy_tree(b: &saman::Blocking, from: &Path, to: &Path) -> Result<(), JobError> {
    fn walk(b: &saman::Blocking, from: &Path, to: &Path, top: bool) -> Result<(), JobError> {
        eitri::fs::create_dir_all(b, to).map_err(|e| io(&to.display().to_string(), e))?;
        for entry in eitri::fs::read_dir(b, from).map_err(|e| io(&from.display().to_string(), e))? {
            let entry = entry.map_err(|e| io("reading a folder", e))?;
            if top && entry.file_name() == OsStr::new(".git") {
                continue;
            }
            let (src, dst) = (entry.path(), to.join(entry.file_name()));
            let meta = eitri::fs::symlink_metadata(b, &src)
                .map_err(|e| io(&src.display().to_string(), e))?;
            if meta.is_dir() {
                walk(b, &src, &dst, false)?;
            } else if meta.is_file() {
                eitri::fs::copy(b, &src, &dst).map_err(|e| io(&src.display().to_string(), e))?;
            } else {
                return Err(JobError::Tree(format!(
                    "{} is not a regular file",
                    src.display()
                )));
            }
        }
        Ok(())
    }
    // a link where the tree should be would make the caller read what the link names
    if !eitri::fs::symlink_metadata(b, from)
        .map_err(|e| io(&from.display().to_string(), e))?
        .is_dir()
    {
        return Err(JobError::Tree(format!(
            "{} is not a folder",
            from.display()
        )));
    }
    walk(b, from, to, true)
}

/// The tree of REPO at COMMIT ([`fetch::HEAD`]: its head, read now) into DEST, which is not there yet, by the sandboxed
/// child. The answer is the commit.
pub fn fetch_tree(
    b: &saman::Blocking,
    repo: &str,
    commit: &str,
    dest: &Path,
    opts: &Options,
) -> Result<String, JobError> {
    let job = FetchJob {
        repo: repo.to_owned(),
        commit: commit.to_owned(),
        dest: dest.to_path_buf(),
    };
    child_fetch(b, &job, opts)
}

/// The body of `packs build NAME TREE SRC OUT` ([`BuildJob::args`]), run in the child [`BuildLaunch`] started: compiles
/// SRC of TREE into OUT. It gives the one line to print (`ok`, or `build MESSAGE`) and the exit code (0 or 2).
pub fn build_main(
    b: &saman::Blocking,
    name: &str,
    tree: &Path,
    src: &str,
    out: &Path,
) -> (String, i32) {
    let job = BuildJob {
        name: name.to_owned(),
        tree: tree.to_path_buf(),
        src: src.to_owned(),
        out: out.to_path_buf(),
    };
    let built = if safe_rel(src) {
        build(b, name, &tree.join(src), out, &out.join(job.lib_name()))
    } else {
        Err(JobError::Build(format!(
            "{name}: the source folder {src:?} is not a folder inside the repository"
        )))
    };
    match built {
        Ok(()) => ("ok".to_owned(), 0),
        Err(e) => (format!("build {}", e.to_string().replace('\n', " ")), 2),
    }
}

/// Compiles JOB in the child of [`Options::build_launch`].
fn child_build(b: &saman::Blocking, job: &BuildJob, opts: &Options) -> Result<(), JobError> {
    let fail = |m: String| JobError::Build(format!("{}: {m}", job.name));
    eitri::fs::create_dir_all(b, &job.out).map_err(|e| io("build folder", e))?;
    let start = (opts.build_launch)(b, job)
        .map_err(|why| fail(format!("cannot run the compiler: {why}")))?;
    let prog = start.spec.program.clone();
    let ran = draugr::run::run_until(b, start.spec, opts.build_timeout, &opts.stop);
    if let Some(why) = (start.end)(b) {
        return Err(fail(why));
    }
    let run = ran.map_err(|e| {
        if e.kind() == std::io::ErrorKind::TimedOut {
            fail(format!(
                "the compiler did not finish in {} s and was killed",
                opts.build_timeout.as_secs()
            ))
        } else {
            fail(format!("cannot run {}: {e}", prog.display()))
        }
    })?;
    let out = String::from_utf8_lossy(&run.stdout[..run.stdout.len().min(64 * 1024)]).into_owned();
    // the answer is the last line of its form: the compiler's driver may say things before it
    let answer = out
        .lines()
        .rev()
        .find(|l| *l == "ok" || l.starts_with("build "))
        .unwrap_or("");
    if answer == "ok" && run.status.success() {
        return Ok(());
    }
    if let Some(m) = answer.strip_prefix("build ") {
        return Err(JobError::Build(clean(
            m.trim_start_matches("build failed: "),
        )));
    }
    Err(fail(format!(
        "the compiler gave no answer (status {}) {}",
        run.status,
        clean(&run.stderr_text())
    )))
}

/// Fetches JOB in the child of [`Options::fetch_launch`].
fn child_fetch(b: &saman::Blocking, job: &FetchJob, opts: &Options) -> Result<String, JobError> {
    let start = (opts.fetch_launch)(b, job)
        .map_err(|why| JobError::Fetch(format!("cannot run git: {why}")))?;
    let ran = draugr::run::run_until(b, start.spec, fetch::GIT_DEADLINE, &opts.stop);
    if let Some(why) = (start.end)(b) {
        return Err(JobError::Fetch(why));
    }
    let run =
        ran.map_err(|e| JobError::Fetch(format!("git's child did not run to its end: {e}")))?;
    let out = String::from_utf8_lossy(&run.stdout[..run.stdout.len().min(64 * 1024)]).into_owned();
    let answer = out
        .lines()
        .rev()
        .find(|l| l.starts_with("ok ") || l.starts_with("fetch "))
        .unwrap_or("");
    if let Some(at) = answer.strip_prefix("ok ")
        && run.status.success()
    {
        return Ok(clean(at));
    }
    Err(JobError::Fetch(match answer.strip_prefix("fetch ") {
        Some(m) => clean(m),
        None => format!(
            "git's child gave no answer (status {}) {}",
            run.status,
            clean(&run.stderr_text())
        ),
    }))
}

/// TEXT that a child quotes from a stranger's source or server, with every control character a space: none of it moves
/// a terminal's cursor or splits a line of a log.
fn clean(text: &str) -> String {
    text.trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// What the compiler said, kept for the error: with no cargo to print to, `cc` drops it otherwise.
#[derive(Default)]
struct Compiler(std::sync::Mutex<Vec<String>>);

impl cc::BuildMessageLogger for Compiler {
    fn log(
        &self,
        kind: cc::BuildMessageKind,
        message: cc::BuildMessage<'_>,
        _: &dyn std::any::Any,
    ) {
        if kind == cc::BuildMessageKind::StderrForwarding {
            let mut lines = saman::lock(&self.0);
            // the first lines name the fault
            if lines.len() < 20 {
                lines.push(message.to_string());
            }
        }
    }
}

/// `parser.c` (and a scanner) of SRC into the shared library OUT.
fn build(
    b: &saman::Blocking,
    name: &str,
    src: &Path,
    work: &Path,
    out: &Path,
) -> Result<(), JobError> {
    let build_err = |m: String| JobError::Build(m);
    let parser = src.join("parser.c");
    if !eitri::fs::is_file(b, &parser) {
        return Err(build_err(format!(
            "{name}: no parser.c in {}",
            src.display()
        )));
    }
    let objdir = work.join("obj");
    eitri::fs::create_dir_all(b, &objdir).map_err(|e| io("object folder", e))?;
    let said = Arc::new(Compiler::default());
    let failed = |e: cc::Error| {
        let lines = saman::lock(&said.0).join(" ");
        let e = e.to_string();
        // `cc`'s words for a compiler that is not there
        if e.contains("find tool") {
            return build_err(format!(
                "{name}: no C compiler in /usr/bin or /bin: install one ({e})"
            ));
        }
        build_err(format!("{name}: {e} {lines}"))
    };
    let base = |cpp: bool| {
        let mut c = cc::Build::new();
        c.target(env!("SKALD_TARGET"))
            .host(env!("SKALD_HOST"))
            .opt_level(2)
            .debug(false)
            .pic(true)
            .warnings(false)
            .cargo_metadata(false)
            .cargo_warnings(false)
            .cargo_debug(false)
            .cargo_output(false)
            .message_logger(Some(said.clone()))
            .out_dir(&objdir)
            .include(src)
            .cpp(cpp);
        // a scanner's `assert` writes its file's path into the library: the same source gives the same bytes
        // in each folder, and no path of this computer is in them
        c.flag_if_supported(format!("-ffile-prefix-map={}=grammar", src.display()));
        c
    };
    let mut c_build = base(false);
    c_build.file(&parser);
    if eitri::fs::is_file(b, src.join("scanner.c")) {
        c_build.file(src.join("scanner.c"));
    }
    let mut objects = c_build.try_compile_intermediates().map_err(failed)?;
    let mut linker = c_build.get_compiler();
    if eitri::fs::is_file(b, src.join("scanner.cc")) {
        let mut cpp = base(true);
        cpp.file(src.join("scanner.cc"));
        objects.extend(cpp.try_compile_intermediates().map_err(failed)?);
        linker = cpp.get_compiler();
    }
    let mut cmd = linker.to_command();
    cmd.arg(if cfg!(target_vendor = "apple") {
        "-dynamiclib"
    } else {
        "-shared"
    })
    .arg("-o")
    .arg(out)
    .args(&objects);
    let result = cmd
        .output()
        .map_err(|e| build_err(format!("{name}: linker: {e}")))?;
    if result.status.success() {
        Ok(())
    } else {
        Err(build_err(format!(
            "{name}: link: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        )))
    }
}

/// The library at PATH and its `tree_sitter_NAME` language. The library must outlive the language and anything
/// built from it (a tree, a query): never drop it while either is in use. Loading a library runs its code, so only this
/// crate calls it: the registry for a shipped pin, and the two sandboxed children by name ([`load_for_worker`] and
/// [`load_check_main`]).
pub(crate) fn load(path: &Path, name: &str) -> Result<(libloading::Library, Language), JobError> {
    let l = |m: String| JobError::Load(format!("{}: {m}", path.display()));
    let symbol = format!("tree_sitter_{}\0", name.replace('-', "_"));
    // SAFETY: loading a grammar library runs its initialisers, as every tree-sitter host's loader does; the symbol is
    // the grammar's `const TSLanguage *tree_sitter_NAME(void)`.
    unsafe {
        let lib = libloading::Library::new(path).map_err(|e| l(e.to_string()))?;
        let f: libloading::Symbol<unsafe extern "C" fn() -> *const ()> =
            lib.get(symbol.as_bytes()).map_err(|e| l(e.to_string()))?;
        let language = Language::from(LanguageFn::from_raw(*f));
        Ok((lib, language))
    }
}

/// [`load`] for the parse worker, which runs under the sandbox with the one library that it was given.
pub fn load_for_worker(
    path: &Path,
    name: &str,
) -> Result<(libloading::Library, Language), JobError> {
    load(path, name)
}

/// [`load`] for tests that build a grammar of their own.
#[cfg(feature = "test-support")]
pub fn load_for_tests(
    path: &Path,
    name: &str,
) -> Result<(libloading::Library, Language), JobError> {
    load(path, name)
}

/// Loads the library at PATH, checks its ABI against MIN_ABI and compiles QUERIES (file name, text) against it.
/// Returns the ABI. This is what `ratatoskr packs load-check` runs in the child.
pub fn check_library(
    path: &Path,
    name: &str,
    min_abi: u32,
    queries: &[(String, String)],
) -> Result<u32, JobError> {
    let (_library, language) = load(path, name)?;
    let abi = language.abi_version() as u32;
    if abi < min_abi {
        return Err(JobError::Abi {
            name: name.into(),
            found: abi,
            min: min_abi,
        });
    }
    for (file, text) in queries {
        tree_sitter::Query::new(&language, text).map_err(|e| JobError::Query {
            file: file.clone(),
            message: e.to_string(),
        })?;
    }
    Ok(abi)
}

/// The body of `packs load-check LIB NAME MIN_ABI [FILE=PATH]…` ([`CheckJob::args`]): the check of [`check_library`] with
/// the query files read. It gives the one line to print ([`check_answer`]) and the exit code the caller reads (0 loaded,
/// 2 the ABI is too low, 3 a query is refused, 4 anything else). Run in the child [`CheckLaunch`] started.
pub fn load_check_main(
    b: &saman::Blocking,
    lib: &Path,
    name: &str,
    min_abi: u32,
    queries: &[(String, PathBuf)],
) -> (String, i32) {
    let mut texts = Vec::new();
    let mut row = None;
    for (file, path) in queries {
        if file == STRESS {
            row = path.to_str();
            continue;
        }
        match eitri::fs::read_to_string(b, path) {
            Ok(t) => texts.push((file.clone(), t)),
            Err(e) => return (format!("load {file}: {e}"), 4),
        }
    }
    let mut r = check_library(lib, name, min_abi, &texts);
    if let (Ok(_), Some(row)) = (&r, row) {
        let parsed = load(lib, name).and_then(|(_library, language)| stress(&language, row));
        if let Err(e) = parsed {
            r = Err(e);
        }
    }
    let code = match r {
        Ok(_) => 0,
        Err(JobError::Abi { .. }) => 2,
        Err(JobError::Query { .. }) => 3,
        Err(_) => 4,
    };
    (check_answer(&r), code)
}

/// The child's answer on stdout, one line: `ok ABI`, `abi FOUND MIN`, `query FILE MESSAGE`, `load MESSAGE`.
/// (`ratatoskr packs load-check` prints it and exits 0, or 2, 3, 4.)
pub fn check_answer(r: &Result<u32, JobError>) -> String {
    match r {
        Ok(abi) => format!("ok {abi}"),
        Err(JobError::Query { file, message }) => {
            format!("query {file} {}", message.replace('\n', " "))
        }
        Err(JobError::Abi { found, min, .. }) => format!("abi {found} {min}"),
        Err(e) => format!("load {}", e.to_string().replace('\n', " ")),
    }
}

fn child_check(
    b: &saman::Blocking,
    lib: &Path,
    name: &str,
    opts: &Options,
    queries: &[(String, String)],
    work: &Path,
    part_bytes_most: Option<usize>,
) -> Result<u32, JobError> {
    let mut files = Vec::new();
    for (i, (file, text)) in queries.iter().enumerate() {
        let path = work.join(format!("query-{name}-{i}.scm"));
        eitri::replace_file(b, &path, text.as_bytes()).map_err(|e| fs_err("query file", e))?;
        files.push((file.clone(), path));
    }
    let job = CheckJob {
        lib: lib.to_path_buf(),
        name: name.to_owned(),
        min_abi: opts.min_abi,
        queries: files,
        stress: None,
    };
    let abi = child_answer(b, job.clone(), opts)?;
    if opts.stress {
        for (row, unit) in STRESS_ROWS {
            let of = |row: String| {
                let row = match part_bytes_most {
                    Some(most) => format!("{row}@{most}"),
                    None => row,
                };
                let job = CheckJob {
                    queries: Vec::new(),
                    stress: Some(row),
                    ..job.clone()
                };
                child_answer(b, job, opts)
            };
            let mut ran = of(row.to_owned());
            // our own limit ended a long text: the same marks in 25 KB must end by themselves
            if !unit.is_empty() && matches!(ran, Err(JobError::Late(_))) {
                ran = of(format!("{SHORT}{row}"));
            }
            ran.map_err(|e| JobError::Load(format!("{name}: the parser test, row {row}: {e}")))?;
        }
    }
    Ok(abi)
}

/// Starts one child of the load check and reads its answer.
fn child_answer(b: &saman::Blocking, job: CheckJob, opts: &Options) -> Result<u32, JobError> {
    let name = job.name.clone();
    let name = name.as_str();
    let l = |m: String| JobError::Load(format!("{name}: {m}"));
    let start = (opts.check_launch)(b, &job)
        .map_err(|why| l(format!("cannot run the load check: {why}")))?;
    let prog = start.spec.program.clone();
    let ran = draugr::run(b, start.spec, opts.check_timeout);
    (start.end)(b);
    let run = ran.map_err(|e| {
        if e.kind() == std::io::ErrorKind::TimedOut {
            JobError::Late(format!(
                "{name}: the load check did not finish in {} s and was killed",
                opts.check_timeout.as_secs_f32().ceil()
            ))
        } else {
            l(format!("cannot run {}: {e}", prog.display()))
        }
    })?;
    let status = run.status;
    let out = String::from_utf8_lossy(&run.stdout[..run.stdout.len().min(64 * 1024)]).into_owned();
    let first = out.lines().next().unwrap_or("");
    if let Some(abi) = first
        .strip_prefix("ok ")
        .and_then(|n| n.trim().parse().ok())
        && status.success()
    {
        return Ok(abi);
    }
    if let Some(rest) = first.strip_prefix("query ") {
        let (file, message) = rest.split_once(' ').unwrap_or((rest, ""));
        return Err(JobError::Query {
            file: clean(file),
            message: clean(message),
        });
    }
    if let Some(rest) = first.strip_prefix("abi ") {
        let mut n = rest.split_whitespace().filter_map(|n| n.parse().ok());
        if let (Some(found), Some(min)) = (n.next(), n.next()) {
            return Err(JobError::Abi {
                name: name.into(),
                found,
                min,
            });
        }
    }
    if let Some(m) = first.strip_prefix("load ") {
        return Err(l(clean(m)));
    }
    use std::os::unix::process::ExitStatusExt;
    // what the child said on stderr (the sandbox's helper says why it could not start the program there)
    let said = clean(&run.stderr_text());
    let said = if said.is_empty() {
        String::new()
    } else {
        format!(": {said}")
    };
    match status.signal() {
        Some(sig) => Err(l(format!("the load check crashed (signal {sig}){said}"))),
        None => Err(l(format!(
            "the load check exited {} with no answer{said}",
            status.code().unwrap_or(-1)
        ))),
    }
}

fn safe_rel(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('/') && s.split('/').all(|c| !c.is_empty() && c != "..")
}

/// Fetches, checks, builds and loads every unit, compiles QUERIES against their grammars, and only then moves the
/// libraries into `STAGING/grammars/NAME/COMMIT/`. A unit whose folder is already there (content-addressed) is kept.
pub fn run(
    b: &saman::Blocking,
    units: &[Unit],
    queries: &[Query],
    opts: &Options,
) -> Result<Vec<Staged>, JobError> {
    eitri::fs::create_dir_all(b, &opts.staging).map_err(|e| io("staging folder", e))?;
    let work = opts.staging.join(format!(".work-{}", std::process::id()));
    remove_tree(b, &work);
    let built = run_in(b, &work, units, queries, opts);
    // a failed job leaves nothing in staging: the end is explicit, not a drop's
    remove_tree(b, &work);
    built
}

/// [`run`] in the work folder WORK.
fn run_in(
    b: &saman::Blocking,
    work: &Path,
    units: &[Unit],
    queries: &[Query],
    opts: &Options,
) -> Result<Vec<Staged>, JobError> {
    eitri::fs::create_dir_all(b, work).map_err(|e| io("work folder", e))?;

    let mut built: Vec<(Staged, PathBuf)> = Vec::new();
    for u in units {
        if !safe_rel(&u.src) {
            return Err(JobError::Build(format!(
                "{}: the source folder {:?} is not a folder inside the repository",
                u.name, u.src
            )));
        }
        let tree = match &opts.sources {
            // a sources folder: the checkout is read where it is, never fetched (it is checked by the same hash)
            Some(dir) => {
                let plain = |s: &str| safe_rel(s) && !s.contains('/');
                if !plain(&u.name) || !plain(&u.commit) {
                    return Err(JobError::Fetch(format!(
                        "{}: the name and the commit of a source are plain words, not {:?} {:?}",
                        u.name, u.name, u.commit
                    )));
                }
                let at = dir.join(&u.name).join(&u.commit);
                if !eitri::fs::is_dir(b, &at) {
                    return Err(JobError::Fetch(format!(
                        "{} at {}: there is no source in {}",
                        u.name,
                        u.commit,
                        at.display()
                    )));
                }
                // copied first: the folder is somebody else's and may change between the hash and the compile
                let tree = work.join(format!("tree-{}", u.name));
                copy_tree(b, &at, &tree)?;
                tree
            }
            None => {
                let tree = work.join(format!("tree-{}", u.name));
                let job = FetchJob {
                    repo: u.repo.clone(),
                    commit: u.commit.clone(),
                    dest: tree.clone(),
                };
                child_fetch(b, &job, opts)?;
                tree
            }
        };
        let got = tree_hash(b, &tree)?;
        if got != u.tree_sha256 {
            return Err(JobError::TreeHash {
                name: u.name.clone(),
                expected: u.tree_sha256.clone(),
                got,
            });
        }
        let lib_dir = work.join(format!("lib-{}", u.name));
        eitri::fs::create_dir_all(b, &lib_dir).map_err(|e| io("library folder", e))?;
        let job = BuildJob {
            name: u.name.clone(),
            tree,
            src: u.src.clone(),
            // the compiler's objects stay out of the folder that becomes `grammars/NAME/COMMIT/`
            out: work.join(format!("out-{}", u.name)),
        };
        child_build(b, &job, opts)?;
        let lib = lib_dir.join(job.lib_name());
        eitri::fs::rename(b, job.out.join(job.lib_name()), &lib)
            .map_err(|e| io(&format!("{}: the compiler left no library", u.name), e))?;
        let lib_sha256 = file_sha256(b, &lib)?;
        let unit_queries: Vec<(String, String)> = queries
            .iter()
            .filter(|q| q.grammar == u.name)
            .map(|q| (q.file.clone(), q.text.clone()))
            .collect();
        let most = u.part_bytes_most;
        let abi = child_check(b, &lib, &u.name, opts, &unit_queries, work, most)?;
        if abi < opts.min_abi {
            return Err(JobError::Abi {
                name: u.name.clone(),
                found: abi,
                min: opts.min_abi,
            });
        }
        let dest = opts.staging.join("grammars").join(&u.name).join(&u.commit);
        let staged = Staged {
            name: u.name.clone(),
            commit: u.commit.clone(),
            tree_sha256: got,
            lib: dest.join(lib.file_name().expect("a file name")),
            lib_sha256,
            abi,
        };
        built.push((staged, lib_dir));
    }
    for (s, lib_dir) in &built {
        let dest = s.lib.parent().expect("a folder");
        if eitri::fs::present(b, dest) {
            continue;
        }
        eitri::fs::create_dir_all(b, dest.parent().expect("a folder"))
            .map_err(|e| io("grammars folder", e))?;
        eitri::rename_dir(b, lib_dir, dest)
            .map_err(|e| fs_err(&format!("moving {} into place", s.name), e))?;
    }
    Ok(built.into_iter().map(|(s, _)| s).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list names a ready parser by its sha256: the folder of the build must not be in it.
    #[test]
    fn the_same_source_in_two_folders_builds_the_same_library() {
        saman::entry(|b| {
            let built = || {
                let d = tempfile::tempdir().unwrap();
                let src = d.path().join("src");
                eitri::fs::create_dir_all(b, &src).unwrap();
                let text = "const char *tree_sitter_made_up(void) { return __FILE__; }\n";
                eitri::fs::write(b, src.join("parser.c"), text).unwrap();
                let out = d.path().join("made-up.so");
                build(b, "made-up", &src, d.path(), &out).unwrap();
                eitri::fs::read(b, &out).unwrap()
            };
            assert_eq!(built(), built());
        })
        .unwrap();
    }

    /// test-pattern: example rows.
    #[test]
    fn what_a_child_quotes_moves_no_cursor() {
        assert_eq!(clean(" a\u{1b}[2Jb\r\nc\u{9b}d\n"), "a [2Jb  c d");
    }

    /// The parser test gives a grammar with a bound no longer text than the bound, and one of exactly that length.
    #[test]
    fn a_bounded_grammar_gets_texts_up_to_its_bound() {
        for (row, _) in STRESS_ROWS {
            let texts = stress_texts(row, Some(16_384)).expect(row);
            assert!(texts.iter().all(|t| t.len() <= 16_384), "{row}");
        }
        let stars = stress_texts("star", Some(16_384)).expect("star");
        assert_eq!(stars[0].len(), 16_384);
        let free = stress_texts("star", None).expect("star");
        assert!(free[0].len() > 16_384);
    }
}
