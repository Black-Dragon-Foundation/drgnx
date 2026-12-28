//! The telemetry's storage (Task 38): `<runner root>/telemetry/YYYY-MM-DD.bin`, fixed-width records, one file per day.
//!
//! A record is 96 bytes. A bucket keeps the min, max, mean and last of one metric of one id over one store window, so a
//! 20 ms spike is still in the 1 s history; a marker keeps a moment's kind and detail. Layout (little endian):
//!
//! | bytes | bucket | marker |
//! |---|---|---|
//! | 0 | kind 1 | kind 2 |
//! | 1 | level | 0 |
//! | 2 | metric | 0 |
//! | 4..8 | sample count | 0 |
//! | 8..16 | window start, epoch ms | the moment, epoch ms |
//! | 16..56 | id, zero padded | id, zero padded |
//! | 56..88 | min, max, mean, last (f64) | `kind` and `detail` as text, `kind:detail`, zero padded |
//! | 88..96 | window width, ms (u32) | 0 |

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use hofr::telemetry::{
    Level, Marker, Place, Point, Range, Ranged, Series, metric_code, metric_name,
};

/// The width of a record.
pub const RECORD: usize = 96;
/// The most bytes of an id a record keeps (a slot instance's id is 34).
pub const ID_BYTES: usize = 40;
/// The most bytes of a marker's `kind:detail` a record keeps.
pub const TEXT_BYTES: usize = 32;

const DAY_MS: u64 = 86_400_000;

/// What one stored window of one metric holds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bucket {
    pub t: u64,
    pub width_ms: u32,
    pub count: u32,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub last: f64,
}

/// A record read back.
#[derive(Clone, Debug, PartialEq)]
pub enum Record {
    Bucket {
        level: Level,
        id: String,
        metric: &'static str,
        b: Bucket,
    },
    Marker(Marker),
}

impl Record {
    /// The moment of a marker, or the start of a bucket's window, epoch ms.
    fn at_ms(&self) -> u64 {
        match self {
            Record::Bucket { b, .. } => b.t,
            Record::Marker(m) => m.at_ms,
        }
    }

    /// The record as its 96 bytes; a bucket of an unknown metric, or an id longer than [`ID_BYTES`], is cut or refused
    /// by returning none.
    pub fn encode(&self) -> Option<[u8; RECORD]> {
        let mut r = [0u8; RECORD];
        match self {
            Record::Bucket {
                level,
                id,
                metric,
                b,
            } => {
                r[0] = 1;
                r[1] = level.code();
                r[2] = metric_code(metric)?;
                r[4..8].copy_from_slice(&b.count.to_le_bytes());
                r[8..16].copy_from_slice(&b.t.to_le_bytes());
                put_text(&mut r[16..16 + ID_BYTES], id);
                for (i, v) in [b.min, b.max, b.mean, b.last].into_iter().enumerate() {
                    r[56 + 8 * i..64 + 8 * i].copy_from_slice(&v.to_le_bytes());
                }
                r[88..92].copy_from_slice(&b.width_ms.to_le_bytes());
            }
            Record::Marker(m) => {
                r[0] = 2;
                r[8..16].copy_from_slice(&m.at_ms.to_le_bytes());
                put_text(&mut r[16..16 + ID_BYTES], &m.id);
                put_text(
                    &mut r[56..56 + TEXT_BYTES],
                    &format!("{}:{}", m.kind, m.detail),
                );
            }
        }
        Some(r)
    }

    /// The record in BYTES, none for a kind, level or metric this reader does not know.
    pub fn decode(bytes: &[u8; RECORD]) -> Option<Record> {
        let f = |i: usize| {
            f64::from_le_bytes(bytes[56 + 8 * i..64 + 8 * i].try_into().unwrap_or([0; 8]))
        };
        let t = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
        let id = get_text(&bytes[16..16 + ID_BYTES]);
        match bytes[0] {
            1 => Some(Record::Bucket {
                level: Level::from_code(bytes[1])?,
                id,
                metric: metric_name(bytes[2])?,
                b: Bucket {
                    t,
                    width_ms: u32::from_le_bytes(bytes[88..92].try_into().ok()?),
                    count: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
                    min: f(0),
                    max: f(1),
                    mean: f(2),
                    last: f(3),
                },
            }),
            2 => {
                let text = get_text(&bytes[56..56 + TEXT_BYTES]);
                let (kind, detail) = text.split_once(':').unwrap_or((&text, ""));
                Some(Record::Marker(Marker {
                    at_ms: t,
                    id,
                    kind: kind.to_string(),
                    detail: detail.to_string(),
                }))
            }
            _ => None,
        }
    }
}

fn put_text(dst: &mut [u8], s: &str) {
    // cut at a character boundary that fits
    let mut n = s.len().min(dst.len());
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    dst[..n].copy_from_slice(&s.as_bytes()[..n]);
}

fn get_text(src: &[u8]) -> String {
    let end = src.iter().position(|b| *b == 0).unwrap_or(src.len());
    String::from_utf8_lossy(&src[..end]).into_owned()
}

