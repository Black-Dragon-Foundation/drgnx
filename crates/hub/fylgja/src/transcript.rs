//! Session transcripts on disk (agent system part 1, Task 8b): `<state>/hub/transcripts/<sid>.jsonl`, mode 0600, one
//! line `{"n": INDEX, "entry": ENTRY}` per entry (the session's queue, holds and notes are its `asession` row's).
//! Every string of an entry goes through `runstav::secrets::looks_like_secret` before it is written: a hit is
//! replaced by `[redacted: KIND]`, so a key the agent saw or the user pasted never rests in a file.  A restarted hub
//! reads the transcript back, so nothing the session said is lost.  The caller gives a step on a private file without
//! its text ([`Store::append`] then takes the earlier lines of that entry out of the file).

use runstav::methods::agents::{Entry, EntryType};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead as _, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::Arc;

pub use runstav::secrets::redact;

/// V with every string value redacted (keys are the protocol's, not content).
pub fn redact_value(v: &mut Value) {
    match v {
        Value::String(s) => {
            let r = redact(s);
            if r != *s {
                *s = r;
            }
        }
        Value::Array(a) => a.iter_mut().for_each(redact_value),
        Value::Object(o) => o.values_mut().for_each(redact_value),
        _ => {}
    }
}

/// The transcripts folder of one hub.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
    /// One write of a file at a time: the hub's own, shared by every [`Store`] of it.
    writes: Arc<saman::Serial>,
}

/// Which file a conversation was read from, and how it was then: another one says that there is more to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    inode: u64,
    len: u64,
    written: (i64, i64),
}

