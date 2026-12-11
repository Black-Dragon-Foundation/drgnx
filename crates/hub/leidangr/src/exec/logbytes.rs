//! A job's log read by bytes (`exec/log` with `at`), and what sits beside the log: `log.first` (the first byte the hub
//! still holds) and `log.at` (the time of each chunk, written by [`crate::runners::link::note_time`]).

use std::path::Path;

use runstav::methods::exec::LineTime;

/// What one read by bytes found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogBytes {
    /// The byte the text starts at.
    pub at: u64,
    /// The byte the next read starts at: after the text, before a character the cut would have split.
    pub next_at: u64,
    /// The first byte the hub holds: 0 until a retention rule cuts a head and writes `log.first`.
    pub first: u64,
    pub text: String,
    /// The time of each line start in the text.
    pub times: Vec<LineTime>,
}

/// The first byte of the log at PATH that the hub still holds.
pub fn first_of(b: &saman::Blocking, path: &Path) -> u64 {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".first");
    eitri::fs::read_to_string(b, path.with_file_name(name))
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0)
}

/// The notes of the log at PATH, `(to, at_ms)` each, oldest first: the chunk that ended at `to` was read at `at_ms`.
fn notes_of(b2: &saman::Blocking, path: &Path) -> Vec<(u64, u64)> {
    let bytes = eitri::fs::read(b2, crate::runners::link::times_file(path)).unwrap_or_default();
    let (records, _) = bytes.as_chunks::<16>();
    records
        .iter()
        .map(|c| {
            let word = |b: &[u8]| b.try_into().map_or(0, u64::from_le_bytes);
            (word(&c[..8]), word(&c[8..]))
        })
        .collect()
}

/// When the chunk holding byte OFFSET was read, by the NOTES of its log: the first note that ends after it; 0 when none.
fn time_in(notes: &[(u64, u64)], offset: u64) -> u64 {
    notes
        .iter()
        .find(|(to, _)| *to > offset)
        .map_or(0, |(_, at_ms)| *at_ms)
}

/// The time of the chunk that held byte OFFSET of the log at PATH (the runner's clock; the hub's for a job that ran
/// here); 0 when none is noted.
pub fn time_of(b: &saman::Blocking, path: &Path, offset: u64) -> u64 {
    time_in(&notes_of(b, path), offset)
}

/// The bytes from FROM to TO of the file at PATH (fewer when it is shorter; none when it cannot be read).
pub fn read_range(b: &saman::Blocking, path: &Path, from: u64, to: u64) -> Vec<u8> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = eitri::fs::open(b, path) else {
        return vec![];
    };
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(from)).is_ok()
        && let Err(e) = f.take(to.saturating_sub(from)).read_to_end(&mut buf)
    {
        tracing::warn!("log: {}: {e}", path.display());
    }
    buf
}

/// At most MAX bytes of the log at PATH from byte AT, cut before a character that would be split; a read below the
/// first byte starts there.
pub fn read(b2: &saman::Blocking, path: &Path, at: u64, max: u64) -> LogBytes {
    let first = first_of(b2, path);
    let len = eitri::fs::metadata(b2, path).map_or(0, |m| m.len());
    let at = at.max(first).min(len);
    let bytes = read_range(b2, path, at, at.saturating_add(max).min(len));
    // a cut that ends inside a character leaves it for the next read (unless nothing else is there)
    let keep = match std::str::from_utf8(&bytes) {
        Err(e) if e.error_len().is_none() && e.valid_up_to() > 0 => e.valid_up_to(),
        _ => bytes.len(),
    };
    let text = String::from_utf8_lossy(&bytes[..keep]).into_owned();
    let notes = notes_of(b2, path);
    let mut times = Vec::new();
    if !notes.is_empty() {
        let at_line_start = at == 0 || read_range(b2, path, at - 1, at).first() == Some(&b'\n');
        let starts = at_line_start
            .then_some(0)
            .into_iter()
            .chain(
                bytes[..keep]
                    .iter()
                    .enumerate()
                    .filter(|(i, b)| **b == b'\n' && i + 1 < keep)
                    .map(|(i, _)| i + 1),
            )
            .filter(|_| keep > 0);
        for i in starts {
            let offset = at + i as u64;
            times.push(LineTime {
                offset,
                at_ms: time_in(&notes, offset),
            });
        }
    }
    LogBytes {
        at,
        next_at: at + keep as u64,
        first,
        text,
        times,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log with the notes `log.at` would hold: (to, at_ms) each.
    fn log_with(
        b: &saman::Blocking,
        dir: &Path,
        text: &str,
        notes: &[(u64, u64)],
    ) -> std::path::PathBuf {
        let log = dir.join("log");
        hlaup::write(b, &log, text).unwrap();
        let mut at = Vec::new();
        for (to, ms) in notes {
            at.extend_from_slice(&to.to_le_bytes());
            at.extend_from_slice(&ms.to_le_bytes());
        }
        hlaup::write(b, &dir.join("log.at"), at).unwrap();
        log
    }

    // [D] a read by bytes: the text, where the next read starts, and the time of each line start (the time of the
    // chunk it came in)
    #[test]
    fn exec_log_by_bytes_returns_times() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let log = log_with(
                b,
                dir.path(),
                "one\ntwo\nthree\n",
                &[(4, 1000), (8, 2000), (14, 3000)],
            );
            let all = read(b, &log, 0, 1 << 20);
            assert_eq!(all.text, "one\ntwo\nthree\n");
            assert_eq!((all.at, all.next_at, all.first), (0, 14, 0));
            assert_eq!(
                all.times,
                vec![
                    LineTime {
                        offset: 0,
                        at_ms: 1000
                    },
                    LineTime {
                        offset: 4,
                        at_ms: 2000
                    },
                    LineTime {
                        offset: 8,
                        at_ms: 3000
                    },
                ]
            );
            // from the middle of the log: the lines that start in the text only
            let rest = read(b, &log, 4, 1 << 20);
            assert_eq!(rest.text, "two\nthree\n");
            assert_eq!(
                rest.times.first(),
                Some(&LineTime {
                    offset: 4,
                    at_ms: 2000
                })
            );
            assert_eq!(rest.times.len(), 2);
            // a log with no notes (a job that ran here and wrote its file itself): no times
            eitri::fs::remove_file(b, dir.path().join("log.at")).unwrap();
            assert!(read(b, &log, 0, 1 << 20).times.is_empty());
        })
        .unwrap();
    }

    // [D] a cut inside a character moves `next_at` back to the character's start
    #[test]
    fn a_byte_read_never_cuts_a_character() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let log = log_with(b, dir.path(), "aé", &[(3, 1)]);
            let r = read(b, &log, 0, 2);
            assert_eq!((r.text.as_str(), r.next_at), ("a", 1));
            let r = read(b, &log, 1, 2);
            assert_eq!((r.text.as_str(), r.next_at), ("é", 3));
        })
        .unwrap();
    }

    // [D] a read below `log.first` starts at it
    #[test]
    fn a_byte_read_below_the_first_byte_starts_there() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let log = log_with(b, dir.path(), "0123456789", &[]);
            hlaup::write(b, &dir.path().join("log.first"), "4").unwrap();
            let r = read(b, &log, 0, 100);
            assert_eq!((r.at, r.first, r.text.as_str()), (4, 4, "456789"));
        })
        .unwrap();
    }
}