/// The day number (days since 1970-01-01) of epoch millisecond T.
pub fn day_of(t_ms: u64) -> u64 {
    t_ms / DAY_MS
}

/// `YYYY-MM-DD` for day number DAY (proleptic Gregorian, civil-from-days).
pub fn day_name(day: u64) -> String {
    stund::rfc3339(day * 86_400)[..10].to_string()
}

/// The day number of a file named `YYYY-MM-DD.bin`.
pub fn day_from_name(name: &str) -> Option<u64> {
    let stem = name.strip_suffix(".bin")?;
    stund::parse_rfc3339(&format!("{stem}T00:00:00Z")).map(|secs| secs / 86_400)
}

/// Each whole record of the day file at PATH from the byte FROM up to the byte TO goes to EACH, with its offset. A busy day's
/// file has no bound, so it is read record by record. The bytes after its last whole record (a write that was cut) are none.
fn read_day(
    b: &saman::Blocking,
    path: &Path,
    (from, to): (u64, u64),
    each: &mut dyn FnMut(u64, &[u8; RECORD]),
) -> io::Result<()> {
    use std::io::{Read as _, Seek as _};
    let mut file = eitri::open_read(b, path)?;
    file.seek(io::SeekFrom::Start(from))?;
    let file = io::BufReader::with_capacity(RECORD << 12, file);
    let mut file = file.take(to.saturating_sub(from));
    let (mut at, mut bytes) = (from, [0; RECORD]);
    loop {
        match file.read_exact(&mut bytes) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            r => r?,
        }
        each(at, &bytes);
        at += RECORD as u64;
    }
}

