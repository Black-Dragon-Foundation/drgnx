//! One open notebook as the hub holds it (design §4.1): the file's model (`hrafn::notebook`), what each cell shows (the outputs of
//! its last run, or the file's own, marked stale), and the version of each tail. The buffer owns what the user types; the hub is told
//! the sources when a cell runs and when the buffer is saved.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use hrafn::notebook::{Kind, Notebook};
use serde_json::Value;

use super::output::file::from_nbformat_raw;
use super::output::{CellRun, MAX_OUTPUTS, RunStatus};
use super::tail::{self, Tail};

/// What the buffer says a cell is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellSync {
    pub id: String,
    pub kind: Kind,
    pub source: String,
}

/// What the hub tells the buffer about a cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellInfo {
    pub id: String,
    pub kind: Kind,
    pub source: String,
    pub execution_count: Option<i64>,
}

struct Shown {
    run: CellRun,
    /// From the file, not from a run of this hub.
    stale: bool,
    version: u64,
}

/// The largest notebook file read.
pub const MAX_NOTEBOOK_BYTES: usize = 32 << 20;

/// The most cells a notebook is read with.
pub const MAX_CELLS: usize = 10_000;
/// The longest language or kernelspec name kept.
const NAME_CHARS: usize = 64;

pub struct Book {
    pub path: PathBuf,
    /// The id of the text that the file held when this book last saw it; none when there was no file.
    disk: Option<eitri::safe::Id>,
    nb: Notebook,
    shown: HashMap<String, Shown>,
    /// A cell's place, kept in step with the notebook's cells.
    index: HashMap<String, usize>,
    /// What the metadata names, read once (it is parsed from the file's text) and short.
    language: Option<String>,
    kernelspec: Option<String>,
}

fn short(s: Option<String>) -> Option<String> {
    s.map(|s| {
        super::output::terminal::clean(&s)
            .chars()
            .take(NAME_CHARS)
            .collect()
    })
}

/// An output object as nbformat's writer writes it: multiline text as a list of lines (images stay one string).
fn for_file(mut o: Value) -> Value {
    fn lines(v: &mut Value) {
        if let Value::String(s) = v {
            *v = Value::Array(
                hrafn::notebook::split_lines(s)
                    .into_iter()
                    .map(|l| Value::String(l.to_owned()))
                    .collect(),
            );
        }
    }
    if let Some(t) = o.get_mut("text") {
        lines(t);
    }
    if let Some(Value::Object(d)) = o.get_mut("data") {
        for (k, v) in d.iter_mut() {
            if k.starts_with("text/") || k == "image/svg+xml" {
                lines(v);
            }
        }
    }
    o
}

