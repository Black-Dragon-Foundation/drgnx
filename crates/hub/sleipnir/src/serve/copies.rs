//! `serve`'s side of an artifact copy (artifact placement spec §6.2): the hub relays the bytes between two runners;
//! this runner is the source of some copies and the target of others.
//!
//! - **Source.** `export` makes the artifact's stream a staging file under `exports/` (a folder's tar, an image's
//!   `podman save`), on a thread, as its own register item; the artifact and the file are held while the copy reads
//!   them. Each tick sends the next chunks from the asked offset (`export-chunk`, with the stream's size and the
//!   artifact's digest); after the last one the holds go and so does the file. A resume asks again from its offset.
//! - **Target.** `import-begin` answers what the target has (`import-part`); each `import-chunk` at that offset is
//!   added; at the stream's end the artifact is unpacked or loaded, checked against the digest and committed, on a
//!   thread, and `imported` says how it ended. A lost link keeps the bytes for the resume.
//! - `copy-cancel` ends either side (an import keeps its bytes).

use super::{Event, Next, Serve};
use crate::artifact::export::{self, Staged};
use crate::artifact::import::Import;
use crate::artifact::store::{KINDS, Store, content_digest};
use crate::proto::{Frame, MAX_CHUNK};
use crate::sync::register::{Register, epoch_s};
use forseti::ArtifactKey;
use forseti::artifact::{Variant, item_id};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

/// The most chunks one export sends per tick, so one copy never starves the loop.
const CHUNKS_PER_TICK: usize = 8;

/// One export being sent.
struct Export {
    /// The artifact's register id (held while the copy reads it).
    item: String,
    staged: Staged,
    offset: u64,
    digest: String,
}

/// The copies of this runner: the exports asked for (staging, or being sent) and the imports coming in.
#[derive(Default)]
pub(crate) struct Copies {
    /// Exports whose staging file is being made: the artifact's id, the offset the hub asked for, and whether the copy
    /// was cancelled meanwhile.
    staging: BTreeMap<String, (String, u64, bool)>,
    exports: BTreeMap<String, Export>,
    imports: BTreeMap<String, Import>,
}

/// The artifact's stream made into a staging file in ROOT for copy COPY: a folder's tar, an image's archive. The
/// artifact (ITEM) and the file are held for the copy.
fn stage(
    root: &Path,
    copy: &str,
    item: &str,
    (project, variant, kind, key): (&str, Variant, &str, &ArtifactKey),
) -> villa::Result<Staged> {
    let dir = Store::at(root)
        .path(project, variant, kind, key)
        .ok_or_else(|| villa::Error::not_found(format!("the artifact {item} is gone")))?;
    let mut reg = Register::open(root)?;
    let now = epoch_s();
    export::hold(&mut reg, item, copy, now)?;
    let made = if kind == "image" {
        let rec: crate::artifact::image::Recorded =
            eitri::read_string(&dir.join(crate::artifact::image::RECORD), eitri::SMALL_FILE)
                .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))
                .and_then(|t| {
                    serde_json::from_str(&t).map_err(|e| villa::Error::invalid(e.to_string()))
                })?;
        export::stage(
            &mut reg,
            project,
            variant,
            kind,
            key,
            &|at| crate::artifact::image::save(&rec.id, at),
            now,
        )
    } else {
        export::stage(
            &mut reg,
            project,
            variant,
            kind,
            key,
            &|at| export::tar_into(&dir, at),
            now,
        )
    };
    match made {
        Ok(s) => {
            export::hold(&mut reg, &s.id, copy, now)?;
            Ok(s)
        }
        Err(e) => {
            export::release(&mut reg, item, now)?;
            Err(e)
        }
    }
}

/// The import ending in ROOT: unpacked or loaded, checked, committed. The `imported` frame.
fn finish(root: &Path, copy: String, imp: Import) -> Frame {
    let done = Register::open(root).and_then(|mut reg| {
        if imp.kind() == "image" {
            imp.finish_image(&mut reg, &crate::artifact::image::load, epoch_s())
                .map(|id| crate::artifact::image::digest_of(&id))
        } else {
            imp.finish(&mut reg, epoch_s())
                .and_then(|d| content_digest(&d))
        }
    });
    match done {
        Ok(digest) => Frame::Imported {
            copy,
            digest: Some(digest),
            error: None,
        },
        Err(e) => Frame::Imported {
            copy,
            digest: None,
            error: Some(room_words(&e.to_string())),
        },
    }
}