/// The runner's telemetry folder. One thread writes in it; any other may read.
#[derive(Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn at(dir: &Path) -> Store {
        Store {
            dir: dir.to_path_buf(),
        }
    }

    /// RECS appended to the day file of each record's time (made if need be). True when it made a day file.
    pub fn append(&self, b2: &saman::Blocking, recs: &[Record]) -> io::Result<bool> {
        use std::io::Write as _;
        let mut by_day: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
        for rec in recs {
            if let Some(bytes) = rec.encode() {
                by_day
                    .entry(day_of(rec.at_ms()))
                    .or_default()
                    .extend_from_slice(&bytes);
            }
        }
        if by_day.is_empty() {
            return Ok(false);
        }
        eitri::fs::create_dir_all(b2, &self.dir)?;
        let mut made = false;
        for (day, bytes) in by_day {
            let path = self.dir.join(format!("{}.bin", day_name(day)));
            made |= !eitri::fs::present(b2, &path);
            let mut f = eitri::open_append(b2, std::path::Path::new(&path), Some(0o644))?;
            // a write that was cut left a part of a record: the next one starts at a whole record, or no reader finds it
            let len = f.metadata()?.len();
            let cut = len % RECORD as u64;
            if cut > 0 {
                f.set_len(len - cut)?;
            }
            f.write_all(&bytes)?;
        }
        Ok(made)
    }

    /// The days from FROM (inclusive) to TO (exclusive) epoch ms that have a file, the first one first.
    fn days(&self, b2: &saman::Blocking, from: u64, to: u64) -> Vec<u64> {
        let last = day_of(to.saturating_sub(1).max(from));
        // the files that are there, not every day of the span (a span may be as long as u64)
        let mut days: Vec<u64> = eitri::fs::read_dir(b2, &self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str().and_then(day_from_name))
            .filter(|d| (day_of(from)..=last).contains(d))
            .collect();
        days.sort_unstable();
        days
    }

    /// Every record from FROM (inclusive) to TO (exclusive) epoch ms, in file order.
    #[cfg(test)]
    pub fn read(&self, b2: &saman::Blocking, from: u64, to: u64) -> Vec<Record> {
        let mut out = Vec::new();
        for day in self.days(b2, from, to) {
            let path = self.dir.join(format!("{}.bin", day_name(day)));
            let whole = (0, u64::MAX);
            read_day(b2, &path, whole, &mut |_, bytes| {
                out.extend(Record::decode(bytes));
            })
            .unwrap();
        }
        out.retain(|rec| (from..to).contains(&rec.at_ms()));
        out
    }

    /// Every day file of the folder in REG's register, kind `telemetry` (`telemetry:<name>`), last used at its day's
    /// end: the disk engine removes it once past `max-age`. Returns how many it added.
    pub fn register_days(
        &self,
        b: &saman::Blocking,
        reg: &mut crate::sync::register::Register,
    ) -> villa::Result<usize> {
        let Ok(rel_dir) = self.dir.strip_prefix(reg.root()).map(Path::to_path_buf) else {
            return Err(villa::Error::refused(
                "the telemetry folder is outside the runner folder",
            ));
        };
        let mut names: Vec<(String, u64)> = eitri::fs::read_dir(b, &self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_string();
                let day = day_from_name(&name)?;
                Some((name, day))
            })
            .collect();
        names.sort();
        for (name, day) in &names {
            let end = (day + 1) * 86_400;
            let item = forseti::disk::DiskItem {
                id: format!("telemetry:{name}"),
                kind: forseti::disk::ItemKind::Telemetry,
                owner: String::new(),
                machine: String::new(),
                bytes: 0,
                last_used: end,
                created: day * 86_400,
                name: None,
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: forseti::JobTrust::Private,
            };
            reg.add(b, item, &rel_dir.join(name))?;
        }
        Ok(names.len())
    }

    /// The history RANGE asks for from the stored files.
    #[cfg(test)]
    pub fn range(&self, b: &saman::Blocking, r: &Range) -> Ranged {
        self.range_with(b, r, vec![])
    }

    /// What the answer to RANGE is made of now: MORE, the records that are in no file yet, and how far each day file goes. It
    /// reads no record, so the one writer of the files can ask for it between two samples.
    pub fn held(&self, b: &saman::Blocking, r: &Range, more: Vec<Record>) -> Held {
        let len = |day: u64| {
            let m = eitri::fs::metadata(b, self.dir.join(format!("{}.bin", day_name(day))));
            m.ok().map(|m| m.len() - m.len() % RECORD as u64)
        };
        let days = self.days(b, r.from, r.to).into_iter();
        Held {
            more,
            days: days.map(|day| (day, len(day))).collect(),
        }
    }

    /// [`Store::answer`] for what is there now.
    #[cfg(test)]
    pub fn range_with(&self, b: &saman::Blocking, r: &Range, more: Vec<Record>) -> Ranged {
        self.answer(b, r, self.held(b, r, more))
    }

    /// The history RANGE asks for from HELD: each (id, metric)'s buckets merged into STEP_MS windows (or kept as stored when
    /// 0), with the min of the mins, the max of the maxes, the count-weighted mean and the latest last; and the markers of the
    /// ids asked.
    ///
    /// The answer is one line of the wire. A history that is longer than the line, or than the points that are asked for, stops
    /// at the start of a window and says where ([`Ranged::next`]): the question from there on gives the rest. No more than one
    /// line is kept in memory, whatever the range is. A day file that could not be read to its end is named.
    ///
    /// The answer also says the first place of a record that is later than it ([`Ranged::place`]). The files only grow at their
    /// ends, so a question that comes with that place reads the file of its day from there; the files of other days it reads
    /// whole.
    pub fn answer(&self, b: &saman::Blocking, r: &Range, held: Held) -> Ranged {
        let mut answer = Answer::new(r);
        let mut missing = vec![];
        for (&day, len) in &held.days {
            // a day after the place where the answer stops has nothing for it
            if answer.cut.is_some_and(|cut| day * DAY_MS >= cut) {
                break;
            }
            let name = format!("{}.bin", day_name(day));
            let path = self.dir.join(&name);
            let start = r.place.filter(|p| p.day == day).map_or(0, |p| p.offset);
            let part = (start - start % RECORD as u64, len.unwrap_or(u64::MAX));
            let read = read_day(b, &path, part, &mut |offset, bytes| {
                answer.stored(bytes, Place { day, offset });
            });
            if let Err(e) = read {
                annall::eline!(
                    "sleipnir serve: telemetry: {}: {e}: its history is not whole",
                    path.display()
                );
                missing.push(name);
            }
        }
        for rec in held.more {
            // it is written after what its file has now
            let day = day_of(rec.at_ms());
            let offset = held.days.get(&day).copied().flatten().unwrap_or(0);
            answer.take(rec, Place { day, offset });
        }
        Ranged {
            missing,
            ..answer.done()
        }
    }
}

/// What one answer is made of ([`Store::held`]).
pub struct Held {
    more: Vec<Record>,
    /// The bytes of the whole records in the file of each day of the range; none: they are not known.
    days: BTreeMap<u64, Option<u64>>,
}

/// The bytes of a line that is an answer, without its points, its markers and the heads of its series: the frame's own words
/// and the names of the days that could not be read.
// fixed: wire — above what the frame's words and some hundred names of day files take
const FRAME_BYTES: u64 = 16 << 10;
/// The most bytes that a point takes in the line, with its comma: five numbers and their names.
// fixed: wire — four numbers of at most 24 bytes, one of 20 and 38 bytes of names
const POINT_BYTES: u64 = 160;
/// The most bytes of a marker, or of the head of a series, without its texts.
// fixed: wire — the names of the fields, a number of at most 20 bytes or a word
const HEAD_BYTES: u64 = 64;

/// The most bytes that S takes in a JSON text: each byte can become `\\u00xx`.
fn text_bytes(s: &str) -> u64 {
    6 * s.len() as u64
}

/// What the samples of one window of one series come to.
struct Win {
    count: u64,
    min: f64,
    max: f64,
    sum: f64,
    last_at: u64,
    last: f64,
}

/// One window of the answer: the points of the series that have one, the markers in it, and the first place of its records.
#[derive(Default)]
struct Window {
    points: BTreeMap<usize, Win>,
    markers: Vec<Marker>,
    place: Option<Place>,
}

/// The first of the places P and AT.
fn first(p: Option<Place>, at: Place) -> Option<Place> {
    Some(p.map_or(at, |p| p.min(at)))
}

