//! What a stop says besides its frames and values: the exception that raised it, and its threads
//! (docs/guide/debugging.md).

use std::collections::BTreeSet;

use mot::Token;
use mynd::view::Ghost;
use runstav::methods::debug::{DebugException, DebugStop};
use runstav::path_text;
use serde_json::{Value, json};
use std::path::Path;

use super::rows::{Data, DebugRow, row};
use super::{DEADLINE, DebugMsg, why};
use crate::frame::{App, Changed};
use crate::link::Msg;

/// The most of an exception's message that one line shows.
const SHOWN: usize = 120;

fn one_line(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(SHOWN) {
        Some((at, _)) => format!("{}\u{2026}", &text[..at]),
        None => text,
    }
}

fn kind_of(e: &DebugException) -> &str {
    e.ty.as_deref().unwrap_or("Exception")
}

/// The row of the exception of the stop that shows; none for another stop.
pub(super) fn exception(data: &Data, out: &mut Vec<DebugRow>) {
    let stop = data.session().and_then(|s| s.stop.as_ref());
    let Some((epoch, e)) = stop.and_then(|s| Some((s.epoch, s.exception.as_ref()?))) else {
        return;
    };
    let mut r = row("exception", epoch, kind_of(e));
    r.value = one_line(&e.message);
    // the whole of it: it is copied, and it opens under the row
    r.path = format!("{}: {}", kind_of(e), e.message);
    r.open = data.folded.contains(OPENED);
    let (open, whole) = (r.open, r.path.clone());
    out.push(r);
    if open {
        for (i, line) in wrapped(&whole).into_iter().enumerate() {
            out.push(row("line", format!("exception-{i}"), &line));
        }
    }
}

/// The key, in the set of the folded parts, of an exception that was opened.
pub(super) const OPENED: &str = "exception-whole";

/// The characters of one line of an opened exception, and the most lines of one.
const WRAP: usize = 44;
const LINES: usize = 200;

/// TEXT in lines of at most [`WRAP`] characters, broken at a space where one is near.
fn wrapped(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut rest: Vec<char> = line.chars().collect();
        while rest.len() > WRAP && out.len() < LINES {
            let at = rest[..WRAP].iter().rposition(|c| *c == ' ');
            let at = at.filter(|at| *at > WRAP / 2).map_or(WRAP, |at| at + 1);
            out.push(rest.drain(..at).collect::<String>());
        }
        if out.len() < LINES {
            out.push(rest.into_iter().collect());
        }
    }
    out
}

/// The most frames that the state carries.
const FRAMES_MOST: usize = 256;
/// Where a frame's file is when the code is not the project's own.
const LIBRARIES: [&str; 5] = [
    "/node_modules/",
    "/site-packages/",
    "/.cargo/registry/",
    "/rustc/",
    "/usr/lib",
];

fn library(path: &str) -> bool {
    path.is_empty() || LIBRARIES.iter().any(|l| path.contains(l))
}

/// Two or more library frames in a row are one row, which opens them. The first frame and the shown one stand.
fn folded_libraries(frames: Vec<DebugRow>, open: &BTreeSet<String>, wide: bool) -> Vec<DebugRow> {
    let close = |run: &mut Vec<DebugRow>, out: &mut Vec<DebugRow>| {
        if run.len() < 2 {
            out.append(run);
            return;
        }
        let key = format!("libraries-{}", run[0].num);
        let name = format!("{} frames of libraries", run.len());
        let mut r = row("lib", &key, &name);
        r.open = wide || open.contains(&key);
        r.path = key;
        let shown = r.open;
        out.push(r);
        match shown {
            true => out.append(run),
            false => run.clear(),
        }
    };
    let mut out = Vec::new();
    let mut run: Vec<DebugRow> = Vec::new();
    for (i, f) in frames.into_iter().enumerate() {
        if i > 0 && !f.current && library(&f.path) {
            run.push(f);
        } else {
            close(&mut run, &mut out);
            out.push(f);
        }
    }
    close(&mut run, &mut out);
    out
}

/// The rows of the Call Stack from FRAMES: library frames folded unless OPEN has their key, a row for the next
/// frames, and with more than one thread each thread, the frames under the shown one.
pub(super) fn stack(
    stop: &DebugStop,
    frames: Vec<DebugRow>,
    open: &BTreeSet<String>,
    wide: bool,
) -> Vec<DebugRow> {
    let held = frames.len();
    let mut frames = folded_libraries(frames, open, wide);
    let total = stop.total_frames.and_then(|t| usize::try_from(t).ok());
    if total.is_some_and(|t| t > held) && held < FRAMES_MOST {
        let mut r = row("more", "frames", "Show more frames");
        r.path = "frames".to_owned();
        frames.push(r);
    }
    threads(stop, frames)
}

/// With more than one thread, each thread, and FRAMES under the shown one.
fn threads(stop: &DebugStop, frames: Vec<DebugRow>) -> Vec<DebugRow> {
    if stop.threads.len() < 2 {
        return frames;
    }
    let mut frames = Some(frames);
    let mut out = Vec::new();
    for t in &stop.threads {
        let mut r = row("thread", t.id, &t.name);
        r.num = t.id;
        r.current = t.id == stop.thread;
        r.open = r.current;
        let current = r.current;
        out.push(r);
        if current {
            out.extend(frames.take().into_iter().flatten().map(|mut f| {
                f.depth = 1;
                f
            }));
        }
    }
    // a shown thread that the adapter's list lacks: its frames still stand
    out.extend(frames.into_iter().flatten());
    out
}

