//! Opening a project or a file, and the list of recent projects (docs/guide/projects.md).
//!
//! Opening is local and never waits for the hub: the root is found in the file system (a file opens its project, the
//! nearest folder with a `.git` upwards, else its own folder), made canonical through links, and the window shows it
//! at once. The project's id is the hub's (it mints it when it first sees the root), so the editor keeps none.
//!
//! [`Recent`] is the one writer of `recent.toml` (`schema = 1`, one `[[project]]` row with a `path` per root, the newest
//! first). A `path` is path text (`runstav::path_text`), which keeps every byte of a name. The file is read again at every call, so it never has a second copy in memory. A write keeps a last-good copy
//! beside it (`recent.toml.good`): a file that is not TOML reads from that copy, and a file of another schema is refused
//! with its line, never replaced.

use runstav::path_text;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The schema of the list's file.
const SCHEMA: i64 = 1;

/// The most roots the list keeps.
pub const MAX_RECENT: usize = 50;

/// PATH in full, with no link in it.
pub(crate) fn canonical(b: &saman::Blocking, path: &Path) -> villa::Result<PathBuf> {
    eitri::fs::canonicalize(b, path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            villa::Error::not_found(format!("There is no file or folder {}.", path.display()))
        } else {
            villa::Error::from(e)
        }
    })
}

/// A project: a folder, and the file the user asked for, when it was a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    root: PathBuf,
    file: Option<PathBuf>,
}

impl Project {
    /// The project of PATH: a folder is its own root; a file's root is the nearest folder above it with a `.git`, else the
    /// file's folder. Both are canonical (no link in them).
    pub fn open(b: &saman::Blocking, path: &Path) -> villa::Result<Project> {
        let canon = canonical(b, path)?;
        if eitri::fs::is_dir(b, &canon) {
            return Ok(Project {
                root: canon,
                file: None,
            });
        }
        let dir = canon
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| villa::Error::invalid(format!("{} has no folder.", canon.display())))?;
        let root = dir
            .ancestors()
            .find(|a| eitri::fs::present(b, a.join(".git")))
            .map_or(dir.clone(), Path::to_path_buf);
        Ok(Project {
            root,
            file: Some(canon),
        })
    }

    /// A project of ROOT that nothing was read of: a scene's (`drgnx scene`), where the listing is made up.
    pub(crate) fn unread(root: PathBuf) -> Project {
        Project { root, file: None }
    }

    /// The project's folder.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The file that was asked for, when a file was.
    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// The project's name: its folder's name, the window's title.
    pub fn name(&self) -> String {
        self.root
            .file_name()
            .map_or_else(|| "drgnx".into(), |n| n.to_string_lossy().into_owned())
    }
}

/// The projects that the editor holds, by their root, and the root that each window shows (docs/develop/ui.md, "The
/// project of a part"). [`OpenProjects::show_in`] is the one writer of the root that a window shows. A project is held
/// while a window shows it, and while it is the one that was asked for last.
#[derive(Default)]
pub(crate) struct OpenProjects {
    held: BTreeMap<PathBuf, Project>,
    /// The root of each window, by its id; none: the window shows the start page.
    at: BTreeMap<u64, Option<PathBuf>>,
    /// The root that was asked for last.
    last: Option<PathBuf>,
}

impl OpenProjects {
    /// The windows WINDOWS show PROJECT from now on; every other window keeps what it shows.
    pub(crate) fn show_in(&mut self, windows: &[u64], project: Project) {
        let root = project.root.clone();
        for &os in windows {
            self.at.insert(os, Some(root.clone()));
        }
        self.held.insert(root.clone(), project);
        self.last = Some(root);
        self.drop_unshown();
    }

    /// Every window shows PROJECT: a made scene's.
    pub(crate) fn show(&mut self, project: Project) {
        let all: Vec<u64> = self.at.keys().copied().collect();
        self.show_in(&all, project);
    }

    /// Window OS is new: it shows the project that was asked for last, and none with none.
    pub(crate) fn join(&mut self, os: u64) {
        let last = self.last.clone();
        self.at.entry(os).or_insert(last);
    }