/// The answer to a range while its records come, in any order. It holds whole windows only, from the start of the range on,
/// and no more of them than fit in the line. One window alone is always kept, so that the next question asks for a later one.
struct Answer<'a> {
    range: &'a Range,
    room: u64,
    used: u64,
    /// The first window that did not fit: nothing from here on is in the answer.
    cut: Option<u64>,
    /// The first place of a record after the end of the answer ([`Ranged::place`]).
    place: Option<Place>,
    windows: BTreeMap<u64, Window>,
    /// The number of each series.
    numbers: BTreeMap<(String, &'static str), usize>,
    /// By the series' number: the bytes of its head, and in how many windows it has a point.
    series: Vec<(u64, usize)>,
}

impl Answer<'_> {
    fn new(range: &Range) -> Answer<'_> {
        let line = hofr::MAX_LINE as u64;
        Answer {
            range,
            room: match range.room_bytes {
                0 => line,
                n => n.min(line),
            },
            used: FRAME_BYTES,
            cut: None,
            place: None,
            windows: BTreeMap::new(),
            numbers: BTreeMap::new(),
            series: vec![],
        }
    }

    /// Whether the answer can still hold the moment T of the record AT that place. A record after the end of the answer is one
    /// that the next question reads.
    fn holds(&mut self, t: u64, at: Place) -> bool {
        let later = t >= self.range.to || self.cut.is_some_and(|cut| t >= cut);
        if later {
            self.place = first(self.place, at);
        }
        t >= self.range.from && !later
    }

    /// A record as a day file has it AT that place: one that the answer does not want is not decoded.
    fn stored(&mut self, bytes: &[u8; RECORD], at: Place) {
        let r = self.range;
        let id = &bytes[16..16 + ID_BYTES];
        let id = &id[..id.iter().position(|b| *b == 0).unwrap_or(ID_BYTES)];
        let wanted = r.ids.is_empty() || r.ids.iter().any(|i| i.as_bytes() == id);
        let level = bytes[0] != 1 || bytes[1] == r.level.code();
        let mut t = [0; 8];
        t.copy_from_slice(&bytes[8..16]);
        if wanted
            && level
            && self.holds(u64::from_le_bytes(t), at)
            && let Some(rec) = Record::decode(bytes)
        {
            self.take(rec, at);
        }
    }

    /// The record REC, which is AT that place, or will be there when it is written.
    fn take(&mut self, rec: Record, at: Place) {
        let r = self.range;
        let wanted = |id: &str| r.ids.is_empty() || r.ids.iter().any(|i| i == id);
        let window = |t: u64| if r.step_ms == 0 { t } else { t - t % r.step_ms };
        // the series that has one more point, if it is one
        let of = match rec {
            Record::Bucket {
                level,
                id,
                metric,
                b,
            } if level == r.level && wanted(&id) && self.holds(b.t, at) => {
                let of = self.number(id, metric);
                let slot = self.windows.entry(window(b.t)).or_default();
                slot.place = first(slot.place, at);
                let win = slot.points.entry(of).or_insert_with(|| {
                    self.used += POINT_BYTES;
                    let (head, points) = &mut self.series[of];
                    if *points == 0 {
                        self.used += *head;
                    }
                    *points += 1;
                    Win {
                        count: 0,
                        min: f64::INFINITY,
                        max: f64::NEG_INFINITY,
                        sum: 0.0,
                        last_at: 0,
                        last: 0.0,
                    }
                });
                let n = u64::from(b.count.max(1));
                win.count += n;
                win.min = win.min.min(b.min);
                win.max = win.max.max(b.max);
                win.sum += b.mean * n as f64;
                if b.t >= win.last_at {
                    win.last_at = b.t;
                    win.last = b.last;
                }
                Some(of)
            }
            Record::Marker(m) if wanted(&m.id) && self.holds(m.at_ms, at) => {
                self.used += marker_bytes(&m);
                let slot = self.windows.entry(window(m.at_ms)).or_default();
                slot.place = first(slot.place, at);
                slot.markers.push(m);
                None
            }
            _ => return,
        };
        let most = usize::try_from(r.points).unwrap_or(usize::MAX);
        let long = |a: &Self| most > 0 && of.is_some_and(|of| a.series[of].1 > most);
        while self.windows.len() > 1 && (self.used > self.room || long(self)) {
            self.drop_last();
        }
    }

    /// The number of the series of METRIC of ID.
    fn number(&mut self, id: String, metric: &'static str) -> usize {
        let head = HEAD_BYTES + text_bytes(&id) + text_bytes(metric);
        let next = self.series.len();
        let of = *self.numbers.entry((id, metric)).or_insert(next);
        if of == next {
            self.series.push((head, 0));
        }
        of
    }

    /// The last window goes: the answer stops where it starts.
    fn drop_last(&mut self) {
        let Some((start, window)) = self.windows.pop_last() else {
            return;
        };
        self.cut = Some(start);
        if let Some(at) = window.place {
            self.place = first(self.place, at);
        }
        self.used -= window.markers.iter().map(marker_bytes).sum::<u64>();
        for of in window.points.into_keys() {
            self.used -= POINT_BYTES;
            let (head, points) = &mut self.series[of];
            *points -= 1;
            if *points == 0 {
                self.used -= *head;
            }
        }
    }

    fn done(self) -> Ranged {
        let mut points: Vec<Vec<Point>> = self.series.iter().map(|_| vec![]).collect();
        let mut markers = vec![];
        for (t, window) in self.windows {
            markers.extend(window.markers);
            for (of, win) in window.points {
                points[of].push(Point {
                    t,
                    min: win.min,
                    max: win.max,
                    mean: win.sum / win.count as f64,
                    last: win.last,
                });
            }
        }
        markers.sort_by_key(|m| m.at_ms);
        let level = self.range.level;
        let series = self.numbers.into_iter().map(|((id, metric), of)| Series {
            level,
            id,
            metric: metric.to_string(),
            points: std::mem::take(&mut points[of]),
        });
        Ranged {
            series: series.filter(|s| !s.points.is_empty()).collect(),
            markers,
            next: self.cut,
            place: self.place,
            missing: vec![],
        }
    }
}

