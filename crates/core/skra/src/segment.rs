//! A segment: one file of framed records, opened by `eitri::open_append` (a link at its path is refused).
//!
//! `append` hands the frame to the process's syncer thread and returns the record's offset at once; it never waits on
//! the disk. Offsets are handed out and the frames queued under one lock, so the file's order is the offsets' order.
//! `open` drops and cuts a torn tail. A reader sees what the syncer has written; `sync` waits until everything queued
//! so far is on disk (shutdown and tests; an editor path never calls it).

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::event::{Record, decode, encode};
use crate::frame::{FRAME, frame, unframe};
use crate::syncer::{self, Job};

/// The largest payload a reader accepts (a longer length is a torn or corrupt frame).
const MAX_PAYLOAD: usize = 1 << 30;

/// What the syncer thread and the appenders share.
pub(crate) struct Inner {
    path: PathBuf,
    /// The append handle: only the syncer thread writes through it.
    pub(crate) file: File,
    /// The next offset to hand out. Held while a frame is queued, so queue order is offset order.
    next: Mutex<u64>,
    flushed: AtomicU64,
    failed: AtomicBool,
    why: Mutex<String>,
}

impl Inner {
    pub(crate) fn is_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub(crate) fn advance_flushed(&self, n: u64) {
        self.flushed.fetch_add(n, Ordering::AcqRel);
    }

    pub(crate) fn fail(&self, why: &str) {
        *saman::lock(&self.why) = why.to_string();
        self.failed.store(true, Ordering::Release);
    }