    /// Window OS is closed.
    pub(crate) fn leave(&mut self, os: u64) {
        self.at.remove(&os);
        let shown = self.at.values().any(|r| *r == self.last);
        if !self.at.is_empty() && !shown {
            self.last = self.at.values().flatten().next().cloned();
        }
        self.drop_unshown();
    }

    fn drop_unshown(&mut self) {
        let (at, last) = (&self.at, &self.last);
        self.held.retain(|root, _| {
            let shown = at.values().flatten().any(|r| r == root);
            shown || last.as_ref() == Some(root)
        });
    }

    /// The project of window OS. A window that is not known has the one that was asked for last.
    pub(crate) fn at(&self, os: u64) -> Option<&Project> {
        let root = self.at.get(&os).unwrap_or(&self.last);
        self.held.get(root.as_deref()?)
    }

    /// The project that was asked for last: what a part shows that still holds one state for one project
    /// (task:bl-89p7a; each use of this call is one that is left). A part that knows its window or its thing asks
    /// [`crate::frame::App::project_at`] or [`OpenProjects::holding`].
    pub(crate) fn shown(&self) -> Option<&Project> {
        self.held.get(self.last.as_deref()?)
    }

    /// The folders of the held projects.
    pub(crate) fn roots(&self) -> impl Iterator<Item = &Path> {
        self.held.keys().map(PathBuf::as_path)
    }

    /// The held project that PATH is in: of nested ones the nearest.
    pub(crate) fn holding(&self, path: &Path) -> Option<&Project> {
        path.ancestors().find_map(|root| self.held.get(root))
    }
}

/// What was asked to open.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// A folder or a file.
    Path(PathBuf),
    /// The recent project at this place in the list, as the file holds it when the request runs.
    Recent(usize),
}

impl Wanted {
    /// The project that was asked for. It reads the file system.
    pub(crate) fn open(&self, b: &saman::Blocking, recent: &Recent) -> villa::Result<Project> {
        match self {
            Wanted::Path(path) => Project::open(b, path),
            Wanted::Recent(i) => {
                let list = recent.list(b)?;
                let root = list.get(*i).ok_or_else(|| {
                    villa::Error::not_found(format!("There is no recent project at {i}."))
                })?;
                Project::open(b, root)
            }
        }
    }
}

/// The recent projects: the one writer of the list's file.
pub struct Recent {
    file: Option<PathBuf>,
    /// One write at a time: a write reads the file fresh under it, so two opens at once both land.
    write: saman::Serial,
    /// The most roots the list keeps (`recent.projects`).
    most: std::sync::atomic::AtomicUsize,
}

impl Recent {
    /// The list keeps MOST roots from the next write on.
    pub(crate) fn keep(&self, most: usize) {
        self.most.store(most, std::sync::atomic::Ordering::Relaxed);
    }

    /// No list: nothing is kept (a test, or a run with no state folder).
    pub fn none() -> Recent {
        Recent {
            file: None,
            write: saman::Serial::new(),
            most: MAX_RECENT.into(),
        }
    }

    /// The list kept in FILE.
    pub fn at(file: PathBuf) -> Recent {
        Recent {
            file: Some(file),
            write: saman::Serial::new(),
            most: MAX_RECENT.into(),
        }
    }

    /// The roots, the newest first.
    pub fn list(&self, b: &saman::Blocking) -> villa::Result<Vec<PathBuf>> {
        match &self.file {
            Some(file) => read(b, file),
            None => Ok(Vec::new()),
        }
    }

    /// ROOT is now the newest root. A link to a root is the root; a root already in the list moves to the front.
    pub fn remember(&self, b: &saman::Blocking, root: &Path) -> villa::Result<()> {
        let root = eitri::fs::canonicalize(b, root).map_err(villa::Error::from)?;
        self.remember_canonical(b, &root).map(drop)
    }

    /// [`Recent::remember`] for a ROOT that is canonical already ([`Project::open`]'s): it reads nothing of the root, so
    /// a root on a mount that hangs holds no job. The roots as written; none when there is no list.
    pub fn remember_canonical(
        &self,
        b: &saman::Blocking,
        root: &Path,
    ) -> villa::Result<Option<Vec<PathBuf>>> {
        let Some(file) = &self.file else {
            return Ok(None);
        };
        let _turn = self.write.enter(b);
        let most = self.most.load(std::sync::atomic::Ordering::Relaxed);
        let rows = crate::start::after(&read(b, file)?, root, most);
        write(b, file, &rows)?;
        Ok(Some(rows))
    }

