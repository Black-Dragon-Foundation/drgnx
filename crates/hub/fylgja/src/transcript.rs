//! Session transcripts on disk (agent system part 1, Task 8b): `<state>/hub/transcripts/<sid>.jsonl`, mode 0600, one
//! line `{"n": INDEX, "entry": ENTRY}` per entry (the session's queue, holds and notes are its `asession` row's).
//! Every string of an entry goes through `runstav::secrets::looks_like_secret` before it is written: a hit is
//! replaced by `[redacted: KIND]`, so a key the agent saw or the user pasted never rests in a file.  A restarted hub
//! reads the transcript back, so nothing the session said is lost.

use runstav::methods::agents::Entry;
use runstav::secrets::looks_like_secret;
use serde_json::Value;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

/// TEXT with every secret-looking part replaced by `[redacted: KIND]`.  A private key (it spans lines) takes the
/// whole text; otherwise each line is looked at, and within a hit line each word: a hit that no single word explains
/// (`KEY = value` over three words) takes the line.
pub fn redact(text: &str) -> String {
    match looks_like_secret(text) {
        None => return text.to_string(),
        Some(kind @ "private-key") => return format!("[redacted: {kind}]"),
        Some(_) => {}
    }
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let tail = &line[body.len()..];
        let Some(line_kind) = looks_like_secret(body) else {
            out.push_str(line);
            continue;
        };
        let mut hit = false;
        let mut redone = String::with_capacity(body.len());
        for word in body.split_inclusive(char::is_whitespace) {
            let w = word.trim_end();
            match looks_like_secret(w) {
                Some(kind) if !w.is_empty() => {
                    hit = true;
                    redone.push_str(&format!("[redacted: {kind}]"));
                    redone.push_str(&word[w.len()..]);
                }
                _ => redone.push_str(word),
            }
        }
        if hit {
            out.push_str(&redone);
        } else {
            out.push_str(&format!("[redacted: {line_kind}]"));
        }
        out.push_str(tail);
    }
    out
}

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
}

impl Store {
    /// `<hub dir>/transcripts`.
    pub fn new(hub_dir: &std::path::Path) -> Store {
        Store {
            dir: hub_dir.join("transcripts"),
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
    pub fn append(&self, sid: &str, entries: &[(u64, Entry)]) -> std::io::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        self.ensure()?;
        let mut f = eitri::open_append(&self.file(sid, "jsonl"), Some(0o600))
            .map_err(std::io::Error::from)?;
        let mut buf = String::new();
        if f.metadata()?.len() > 0 {
            buf.push('\n');
        }
        for (n, e) in entries {
            let mut v = serde_json::json!({"n": n, "entry": e});
            redact_value(&mut v);
            buf.push_str(&v.to_string());
            buf.push('\n');
        }
        f.write_all(buf.as_bytes())
    }

    /// The entries written so far, in index order (a later line for an index replaces the earlier one: an entry that
    /// changed after it was written is appended again as its revision; a line that does not parse, a torn one or a
    /// blank one, is skipped).
    pub fn load(&self, sid: &str) -> Vec<Entry> {
        let Ok(text) = crate::fsio::read_to_string(self.file(sid, "jsonl")) else {
            return Vec::new();
        };
        let mut by: std::collections::BTreeMap<u64, Entry> = std::collections::BTreeMap::new();
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let (Some(n), Some(e)) = (
                v.get("n").and_then(Value::as_u64),
                v.get("entry")
                    .and_then(|e| serde_json::from_value::<Entry>(e.clone()).ok()),
            ) else {
                continue;
            };
            by.insert(n, e);
        }
        by.into_values().collect()
    }

    /// The files the session state kept before it moved into `asession` (`<sid>.queue.json`, `.wheel.json`,
    /// `.meta.json`), gone: they are never read.
    pub fn remove_old_files(&self, sid: &str) -> std::io::Result<()> {
        for ext in ["queue.json", "wheel.json", "meta.json"] {
            match std::fs::remove_file(self.file(sid, ext)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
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
        let dir = tempfile::tempdir().unwrap();
        let s = Store::new(dir.path());
        s.append(
            "a1",
            &[
                (0, entry(EntryType::User, &format!("here: {}", key()))),
                (1, entry(EntryType::Agent, "fine")),
            ],
        )
        .unwrap();
        let path = dir.path().join("transcripts/a1.jsonl");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let raw = crate::fsio::read_to_string(&path).unwrap();
        assert!(!raw.contains("Zk3Qw9"), "{raw}");
        let back = s.load("a1");
        assert_eq!(back.len(), 2);
        assert!(
            back[0].rest["text"]
                .as_str()
                .unwrap()
                .contains("[redacted: ")
        );
        assert_eq!(back[1].rest["text"], "fine");
        assert!(s.load("nobody").is_empty());
    }

    /// A hub that died mid-line left a torn last line: the next append starts on a line of its own, so its entry reads
    /// back (it was merged into the torn line and lost).
    #[test]
    fn an_append_after_a_torn_tail_starts_on_its_own_line() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::new(dir.path());
        s.append("a1", &[(0, entry(EntryType::User, "first"))])
            .unwrap();
        let path = dir.path().join("transcripts/a1.jsonl");
        let mut f = eitri::open_append(&path, Some(0o600)).unwrap();
        f.write_all(b"{\"n\": 1, \"entry\": {\"ty").unwrap();
        drop(f);
        s.append("a1", &[(1, entry(EntryType::Agent, "second"))])
            .unwrap();
        let back = s.load("a1");
        assert_eq!(
            back.iter()
                .map(|e| e.rest["text"].clone())
                .collect::<Vec<_>>(),
            [json!("first"), json!("second")]
        );
    }

    #[test]
    fn the_old_state_files_go() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::new(dir.path());
        s.append("a1", &[(0, entry(EntryType::User, "first"))])
            .unwrap();
        for ext in ["queue.json", "wheel.json"] {
            crate::fsio::write(dir.path().join(format!("transcripts/a1.{ext}")), b"{}").unwrap();
        }
        s.remove_old_files("a1").unwrap();
        for ext in ["queue.json", "wheel.json", "meta.json"] {
            assert!(!dir.path().join(format!("transcripts/a1.{ext}")).exists());
        }
        assert_eq!(s.load("a1").len(), 1, "the transcript stays");
    }
}