    fn check(&self) -> villa::Result<()> {
        if self.is_failed() {
            let why = saman::lock(&self.why).clone();
            return Err(villa::Error::io(format!(
                "the log cannot be written: {why}"
            )));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Segment {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Segment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Segment")
    }
}

impl Segment {
    /// Opens (or makes) the segment `name` in `dir`. A torn tail (a frame cut short, or one whose lengths or CRC
    /// disagree) and everything after it is cut off.
    pub fn open(b: &saman::Blocking, dir: &Path, name: &str) -> villa::Result<Segment> {
        let path = dir.join(name);
        let valid = match eitri::open_read(b, &path) {
            Ok(f) => {
                // frames that an earlier handle of this process queued are part of the file: a scan before they are
                // written would hand out their offsets again, and would cut a frame that is half written
                syncer::flush(b)?;
                scan(f)?
            }
            Err(eitri::FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e.into()),
        };
        let file = eitri::open_append(b, &path, Some(0o600))?;
        if file.metadata()?.len() > valid {
            file.set_len(valid)?;
            eitri::sync::data(b, &file)?;
        }
        Ok(Segment {
            inner: Arc::new(Inner {
                path,
                file,
                next: Mutex::new(valid),
                flushed: AtomicU64::new(valid),
                failed: AtomicBool::new(false),
                why: Mutex::new(String::new()),
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Queues `r` and returns its offset. Never waits on the disk. `Io` when an earlier write failed.
    pub fn append(&self, r: &Record) -> villa::Result<u64> {
        self.inner.check()?;
        let mut payload = Vec::with_capacity(64);
        encode(r, &mut payload);
        let mut bytes = Vec::with_capacity(payload.len() + FRAME);
        frame(&payload, &mut bytes);
        let q = syncer::queue()?;
        let n = bytes.len() as u64;
        let mut next = saman::lock(&self.inner.next);
        let off = *next;
        q.send(Job::Write {
            seg: self.inner.clone(),
            bytes,
        })
        .map_err(|_| villa::Error::unavailable("the log's writer thread has stopped"))?;
        *next += n;
        Ok(off)
    }

    /// Waits until everything queued so far is on disk. `Io` when a write failed.
    pub fn sync(&self, b: &saman::Blocking) -> villa::Result<()> {
        syncer::flush(b)?;
        self.inner.check()
    }

    /// The offset up to which the segment is on disk.
    pub fn flushed(&self) -> u64 {
        self.inner.flushed.load(Ordering::Acquire)
    }

    /// The offset the next record gets: the bytes handed out so far, written or not.
    pub fn next_offset(&self) -> u64 {
        *saman::lock(&self.inner.next)
    }

    /// The file's size on disk now.
    pub fn bytes_on_disk(&self) -> u64 {
        self.inner.file.metadata().map_or(0, |m| m.len())
    }

    /// Whether the last record on disk is an `End` (the writer left this segment). Call it when nothing is queued: a freshly
    /// opened segment, where a torn tail is already cut.
    pub fn ends_with_end(&self, b: &saman::Blocking) -> villa::Result<bool> {
        let mut payload = Vec::new();
        encode(&Record::End, &mut payload);
        let mut want = Vec::new();
        frame(&payload, &mut want);
        let len = self.next_offset();
        let n = want.len() as u64;
        if len < n {
            return Ok(false);
        }
        let mut f = eitri::open_read(b, &self.inner.path)?;
        f.seek(SeekFrom::Start(len - n))?;
        let mut got = vec![0u8; want.len()];
        Ok(read_full(&mut f, &mut got)? && got == want)
    }

    /// The records on disk from the offset `off` (a record's start), each with its offset. The first torn or corrupt
    /// frame ends the iteration; a record that frames but does not decode is an `Invalid` item, and the last.
    pub fn records_from(&self, b: &saman::Blocking, off: u64) -> Records {
        Records::open(b, &self.inner.path, off)
    }

    /// A reader of the segment `name` in `dir` from `off`, with no writer: for a process that only reads it.
    pub fn reader(b: &saman::Blocking, dir: &Path, name: &str, off: u64) -> Records {
        Records::open(b, &dir.join(name), off)
    }
}

/// The valid length of a segment's file: whole frames from the start.
fn scan(f: File) -> villa::Result<u64> {
    let file_len = f.metadata()?.len();
    let mut r = BufReader::with_capacity(1 << 16, f);
    let mut valid = 0u64;
    let mut buf = Vec::new();
    while let Some(n) = next_frame(&mut r, &mut buf, file_len)? {
        valid += n as u64;
    }
    Ok(valid)
}

/// Reads the next whole frame into `buf`: its length, or `None` at the end or at a torn one. `file_len` is the file's
/// size: a header that claims more than that is torn or corrupt, and nothing is allocated for it.
fn next_frame(
    r: &mut BufReader<File>,
    buf: &mut Vec<u8>,
    file_len: u64,
) -> villa::Result<Option<usize>> {
    let mut head = [0u8; 8];
    if !read_full(r, &mut head)? {
        return Ok(None);
    }
    let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    if len > MAX_PAYLOAD || !frame_fits(len, file_len) {
        return Ok(None);
    }
    buf.clear();
    buf.extend_from_slice(&head);
    buf.resize(8 + len + 4, 0);
    if !read_full(r, &mut buf[8..])? {
        return Ok(None);
    }
    Ok(unframe(buf).map(|(_, n)| n))
}

/// Whether a frame whose header says `len` payload bytes can be in a file of `file_len` bytes: a longer claim is a torn or
/// corrupt header, and nothing is allocated for it.
fn frame_fits(len: usize, file_len: u64) -> bool {
    len as u64 <= file_len
}

/// Fills `out`; `false` when the file ends first.
fn read_full(r: &mut impl Read, out: &mut [u8]) -> villa::Result<bool> {
    let mut got = 0;
    while got < out.len() {
        let n = r.read(&mut out[got..])?;
        if n == 0 {
            return Ok(false);
        }
        got += n;
    }
    Ok(true)
}

/// The records of a segment from an offset, as [`Segment::records_from`] gives them.
pub struct Records {
    reader: Option<BufReader<File>>,
    off: u64,
    buf: Vec<u8>,
    /// The file's size when it was opened.
    file_len: u64,
    first_error: Option<villa::Error>,
    /// Skip a frame that is whole but does not decode (kept in `bad`) instead of ending with an error.
    tolerant: bool,
    bad: Vec<(u64, String, Vec<u8>)>,
}

impl Records {
    fn open(b: &saman::Blocking, path: &Path, off: u64) -> Records {
        let opened = eitri::open_read(b, path)
            .map_err(villa::Error::from)
            .and_then(|mut f| {
                f.seek(SeekFrom::Start(off))?;
                let len = f.metadata()?.len();
                Ok((f, len))
            });
        match opened {
            Ok((f, file_len)) => Records {
                reader: Some(BufReader::with_capacity(1 << 16, f)),
                off,
                buf: Vec::new(),
                file_len,
                first_error: None,
                tolerant: false,
                bad: Vec::new(),
            },
            Err(e) => Records {
                reader: None,
                off,
                buf: Vec::new(),
                file_len: 0,
                first_error: Some(e),
                tolerant: false,
                bad: Vec::new(),
            },
        }
    }

    /// The offset after the last record given (the start offset before the first).
    pub fn next_offset(&self) -> u64 {
        self.off
    }

    /// A reader that skips a frame that is whole but does not decode: its offset and the decoder's message go to
    /// [`Records::take_bad`], and the next records are read. A torn or corrupt frame still ends the iteration.
    pub fn tolerant(mut self) -> Records {
        self.tolerant = true;
        self
    }

    /// The frames skipped so far (offset, why, payload), and forgets them.
    pub fn take_bad(&mut self) -> Vec<(u64, String, Vec<u8>)> {
        std::mem::take(&mut self.bad)
    }
}

/// Whether a whole frame ends exactly at `off` in the segment `name` of `dir` (always at 0). A reader's position that is
/// past the file's end, or inside a frame, is not a boundary: the file was cut by a power loss and written again.
pub(crate) fn has_boundary(
    b: &saman::Blocking,
    dir: &Path,
    name: &str,
    off: u64,
) -> villa::Result<bool> {
    if off == 0 {
        return Ok(true);
    }
    let mut f = eitri::open_read(b, &dir.join(name))?;
    if off > f.metadata()?.len() || off < FRAME as u64 {
        return Ok(false);
    }
    f.seek(SeekFrom::Start(off - 4))?;
    let mut tail = [0u8; 4];
    if !read_full(&mut f, &mut tail)? {
        return Ok(false);
    }
    let total = u64::from(u32::from_le_bytes(tail)) + FRAME as u64;
    if total > off {
        return Ok(false);
    }
    f.seek(SeekFrom::Start(off - total))?;
    let mut buf = vec![0u8; total as usize];
    Ok(read_full(&mut f, &mut buf)? && unframe(&buf).is_some_and(|(_, n)| n as u64 == total))
}

impl Iterator for Records {
    type Item = villa::Result<(u64, Record)>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(e) = self.first_error.take() {
            return Some(Err(e));
        }
        loop {
            let reader = self.reader.as_mut()?;
            let n = match next_frame(reader, &mut self.buf, self.file_len) {
                Ok(Some(n)) => n,
                Ok(None) => {
                    self.reader = None;
                    return None;
                }
                Err(e) => {
                    self.reader = None;
                    return Some(Err(e));
                }
            };
            let at = self.off;
            let payload = &self.buf[8..n - 4];
            match decode(payload) {
                Ok(r) => {
                    self.off += n as u64;
                    return Some(Ok((at, r)));
                }
                Err(e) if self.tolerant => {
                    self.bad
                        .push((at, e.message().to_string(), payload.to_vec()));
                    self.off += n as u64;
                }
                Err(e) => {
                    self.reader = None;
                    return Some(Err(e));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::frame_fits;

    #[test]
    fn a_header_that_claims_more_than_the_file_holds_is_refused_before_any_allocation() {
        assert!(!frame_fits(1 << 29, 100), "half a GiB in a 100-byte file");
        assert!(!frame_fits(101, 100));
        assert!(frame_fits(50, 100));
        assert!(frame_fits(0, 100), "an empty payload fits");
    }
}