/// The line (from 0) and the words for the stopped line of the exception, and the file.
fn raised(data: &Data) -> Option<(&str, u32, String)> {
    let stop = data.session()?.stop.as_ref()?;
    let e = stop.exception.as_ref()?;
    let top = stop.frames.first()?;
    let words = format!("{}: {}", kind_of(e), one_line(&e.message));
    Some((top.path.as_deref()?, top.line, words))
}

impl App {
    /// The thread ID of the stop shows from now on.
    pub(super) fn debug_thread(&mut self, os: u64, root: &Path, id: i64) -> villa::Result<Changed> {
        let session = self.debug_session(os)?;
        let params = json!({ "session": session, "thread": id, "frame": 0 });
        ask!(
            self,
            root.to_path_buf(),
            Value,
            "debug/select",
            params,
            DEADLINE,
            DebugMsg::Done
        );
        Ok(Changed::Nothing)
    }

    /// Each turn: the line that raised the exception says it, in each view of its file. Whether something changed on
    /// the screen.
    pub(crate) fn sync_exception_line(&mut self) -> bool {
        let lines: Vec<(&str, u32, String)> = self
            .debugger
            .values()
            .filter_map(|d| raised(&d.data))
            .collect();
        let docs = self.docs.docs();
        let shown: Vec<_> = self
            .tab_views()
            .map(|(path, view)| {
                let name = path_text::encode(&path);
                let ghost = lines
                    .iter()
                    .find(|l| l.0 == name)
                    .and_then(|(_, line, words)| {
                        let doc = docs.view_doc(view).ok()?;
                        let first = docs.text_doc(doc, |d| d.begins().line).ok()?;
                        Some(Ghost {
                            line: (*line as usize).checked_sub(first + 1)?,
                            text: words.clone(),
                            token: Token::Error,
                        })
                    });
                (view, ghost.into_iter().collect::<Vec<_>>())
            })
            .collect();
        let documents = self.docs.documents();
        shown.into_iter().fold(false, |changed, (view, ghosts)| {
            documents.set_ghosts(view, "debug-exception", ghosts) | changed
        })
    }
}

#[cfg(test)]
mod tests {
    use runstav::methods::debug::{DebugSession, DebugStackFrame, DebugThread};

    use super::*;

    // Catches: the frames under a thread that does not have them, or an exception that the view does not say
    #[test]
    fn library_frames_fold_and_open() {
        let frame = |id: i64, path: &str| {
            let mut r = row("frame", id, "f");
            r.num = id;
            r.path = path.to_owned();
            r
        };
        let frames = vec![
            frame(1, "/p/a.py"),
            frame(2, "/x/site-packages/b.py"),
            frame(3, ""),
            frame(4, "/p/c.py"),
            frame(5, "/x/site-packages/d.py"),
        ];
        let kinds = |open: &BTreeSet<String>| -> Vec<String> {
            let rows = folded_libraries(frames.clone(), open, false);
            rows.into_iter().map(|r| r.kind).collect()
        };
        assert_eq!(kinds(&BTreeSet::new()), ["frame", "lib", "frame", "frame"]);
        let open = BTreeSet::from(["libraries-2".to_owned()]);
        assert_eq!(
            kinds(&open),
            ["frame", "lib", "frame", "frame", "frame", "frame"]
        );
    }

    // Catches: the frames under a thread that does not have them, or an exception that the view does not say
    #[test]
    fn the_stack_stands_under_its_thread_and_the_exception_over_the_values() {
        let thread = |id: i64| DebugThread {
            id,
            name: format!("worker-{id}"),
        };
        let stop = DebugStop {
            thread: 2,
            threads: vec![thread(1), thread(2), thread(3)],
            frames: vec![DebugStackFrame {
                id: 7,
                path: Some("/p/a.py".to_owned()),
                line: 3,
                ..DebugStackFrame::default()
            }],
            exception: Some(DebugException {
                ty: Some("KeyError".to_owned()),
                message: "'nut'\n  not found".to_owned(),
            }),
            ..DebugStop::default()
        };
        let frames = vec![row("frame", 7, "main")];
        let rows = threads(&stop, frames.clone());
        let got: Vec<(&str, u32)> = rows.iter().map(|r| (r.name.as_str(), r.depth)).collect();
        assert_eq!(
            got,
            [
                ("worker-1", 0),
                ("worker-2", 0),
                ("main", 1),
                ("worker-3", 0)
            ]
        );
        let mut one = stop.clone();
        one.threads.truncate(1);
        assert!(threads(&one, frames.clone()) == frames);
        let data = Data {
            sessions: vec![DebugSession {
                stop: Some(stop),
                ..DebugSession::default()
            }],
            ..Data::default()
        };
        let mut out = Vec::new();
        exception(&data, &mut out);
        assert_eq!(out[0].name, "KeyError");
        assert_eq!(out[0].value, "'nut' not found");
        let (path, line, words) = raised(&data).expect("a line");
        assert_eq!((path, line), ("/p/a.py", 3));
        assert_eq!(words, "KeyError: 'nut' not found");
    }
}
