//! A segment: one file of framed records, opened by `eitri::open_append` (a link at its path is refused).
//!
//! `append` hands the frame to the process's syncer thread and returns the record's offset at once; it never waits on
//! the disk. Offsets are handed out and the frames queued under one lock, so the file's order is the offsets' order.
//! `open` drops and cuts a torn tail. A reader sees what the syncer has written; `sync` waits until everything queued
//! so far is on disk (shutdown and tests; an editor path never calls it).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::event::{Record, decode, encode};
use crate::frame::{FRAME, frame, unframe};
use crate::syncer::{self, Job};

/// The largest payload a reader accepts (a longer length is a torn or corrupt frame).
const MAX_PAYLOAD: usize = 1 << 30;

/// Why a log takes no records now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The disk is full, or the user's share of it.
    DiskFull,
    /// Anything else, in the system's words.
    Other(String),
}

impl Trouble {
    pub fn of(e: &villa::Error) -> Trouble {
        use std::io::ErrorKind;
        let mut at: Option<&(dyn std::error::Error + 'static)> = Some(e);
        while let Some(e) = at {
            if e.downcast_ref::<std::io::Error>().is_some_and(|e| {
                matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded)
            }) {
                return Trouble::DiskFull;
            }
            at = e.source();
        }
        Trouble::Other(e.message().to_owned())
    }
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Trouble::DiskFull => f.write_str("the disk is full"),
            Trouble::Other(why) => f.write_str(why),
        }
    }
}

/// What a writer runs when a log's trouble begins or ends, on the thread that finds it.
pub type Told = Arc<dyn Fn() + Send + Sync>;

/// The folders under which every write fails, with the reason.
static REFUSED: Mutex<BTreeMap<PathBuf, std::io::ErrorKind>> = Mutex::new(BTreeMap::new());

/// For a test: from now on each write of a log under `dir` fails for the reason `why` (a full disk), or with none the
/// writes go through again.
pub fn refuse_writes_under(dir: &Path, why: Option<std::io::ErrorKind>) {
    let mut refused = saman::lock(&REFUSED);
    match why {
        Some(why) => refused.insert(dir.to_path_buf(), why),
        None => refused.remove(dir),
    };
}

/// Whether a write to `path` is refused ([`refuse_writes_under`]).
pub(crate) fn refused(path: &Path) -> std::io::Result<()> {
    let refused = saman::lock(&REFUSED);
    match refused.iter().find(|(dir, _)| path.starts_with(dir)) {
        Some((_, why)) => Err((*why).into()),
        None => Ok(()),
    }
}

/// What the syncer thread and the appenders share.
pub(crate) struct Inner {
    path: PathBuf,
    /// The append handle: only the syncer thread writes through it. None until the syncer has made the file of a segment
    /// that [`Segment::start`] gave.
    file: OnceLock<File>,
    /// The next offset to hand out. Held while a frame is queued, so queue order is offset order.
    next: Mutex<u64>,
    flushed: AtomicU64,
    /// Set once: the segment is failed for good.
    trouble: OnceLock<Trouble>,
    told: OnceLock<Told>,
}

