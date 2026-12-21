//! `serve`'s side of an artifact copy (artifact placement spec §6.2): the hub relays the bytes between two runners;
//! this runner is the source of some copies and the target of others. Every read and write of a copy runs on the
//! `serve-copy` class ([`super::calls::COPY`]), and a copy's frames wait their turn as an attempt's do
//! ([`super::calls::copy_key`]): the loop never waits on the disk for a copy.
//!
//! - **Source.** `export` makes the artifact's stream a staging file in its own folder `exports/<name>/` (a folder's tar,
//!   an image's `podman save`) as its own register item, named by the artifact's key; the copy holds the folder's claim
//!   while it reads, and a live maker of the same stream answers `copy-busy`; a file that is whole is used again, so the
//!   same key is saved once. The artifact and the file are held while the copy reads them. The loop reads the next
//!   chunks of an export from the asked offset in one call (`export-chunk`, with the stream's size and the artifact's
//!   digest) when it has credit: at most [`outbox::EXPORT_WINDOW`] bytes of `export-chunk` frames wait in the link's
//!   queue, and the link's writer tells the loop each time it takes one (no timer). At the last chunk the holds go;
//!   the staging file stays, for the next copy of the key, until the disk guard removes it. A resume asks again from
//!   its offset, and chunks read for the old offset are dropped.
//! - **Target.** `import-begin` makes the copy an item with its folder and claim (`imports/<name>/`; a live claim of
//!   another process answers `copy-busy`) and answers what the target has (`import-part`), or `imported` at once when the target holds
//!   the artifact whole with the digest the hub names (no byte moves, and the source is never asked); each
//!   `import-chunk` at that offset is added; at the stream's end the artifact is unpacked or loaded, checked against
//!   the digest (in the commit's one read of the files) and committed, and `imported` says how it ended. A lost link
//!   keeps the bytes for the resume.
//! - `copy-cancel` ends either side (an import keeps its bytes) and is answered by `imported` with an error, which is
//!   what ends a stopped copy at the hub.

use super::calls::{self, copy_key};
use super::{Next, Serve, outbox};
use crate::artifact::export::{self, Staged};
use crate::artifact::import::Import;
use crate::artifact::store::{KINDS, Store, content_digest};
use crate::proto::{Frame, MAX_CHUNK};
use crate::sync::register::{Register, epoch_s};
use forseti::ArtifactKey;
use forseti::artifact::{Variant, item_id};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The most chunks one export sends per tick, so one copy never starves the loop.
const CHUNKS_PER_TICK: usize = 8;

/// One export being sent.
pub(super) struct Export {
    /// The artifact's register id (held while the copy reads it).
    item: String,
    staged: Staged,
    offset: u64,
    digest: String,
    /// The copy's shared claim on the staging folder (rule R3): while it lives no guard removes the stream it reads.
    _claim: Option<eitri::claim::Claim>,
}

/// The copies of this runner: the exports being sent and the imports coming in (an import is out of the map while a
/// call writes to it; its copy's frames wait for the call).
#[derive(Default)]
pub(crate) struct Copies {
    exports: BTreeMap<String, Export>,
    imports: BTreeMap<String, Import>,
}

impl Copies {
    /// The export of copy COPY, out of the map, for a test of its end.
    #[cfg(test)]
    pub(super) fn take_for_test(&mut self, copy: &str) -> Option<Export> {
        self.exports.remove(copy)
    }

    /// Whether an export is being sent, for a test.
    #[cfg(test)]
    pub(super) fn has_export(&self) -> bool {
        !self.exports.is_empty()
    }

    /// An export of the staging file STAGED as copy `copy`, for a test.
    #[cfg(test)]
    pub(super) fn export_for_test(&mut self, staged: Staged) {
        self.exports.insert(
            "copy".into(),
            Export {
                item: "x".into(),
                staged,
                offset: 0,
                digest: String::new(),
                _claim: None,
            },
        );
    }
}