    /// ROOT is no longer in the list (a root that is not in it changes nothing). ROOT is a root as the list holds it, so a
    /// folder that is gone can be forgotten too. The roots as written; none when there is no list.
    pub fn forget(&self, b: &saman::Blocking, root: &Path) -> villa::Result<Option<Vec<PathBuf>>> {
        let Some(file) = &self.file else {
            return Ok(None);
        };
        let _turn = self.write.enter(b);
        let mut rows = read(b, file)?;
        rows.retain(|r| r != root);
        write(b, file, &rows)?;
        Ok(Some(rows))
    }
}

/// The command's action: the app opens the project or the file after it.
fn action(kind: &str, key: &str, value: Value) -> villa::Result<Value> {
    Ok(json!({ "open": kind, key: value }))
}

fn path_arg(args: &Value, what: &str) -> villa::Result<String> {
    args["path"]
        .as_str()
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| villa::Error::invalid(format!("{what} needs a `path`.")))
}

bod::command! {
    id: "project.open",
    title: "Open a project",
    doc: "Open the folder PATH as the project: its name is the window's title, and it is the newest recent project.",
    args: bod::ArgSpec::of(&[("path", "The project's folder.")]),
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, args| action("project", "path", Value::String(path_arg(&args, "project.open")?)),
}

bod::command! {
    id: "project.open-recent",
    title: "Open a recent project",
    doc: "Open the recent project at INDEX in the list (0 is the newest).",
    args: bod::ArgSpec {
        args: vec![bod::Arg {
            name: "index".into(),
            kind: bod::ArgKind::Number,
            required: true,
            doc: "The place in the list of recent projects, 0 first.".into(),
        }],
    },
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, args| {
        let index = args["index"].as_u64().ok_or_else(|| {
            villa::Error::invalid("project.open-recent needs an `index`, a whole number.")
        })?;
        action("recent", "index", json!(index))
    },
}

bod::command! {
    id: "project.forget-recent",
    title: "Forget a recent project",
    doc: "Take the recent project PATH out of the list. The folder is not touched; the project opens again from `project.open` and is then the newest.",
    args: bod::ArgSpec::of(&[("path", "The project's folder.")]),
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, args| {
        action("forget", "path", Value::String(path_arg(&args, "project.forget-recent")?))
    },
}

bod::command! {
    id: "file.open",
    title: "Open a file",
    doc: "Open the file PATH in a tab, read only. The project stays as it is.",
    args: bod::ArgSpec::of(&[("path", "The file.")]),
    exposure: bod::Exposure::Palette,
    handler: |_cx, args| action("file", "path", Value::String(path_arg(&args, "file.open")?)),
}

/// What an opening command asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Open {
    /// A folder, or a file: the project of a path.
    Path(PathBuf),
    /// The recent project at an index.
    Recent(usize),
    /// Take a recent project out of the list. It is named by its folder: another editor may change the list between.
    Forget(PathBuf),
}

impl Open {
    /// The action an opening command's handler returned. Its `path` is path text (`runstav::path_text`).
    pub fn parse(v: &Value) -> villa::Result<Open> {
        let path = |p| PathBuf::from(path_text::decode(p));
        match v["open"].as_str() {
            Some("project" | "file") => v["path"]
                .as_str()
                .map(|p| Open::Path(path(p)))
                .ok_or_else(|| villa::Error::invalid("An open action names no path.")),
            Some("recent") => v["index"]
                .as_u64()
                .and_then(|i| usize::try_from(i).ok())
                .map(Open::Recent)
                .ok_or_else(|| villa::Error::invalid("An open action names no index.")),
            Some("forget") => v["path"]
                .as_str()
                .map(|p| Open::Forget(path(p)))
                .ok_or_else(|| villa::Error::invalid("A forget action names no path.")),
            _ => Err(villa::Error::invalid("An open action names no kind.")),
        }
    }
}