fn random_id() -> String {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("the OS random generator");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Book {
    /// The notebook at PATH whose text is TEXT (the file's, read by the caller); ids are minted for cells that lack one.
    pub fn open(path: &Path, text: String) -> villa::Result<Book> {
        if text.len() > MAX_NOTEBOOK_BYTES {
            return Err(villa::Error::invalid(format!(
                "{}: too large for a notebook ({} MiB; the limit is {} MiB)",
                path.display(),
                text.len() >> 20,
                MAX_NOTEBOOK_BYTES >> 20
            )));
        }
        let disk = eitri::safe::id(text.as_bytes());
        let nb = Notebook::parse(text, &mut random_id).map_err(|e| {
            villa::Error::invalid(format!("{}: not a notebook: {e:?}", path.display()))
        })?;
        if nb.cells().len() > MAX_CELLS {
            return Err(villa::Error::invalid(format!(
                "{}: too many cells ({}; the limit is {MAX_CELLS})",
                path.display(),
                nb.cells().len()
            )));
        }
        let (language, kernelspec) = (short(nb.language()), short(nb.kernelspec_name()));
        let index = nb
            .cells()
            .iter()
            .enumerate()
            .map(|(i, c)| (c.id.clone(), i))
            .collect();
        let shown = nb
            .cells()
            .iter()
            .enumerate()
            .filter(|(_, c)| c.kind == Kind::Code)
            .map(|(i, c)| {
                // one past the cap, so a cell with more says it was cut
                let outputs = nb
                    .outputs_raw(i, MAX_OUTPUTS + 1)
                    .iter()
                    .filter_map(|r| from_nbformat_raw(r))
                    .collect::<Vec<_>>();
                let mut run = CellRun::from_outputs(&c.id, outputs, RunStatus::Ok);
                run.execution_count = c.execution_count;
                (
                    c.id.clone(),
                    Shown {
                        run,
                        stale: true,
                        version: 1,
                    },
                )
            })
            .collect();
        Ok(Book {
            path: path.to_path_buf(),
            disk: Some(disk),
            nb,
            shown,
            index,
            language,
            kernelspec,
        })
    }

    pub fn cells(&self) -> Vec<CellInfo> {
        self.nb
            .cells()
            .iter()
            .map(|c| CellInfo {
                id: c.id.clone(),
                kind: c.kind,
                source: c.source.clone(),
                execution_count: c.execution_count,
            })
            .collect()
    }

    /// One cell, without copying the others.
    pub fn cell_info(&self, id: &str) -> Option<CellInfo> {
        let c = &self.nb.cells()[self.index(id)?];
        Some(CellInfo {
            id: c.id.clone(),
            kind: c.kind,
            source: c.source.clone(),
            execution_count: c.execution_count,
        })
    }

    /// A cell's kind and execution count (what its head shows), without its text.
    pub fn cell_head(&self, id: &str) -> Option<(Kind, Option<i64>)> {
        let c = &self.nb.cells()[self.index(id)?];
        Some((c.kind, c.execution_count))
    }

    /// The text of the cells in CELLS is the notebook's (the others are as they were): what a run needs, however many cells there are.
    pub fn update(&mut self, cells: &[CellSync]) {
        for c in cells {
            if let Some(i) = self.index(&c.id)
                && self.nb.cells()[i].source != c.source
            {
                self.nb.set_source(i, &c.source);
            }
        }
    }

    /// Cell ID's tail is a new version: the number it carries (it counts up with every change the editor is told of).
    pub fn next_version(&mut self, id: &str) -> u64 {
        let s = self.shown.entry(id.to_string()).or_insert_with(|| Shown {
            run: CellRun::from_outputs(id, [], RunStatus::Ok),
            stale: false,
            version: 0,
        });
        s.version += 1;
        s.version
    }

    /// A cell that did not run (it was aborted or cancelled while queued) says so and keeps the outputs it had.
    pub fn mark(&mut self, id: &str, status: RunStatus) -> u64 {
        let v = self.next_version(id);
        if let Some(s) = self.shown.get_mut(id) {
            s.run.status = status;
        }
        v
    }

    /// Cell ID has no output and no execution count.
    pub fn clear(&mut self, id: &str) {
        let Some(i) = self.index(id) else { return };
        if self.nb.cells()[i].kind != Kind::Code {
            return;
        }
        self.nb.set_execution_count(i, None);
        let version = self.shown.get(id).map_or(0, |s| s.version) + 1;
        let run = CellRun::from_outputs(id, [], RunStatus::Ok);
        self.shown.insert(
            id.to_string(),
            Shown {
                run,
                stale: false,
                version,
            },
        );
    }

    pub fn kernelspec_name(&self) -> Option<String> {
        self.kernelspec.clone()
    }

    pub fn language(&self) -> Option<String> {
        self.language.clone()
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.index.get(id).copied()
    }

    /// Make the notebook's cells what the buffer says: removed ones go, moved ones move, new ones come, text and type follow.
    pub fn sync(&mut self, cells: &[CellSync]) {
        // the usual case, the same cells in the same order: one pass, nothing found or moved
        if cells.len() == self.nb.cells().len()
            && cells.iter().zip(self.nb.cells()).all(|(a, b)| a.id == b.id)
        {
            for (i, c) in cells.iter().enumerate() {
                if self.nb.cells()[i].source != c.source {
                    self.nb.set_source(i, &c.source);
                }
                self.nb.set_kind(i, c.kind);
            }
            return;
        }
        // anything else (cells added, removed or moved): one pass, whatever changed
        let plan: Vec<(String, Kind, String)> = cells
            .iter()
            .map(|c| (c.id.clone(), c.kind, c.source.clone()))
            .collect();
        self.nb.rearrange(&plan, &mut random_id);
        self.index = self
            .nb
            .cells()
            .iter()
            .enumerate()
            .map(|(i, c)| (c.id.clone(), i))
            .collect();
        let index = &self.index;
        self.shown.retain(|id, _| index.contains_key(id));
    }

    /// Cell ID shows what RUN has now (its outputs, its state, whether they were cut), with its execution count.
    pub fn show(&mut self, id: &str, run: &CellRun) {
        let Some(i) = self.index(id) else { return };
        if run.execution_count.is_some() {
            self.nb.set_execution_count(i, run.execution_count);
        }
        let version = self.shown.get(id).map_or(0, |s| s.version);
        self.shown.insert(
            id.to_string(),
            Shown {
                run: run.clone(),
                stale: false,
                version,
            },
        );
    }

    /// The tail of cell ID, and whether it is the file's own (stale).
    pub fn tail(&self, id: &str) -> Option<(Tail, bool)> {
        self.index(id)?;
        Some(match self.shown.get(id) {
            Some(s) => (tail::build(id, &s.run, s.version), s.stale),
            None => (
                tail::build(id, &CellRun::from_outputs(id, [], RunStatus::Ok), 0),
                false,
            ),
        })
    }

    /// What cell ID shows as a run (its outputs as the hub holds them), for the full-output view.
    pub fn run_of(&self, id: &str) -> Option<CellRun> {
        self.index(id)?;
        Some(self.shown.get(id).map_or_else(
            || CellRun::from_outputs(id, [], RunStatus::Ok),
            |s| s.run.clone(),
        ))
    }

    /// The cell's full output as nbformat objects.
    pub fn outputs_of(&self, id: &str) -> Vec<Value> {
        self.shown
            .get(id)
            .map(|s| s.run.to_nbformat())
            .unwrap_or_default()
    }

    /// The file's text as it would be written.
    pub fn render(&mut self) -> String {
        for i in 0..self.nb.cells().len() {
            let c = &self.nb.cells()[i];
            if c.kind != Kind::Code {
                continue;
            }
            if let Some(s) = self.shown.get(&c.id).filter(|s| !s.stale) {
                let objs: Vec<Value> = s.run.to_nbformat().into_iter().map(for_file).collect();
                self.nb.set_outputs(i, &objs);
            }
        }
        self.nb.render()
    }

    /// Write the notebook to its file by the safe write: over the text that the file had when this book last saw it.
    /// The answer is what to tell of a text that the write set aside.
    pub fn save(&mut self, b: &saman::Blocking) -> villa::Result<Option<String>> {
        let text = self.render();
        let (new, done) = write_text(b, &self.path, self.disk, &text);
        if let Some(new) = new {
            self.saved(new);
        }
        done
    }

    /// What [`Book::save`] writes, and where: the rendered text and the file.  An async caller renders under its lock
    /// and writes with [`write_text`] on the FS class, over [`Book::disk`], and then tells [`Book::saved`].
    pub fn rendered(&mut self) -> (PathBuf, String) {
        (self.path.clone(), self.render())
    }

    /// The id of what the file held when this book last saw it; none when there was no file.
    pub fn disk(&self) -> Option<eitri::safe::Id> {
        self.disk
    }

    /// The file holds the text with the id DISK now (none: there is no file).
    pub fn saw(&mut self, disk: Option<eitri::safe::Id>) {
        self.disk = disk;
    }

    /// The file holds what a save wrote, with the id NEW.
    pub fn saved(&mut self, new: eitri::safe::Id) {
        self.disk = Some(new);
    }
}

/// TEXT written to the notebook file PATH over the text with the id EXPECTED (none: there is no file), by the safe
/// write: the id of what the file holds now when TEXT is in it (also after a write that landed and then failed), and
/// whether the write ended, with what to tell of a text that it set aside.
pub fn write_text(
    b: &saman::Blocking,
    path: &Path,
    expected: Option<eitri::safe::Id>,
    text: &str,
) -> (Option<eitri::safe::Id>, villa::Result<Option<String>>) {
    let new = eitri::safe::id(text.as_bytes());
    let request = eitri::safe::Request {
        path,
        expected,
        new: Some(text.as_bytes()),
        mode: expected.is_none().then_some(0o644),
        op: "notebook-save",
        root: None,
    };
    match eitri::safe::write(b, &request) {
        Ok(done) => (Some(new), Ok(eitri::safe::kept_note(&done.into_parts().1))),
        Err(r) if r.is_saved_already(new) => (Some(new), Ok(None)),
        Err(r) => (r.written.then_some(new), Err((*r).into())),
    }
}

#[cfg(test)]
mod tests;
