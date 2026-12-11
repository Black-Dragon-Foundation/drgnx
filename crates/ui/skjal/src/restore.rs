//! What the editor keeps of its views across a restart: per window preset, a TOML file `<state>/views/<preset>.toml`
//! (the editor's own file, with one writer: the editor). Per view: the document (its file's path, or its id when it has
//! no file), each writer's selections as chars, the scroll, the folds as chars, the wrap and the followed writer. The
//! documents come back first (`Document::restore`, from the journal); `load` then anchors the views in them.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use skra::{DocId, WriterId};

use crate::cursors::Sel;
use crate::document::Docs;
use crate::view::{View, Wrap};

#[derive(Serialize, Deserialize)]
struct File {
    preset: String,
    #[serde(default)]
    view: Vec<ViewRec>,
}

#[derive(Serialize, Deserialize)]
struct ViewRec {
    /// The document's file, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    /// The document's id (16 hex digits), when it has no file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    doc: Option<String>,
    top_line: usize,
    left_col: usize,
    wrap: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    follow: Option<String>,
    #[serde(default)]
    folds: Vec<[usize; 2]>,
    #[serde(default)]
    cursors: Vec<CursorRec>,
}

#[derive(Serialize, Deserialize)]
struct CursorRec {
    /// The writer (32 hex digits).
    writer: String,
    /// `[anchor, head]` for each selection.
    sels: Vec<[usize; 2]>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str, want: usize) -> villa::Result<Vec<u8>> {
    if s.len() != want * 2 || !s.is_ascii() {
        return Err(villa::Error::invalid(
            "The restore file holds an id that is not right.",
        ));
    }
    (0..want)
        .map(|i| {
            u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| {
                villa::Error::invalid("The restore file holds an id that is not right.")
            })
        })
        .collect()
}

fn writer_of(s: &str) -> villa::Result<WriterId> {
    let b = unhex(s, 16)?;
    let mut id = [0u8; 16];
    id.copy_from_slice(&b);
    Ok(WriterId(id))
}

fn doc_of(s: &str) -> villa::Result<DocId> {
    let b = unhex(s, 8)?;
    let mut n = [0u8; 8];
    n.copy_from_slice(&b);
    Ok(DocId(u64::from_be_bytes(n)))
}

fn bad_text(e: impl std::error::Error + Send + Sync + 'static) -> villa::Error {
    villa::Error::invalid("The restore file is not right.").with_source(e)
}

/// The TOML text of VIEWS for the window preset PRESET. Each view's document must be open in DOCS.
pub fn save(preset: &str, views: &[View], docs: &Docs) -> villa::Result<String> {
    let mut out = Vec::with_capacity(views.len());
    for v in views {
        let d = docs.get(v.doc)?;
        let buf = d.buffer();
        let (path, doc) = match &d.binding {
            Some(p) => (
                Some(
                    p.to_str()
                        .ok_or_else(|| villa::Error::invalid("A file name is not text."))?
                        .to_string(),
                ),
                None,
            ),
            None => (None, Some(hex(&d.id.0.to_be_bytes()))),
        };
        let mut cursors = Vec::new();
        for w in v.cursors.writers() {
            let sels = v
                .cursors
                .get(w, buf)?
                .iter()
                .map(|s| [s.anchor, s.head])
                .collect();
            cursors.push(CursorRec {
                writer: hex(&w.0),
                sels,
            });
        }
        out.push(ViewRec {
            path,
            doc,
            top_line: v.scroll.top_line,
            left_col: v.scroll.left_col,
            wrap: match v.wrap {
                Wrap::Off => "off",
                Wrap::Soft => "soft",
            }
            .to_string(),
            follow: v.follow.map(|w| hex(&w.0)),
            folds: v
                .folds
                .ranges(buf)?
                .into_iter()
                .map(|(a, b)| [a, b])
                .collect(),
            cursors,
        });
    }
    toml::to_string(&File {
        preset: preset.to_string(),
        view: out,
    })
    .map_err(bad_text)
}

/// The views of a saved text, anchored in the documents of DOCS (restore the documents first). A view whose document is
/// not open is `NotFound`.
pub fn load(text: &str, docs: &Docs) -> villa::Result<Vec<View>> {
    let file: File = toml::from_str(text).map_err(bad_text)?;
    let mut views = Vec::with_capacity(file.view.len());
    for r in file.view {
        let id = match (&r.path, &r.doc) {
            (Some(p), _) => skra::doc_id_of(Path::new(p)),
            (None, Some(d)) => doc_of(d)?,
            (None, None) => {
                return Err(villa::Error::invalid(
                    "A view in the restore file names no document.",
                ));
            }
        };
        let buf = docs.get(id)?.buffer();
        let mut v = View::new(id);
        for c in &r.cursors {
            let sels: Vec<Sel> = c
                .sels
                .iter()
                .map(|[anchor, head]| Sel {
                    anchor: *anchor,
                    head: *head,
                })
                .collect();
            v.cursors.set(writer_of(&c.writer)?, buf, &sels);
        }
        for [a, b] in &r.folds {
            v.folds.fold(buf, *a, *b);
        }
        v.scroll.top_line = r.top_line;
        v.scroll.left_col = r.left_col;
        v.wrap = if r.wrap == "soft" {
            Wrap::Soft
        } else {
            Wrap::Off
        };
        v.follow = r.follow.as_deref().map(writer_of).transpose()?;
        views.push(v);
    }
    Ok(views)
}

/// The file of PRESET under STATE. A preset's name is plain: letters, digits, `-`, `_` and `.` (never first).
fn file_of(state: &Path, preset: &str) -> villa::Result<PathBuf> {
    let plain = !preset.is_empty()
        && !preset.starts_with('.')
        && preset
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !plain {
        return Err(villa::Error::invalid(
            "A window preset's name has letters, digits, - and _ only.",
        ));
    }
    Ok(state.join("views").join(format!("{preset}.toml")))
}

/// Writes the views of PRESET under STATE, as one atomic write (the old file stays whole until the new one is complete).
pub fn write(
    b: &saman::Blocking,
    state: &Path,
    preset: &str,
    views: &[View],
    docs: &Docs,
) -> villa::Result<()> {
    let file = file_of(state, preset)?;
    let text = save(preset, views, docs)?;
    if let Some(dir) = file.parent() {
        eitri::fs::create_dir_all(b, dir)?;
    }
    eitri::fs::write_atomic(b, &file, &text)?;
    Ok(())
}

/// Reads the views of PRESET under STATE; none when it was never saved.
pub fn read(
    b: &saman::Blocking,
    state: &Path,
    preset: &str,
    docs: &Docs,
) -> villa::Result<Vec<View>> {
    let file = file_of(state, preset)?;
    match eitri::fs::read_to_string(b, &file) {
        Ok(text) => load(&text, docs),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}