/// What a call made of an import's chunk.
enum Chunked {
    /// Kept (or not this stream's): the import waits for the next chunk.
    Kept(Import),
    /// The import ended: its `imported` frame.
    Ended(Frame),
}

/// What an `import-begin` found.
enum Begun {
    /// This runner holds the artifact already, with this digest: nothing is copied.
    Held(String),
    /// The copy's part: the import, and the bytes it has.
    Part(Import, u64),
}

/// The digest of the artifact (PROJECT, VARIANT, KIND and KEY) when this runner holds it whole and the digest is WANT.
/// An image artifact is held only when IMAGE_HAS says podman has the image of its record (`podman image inspect` in
/// `serve`; a test passes its own).
fn held(
    b: &saman::Blocking,
    root: &Path,
    (project, variant, kind, key): (&str, Variant, &str, &ArtifactKey),
    want: &str,
    image_has: &dyn Fn(&str) -> bool,
) -> Option<String> {
    if want.is_empty() {
        return None;
    }
    let dir = Store::at(root).path(b, project, variant, kind, key)?;
    let have = Register::open(b, root)
        .ok()?
        .digest_of(&item_id(variant, project, key))?;
    if have != want {
        return None;
    }
    // an image artifact is its podman image: the record's id must be one podman has
    if kind == "image" {
        let rec: crate::artifact::image::Recorded = serde_json::from_str(
            &eitri::read_string(
                b,
                &dir.join(crate::artifact::image::RECORD),
                eitri::SMALL_FILE,
            )
            .ok()?,
        )
        .ok()?;
        if !image_has(&rec.id) {
            return None;
        }
    }
    Some(have)
}

/// The chunks one export's read gave, from the offset asked: each at its offset, or why the read failed.
type Reads = Vec<Result<(u64, Vec<u8>), String>>;

/// The artifact's stream made into a staging file in ROOT for copy COPY: a folder's tar, an image's archive. The
/// artifact (ITEM) and the file are held for the copy.
fn stage(
    b: &saman::Blocking,
    root: &Path,
    copy: &str,
    item: &str,
    of: &export::Of<'_>,
) -> villa::Result<Staged> {
    let export::Of {
        project,
        variant,
        kind,
        key,
    } = *of;
    let dir = Store::at(root)
        .path(b, project, variant, kind, key)
        .ok_or_else(|| villa::Error::not_found(format!("the artifact {item} is gone")))?;
    let mut reg = Register::open(b, root)?;
    let now = epoch_s();
    export::hold(b, &mut reg, item, copy, now)?;
    let made = if kind == "image" {
        let rec: crate::artifact::image::Recorded = eitri::read_string(
            b,
            &dir.join(crate::artifact::image::RECORD),
            eitri::SMALL_FILE,
        )
        .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())))
        .and_then(|t| serde_json::from_str(&t).map_err(|e| villa::Error::invalid(e.to_string())))?;
        export::stage(
            b,
            &mut reg,
            of,
            &|at| crate::artifact::image::save(b, &rec.id, at),
            now,
        )
    } else {
        export::stage(b, &mut reg, of, &|at| export::tar_into(b, &dir, at), now)
    };
    match made {
        Ok(s) => {
            export::hold(b, &mut reg, &s.id, copy, now)?;
            Ok(s)
        }
        Err(e) => {
            export::release(b, &mut reg, item, now)?;
            Err(e)
        }
    }
}