impl Stamp {
    /// What the file at PATH is now; none when there is no file.
    pub fn of(b: &saman::Blocking, path: &std::path::Path) -> std::io::Result<Option<Stamp>> {
        use std::os::unix::fs::MetadataExt as _;
        match eitri::fs::metadata(b, path) {
            Ok(m) => Ok(Some(Stamp {
                inode: m.ino(),
                len: m.len(),
                written: (m.mtime(), m.mtime_nsec()),
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl Store {
    /// `<hub dir>/transcripts`, written in turns of WRITES.
    pub fn new(hub_dir: &std::path::Path, writes: Arc<saman::Serial>) -> Store {
        Store {
            dir: hub_dir.join("transcripts"),
            writes,
        }
    }

    fn file(&self, sid: &str, ext: &str) -> PathBuf {
        self.dir.join(format!("{sid}.{ext}"))
    }

    fn ensure(&self) -> std::io::Result<()> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
    }

    /// Append ENTRIES (index, entry), redacted.  A batch after the first starts on a line of its own (a blank line
    /// between batches, which [`Store::load`] skips), so a line a hub left torn when it died never swallows the next.
    /// When an entry is private now and an earlier line of it holds its text, the file is written again instead.
    pub fn append(
        &self,
        b: &saman::Blocking,
        sid: &str,
        entries: &[(u64, Entry)],
    ) -> std::io::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        self.ensure()?;
        let _turn = self.writes.enter(b);
        let hidden: BTreeSet<u64> = entries
            .iter()
            .filter(|(_, e)| private(e))
            .map(|(n, _)| *n)
            .collect();
        if !hidden.is_empty()
            && let Some(old) = self.text(b, sid)?
            && old
                .lines()
                .filter_map(read_line)
                .any(|(n, e)| hidden.contains(&n) && !private(&e))
        {
            return self.rewrite(b, sid, &old, entries);
        }
        let mut f = eitri::open_append(b, &self.file(sid, "jsonl"), Some(0o600))
            .map_err(std::io::Error::from)?;
        let mut buf = String::new();
        if f.metadata()?.len() > 0 {
            buf.push('\n');
        } else {
            buf.push_str(JUDGED);
            buf.push('\n');
        }
        for (n, e) in entries {
            buf.push_str(&line(*n, e));
        }
        f.write_all(buf.as_bytes())
    }

    /// The sessions that have a file, each with the time it was last written (seconds since the epoch).
    pub fn sessions(&self, b: &saman::Blocking) -> std::io::Result<Vec<(String, f64)>> {
        let entries = match eitri::fs::read_dir(b, &self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(sid) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let written = eitri::fs::metadata(b, &path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0.0, |d| d.as_secs_f64());
            out.push((sid.to_owned(), written));
        }
        Ok(out)
    }

    /// The first message of SID's conversation, redacted, at most 120 characters (none: it has no message, or no
    /// file).  Only the start of the file is read.
    pub fn first_message(&self, b: &saman::Blocking, sid: &str) -> Option<String> {
        use std::io::Read as _;
        let file = eitri::fs::open(b, self.file(sid, "jsonl")).ok()?;
        let mut head = Vec::new();
        file.take(64 * 1024).read_to_end(&mut head).ok()?;
        let text = String::from_utf8_lossy(&head);
        text.lines().find_map(|line| {
            let v: Value = serde_json::from_str(line).ok()?;
            let entry: Entry = serde_json::from_value(v.get("entry")?.clone()).ok()?;
            if entry.kind != EntryType::User {
                return None;
            }
            let text = redact(entry.rest.get("text")?.as_str()?);
            let line = text.lines().find(|l| !l.trim().is_empty())?.trim();
            Some(line.chars().take(120).collect())
        })
    }

    /// SID's conversation, gone (no file: nothing to do).
    pub fn delete(&self, b: &saman::Blocking, sid: &str) -> std::io::Result<()> {
        match eitri::fs::remove_file(b, self.file(sid, "jsonl")) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// The entries of SID's file when it was written before the hub asked about each file ([`JUDGED`] is not its first
    /// line), by number; none for a newer file and for a session with no file.
    pub fn old_entries(
        &self,
        b: &saman::Blocking,
        sid: &str,
    ) -> std::io::Result<Option<Vec<(u64, Entry)>>> {
        Ok(self
            .text(b, sid)?
            .filter(|t| t.lines().next() != Some(JUDGED))
            .map(|t| newest(&t).into_iter().collect()))
    }

    /// SID's old file written again, once, with only the newest line of each entry: each of JUDGED takes the place of
    /// the entry it was made of, and an entry that changed since then stays as it is now. The file is then marked as a
    /// newer one. A temporary file and a rename: a crash leaves the old file or the new one.
    pub fn clean(
        &self,
        b: &saman::Blocking,
        sid: &str,
        judged: &[(u64, Entry, Entry)],
    ) -> std::io::Result<()> {
        let _turn = self.writes.enter(b);
        let Some(old) = self.text(b, sid)? else {
            return Ok(());
        };
        let mut by = newest(&old);
        for (n, was, now) in judged {
            if by.get(n) == Some(was) {
                by.insert(*n, now.clone());
            }
        }
        let mut out = format!("{JUDGED}\n");
        for (n, e) in by {
            out.push_str(&line(n, &e));
        }
        eitri::replace_file_mode(b, &self.file(sid, "jsonl"), out.as_bytes(), 0o600)
            .map_err(std::io::Error::from)
    }

    /// The entries written so far, in index order (a later line for an index replaces the earlier one: an entry that
    /// changed after it was written is appended again as its revision; a line that does not parse, a torn one or a
    /// blank one, is skipped).
    pub fn load(&self, b: &saman::Blocking, sid: &str) -> Vec<Entry> {
        self.try_load(b, sid).unwrap_or_default()
    }

    /// [`Store::load`] for a caller that must not take a file it cannot read for an empty one; a session with no file
    /// yet has no entries. An entry keeps its number: the place of a line that could not be read holds an
    /// [`EntryType::Lost`] entry.
    pub fn try_load(&self, b: &saman::Blocking, sid: &str) -> std::io::Result<Vec<Entry>> {
        Ok(self.try_read(b, sid)?.unwrap_or_default())
    }

    /// [`Store::try_load`] that says a session with no file (none) apart from one whose file holds no entry.
    pub fn try_read(&self, b: &saman::Blocking, sid: &str) -> std::io::Result<Option<Vec<Entry>>> {
        self.try_read_as(b, sid, |e| e)
    }

    /// [`Store::try_read`] of each entry as KEEP makes it. The file is read line by line, so what KEEP leaves out is
    /// never held together.
    pub fn try_read_as(
        &self,
        b: &saman::Blocking,
        sid: &str,
        keep: impl Fn(Entry) -> Entry,
    ) -> std::io::Result<Option<Vec<Entry>>> {
        let file = match eitri::fs::open(b, self.file(sid, "jsonl")) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut by: BTreeMap<u64, Entry> = BTreeMap::new();
        for line in std::io::BufReader::new(file).lines() {
            if let Some((n, e)) = read_line(&line?) {
                by.insert(n, keep(e));
            }
        }
        let mut out: Vec<Entry> = Vec::new();
        for (n, e) in by {
            // a number far past the end is no torn line: the file says something else than was written
            let gap = usize::try_from(n).unwrap_or(usize::MAX);
            while out.len() < gap && gap - out.len() <= LOST_MOST {
                out.push(Entry {
                    kind: EntryType::Lost,
                    rest: Map::new(),
                });
            }
            out.push(e);
        }
        Ok(Some(out))
    }

    /// What SID's file is now; none for a session with no file.
    pub fn stamp(&self, b: &saman::Blocking, sid: &str) -> std::io::Result<Option<Stamp>> {
        Stamp::of(b, &self.file(sid, "jsonl"))
    }

    fn text(&self, b: &saman::Blocking, sid: &str) -> std::io::Result<Option<String>> {
        match eitri::fs::read_to_string(b, self.file(sid, "jsonl")) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// SID's file again with only the newest line of each entry, ENTRIES (redacted) among them: no line that held the
    /// text of an entry that is private now stays. A temporary file and a rename: the old file or the new one.
    fn rewrite(
        &self,
        b: &saman::Blocking,
        sid: &str,
        old: &str,
        entries: &[(u64, Entry)],
    ) -> std::io::Result<()> {
        let mut by = newest(old);
        for (n, e) in entries {
            by.insert(*n, e.clone());
        }
        let mut out = String::new();
        if old.lines().any(|l| l == JUDGED) {
            out.push_str(JUDGED);
            out.push('\n');
        }
        for (n, e) in by {
            out.push_str(&line(n, &e));
        }
        eitri::replace_file_mode(b, &self.file(sid, "jsonl"), out.as_bytes(), 0o600)
            .map_err(std::io::Error::from)
    }
}

/// The first line of a file that was written with the word about each file: what is in it needs no second look.
pub const JUDGED: &str = "{\"judged\":1}";
/// The most places that are filled for lines that could not be read.
const LOST_MOST: usize = 1000;

/// Whether E is written without the text of a private file.
fn private(e: &Entry) -> bool {
    e.rest.get("private").and_then(Value::as_bool) == Some(true)
}

/// The number and the entry of one line; none for a line that is torn, blank or the first line.
fn read_line(line: &str) -> Option<(u64, Entry)> {
    let v = serde_json::from_str::<Value>(line).ok()?;
    let n = v.get("n").and_then(Value::as_u64)?;
    let e = serde_json::from_value::<Entry>(v.get("entry")?.clone()).ok()?;
    Some((n, e))
}

/// The newest line of each entry in TEXT, by number.
fn newest(text: &str) -> BTreeMap<u64, Entry> {
    text.lines().filter_map(read_line).collect()
}

/// Entry N as its line, redacted.
fn line(n: u64, e: &Entry) -> String {
    let mut v = serde_json::json!({"n": n, "entry": e});
    redact_value(&mut v);
    let mut out = v.to_string();
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::methods::agents::EntryType;
    use serde_json::{Map, json};
    use std::os::unix::fs::PermissionsExt;

    fn entry(kind: EntryType, text: &str) -> Entry {
        let mut rest = Map::new();
        rest.insert("text".into(), json!(text));
        Entry { kind, rest }
    }

    /// Built in two pieces: this source is public, and a key-shaped literal would trip the secret scan.
    fn key() -> String {
        ["sk-ant-", "api03-Zk3Qw9Lm2Xv8Rt5Yp7Hn4Bd6Fg1Jc0Ua"].concat()
    }

    #[test]
    fn a_key_in_a_sentence_is_replaced_and_the_rest_kept() {
        let r = redact(&format!("use {} for the call\nsecond line", key()));
        assert!(!r.contains("Zk3Qw9"), "{r}");
        assert!(r.contains("[redacted: "), "{r}");
        assert!(r.starts_with("use "), "{r}");
        assert!(
            r.ends_with("for the call\nsecond line") || r.contains("second line"),
            "{r}"
        );
        assert_eq!(redact("nothing secret here"), "nothing secret here");
    }

    #[test]
    fn a_private_key_takes_the_whole_text() {
        let t = [
            "-----BEGIN ",
            "PRIVATE KEY-----\nMIIEvQIBADANBgkq\n-----END PRIVATE KEY-----\n",
        ]
        .concat();
        assert_eq!(redact(&t), "[redacted: private-key]");
    }

    #[test]
    fn the_file_is_private_redacted_and_read_back() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let s = Store::new(dir.path(), Default::default());
            s.append(
                b,
                "a1",
                &[
                    (0, entry(EntryType::User, &format!("here: {}", key()))),
                    (1, entry(EntryType::Agent, "fine")),
                ],
            )
            .unwrap();
            let path = dir.path().join("transcripts/a1.jsonl");
            let mode = eitri::fs::metadata(b, &path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let raw = eitri::fs::read_to_string(b, &path).unwrap();
            assert!(!raw.contains("Zk3Qw9"), "{raw}");
            let back = s.load(b, "a1");
            assert_eq!(back.len(), 2);
            assert!(
                back[0].rest["text"]
                    .as_str()
                    .unwrap()
                    .contains("[redacted: ")
            );
            assert_eq!(back[1].rest["text"], "fine");
            assert!(s.load(b, "nobody").is_empty());
        })
        .unwrap();
    }

    /// A hub that died mid-line left a torn last line: the next append starts on a line of its own, so its entry reads
    /// back (it was merged into the torn line and lost).
    #[test]
    fn an_append_after_a_torn_tail_starts_on_its_own_line() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let s = Store::new(dir.path(), Default::default());
            s.append(b, "a1", &[(0, entry(EntryType::User, "first"))])
                .unwrap();
            let path = dir.path().join("transcripts/a1.jsonl");
            let mut f = eitri::open_append(b, &path, Some(0o600)).unwrap();
            f.write_all(b"{\"n\": 1, \"entry\": {\"ty").unwrap();
            drop(f);
            s.append(b, "a1", &[(1, entry(EntryType::Agent, "second"))])
                .unwrap();
            let back = s.load(b, "a1");
            assert_eq!(
                back.iter()
                    .map(|e| e.rest["text"].clone())
                    .collect::<Vec<_>>(),
                [json!("first"), json!("second")]
            );
        })
        .unwrap();
    }

    #[test]
    fn a_path_that_comes_late_takes_the_text_out_of_the_file() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let s = Store::new(dir.path(), Default::default());
            s.append(b, "a1", &[(0, entry(EntryType::Tool, "SECRETWORD"))])
                .unwrap();
            s.append(b, "a1", &[(1, entry(EntryType::Agent, "kept"))])
                .unwrap();
            let mut late = entry(EntryType::Tool, "");
            late.rest.insert("private".into(), json!(true));
            s.append(b, "a1", &[(0, late)]).unwrap();
            let path = dir.path().join("transcripts/a1.jsonl");
            let text = eitri::fs::read_to_string(b, &path).unwrap();
            assert!(!text.contains("SECRETWORD"), "{text}");
            assert_eq!(s.load(b, "a1").len(), 2);
            let mode = eitri::fs::metadata(b, &path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        })
        .unwrap();
    }

    /// A torn line loses its entry, never the place of the ones after it.
    #[test]
    fn a_torn_line_does_not_move_the_later_entries() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let s = Store::new(dir.path(), Default::default());
            s.append(b, "a1", &[(0, entry(EntryType::User, "first"))])
                .unwrap();
            s.append(b, "a1", &[(2, entry(EntryType::Agent, "third"))])
                .unwrap();
            let back = s.load(b, "a1");
            assert_eq!(back.len(), 3);
            assert_eq!(back[1].kind, EntryType::Lost);
            assert_eq!(back[2].rest["text"], json!("third"));
        })
        .unwrap();
    }
}
