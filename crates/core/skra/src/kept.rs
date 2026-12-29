//! Kept texts: a text of the user that was not saved and that left its window, because the user chose the file's text or
//! closed the tab of a file that is gone. Each one is a file of its own under `kept/` beside the journals, and only the
//! user deletes one ([`KeptText::delete`]). A text that is back in its document ([`KeptText::came_back`]) has another
//! ending, so no list shows it any more, and its file stays.
//!
//! A file is two frames (`frame.rs`), so a list reads only the first one: the head (`version | path | git head | why |
//! time | lines | waits`), then the texts (`base (0, or 1 and its hash and bytes) | text`).

use std::io::Read as _;
use std::path::{Path, PathBuf};

use crate::event::{Head, Reader, put_bytes, put_git, put_path, put_var};

/// The version of the file; another one is refused.
const VERSION: u64 = 1;
/// The endings of a text that is kept, and of one that is back in its document.
const KEPT: &str = "text";
const BACK: &str = "back";
/// The first frame is smaller than this: a path, two names of git and some numbers.
const HEAD_MOST: u64 = 64 << 10;

/// Which kept text: the name of its file, with no ending.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct KeptId(String);

impl KeptId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a text left its window.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WhyKept {
    /// The file had another text, and the user kept the file's.
    KeptFile,
    /// The branch changed, and the user looked at the file of the new one.
    ShowedFile,
    /// The file was gone, and the user closed its tab.
    Deleted,
}

impl WhyKept {
    fn wire(self) -> u8 {
        match self {
            WhyKept::KeptFile => 0,
            WhyKept::ShowedFile => 1,
            WhyKept::Deleted => 2,
        }
    }

    fn of_wire(n: u8) -> Option<WhyKept> {
        [WhyKept::KeptFile, WhyKept::ShowedFile, WhyKept::Deleted]
            .into_iter()
            .find(|w| w.wire() == n)
    }
}

/// What a list says of a kept text.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct KeptHead {
    /// The file that it is a text of.
    pub path: PathBuf,
    /// The git head that the text was made at; none: no git.
    pub head: Option<Head>,
    pub why: WhyKept,
    pub time_ms: u64,
    /// How many lines are not as in the text of the file that it was made on.
    pub lines: u64,
    /// It goes back into its document when git has its `head` again.
    pub waits: bool,
}

/// The text of the file that a kept text was made on.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct KeptBase {
    pub hash: [u8; 32],
    pub text: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct KeptText {
    pub what: KeptHead,
    /// None: it is not known.
    pub base: Option<KeptBase>,
    pub text: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct KeptList {
    /// The newest first.
    pub texts: Vec<(KeptId, KeptHead)>,
    /// The files that are no kept text, or that another version wrote.
    pub unread: Vec<PathBuf>,
}

/// What [`KeptText::with_text`] found.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct KeptWithText {
    /// The newest first.
    pub texts: Vec<(KeptId, KeptHead)>,
    /// The files that could not be read, and why: they may have the text.
    pub unread: Vec<(PathBuf, String)>,
}

fn folder(root: &Path) -> PathBuf {
    root.join("kept")
}

fn file(root: &Path, id: &KeptId, ending: &str) -> PathBuf {
    folder(root).join(format!("{}.{ending}", id.0))
}

fn bad(path: &Path) -> villa::Error {
    villa::Error::invalid(format!("{} is no kept text", path.display()))
}

impl KeptHead {
    fn put(&self, out: &mut Vec<u8>) {
        put_var(out, VERSION);
        put_path(out, &self.path);
        put_git(out, self.head.as_ref());
        out.push(self.why.wire());
        put_var(out, self.time_ms);
        put_var(out, self.lines);
        out.push(u8::from(self.waits));
    }

    fn read(b: &[u8]) -> Option<KeptHead> {
        let mut r = Reader::new(b);
        if r.var()? != VERSION {
            return None;
        }
        Some(KeptHead {
            path: r.path()?,
            head: r.git()?,
            why: WhyKept::of_wire(r.u8()?)?,
            time_ms: r.var()?,
            lines: r.var()?,
            waits: r.u8()? != 0,
        })
    }
}

impl KeptText {
    /// Keeps the text beside the journals under `root`. It is on the disk when this returns: only then may its document let
    /// go of it.
    pub fn put(&self, b: &saman::Blocking, root: &Path) -> villa::Result<KeptId> {
        let mut head = Vec::new();
        self.what.put(&mut head);
        let mut texts = Vec::new();
        texts.push(u8::from(self.base.is_some()));
        if let Some(base) = &self.base {
            texts.extend_from_slice(&base.hash);
            put_bytes(&mut texts, &base.text);
        }
        put_bytes(&mut texts, &self.text);
        let mut out = Vec::new();
        crate::frame(&head, &mut out);
        crate::frame(&texts, &mut out);

        eitri::fs::create_dir_all(b, folder(root))?;
        eitri::sync::dir(b, root)?;
        let doc = crate::doc_id_of(&self.what.path);
        for n in 0u32.. {
            let id = KeptId(format!("{:013}-{:016x}-{n}", self.what.time_ms, doc.0));
            let taken = |ending| eitri::fs::present(b, file(root, &id, ending));
            // one process makes and names them: the editor that has the documents
            if taken(KEPT) || taken(BACK) {
                continue;
            }
            eitri::replace_file_mode(b, &file(root, &id, KEPT), &out, 0o600)?;
            return Ok(id);
        }
        Err(villa::Error::internal("no name is free for a kept text"))
    }