/// The last-good copy of FILE.
fn good(file: &Path) -> PathBuf {
    let mut name = file
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".good");
    file.with_file_name(name)
}

/// The roots in FILE: none when there is no file; a file that is not TOML reads from the last-good copy.
fn read(b: &saman::Blocking, file: &Path) -> villa::Result<Vec<PathBuf>> {
    let text = match eitri::fs::read_to_string(b, file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(villa::Error::io(format!(
                "The recent projects {} could not be read.",
                file.display()
            ))
            .with_detail(e.to_string()));
        }
    };
    match parse(&text, file) {
        Err(e) if e.kind() == villa::Kind::Invalid && !is_schema(&text) => {
            // the file is damaged: the last-good copy is the list, and the next write replaces the damage
            match eitri::fs::read_to_string(b, good(file)) {
                Ok(t) => parse(&t, &good(file)).or(Err(e)),
                Err(_) => Err(e),
            }
        }
        other => other,
    }
}

/// Whether TEXT parses as TOML and says another schema than ours (that is a refusal, not damage).
fn is_schema(text: &str) -> bool {
    toml_edit::Document::parse(text.to_string()).is_ok_and(|d| {
        d.get("schema")
            .is_some_and(|i| i.as_integer() != Some(SCHEMA))
    })
}

/// The line (1 based) of byte offset AT in TEXT.
fn line_of(text: &str, at: usize) -> u32 {
    let lines = text.as_bytes()[..at.min(text.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count();
    u32::try_from(lines).map_or(u32::MAX, |n| n.saturating_add(1))
}

/// The roots of TEXT, the content of FILE.
fn parse(text: &str, file: &Path) -> villa::Result<Vec<PathBuf>> {
    let what = "The recent projects could not be read.";
    let doc = toml_edit::Document::parse(text.to_string()).map_err(|e| {
        let line = e.span().map_or(1, |s| line_of(text, s.start));
        villa::Error::invalid(what).with_detail(format!(
            "{}:{line}: {}",
            file.display(),
            e.message()
        ))
    })?;
    match doc.get("schema") {
        Some(item) if item.as_integer() == Some(SCHEMA) => {}
        other => {
            let line = other
                .and_then(|i| i.span())
                .map_or(1, |s| line_of(text, s.start));
            return Err(villa::Error::invalid(what).with_detail(format!(
                "{}:{line}: `schema` must be {SCHEMA}",
                file.display()
            )));
        }
    }
    let mut out = Vec::new();
    let rows = doc
        .get("project")
        .and_then(toml_edit::Item::as_array_of_tables);
    for row in rows.into_iter().flat_map(|r| r.iter()) {
        let line = row.span().map_or(1, |s| line_of(text, s.start));
        let Some(path) = row.get("path").and_then(toml_edit::Item::as_str) else {
            return Err(villa::Error::invalid(what).with_detail(format!(
                "{}:{line}: a project needs a `path`, text",
                file.display()
            )));
        };
        out.push(PathBuf::from(path_text::decode(path)));
    }
    Ok(out)
}

/// ROWS as the file at FILE, and as its last-good copy.
fn write(b: &saman::Blocking, file: &Path, rows: &[PathBuf]) -> villa::Result<()> {
    let mut doc = toml_edit::DocumentMut::new();
    doc["schema"] = toml_edit::value(SCHEMA);
    let mut tables = toml_edit::ArrayOfTables::new();
    for r in rows {
        let mut t = toml_edit::Table::new();
        t["path"] = toml_edit::value(path_text::encode(r));
        tables.push(t);
    }
    if !tables.is_empty() {
        doc["project"] = toml_edit::Item::ArrayOfTables(tables);
    }
    let text = doc.to_string();
    if let Some(dir) = file.parent() {
        eitri::fs::create_dir_all(b, dir).map_err(villa::Error::from)?;
    }
    // the copy first: if the list's own write is cut short, the copy is whole
    for to in [good(file), file.to_path_buf()] {
        eitri::replace_file(b, &to, text.as_bytes()).map_err(|e| {
            villa::Error::io(format!(
                "The recent projects {} could not be written.",
                to.display()
            ))
            .with_detail(e.to_string())
        })?;
    }
    Ok(())
}