/// An error's words, with "no room" when the disk was full (the hub reads it so).
fn room_words(e: &str) -> String {
    if e.contains("No space left") {
        format!("no room: {e}")
    } else {
        e.to_string()
    }
}

impl<W: Write + 'static> Serve<W> {
    /// A frame that is a copy's, or one this end does not take (logged).
    pub(super) fn copy_frame(&mut self, f: Frame) -> Next {
        match f {
            Frame::Export {
                copy,
                project,
                key,
                variant,
                kind,
                offset,
            } => self.export(copy, &project, ArtifactKey(key), variant, &kind, offset),
            Frame::ImportBegin {
                copy,
                project,
                key,
                variant,
                kind,
                total,
                digest,
            } => {
                let store = Store::at(&self.cfg.root);
                let key = ArtifactKey(key);
                match Import::begin(&store, &project, variant, &kind, &key, total, &digest) {
                    Ok(i) => {
                        let have = i.have();
                        self.disk.copies.imports.insert(copy.clone(), i);
                        self.send(&Frame::ImportPart { copy, have })
                    }
                    Err(e) => self.send(&Frame::Imported {
                        copy,
                        digest: None,
                        error: Some(e.to_string()),
                    }),
                }
            }
            Frame::ImportChunk {
                copy,
                offset,
                total,
                bytes,
            } => self.import_chunk(copy, offset, total, &bytes),
            Frame::CopyCancel { copy } => {
                // an import keeps its bytes for a resume; an export lets its artifact and its file go
                self.disk.copies.imports.remove(&copy);
                if let Some(s) = self.disk.copies.staging.get_mut(&copy) {
                    s.2 = true;
                }
                if let Some(x) = self.disk.copies.exports.remove(&copy) {
                    self.export_end(&x);
                }
                Next::Go
            }
            other => {
                if let Some(line) = other.loggable() {
                    annall::eline!("sleipnir serve: not handled here: {line}");
                }
                Next::Go
            }
        }
    }

    /// The hub asks for copy COPY of an artifact from OFFSET: sent from its staging file, made first when there is none.
    fn export(
        &mut self,
        copy: String,
        project: &str,
        key: ArtifactKey,
        variant: Variant,
        kind: &str,
        offset: u64,
    ) -> Next {
        if let Some(x) = self.disk.copies.exports.get_mut(&copy) {
            x.offset = offset;
            return Next::Go;
        }
        if let Some(s) = self.disk.copies.staging.get_mut(&copy) {
            (s.1, s.2) = (offset, false);
            return Next::Go;
        }
        let item = item_id(variant, project, &key);
        if !KINDS.contains(&kind) {
            return self.export_failed(copy, format!("{kind:?} is no artifact kind"));
        }
        self.disk
            .copies
            .staging
            .insert(copy.clone(), (item.clone(), offset, false));
        let root = self.cfg.root.clone();
        let (project, kind, c) = (project.to_string(), kind.to_string(), copy.clone());
        let what = move || stage(&root, &c, &item, (&project, variant, &kind, &key));
        match self.events.clone() {
            Some(tx) => {
                let id = copy.clone();
                let started = saman::spawn_thread("sleipnir-export", move || {
                    let r = what();
                    if tx.send(Event::Staged(id, r)).is_err() {
                        tracing::debug!("an export was staged after serve ended");
                    }
                });
                match started {
                    Ok(_) => Next::Go,
                    Err(e) => {
                        self.disk.copies.staging.remove(&copy);
                        self.export_failed(copy, format!("the export did not start: {e}"))
                    }
                }
            }
            None => {
                let r = what();
                self.staged(&copy, r)
            }
        }
    }

    /// The staging file of copy COPY is made (or why not): its chunks go from the next tick.
    pub(super) fn staged(&mut self, copy: &str, r: villa::Result<Staged>) -> Next {
        let Some((item, offset, cancelled)) = self.disk.copies.staging.remove(copy) else {
            return Next::Go;
        };
        if cancelled {
            if let Ok(staged) = r {
                self.export_end(&Export {
                    item,
                    staged,
                    offset,
                    digest: String::new(),
                });
            }
            return Next::Go;
        }
        match r {
            Ok(staged) => {
                let digest = Register::open(&self.cfg.root)
                    .ok()
                    .and_then(|reg| reg.digest_of(&item))
                    .unwrap_or_default();
                self.disk.copies.exports.insert(
                    copy.to_string(),
                    Export {
                        item,
                        staged,
                        offset,
                        digest,
                    },
                );
                Next::Go
            }
            Err(e) => self.export_failed(copy.to_string(), room_words(&e.to_string())),
        }
    }

    fn export_failed(&mut self, copy: String, error: String) -> Next {
        self.send(&Frame::ExportChunk {
            copy,
            offset: 0,
            total: 0,
            digest: String::new(),
            error: Some(error),
            bytes: vec![],
        })
    }

    /// Export X ended: its artifact is at rest again, and its staging file goes.
    fn export_end(&self, x: &Export) {
        match Register::open(&self.cfg.root) {
            Ok(mut reg) => {
                super::note("the export", export::release(&mut reg, &x.item, epoch_s()));
                export::unstage(&mut reg, &x.staged);
            }
            Err(e) => annall::eline!("sleipnir serve: the export's end: {e}"),
        }
    }

    /// Each export's next chunks, up to [`CHUNKS_PER_TICK`]; an export whose last chunk went ends.
    pub(super) fn copies_tick(&mut self) -> Next {
        let copies: Vec<String> = self.disk.copies.exports.keys().cloned().collect();
        for copy in copies {
            for _ in 0..CHUNKS_PER_TICK {
                let Some(x) = self.disk.copies.exports.get(&copy) else {
                    break;
                };
                if x.offset >= x.staged.total {
                    if let Some(x) = self.disk.copies.exports.remove(&copy) {
                        self.export_end(&x);
                    }
                    break;
                }
                let read = read_at(&x.staged.path, x.offset, MAX_CHUNK);
                let (offset, total, digest) = (x.offset, x.staged.total, x.digest.clone());
                let f = match read {
                    Ok(bytes) => {
                        if let Some(x) = self.disk.copies.exports.get_mut(&copy) {
                            x.offset += bytes.len() as u64;
                        }
                        Frame::ExportChunk {
                            copy: copy.clone(),
                            offset,
                            total,
                            digest,
                            error: None,
                            bytes,
                        }
                    }
                    Err(e) => {
                        if let Some(x) = self.disk.copies.exports.remove(&copy) {
                            self.export_end(&x);
                        }
                        Frame::ExportChunk {
                            copy: copy.clone(),
                            offset,
                            total,
                            digest,
                            error: Some(e.to_string()),
                            bytes: vec![],
                        }
                    }
                };
                if self.send(&f) == Next::Stop {
                    return Next::Stop;
                }
            }
        }
        Next::Go
    }

    /// Copy COPY's chunk at OFFSET of a stream of TOTAL bytes: added; at the stream's end the artifact is made.
    fn import_chunk(&mut self, copy: String, offset: u64, total: u64, bytes: &[u8]) -> Next {
        let Some(imp) = self.disk.copies.imports.get_mut(&copy) else {
            tracing::debug!(copy = %copy, "a chunk of no import here");
            return Next::Go;
        };
        if total > 0 {
            imp.expect(total);
        }
        // a chunk an older stream still sends is not this one's
        if offset != imp.have() {
            return Next::Go;
        }
        if let Err(e) = imp.write(offset, bytes) {
            self.disk.copies.imports.remove(&copy);
            return self.send(&Frame::Imported {
                copy,
                digest: None,
                error: Some(room_words(&e.to_string())),
            });
        }
        if !imp.complete() {
            return Next::Go;
        }
        let Some(imp) = self.disk.copies.imports.remove(&copy) else {
            return Next::Go;
        };
        let root = self.cfg.root.clone();
        match self.events.clone() {
            Some(tx) => {
                let started = saman::spawn_thread("sleipnir-import", move || {
                    let f = finish(&root, copy, imp);
                    if tx.send(Event::Telemetry(f)).is_err() {
                        tracing::debug!("an import ended after serve ended");
                    }
                });
                if let Err(e) = started {
                    annall::eline!("sleipnir serve: the import did not finish: {e}");
                }
                Next::Go
            }
            None => {
                let f = finish(&root, copy, imp);
                self.send(&f)
            }
        }
    }
}

/// Up to MAX bytes of the file at PATH from OFFSET.
fn read_at(path: &Path, offset: u64, max: usize) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::with_capacity(max);
    f.take(max as u64).read_to_end(&mut buf)?;
    if buf.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!("{} ends before {offset}", path.display()),
        ));
    }
    Ok(buf)
}