    /// The kept texts under `root`.
    pub fn list(b: &saman::Blocking, root: &Path) -> villa::Result<KeptList> {
        listed(b, root, |_| true)
    }

    /// The kept texts under `root` of the file `path`. No other one is read.
    pub fn of_file(b: &saman::Blocking, root: &Path, path: &Path) -> villa::Result<KeptList> {
        let part = format!("-{:016x}-", crate::doc_id_of(path).0);
        let mut list = listed(b, root, |name| name.contains(&part))?;
        list.texts.retain(|(_, head)| head.path == path);
        Ok(list)
    }

    pub fn read(b: &saman::Blocking, root: &Path, id: &KeptId) -> villa::Result<KeptText> {
        read_at(b, &file(root, id, KEPT))
    }

    /// The kept texts under `root` that have `text`, in them or in the text of the file that they were made on; those too
    /// that are back in their document.
    pub fn with_text(b: &saman::Blocking, root: &Path, text: &str) -> villa::Result<KeptWithText> {
        let mut out = KeptWithText::default();
        let rd = match eitri::fs::read_dir(b, folder(root)) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        for entry in rd {
            let path = entry?.path();
            let is_kept = path.extension().is_some_and(|e| e == KEPT || e == BACK);
            let Some(name) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|_| is_kept)
            else {
                continue;
            };
            match read_at(b, &path) {
                Ok(kept) => {
                    let has = |bytes: &[u8]| crate::history::has(bytes, text);
                    if has(&kept.text) || kept.base.is_some_and(|base| has(&base.text)) {
                        out.texts.push((KeptId(name.into()), kept.what));
                    }
                }
                Err(e) => out.unread.push((path, e.message().to_owned())),
            }
        }
        out.texts
            .sort_by(|a, z| (z.1.time_ms, &z.0).cmp(&(a.1.time_ms, &a.0)));
        Ok(out)
    }

    /// The kept text `id` goes from the disk, also when it is back in its document. Only the user asks for it.
    pub fn delete(b: &saman::Blocking, root: &Path, id: &KeptId) -> villa::Result<()> {
        for ending in [KEPT, BACK] {
            match eitri::fs::remove_file(b, file(root, id, ending)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        eitri::sync::dir(b, folder(root))?;
        Ok(())
    }

    /// The text `id` is back in its document, whose journal has it on the disk: no list shows it any more.
    pub fn came_back(b: &saman::Blocking, root: &Path, id: &KeptId) -> villa::Result<()> {
        eitri::fs::rename(b, file(root, id, KEPT), file(root, id, BACK))?;
        eitri::sync::dir(b, folder(root))?;
        Ok(())
    }
}

fn listed(
    b: &saman::Blocking,
    root: &Path,
    wanted: impl Fn(&str) -> bool,
) -> villa::Result<KeptList> {
    let mut out = KeptList::default();
    let rd = match eitri::fs::read_dir(b, folder(root)) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
    };
    for entry in rd {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != KEPT) {
            continue;
        }
        let name = path.file_stem().and_then(|s| s.to_str());
        if name.is_some_and(|name| !wanted(name)) {
            continue;
        }
        let id = name.map(|s| KeptId(s.into()));
        match id.zip(head_of(b, &path)?) {
            Some(kept) => out.texts.push(kept),
            None => out.unread.push(path),
        }
    }
    out.texts
        .sort_by(|a, z| (z.1.time_ms, &z.0).cmp(&(a.1.time_ms, &a.0)));
    Ok(out)
}

fn read_at(b: &saman::Blocking, path: &Path) -> villa::Result<KeptText> {
    let bytes = eitri::fs::read(b, path)?;
    let read = || {
        let (head, n) = crate::unframe(&bytes)?;
        let (texts, _) = crate::unframe(bytes.get(n..)?)?;
        let what = KeptHead::read(head)?;
        let mut r = Reader::new(texts);
        let base = match r.u8()? {
            0 => None,
            _ => Some(KeptBase {
                hash: r.take(32)?.try_into().ok()?,
                text: r.bytes()?,
            }),
        };
        let text = r.bytes()?;
        Some(KeptText { what, base, text })
    };
    read().ok_or_else(|| bad(path))
}

/// The head of the kept text at `path`; none when it is no kept text.
fn head_of(b: &saman::Blocking, path: &Path) -> villa::Result<Option<KeptHead>> {
    let mut start = Vec::new();
    eitri::open_read(b, path)?
        .take(HEAD_MOST)
        .read_to_end(&mut start)?;
    Ok(crate::unframe(&start).and_then(|(head, _)| KeptHead::read(head)))
}
