//! The hidden files of a mirror (their names: [`norn::hidden`]), and the one place that writes, moves and removes them.  The
//! swap file is where a render waits for its exchange with the mirror's file, and where the text that it displaced is until
//! the store has it.  A text of the user that has no other place goes to a save file beside the mirror's file.
//!
//! Two rules keep each save of the user.  A text in the swap file goes only when the hub knows it (a render, or a text that
//! the store has); any other text moves to a save file first ([`Hidden::clear`]).  A save file gets a name that is free, and
//! the hub never writes to it again ([`Hidden::keep`]).

use super::{Digest, disk, io};
use saga::view;
use std::fs::Permissions;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The hidden files of the mirror at FILE.
pub(super) struct Hidden {
    file: PathBuf,
    swap: PathBuf,
}

impl Hidden {
    pub(super) fn of(file: &Path) -> Hidden {
        Hidden {
            file: file.to_path_buf(),
            swap: norn::hidden::swap(file),
        }
    }

    /// The text in the swap file: a render that waits, or what one displaced (none: no file, or not text).
    pub(super) fn swapped(&self, b: &saman::Blocking) -> Option<String> {
        disk(b, &self.swap)
    }

    /// The text that an exchange put into the swap file.  One that the hub EXPECTED is not a save: it goes, and the answer
    /// is none.  Any other stays in the swap file until the store has it.
    pub(super) fn displaced(
        &self,
        b: &saman::Blocking,
        expected: &[Digest],
    ) -> villa::Result<Option<String>> {
        let Some(text) = self.swapped(b) else {
            return Ok(None);
        };
        if !expected.contains(&view::digest(&text)) {
            return Ok(Some(text));
        }
        self.remove(b)?;
        Ok(None)
    }

    /// Whether there is a swap file.
    pub(super) fn has_swap(&self, b: &saman::Blocking) -> bool {
        eitri::fs::present(b, &self.swap)
    }

    /// TEXT in the swap file, after what is there now went ([`Hidden::clear`], by the KNOWN texts): whether that made a save
    /// file.  The swap file becomes the mirror's file, so it has the permission bits of the one that it replaces.
    pub(super) fn write(
        &self,
        b: &saman::Blocking,
        text: &str,
        known: &[Digest],
    ) -> villa::Result<bool> {
        let kept = self.clear(b, known)?;
        let bits = match eitri::fs::symlink_metadata(b, &self.file) {
            Ok(meta) => meta.is_file().then(|| meta.permissions().mode() & 0o777),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(io(&self.file, e)),
        };
        let written = match bits {
            // made with these bits less the umask, so nobody reads it who can't read the file, and then given all of them
            Some(bits) => eitri::fs::write_mode(b, &self.swap, text, bits).and_then(|()| {
                eitri::fs::set_permissions(b, &self.swap, Permissions::from_mode(bits))
            }),
            // no file to replace: the bits of any new file
            None => eitri::fs::write(b, &self.swap, text),
        };
        written.map_err(|e| io(&self.swap, e))?;
        Ok(kept)
    }

    /// The text of the swap file put into the mirror's file: whether that displaced a text, which is in the swap file then.
    /// Not while a program has the mirror's file open for writing: what it writes would be in the displaced file.
    pub(super) fn swap_in(&self, b: &saman::Blocking) -> villa::Result<bool> {
        if eitri::safe::has_writer(&self.file) {
            return Err(open_for_writing(&self.file));
        }
        // this rename replaces nothing, so a file that the user makes in this moment is displaced as any other
        if eitri::rename_new(b, &self.swap, &self.file)? {
            return Ok(false);
        }
        eitri::exchange(b, &self.swap, &self.file)?;
        // it was opened in that moment: the same file goes back
        if eitri::safe::has_writer(&self.swap) {
            eitri::exchange(b, &self.swap, &self.file)?;
            return Err(open_for_writing(&self.file));
        }
        Ok(true)
    }