impl Inner {
    fn new(path: PathBuf, valid: u64) -> Inner {
        Inner {
            path,
            file: OnceLock::new(),
            next: Mutex::new(valid),
            flushed: AtomicU64::new(valid),
            trouble: OnceLock::new(),
            told: OnceLock::new(),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn file(&self) -> Option<&File> {
        self.file.get()
    }

    pub(crate) fn is_failed(&self) -> bool {
        self.trouble.get().is_some()
    }

    pub(crate) fn advance_flushed(&self, n: u64) {
        self.flushed.fetch_add(n, Ordering::AcqRel);
    }

    /// The segment is failed for good, for the reason `e`; an earlier reason stays.
    pub(crate) fn fail(&self, e: &villa::Error) {
        if self.trouble.set(Trouble::of(e)).is_ok() {
            self.tell();
        }
    }

    /// The syncer made the segment's `file` with its first `n` bytes.
    pub(crate) fn started(&self, file: File, n: u64) {
        self.file.get_or_init(|| file);
        self.longer(n);
        self.tell();
    }

    /// The syncer wrote `n` bytes that no appender has a place for.
    pub(crate) fn longer(&self, n: u64) {
        *saman::lock(&self.next) += n;
        self.advance_flushed(n);
    }

    fn tell(&self) {
        if let Some(told) = self.told.get() {
            told();
        }
    }

    fn check(&self) -> villa::Result<()> {
        match self.trouble.get() {
            Some(why) => Err(villa::Error::io(format!(
                "the log cannot be written: {why}"
            ))),
            None => Ok(()),
        }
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
        let inner = Inner::new(path, valid);
        inner.file.get_or_init(|| file);
        Ok(Segment {
            inner: Arc::new(inner),
        })
    }

    /// The segment `name` in `dir`, new, with the records that `first` gives as its first ones. The syncer makes both, so
    /// this never waits on the disk; a file that cannot be made is a failed segment. What a segment of this name had is
    /// gone, and `first`, which runs before that, can refuse it.
    pub(crate) fn start(
        dir: &Path,
        name: &str,
        told: Option<Told>,
        first: impl FnOnce(&saman::Blocking) -> villa::Result<Vec<Record>> + Send + 'static,
    ) -> villa::Result<Segment> {
        let seg = Segment {
            inner: Arc::new(Inner::new(dir.join(name), 0)),
        };
        if let Some(told) = told {
            seg.told(told);
        }
        seg.queue(Job::Start {
            seg: seg.inner.clone(),
            first: Box::new(move |b| Ok(frames(&first(b)?))),
        })?;
        Ok(seg)
    }

    /// Queues the record that `made` gives; the syncer runs it. Never waits on the disk.
    pub(crate) fn append_made(
        &self,
        made: impl FnOnce(&saman::Blocking) -> villa::Result<Record> + Send + 'static,
    ) -> villa::Result<()> {
        self.inner.check()?;
        self.queue(Job::Made {
            seg: self.inner.clone(),
            made: Box::new(move |b| Ok(frames(&[made(b)?]))),
        })
    }

    fn queue(&self, job: Job) -> villa::Result<()> {
        syncer::queue()?
            .send(job)
            .map_err(|_| villa::Error::unavailable("the log's writer thread has stopped"))
    }

    /// Whether the segment has its file: a started one gets it from the syncer.
    pub(crate) fn has_file(&self) -> bool {
        self.inner.file().is_some()
    }

    /// Ends the segment `name` in `dir` that a crash left with no `End`, on the syncer's own thread: nothing that this
    /// process queued is for it.
    pub(crate) fn end_left(b: &saman::Blocking, dir: &Path, name: &str) -> villa::Result<()> {
        let path = dir.join(name);
        let valid = scan(eitri::open_read(b, &path)?)?;
        let seg = Segment {
            inner: Arc::new(Inner::new(path, valid)),
        };
        if seg.ends_with_end(b)? {
            return Ok(());
        }
        Segment::add_left(b, dir, name, &[Record::End])
    }

    /// Writes `records` at the end of the segment `name` in `dir`, which it makes when there is none, and waits for the disk.
    /// Only for a segment that no writer has and for which nothing is queued.
    pub(crate) fn add_left(
        b: &saman::Blocking,
        dir: &Path,
        name: &str,
        records: &[Record],
    ) -> villa::Result<()> {
        let path = dir.join(name);
        refused(&path)?;
        let mut file = eitri::open_append(b, &path, Some(0o600))?;
        file.set_len(scan(eitri::open_read(b, &path)?)?)?;
        file.write_all(&frames(records))?;
        Ok(eitri::sync::data(b, &file)?)
    }

    /// `told` runs when the segment fails, and when the file of a started segment is there.
    pub(crate) fn told(&self, told: Told) {
        self.inner.told.get_or_init(|| told);
    }

    /// Why the segment takes no records; none while it does.
    pub fn trouble(&self) -> Option<Trouble> {
        self.inner.trouble.get().cloned()
    }

    /// The segment takes no more records, for the reason `e`.
    pub(crate) fn fail(&self, e: &villa::Error) {
        self.inner.fail(e);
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
        self.inner
            .file()
            .and_then(|f| f.metadata().ok())
            .map_or(0, |m| m.len())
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

/// `records` as whole frames.
fn frames(records: &[Record]) -> Vec<u8> {
    let (mut payload, mut out) = (Vec::new(), Vec::new());
    for r in records {
        payload.clear();
        encode(r, &mut payload);
        out.reserve(payload.len() + FRAME);
        frame(&payload, &mut out);
    }
    out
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