fn marker_bytes(m: &Marker) -> u64 {
    HEAD_BYTES + text_bytes(&m.id) + text_bytes(&m.kind) + text_bytes(&m.detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn bucket(t: u64, v: f64, max: f64) -> Record {
        Record::Bucket {
            level: Level::Job,
            id: "a3f".into(),
            metric: "cpu",
            b: Bucket {
                t,
                width_ms: 1000,
                count: 4,
                min: v,
                max,
                mean: v,
                last: v,
            },
        }
    }

    /// [D] pure: a bucket and a marker round-trip through their 96 bytes; an id too long is cut at the width, a marker's
    /// text too, and a metric the format does not have is refused.
    #[test]
    fn records_round_trip_in_96_bytes() {
        let b = bucket(1_700_000_000_000, 0.5, 3.25);
        assert_eq!(Record::decode(&b.encode().unwrap()), Some(b));
        let m = Record::Marker(Marker {
            at_ms: 42,
            id: "a3f".into(),
            kind: "waited".into(),
            detail: "needs 4096 MiB; 1000 MiB is free".into(),
        });
        let back = Record::decode(&m.encode().unwrap()).unwrap();
        let Record::Marker(back) = back else {
            panic!("a marker")
        };
        assert_eq!((back.kind.as_str(), back.at_ms), ("waited", 42));
        assert_eq!(
            back.detail.len(),
            TEXT_BYTES - "waited:".len(),
            "cut at the width"
        );
        let long = Record::Bucket {
            level: Level::Slot,
            id: "x".repeat(60),
            metric: "cpu",
            b: Bucket {
                t: 1,
                width_ms: 1,
                count: 1,
                min: 0.0,
                max: 0.0,
                mean: 0.0,
                last: 0.0,
            },
        };
        let Some(Record::Bucket { id, .. }) = Record::decode(&long.encode().unwrap()) else {
            panic!("a bucket")
        };
        assert_eq!(id.len(), ID_BYTES);
        assert!(
            Record::Bucket {
                level: Level::Job,
                id: "a".into(),
                metric: "nope",
                b: Bucket {
                    t: 0,
                    width_ms: 0,
                    count: 0,
                    min: 0.0,
                    max: 0.0,
                    mean: 0.0,
                    last: 0.0
                }
            }
            .encode()
            .is_none()
        );
    }

    /// [D] pure: the day files' names are the civil dates of the epoch day, both ways, across a leap day.
    #[test]
    fn day_names_are_civil_dates() {
        assert_eq!(day_name(0), "1970-01-01");
        assert_eq!(day_name(19_782), "2024-02-29");
        assert_eq!(day_name(day_of(1_700_000_000_000)), "2023-11-14");
        for d in [0, 59, 60, 365, 19_782, 20_000, 24_000] {
            assert_eq!(
                day_from_name(&format!("{}.bin", day_name(d))),
                Some(d),
                "{d}"
            );
        }
        assert_eq!(day_from_name("notes.txt"), None);
        assert_eq!(day_from_name("2024-13-01.bin"), None);
    }

    /// [D] pure (a folder): records land in the day file of their time, and a read finds the window asked for.
    #[test]
    fn append_files_by_day_and_read_by_window() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let s = Store::at(&t.path().join("telemetry"));
            let day2 = 2 * DAY_MS;
            s.append(
                b,
                &[
                    bucket(100, 1.0, 1.0),
                    bucket(day2 + 5, 2.0, 2.0),
                    bucket(day2 + 9, 3.0, 3.0),
                ],
            )
            .unwrap();
            let mut names: Vec<String> = eitri::fs::read_dir(b, t.path().join("telemetry"))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            assert_eq!(names, ["1970-01-01.bin", "1970-01-03.bin"]);
            assert_eq!(s.read(b, 0, u64::MAX).len(), 3);
            assert_eq!(s.read(b, day2, day2 + 9).len(), 1, "to is exclusive");
            assert_eq!(s.read(b, day2 + 6, u64::MAX).len(), 1);
        })
        .unwrap();
    }

    /// [D] (2026-12-28: the history of a busy day was empty, and nothing said why) A day file larger than a small file gives
    /// the window that is asked for, and a record that is half written at its end hides no other one.
    #[test]
    fn a_day_file_of_any_size_gives_the_window_that_is_asked_for() {
        use std::io::Write as _;
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let s = Store::at(t.path());
            let records = eitri::SMALL_FILE / RECORD as u64 + 100;
            let day: Vec<Record> = (0..records).map(|i| bucket(i * 400, 1.0, 1.0)).collect();
            assert_eq!(day_of(records * 400), 0, "all of them are of one day");
            s.append(b, &day).unwrap();
            let file = t.path().join("1970-01-01.bin");
            let mut f = eitri::open_append(b, &file, None).unwrap();
            f.write_all(&[1; 10]).unwrap();
            let len = eitri::fs::metadata(b, &file).unwrap().len();
            assert!(len > eitri::SMALL_FILE, "the row can fail: {len}");
            let from = (records - 3) * 400;
            assert_eq!(s.read(b, from, DAY_MS), day[day.len() - 3..]);
            assert_eq!(s.read(b, 0, 800), day[..2]);
        })
        .unwrap();
    }

    /// The answers to R from S and MORE, each from where the one before it stopped, until one says that it is whole. MORE goes to
    /// its files after the first answer.
    fn answers(b: &saman::Blocking, s: &Store, r: &Range, more: &[Record]) -> Vec<Ranged> {
        let mut out = vec![];
        let mut more = more.to_vec();
        let (mut from, mut place) = (r.from, r.place);
        loop {
            let asked = Range {
                from,
                place,
                ..r.clone()
            };
            let got = s.range_with(b, &asked, more.clone());
            s.append(b, &std::mem::take(&mut more)).unwrap();
            let next = got.next;
            place = got.place;
            out.push(got);
            let Some(at) = next else {
                return out;
            };
            assert!(at > from && at < r.to, "from {from} to {at}");
            from = at;
        }
    }

    /// ALL as one history.
    fn joined(all: Vec<Ranged>) -> Ranged {
        let mut series: BTreeMap<(String, String), Series> = BTreeMap::new();
        let mut out = Ranged::default();
        for one in all {
            for s in one.series {
                let key = (s.id.clone(), s.metric.clone());
                match series.get_mut(&key) {
                    Some(of) => of.points.extend(s.points),
                    None => drop(series.insert(key, s)),
                }
            }
            out.markers.extend(one.markers);
        }
        out.series = series.into_values().collect();
        out
    }

    /// RANGED as the line of its frame.
    fn line(ranged: &Ranged) -> Vec<u8> {
        let mut wire = Vec::new();
        let frame = hofr::Frame::TelemetryRanged {
            id: u64::MAX,
            ranged: ranged.clone(),
        };
        hofr::FrameWriter::new(&mut wire).write(&frame).unwrap();
        wire
    }

    /// [D] (review of 2026-12-28: a day of 300,000 points was one line of 32 MB, and the hub ended the link at 16 MiB) Each
    /// answer is a frame that the hub reads, and all of them together are the whole day.
    #[test]
    fn the_history_of_a_busy_day_is_frames_that_the_hub_reads() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let s = Store::at(t.path());
            let day: Vec<Record> = (0..300_000u64)
                .map(|i| bucket(i * 250, i as f64 / 7.0, i as f64 / 3.0))
                .collect();
            s.append(b, &day).unwrap();
            let r = Range {
                level: Level::Job,
                ids: vec![],
                from: 0,
                to: DAY_MS,
                step_ms: 0,
                room_bytes: 0,
                points: 0,
                place: None,
            };
            let all = answers(b, &s, &r, &[]);
            for one in &all {
                let wire = line(one);
                let read = hofr::FrameReader::new(&wire[..]).read();
                let e = read.as_ref().err().map(ToString::to_string);
                assert_eq!(e, None, "{} bytes", wire.len());
            }
            let points = &joined(all).series[0].points;
            assert_eq!(points.len(), day.len());
            assert!(points.is_sorted_by(|a, b| a.t < b.t));
        })
        .unwrap();
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// [P] (the same review) Records of two days in any order, some of them in no file until the first answer is there, points
        /// as stored and in windows: an answer is no longer than its room, except when it is one window, no series of it has more
        /// points than were asked for, and the answers together, each read from the place of the one before it, are the
        #[test]
        fn the_answers_of_a_range_are_the_whole_range(
            recs in prop::collection::vec((0u8..4, 0u64..40, 0u8..3, 0u32..100), 0..300),
            stored in 0usize..300,
            step_ms in prop::sample::select(vec![0u64, 7]),
            (room_bytes, points) in (16_500u64..24_000, prop::sample::select(vec![0u64, 5])),
            (from, ids) in (0u64..10, prop::sample::select(vec![vec![], vec!["1".to_string()]])),
        ) {
            saman::entry(|b| {
                let start = DAY_MS - 20;
                let recs: Vec<Record> = recs
                    .into_iter()
                    // eighths: their sum is the same in each order
                    .map(|(what, t, id, v)| match (what, bucket(start + t, f64::from(v) / 8.0, 100.0)) {
                        (0, _) => Record::Marker(Marker {
                            at_ms: start + t,
                            id: id.to_string(),
                            kind: "paused".into(),
                            detail: v.to_string(),
                        }),
                        (_, Record::Bucket { metric, b, .. }) => Record::Bucket {
                            level: if what == 1 { Level::Slot } else { Level::Job },
                            id: id.to_string(),
                            metric,
                            b,
                        },
                        (_, m) => m,
                    })
                    .collect();
                let (files, more) = recs.split_at(stored.min(recs.len()));
                let t = tempfile::tempdir().unwrap();
                let s = Store::at(t.path());
                s.append(b, files).unwrap();
                let r = Range {
                    level: Level::Job,
                    ids,
                    from: start + from,
                    to: start + 35,
                    step_ms,
                    room_bytes,
                    points,
                    place: None,
                };
                let all_of_it = Range { room_bytes: 0, points: 0, ..r.clone() };
                let whole = s.range_with(b, &all_of_it, more.to_vec());
                assert_eq!(whole.next, None);
                let marks = recs.iter().filter(|rec| match rec {
                    Record::Marker(m) => {
                        (r.from..r.to).contains(&m.at_ms) && (r.ids.is_empty() || r.ids.contains(&m.id))
                    }
                    Record::Bucket { .. } => false,
                });
                assert_eq!(whole.markers.len(), marks.count());
                let all = answers(b, &s, &r, more);
                for one in &all {
                    let window = |t: u64| if step_ms == 0 { t } else { t - t % step_ms };
                    let at = one.series.iter().flat_map(|s| s.points.iter().map(|p| p.t));
                    let marks = one.markers.iter().map(|m| window(m.at_ms));
                    let windows: std::collections::BTreeSet<u64> = at.chain(marks).collect();
                    let len = line(one).len() as u64;
                    assert!(len <= room_bytes || windows.len() == 1, "{len} of {room_bytes}");
                    let longest = one.series.iter().map(|s| s.points.len() as u64).max();
                    assert!(points == 0 || longest <= Some(points), "{longest:?} of {points}");
                }
                assert_eq!(joined(all), Ranged { place: None, ..whole });
            })
            .unwrap();
        }
    }

    /// [D] (review of 2026-12-28: each page of a busy day read its whole file) A page has as many points as the reader wants, and
    /// the next one reads the file from the place where this one stopped: what is before that place is not looked at again. So
    /// does the question after one that ended at its own `to`.
    #[test]
    fn a_page_reads_on_from_the_place_of_the_last_one() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let s = Store::at(t.path());
            let day: Vec<Record> = (0..100).map(|i| bucket(i * 400, 1.0, 1.0)).collect();
            s.append(b, &day).unwrap();
            let r = Range {
                level: Level::Job,
                ids: vec![],
                from: 0,
                to: DAY_MS,
                step_ms: 0,
                room_bytes: 0,
                points: 10,
                place: None,
            };
            let place = Some(Place {
                day: 0,
                offset: 10 * RECORD as u64,
            });
            let first = s.range_with(b, &r, vec![]);
            assert_eq!((first.next, first.place), (Some(4000), place));
            let ends = s.range_with(
                b,
                &Range {
                    to: 4000,
                    ..r.clone()
                },
                vec![],
            );
            assert_eq!((ends.next, ends.place), (None, place));
            // a record before that place that a new read of the whole file would find
            let file = t.path().join("1970-01-01.bin");
            let mut bytes = eitri::fs::read(b, &file).unwrap();
            bytes[..RECORD].copy_from_slice(&bucket(4001, 9.0, 9.0).encode().unwrap());
            eitri::replace_file(b, &file, &bytes).unwrap();
            let from = 4000;
            let next = s.range_with(b, &Range { from, place, ..r }, vec![]);
            let at: Vec<u64> = next.series[0].points.iter().map(|p| p.t).collect();
            assert_eq!(at, (10..20).map(|i| i * 400).collect::<Vec<_>>());
            assert_eq!(next.next, Some(8000));
        })
        .unwrap();
    }

    /// [D] (task bl-60i7l: only the runner's log named a day that it could not read) The answer names the file, and it has the
    /// other days.
    #[test]
    fn a_day_file_that_cannot_be_read_is_named_in_the_answer() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let s = Store::at(t.path());
            eitri::fs::create_dir(b, t.path().join("1970-01-01.bin")).unwrap();
            s.append(b, &[bucket(DAY_MS + 5, 1.0, 1.0)]).unwrap();
            let r = Range {
                level: Level::Job,
                ids: vec![],
                from: 0,
                to: 2 * DAY_MS,
                step_ms: 0,
                room_bytes: 0,
                points: 0,
                place: None,
            };
            let got = s.range_with(b, &r, vec![]);
            assert_eq!(got.missing, ["1970-01-01.bin"]);
            assert_eq!(got.series.len(), 1);
            let day_2 = s.range_with(b, &Range { from: DAY_MS, ..r }, vec![]);
            assert!(day_2.missing.is_empty(), "{:?}", day_2.missing);
        })
        .unwrap();
    }

    /// [D] (the same review) A write that was cut leaves a part of a record at the end of the file. The next write starts at a
    /// whole record, so each record after it is read.
    #[test]
    fn the_records_after_a_cut_write_are_read() {
        use std::io::Write as _;
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let s = Store::at(t.path());
            let day: Vec<Record> = (0..3).map(|i| bucket(i * 400, 1.0, 1.0)).collect();
            s.append(b, &day[..1]).unwrap();
            let file = t.path().join("1970-01-01.bin");
            let mut f = eitri::open_append(b, &file, None).unwrap();
            f.write_all(&[1; 10]).unwrap();
            drop(f);
            s.append(b, &day[1..]).unwrap();
            assert_eq!(s.read(b, 0, DAY_MS), day);
        })
        .unwrap();
    }

    /// [D] pure (a folder): the stored series never loses a peak; a range as stored hands back each bucket's own
    /// min, max, mean and last.
    #[test]
    fn a_stored_bucket_keeps_the_spike_max() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let s = Store::at(t.path());
            // one second of a job's cpu: mostly 0.2 cores, one 20 ms spike to 7.5
            s.append(
                b,
                &[Record::Bucket {
                    level: Level::Job,
                    id: "a3f".into(),
                    metric: "cpu",
                    b: Bucket {
                        t: 1000,
                        width_ms: 1000,
                        count: 200,
                        min: 0.1,
                        max: 7.5,
                        mean: 0.3,
                        last: 0.2,
                    },
                }],
            )
            .unwrap();
            let r = s.range(
                b,
                &Range {
                    level: Level::Job,
                    ids: vec![],
                    from: 0,
                    to: 10_000,
                    step_ms: 0,
                    room_bytes: 0,
                    points: 0,
                    place: None,
                },
            );
            assert_eq!(r.series.len(), 1);
            assert_eq!(
                r.series[0].points,
                [Point {
                    t: 1000,
                    min: 0.1,
                    max: 7.5,
                    mean: 0.3,
                    last: 0.2
                }]
            );
        })
        .unwrap();
    }

    /// [D] pure (a folder): downsampling merges buckets into wider windows with the min of the mins, the max of the
    /// maxes, the mean weighted by sample count and the latest last; other levels and ids stay out; markers in the
    /// window come with it.
    #[test]
    fn range_downsampling_keeps_min_and_max() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let s = Store::at(t.path());
            let mk =
                |t: u64, count: u32, min: f64, max: f64, mean: f64, last: f64| Record::Bucket {
                    level: Level::Job,
                    id: "a3f".into(),
                    metric: "cpu",
                    b: Bucket {
                        t,
                        width_ms: 1000,
                        count,
                        min,
                        max,
                        mean,
                        last,
                    },
                };
            let other = Record::Bucket {
                level: Level::Slot,
                id: "s1-0".into(),
                metric: "cpu",
                b: Bucket {
                    t: 1000,
                    width_ms: 1000,
                    count: 1,
                    min: 9.0,
                    max: 9.0,
                    mean: 9.0,
                    last: 9.0,
                },
            };
            s.append(
                b,
                &[
                    mk(10_000, 1, 1.0, 1.0, 1.0, 1.0),
                    mk(11_000, 3, 0.5, 4.0, 2.0, 3.0),
                    mk(12_000, 4, 0.2, 0.9, 0.5, 0.4),
                    mk(20_000, 1, 8.0, 8.0, 8.0, 8.0),
                    other,
                    Record::Marker(Marker {
                        at_ms: 11_500,
                        id: "a3f".into(),
                        kind: "paused".into(),
                        detail: String::new(),
                    }),
                ],
            )
            .unwrap();
            let r = s.range(
                b,
                &Range {
                    level: Level::Job,
                    ids: vec!["a3f".into()],
                    from: 10_000,
                    to: 30_000,
                    step_ms: 5000,
                    room_bytes: 0,
                    points: 0,
                    place: None,
                },
            );
            assert_eq!(r.series.len(), 1, "one id, one metric");
            let pts = &r.series[0].points;
            assert_eq!(pts.len(), 2);
            // 10 s..15 s: counts 1, 3, 4 → mean (1×1 + 3×2 + 4×0.5) / 8
            assert_eq!(pts[0].t, 10_000);
            assert_eq!((pts[0].min, pts[0].max), (0.2, 4.0));
            assert!((pts[0].mean - 9.0 / 8.0).abs() < 1e-9, "{}", pts[0].mean);
            assert_eq!(pts[0].last, 0.4, "the latest window's last");
            assert_eq!((pts[1].t, pts[1].max), (20_000, 8.0));
            assert_eq!(r.markers.len(), 1);
            assert_eq!(r.markers[0].kind, "paused");
        })
        .unwrap();
    }
}