    /// The swap file removed.  Its text goes to a save file first, unless the hub KNOWS it: whether that made one.
    pub(super) fn clear(&self, b: &saman::Blocking, known: &[Digest]) -> villa::Result<bool> {
        let bytes = match eitri::fs::read(b, &self.swap) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(io(&self.swap, e)),
        };
        // a program still writes it: the file itself becomes a save file, so that what it writes on is not lost
        if eitri::safe::has_writer(&self.swap) {
            let at = self.free_save(b)?;
            eitri::fs::rename(b, &self.swap, &at).map_err(|e| io(&at, e))?;
            self.told(&at);
            return Ok(true);
        }
        let is_known = std::str::from_utf8(&bytes).is_ok_and(|t| known.contains(&view::digest(t)));
        let kept = !is_known && self.keep(b, &bytes)?;
        self.remove(b)?;
        Ok(kept)
    }

    /// The swap file removed when it holds exactly RENDER, byte for byte.
    pub(super) fn drop_render(&self, b: &saman::Blocking, render: &str) -> villa::Result<()> {
        match eitri::fs::read(b, &self.swap) {
            Ok(bytes) if bytes == render.as_bytes() => self.remove(b),
            Ok(_) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io(&self.swap, e)),
        }
    }

    /// BYTES, a save of the user, in a new save file: whether one was made.  None is when the mirror's file or a save file
    /// has these bytes already.
    pub(super) fn keep(&self, b: &saman::Blocking, bytes: &[u8]) -> villa::Result<bool> {
        let same = |p: &Path| eitri::fs::read(b, p).is_ok_and(|t| t == bytes);
        if bytes.is_empty() || same(&self.file) || self.saves(b)?.iter().any(|p| same(p)) {
            return Ok(false);
        }
        // the name is taken only when it is free, so two saves never get one name
        let at = self.free_save(b)?;
        if let Err(e) = eitri::fs::write(b, &at, bytes) {
            // the save stays where it was, and the empty file that has its name goes
            annall::done(eitri::fs::remove_file(b, &at), "records");
            return Err(io(&at, e));
        }
        self.told(&at);
        Ok(true)
    }

    /// TEXT, a save that RENDER displaced, back in the mirror's file when that is exactly RENDER, else in a save file:
    /// whether a save file was made.  The hub KNOWS the other texts that can be in the swap file.
    pub(super) fn put_back(
        &self,
        b: &saman::Blocking,
        text: &str,
        render: &Digest,
        known: &[Digest],
    ) -> villa::Result<bool> {
        let is_render = |t: Option<String>| t.is_some_and(|t| view::digest(&t) == *render);
        if !is_render(disk(b, &self.file)) || eitri::safe::has_writer(&self.file) {
            return self.keep(b, text.as_bytes());
        }
        let mut kept = false;
        if self.swapped(b).as_deref() != Some(text) {
            kept = self.write(b, text, known)?;
        }
        eitri::exchange(b, &self.swap, &self.file)?;
        if is_render(self.swapped(b)) {
            self.remove(b)?;
            return Ok(kept);
        }
        // the user saved in that moment: that text goes back, and TEXT is a save beside it.  The hub may know TEXT from its
        // store, so it is kept by name; what else is in the swap file is one more save of the user
        eitri::exchange(b, &self.swap, &self.file)?;
        let text_kept = self.keep(b, text.as_bytes())?;
        let other_kept = self.clear(b, &[])?;
        Ok(kept || text_kept || other_kept)
    }

    /// The save files that are there.
    fn saves(&self, b: &saman::Blocking) -> villa::Result<Vec<PathBuf>> {
        let Some(dir) = self.file.parent() else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        for e in eitri::fs::read_dir(b, dir).map_err(|e| io(dir, e))? {
            let at = e.map_err(|e| io(dir, e))?.path();
            if at != self.swap && norn::hidden::file_of(&at).as_ref() == Some(&self.file) {
                found.push(at);
            }
        }
        Ok(found)
    }

    fn remove(&self, b: &saman::Blocking) -> villa::Result<()> {
        eitri::fs::remove_file(b, &self.swap).map_err(|e| io(&self.swap, e))
    }

    /// A name for a save file, taken by an empty file that is made only when the name is free.
    fn free_save(&self, b: &saman::Blocking) -> villa::Result<PathBuf> {
        let mut n = 1;
        loop {
            let at = norn::hidden::save(&self.file, n);
            if eitri::create_new(b, &at, 0o600)? {
                return Ok(at);
            }
            n += 1;
        }
    }

    fn told(&self, at: &Path) {
        tracing::warn!(
            "a text of {} that is not in it is in {}",
            self.file.display(),
            at.display()
        );
    }
}

/// The refusal of an exchange while a program writes the mirror's file at PATH.
fn open_for_writing(path: &Path) -> villa::Error {
    villa::Error::unavailable(format!(
        "{}: another program has the file open for writing, so it is not written",
        path.display()
    ))
}

#[cfg(test)]
mod tests {
    //! test-pattern: real disk (a temporary folder), the other program is an open file of this process.
    use super::*;

    #[test]
    fn a_mirror_that_a_program_writes_is_not_exchanged() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("plan.md");
            eitri::fs::write(b, &file, "old\n").unwrap();
            let hidden = Hidden::of(&file);
            hidden.write(b, "render\n", &[]).unwrap();
            let writer = eitri::fs::append(b, &file, false).unwrap();
            let refused = hidden.swap_in(b).unwrap_err().to_string();
            assert!(refused.contains("open for writing"), "{refused}");
            assert_eq!(eitri::fs::read_to_string(b, &file).unwrap(), "old\n");
            drop(writer);
            assert!(hidden.swap_in(b).unwrap());
            assert_eq!(eitri::fs::read_to_string(b, &file).unwrap(), "render\n");
        })
        .unwrap();
    }
}