/// The import ending in ROOT: unpacked or loaded, checked, committed. The `imported` frame.
fn finish(b: &saman::Blocking, root: &Path, copy: String, imp: Import) -> Frame {
    let done = Register::open(b, root).and_then(|mut reg| {
        if imp.kind() == "image" {
            imp.finish_image(
                b,
                &mut reg,
                &|at| crate::artifact::image::load(b, at),
                &|id| crate::sync::guard::remove_image(b, id),
                epoch_s(),
            )
            .map(|id| crate::artifact::image::digest_of(&id))
        } else {
            // the commit read every file once and put the digest in the register: no second read for the frame
            let item = imp.item_id();
            imp.finish(b, &mut reg, epoch_s()).and_then(|d| {
                reg.digest_of(&item)
                    .map_or_else(|| content_digest(b, &d), Ok)
            })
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

/// Import IMP of copy COPY in ROOT takes the chunk at OFFSET of a stream of TOTAL bytes: added; at the stream's end
/// the artifact is made.
fn take_chunk(
    b: &saman::Blocking,
    root: &Path,
    copy: String,
    mut imp: Import,
    (offset, total, bytes): (u64, u64, Vec<u8>),
) -> Chunked {
    if total > 0 {
        imp.expect(total);
    }
    // a chunk an older stream still sends is not this one's
    if offset != imp.have(b) {
        return Chunked::Kept(imp);
    }
    if let Err(e) = imp.write(b, offset, &bytes) {
        return Chunked::Ended(Frame::Imported {
            copy,
            digest: None,
            error: Some(room_words(&e.to_string())),
        });
    }
    if !imp.complete(b) {
        return Chunked::Kept(imp);
    }
    Chunked::Ended(finish(b, root, copy, imp))
}

/// The next chunks of the staging file at PATH (TOTAL bytes) from OFFSET, up to [`CHUNKS_PER_TICK`]; a failed read
/// ends them.
fn read_chunks(b: &saman::Blocking, path: &Path, offset: u64, total: u64, most: usize) -> Reads {
    let mut out = vec![];
    let mut at = offset;
    while out.len() < most && at < total {
        match read_at(b, path, at, MAX_CHUNK) {
            Ok(bytes) => {
                let n = bytes.len() as u64;
                out.push(Ok((at, bytes)));
                at += n;
            }
            Err(e) => {
                out.push(Err(e.to_string()));
                break;
            }
        }
    }
    out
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
                let hold = copy_key(&copy);
                let root = self.cfg.root.clone();
                // a stale import of this serve's own for the key (the hub began again, a link was lost): it goes, so its
                // claim is let go and the new copy takes the key over
                let own = crate::artifact::import::import_id(variant, &project, &key);
                self.disk.copies.imports.retain(|_, i| i.import_id() != own);
                self.call(
                    &calls::COPY,
                    "import-begin",
                    Some(hold),
                    move |b| {
                        let image_has = |id: &str| crate::artifact::image::id_of(b, id).is_ok();
                        let what = (project.as_str(), variant, kind.as_str(), &key);
                        if let Some(d) = held(b, &root, what, &digest, &image_has) {
                            return Ok(Begun::Held(d));
                        }
                        let mut i =
                            Import::begin(&store, &project, variant, &kind, &key, total, &digest)?;
                        // the entry, the folder and the claim before the first byte (a live maker of the key: busy)
                        i.open(b, &mut Register::open(b, &root)?, epoch_s())?;
                        let have = i.have(b);
                        Ok(Begun::Part(i, have))
                    },
                    move |s, _b, done| match done.and_then(|r| r) {
                        Ok(Begun::Held(digest)) => s.send(&Frame::Imported {
                            copy,
                            digest: Some(digest),
                            error: None,
                        }),
                        Ok(Begun::Part(i, have)) => {
                            s.disk.copies.imports.insert(copy.clone(), i);
                            s.send(&Frame::ImportPart { copy, have })
                        }
                        Err(e) if e.kind() == villa::Kind::Unavailable => s.send_busy(copy, own),
                        Err(e) => s.send(&Frame::Imported {
                            copy,
                            digest: None,
                            error: Some(e.to_string()),
                        }),
                    },
                )
            }
            Frame::ImportChunk {
                copy,
                offset,
                total,
                bytes,
            } => self.import_chunk(copy, offset, total, bytes),
            Frame::CopyCancel { copy } => {
                // an import keeps its bytes for a resume; an export lets its artifact and its file go. The hub ends a
                // stopped copy on its target's `imported`, so any end but an export answers it (a source's is not
                // read: the hub takes `imported` from the target only)
                if let Some(i) = self.disk.copies.imports.remove(&copy) {
                    self.import_end(i);
                }
                if let Some(x) = self.disk.copies.exports.remove(&copy) {
                    self.export_end(x);
                    return Next::Go;
                }
                self.send(&Frame::Imported {
                    copy,
                    digest: None,
                    error: Some("cancelled".into()),
                })
            }
            other => {
                if let Some(line) = other.loggable() {
                    annall::eline!("sleipnir serve: not handled here: {line}");
                }
                Next::Go
            }
        }
    }

    /// The hub asks for copy COPY of an artifact from OFFSET: sent from its staging file, made first when there is none
    /// (on the copy class, holding the copy: its next frames wait for the file).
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
        if !KINDS.contains(&kind) {
            return self.export_failed(copy, format!("{kind:?} is no artifact kind"));
        }
        let item = item_id(variant, project, &key);
        // the staging item a second maker of this stream is told busy on
        let busy_item = export::staging_id(variant, project, &key);
        let root = self.cfg.root.clone();
        let (project, kind, c) = (project.to_string(), kind.to_string(), copy.clone());
        self.call(
            &calls::COPY,
            "export-stage",
            Some(copy_key(&copy)),
            move |b| {
                let of = export::Of {
                    project: &project,
                    variant,
                    kind: &kind,
                    key: &key,
                };
                let staged = stage(b, &root, &c, &item, &of)?;
                // the copy's claim on the staging folder: held while the copy reads the stream
                let claim = eitri::claim::take(b, &staged.path.with_file_name(export::CLAIM))
                    .map_err(|e| villa::Error::unavailable(format!("the stream's claim: {e}")))?;
                let digest = Register::open(b, &root)
                    .ok()
                    .and_then(|reg| reg.digest_of(&item))
                    .unwrap_or_default();
                Ok::<_, villa::Error>(Export {
                    item,
                    staged,
                    offset,
                    digest,
                    _claim: Some(claim),
                })
            },
            move |s, _b, done| match done.and_then(|r| r) {
                Ok(x) => {
                    s.disk.copies.exports.insert(copy, x);
                    Next::Go
                }
                // a live maker of the stream: the hub waits for `item-free` (never read as a gone source)
                Err(e) if e.kind() == villa::Kind::Unavailable => s.send_busy(copy, busy_item),
                Err(e) => s.export_failed(copy, room_words(&e.to_string())),
            },
        )
    }

    /// Copy COPY ended `busy` on ITEM (a live maker holds it): `copy-busy` names the item the hub waits on, and one waiter
    /// per item (not per copy) asks the kernel for the item's lock; the kernel gives it when the maker ends or dies (this
    /// serve's, another process's, another hub's), and the waiter then sends `item-free`. No timer, no probe loop; a
    /// maker that ended before the waiter started gives the lock at once.
    fn send_busy(&mut self, copy: String, item: String) -> Next {
        let sent = self.send(&Frame::CopyBusy {
            copy,
            item: item.clone(),
        });
        if sent == Next::Stop {
            return sent;
        }
        self.wait_item(item);
        Next::Go
    }

    /// The one waiter of ITEM, started if none is: its thread blocks on the item's lock and tells the loop to send
    /// `item-free` ([`Event::Telemetry`]); the loop forgets the waiter when it sends. A `serve` driven by hand has no
    /// loop, so no waiter.
    fn wait_item(&mut self, item: String) {
        let Some(events) = self.events.clone() else {
            return;
        };
        if !self.item_waits.insert(item.clone()) {
            return;
        }
        let root = self.cfg.root.clone();
        let (waited, name) = (item.clone(), "item-wait");
        let started = saman::spawn_thread(name, move |b| {
            if let Err(e) = crate::sync::guard::wait_free(b, &root, &waited, || ()) {
                tracing::warn!(item = %waited, error = %e, "the wait for an item's lock failed; it is told free");
            }
            drop(events.send(super::Event::Telemetry(Frame::ItemFree { item: waited })));
        });
        if let Err(e) = started {
            self.item_waits.remove(&item);
            annall::eline!("sleipnir serve: the waiter of {item}: {e}");
        }
    }

    /// Import I was cancelled: its claim goes (the import is dropped), and its item is released, so the guard may remove
    /// the folder with its bytes (on the copy class). The copy's bytes wait for a resume until the guard decides.
    fn import_end(&mut self, i: Import) {
        let root = self.cfg.root.clone();
        self.call(
            &calls::COPY,
            "import-end",
            None,
            move |b| {
                let id = i.import_id();
                drop(i);
                match Register::open(b, &root) {
                    Ok(mut reg) => {
                        super::note("the import", export::release(b, &mut reg, &id, epoch_s()))
                    }
                    Err(e) => annall::eline!("sleipnir serve: the import's end: {e}"),
                }
            },
            |_, _b, done| {
                if let Err(e) = done {
                    annall::eline!("sleipnir serve: the import's end: {e}");
                }
                Next::Go
            },
        );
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

    /// Export X ended: its artifact and its staging file are at rest again (on the copy class).
    pub(super) fn export_end(&mut self, x: Export) {
        let root = self.cfg.root.clone();
        self.call(
            &calls::COPY,
            "export-end",
            None,
            move |b| match Register::open(b, &root) {
                Ok(mut reg) => {
                    let now = epoch_s();
                    super::note("the export", export::release(b, &mut reg, &x.item, now));
                    // the staging file stays, at rest, for the next copy of the key; the disk guard may remove it
                    super::note(
                        "the export's file",
                        export::release(b, &mut reg, &x.staged.id, now),
                    );
                }
                Err(e) => annall::eline!("sleipnir serve: the export's end: {e}"),
            },
            |_, _b, done| {
                if let Err(e) = done {
                    annall::eline!("sleipnir serve: the export's end: {e}");
                }
                Next::Go
            },
        );
    }

    /// Each export's next chunks, read in one call on the copy class (one at a time); an export whose last chunk went
    /// ends.
    pub(super) fn copies_tick(&mut self) -> Next {
        if self.disk.copies.exports.is_empty() || self.running("copies") {
            return Next::Go;
        }
        let asks: Vec<(String, PathBuf, u64, u64)> = self
            .disk
            .copies
            .exports
            .iter()
            .filter(|(c, _)| !self.busy(&copy_key(c)))
            .map(|(c, x)| (c.clone(), x.staged.path.clone(), x.offset, x.staged.total))
            .collect();
        if asks.is_empty() {
            return Next::Go;
        }
        let room = match &self.backlog {
            Some(q) => outbox::export_room(q.queued_of(outbox::EXPORT_CHUNK)),
            None => CHUNKS_PER_TICK,
        };
        if room == 0 {
            return Next::Go;
        }
        self.call(
            &calls::COPY,
            "copies",
            None,
            move |b| {
                asks.into_iter()
                    .map(|(copy, path, offset, total)| {
                        (copy, offset, read_chunks(b, &path, offset, total, room))
                    })
                    .collect::<Vec<_>>()
            },
            |s, _b, done| match done {
                Ok(read) => s.copies_read(read),
                Err(e) => {
                    annall::eline!("sleipnir serve: the exports' chunks: {e}");
                    Next::Go
                }
            },
        )
    }

    /// The chunks READ gave each export, from the offset it was read at: sent, unless the hub asked for another offset
    /// meanwhile; an export at its end, or whose read failed, ends.
    fn copies_read(&mut self, read: Vec<(String, u64, Reads)>) -> Next {
        for (copy, from, chunks) in read {
            if self
                .disk
                .copies
                .exports
                .get(&copy)
                .is_none_or(|x| x.offset != from)
            {
                continue;
            }
            for chunk in chunks {
                let Some(x) = self.disk.copies.exports.get_mut(&copy) else {
                    break;
                };
                let (total, digest) = (x.staged.total, x.digest.clone());
                let f = match chunk {
                    Ok((offset, bytes)) => {
                        x.offset = offset + bytes.len() as u64;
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
                        let offset = x.offset;
                        if let Some(x) = self.disk.copies.exports.remove(&copy) {
                            self.export_end(x);
                        }
                        Frame::ExportChunk {
                            copy: copy.clone(),
                            offset,
                            total,
                            digest,
                            error: Some(e),
                            bytes: vec![],
                        }
                    }
                };
                if self.send(&f) == Next::Stop {
                    return Next::Stop;
                }
            }
            if self
                .disk
                .copies
                .exports
                .get(&copy)
                .is_some_and(|x| x.offset >= x.staged.total)
                && let Some(x) = self.disk.copies.exports.remove(&copy)
            {
                self.export_end(x);
            }
        }
        Next::Go
    }

    /// Copy COPY's chunk at OFFSET of a stream of TOTAL bytes: added on the copy class, holding the copy; at the
    /// stream's end the artifact is made.
    fn import_chunk(&mut self, copy: String, offset: u64, total: u64, bytes: Vec<u8>) -> Next {
        let Some(imp) = self.disk.copies.imports.remove(&copy) else {
            tracing::debug!(copy = %copy, "a chunk of no import here");
            return Next::Go;
        };
        let (root, c) = (self.cfg.root.clone(), copy.clone());
        self.call(
            &calls::COPY,
            "import-chunk",
            Some(copy_key(&copy)),
            move |b| take_chunk(b, &root, c, imp, (offset, total, bytes)),
            move |s, _b, done| match done {
                Ok(Chunked::Kept(imp)) => {
                    s.disk.copies.imports.insert(copy, imp);
                    Next::Go
                }
                Ok(Chunked::Ended(f)) => s.send(&f),
                Err(e) => s.send(&Frame::Imported {
                    copy,
                    digest: None,
                    error: Some(room_words(&e.to_string())),
                }),
            },
        )
    }
}

/// Up to MAX bytes of the file at PATH from OFFSET.
fn read_at(b: &saman::Blocking, path: &Path, offset: u64, max: usize) -> std::io::Result<Vec<u8>> {
    let mut f = eitri::fs::open(b, path)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure (F-10 of the runner-faults table): an `import-begin` of an image artifact this runner holds whole, with the
    // digest the hub names, is held only while podman has the image of its record; no podman is run: the check is passed
    // in
    #[test]
    fn a_held_image_artifact_needs_its_podman_image() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("root");
            let k = ArtifactKey("i".repeat(64));
            let store = Store::at(&root);
            let mut reg = Register::open(b, &root).unwrap();
            let part = store
                .begin(b, "p", Variant::Gate, "image", &k)
                .unwrap()
                .part()
                .unwrap();
            let rec = crate::artifact::image::Recorded {
                id: "abc".into(),
                source: "built".into(),
                reference: None,
            };
            let json = serde_json::to_vec(&rec).unwrap();
            eitri::replace_file(
                b,
                &part.path().join(crate::artifact::image::RECORD),
                json.as_slice(),
            )
            .unwrap();
            let there = part.commit(b, &mut reg, 10).unwrap();
            let digest = content_digest(b, &there).unwrap();
            let what = ("p", Variant::Gate, "image", &k);
            assert_eq!(
                held(b, &root, what, &digest, &|_| false),
                None,
                "podman lacks it"
            );
            assert_eq!(
                held(b, &root, what, &digest, &|id| id == "abc"),
                Some(digest.clone()),
                "podman has the record's image"
            );
            assert_eq!(
                held(b, &root, what, "sha256:other", &|_| true),
                None,
                "another digest is no hold"
            );
        })
        .unwrap();
    }
}
