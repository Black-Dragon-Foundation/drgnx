//! The rows of the text-tree benchmark: the text of a buffer (`vefr`), the merge of edits (`spor`) and the rows of the
//! display (`skuggsja`). Each row uses only public calls, so one program measures any tree under them. The benchmark
//! (`benches/text_tree.rs`) runs a row at full size; `tests/bench_rows.rs` runs each at a small size.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kvardi::Lp;
use serde_json::Value;
use skjal::{View, Wrap};
use skra::DocId;
use skuggsja::{DisplayCfg, DisplayMap};
use spor::egwalker::{Frontier, Graph, ListOp};
use vefr::{Buffer, Edit, Original, Rope, Stamp, WriterKey};

/// The pattern of the search row: a test function, also one that a line break splits.
const PATTERN: &str = r"fn\s+\w+_test";
/// The longest match the search row can find (the corpus's matches are far shorter).
const WINDOW: usize = 4096;
/// A piece of this size or more is searched where it is; smaller pieces are gathered first.
const BIG_PIECE: usize = 64 * 1024;
const GATHER: usize = 1 << 20;

const FRIENDS: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/traces/friendsforever.json.gz"
));
const CLOWN: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/traces/clownschool.json.gz"
));

/// How big each row is. The benchmark has the sizes of the targets, the test small ones.
#[derive(Clone, Copy, Debug)]
pub struct Sizes {
    pub memory_text: usize,
    pub memory_edits: usize,
    pub far_file: usize,
    pub far_edits: usize,
    pub far_runs: usize,
    pub open_runs: usize,
    pub index_runs: usize,
    pub regex_file: usize,
    pub regex_edits: usize,
    pub regex_runs: usize,
    pub merge_runs: usize,
    pub writer_events: usize,
    pub display_lines: usize,
    pub display_keys: usize,
    pub display_fulls: usize,
}

/// One measured number: what it is, and the spread of its repeats.
#[derive(Clone, Debug)]
pub struct Line {
    pub name: String,
    pub unit: &'static str,
    pub n: usize,
    pub min: f64,
    pub p50: f64,
    pub p99: f64,
    pub max: f64,
}

impl Line {
    pub fn of(name: impl Into<String>, unit: &'static str, mut samples: Vec<f64>) -> Line {
        samples.sort_by(f64::total_cmp);
        let at = |q: f64| {
            samples
                .get(((samples.len() as f64 * q).ceil() as usize).saturating_sub(1))
                .copied()
                .unwrap_or(f64::NAN)
        };
        Line {
            name: name.into(),
            unit,
            n: samples.len(),
            min: at(0.0),
            p50: at(0.5),
            p99: at(0.99),
            max: at(1.0),
        }
    }

    pub fn text(&self) -> String {
        format!(
            "{:<58} n={:<5} min={:.4} p50={:.4} p99={:.4} max={:.4} {}",
            self.name, self.n, self.min, self.p50, self.p99, self.max, self.unit
        )
    }
}

fn ms(since: stund::real::Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

/// A small deterministic random source (xorshift), so that each tree gets the same edits.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.max(1))
    }

    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// Code-like lines: mostly ASCII, some with multi-byte chars, now and then a test function, some split over two lines.
struct Corpus(usize);

impl Corpus {
    fn line(&mut self, out: &mut Vec<u8>) -> villa::Result<()> {
        let i = self.0;
        self.0 += 1;
        if i.is_multiple_of(997) {
            writeln!(out, "fn\n    split_{i}_test() {{}}")?;
        } else if i.is_multiple_of(311) {
            writeln!(out, "fn check_case_{i}_test() {{")?;
        } else if i.is_multiple_of(17) {
            writeln!(
                out,
                "    // h\u{e9}llo w\u{f6}rld \u{4e2d}\u{6587} comment {i}"
            )?;
        } else {
            writeln!(out, "    let value_{i} = compute(input, {i}) + offset;")?;
        }
        Ok(())
    }

    /// At least `len` bytes of whole lines.
    fn bytes(len: usize) -> villa::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len + 128);
        let mut c = Corpus(1);
        while out.len() < len {
            c.line(&mut out)?;
        }
        Ok(out)
    }
}

/// A file of at least `len` bytes of the corpus, removed when it is dropped.
struct CorpusFile<'a> {
    token: &'a saman::Blocking,
    dir: PathBuf,
    name: &'static str,
    path: PathBuf,
}

impl<'a> CorpusFile<'a> {
    fn new(
        token: &'a saman::Blocking,
        dir: &Path,
        name: &'static str,
        len: usize,
    ) -> villa::Result<CorpusFile<'a>> {
        let path = dir.join(name);
        let mut f = eitri::create_exclusive(token, &path, 0o600)?;
        let file = CorpusFile {
            token,
            dir: dir.to_path_buf(),
            name,
            path,
        };
        let mut c = Corpus(1);
        let mut block = Vec::with_capacity(1 << 20);
        let mut written = 0;
        while written < len {
            block.clear();
            while block.len() < (1 << 20) - 128 && written + block.len() < len {
                c.line(&mut block)?;
            }
            f.write_all(&block)?;
            written += block.len();
        }
        Ok(file)
    }

    fn open(&self) -> villa::Result<Arc<Original>> {
        Ok(Arc::new(Original::open(self.token, &self.path)?))
    }
}

impl Drop for CorpusFile<'_> {
    fn drop(&mut self) {
        let removed = eitri::open_path(self.token, &self.dir, eitri::Kind::Dir).and_then(|d| {
            eitri::remove_beneath(
                self.token,
                std::os::fd::AsFd::as_fd(&d.fd),
                Path::new(self.name),
            )
        });
        annall::done(removed, "remove the benchmark's file");
    }
}

fn stamp(seq: u64) -> Stamp {
    Stamp {
        writer: WriterKey([7; 16]),
        seq,
    }
}

/// Replaces up to 8 chars at a random place with up to 8 new ones.
fn random_edit(b: &mut Buffer, rng: &mut Rng, seq: u64) -> villa::Result<()> {
    let len = b.len_chars();
    let at = rng.below(len + 1);
    let del = rng.below(9).min(len - at);
    let ins: String = (0..rng.below(9))
        .map(|_| match rng.below(20) {
            0 => '\n',
            n => char::from(b'a' + n as u8),
        })
        .collect();
    b.apply(Edit { at, del, ins }, stamp(seq))?;
    Ok(())
}

/// The process's heap bytes (Linux): the anonymous resident bytes and the swapped ones, not the mapped files. A page
/// that the machine swapped out is still a page that the tree holds.
fn heap() -> villa::Result<f64> {
    let path = PathBuf::from(format!("/proc/{}/status", std::process::id()));
    let s = eitri::read_under_string(Path::new("/proc"), &path, 1 << 20)?;
    let field = |name: &str| {
        s.lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok())
            .ok_or_else(|| villa::Error::invalid(format!("no {name} in the process's status")))
    };
    Ok((field("RssAnon:")? + field("VmSwap:")?) * 1024.0)
}

/// The heap of a buffer through random edits with no idle time, as a multiple of the text. It must run in its own
/// process: the baseline is the heap before the text exists.
pub fn memory(sizes: &Sizes) -> villa::Result<Vec<Line>> {
    let base = heap()?;
    let mut buf = {
        let text = Corpus::bytes(sizes.memory_text)?;
        Buffer::from_bytes(&text)
    };
    let ratio = |buf: &Buffer| -> villa::Result<f64> {
        Ok((heap()? - base).max(0.0) / buf.len_bytes() as f64)
    };
    let opened = ratio(&buf)?;
    let mut peak = opened;
    let mut rng = Rng::new(1);
    let every = (sizes.memory_edits / 1000).max(1);
    let t = stund::real::Instant::now();
    for i in 0..sizes.memory_edits {
        random_edit(&mut buf, &mut rng, i as u64)?;
        if i % every == 0 {
            peak = peak.max(ratio(&buf)?);
        }
    }
    let took = ms(t);
    let end = ratio(&buf)?;
    let peak = peak.max(end);
    Ok(vec![
        Line::of("memory: heap / text, at open", "x", vec![opened]),
        Line::of(
            "memory: heap / text, end of the random edits",
            "x",
            vec![end],
        ),
        Line::of(
            "memory: heap / text, peak during the edits",
            "x",
            vec![peak],
        ),
        Line::of("memory: time of all the random edits", "ms", vec![took]),
    ])
}

/// The heap of a buffer through random inserts until the text has doubled, as a multiple of the final text. As `memory`,
/// it must run in its own process.
pub fn memory_grow(sizes: &Sizes) -> villa::Result<Vec<Line>> {
    let base = heap()?;
    let mut buf = {
        let text = Corpus::bytes(sizes.memory_text)?;
        Buffer::from_bytes(&text)
    };
    let goal = buf.len_bytes() * 2;
    let used = || -> villa::Result<f64> { Ok((heap()? - base).max(0.0)) };
    let mut peak = used()?;
    let mut rng = Rng::new(4);
    let mut seq = 0u64;
    while buf.len_bytes() < goal {
        let at = rng.below(buf.len_chars() + 1);
        let ins: String = (0..1 + rng.below(8))
            .map(|_| match rng.below(20) {
                0 => '\n',
                n => char::from(b'a' + n as u8),
            })
            .collect();
        buf.apply(Edit { at, del: 0, ins }, stamp(seq))?;
        if seq.is_multiple_of(10_000) {
            peak = peak.max(used()?);
        }
        seq += 1;
    }
    let end = used()?;
    let peak = peak.max(end);
    let len = buf.len_bytes() as f64;
    Ok(vec![
        Line::of(
            "memory: heap / final text, end of the inserts to double",
            "x",
            vec![end / len],
        ),
        Line::of(
            "memory: heap / final text, peak of the inserts to double",
            "x",
            vec![peak / len],
        ),
    ])
}
/// One insert far from the start of a mapped file: at the same place each time, and at random places of the far half.
pub fn far_edit(b: &saman::Blocking, dir: &Path, sizes: &Sizes) -> villa::Result<Vec<Line>> {
    let file = CorpusFile::new(b, dir, "far.txt", sizes.far_file)?;
    let mut same = Vec::new();
    let mut spread = Vec::new();
    let mut same_p99 = Vec::new();
    let mut spread_p99 = Vec::new();
    for run in 0..sizes.far_runs {
        for random in [false, true] {
            let mut buf = Buffer::open_mapped(b, &file.path)?;
            let len = buf.len_chars();
            let far = buf.byte_to_char(buf.len_bytes().saturating_sub(1000));
            let mut rng = Rng::new(run as u64 + 1);
            let mut times = Vec::with_capacity(sizes.far_edits);
            for i in 0..sizes.far_edits {
                let at = if random {
                    len / 2 + rng.below(len / 2)
                } else {
                    far
                };
                let e = Edit {
                    at,
                    del: 0,
                    ins: "x".into(),
                };
                let t = stund::real::Instant::now();
                buf.apply(e, stamp(i as u64))?;
                times.push(ms(t));
            }
            let p99 = Line::of("", "ms", times.clone()).p99;
            if random {
                spread.extend(times);
                spread_p99.push(p99);
            } else {
                same.extend(times);
                same_p99.push(p99);
            }
        }
    }
    Ok(vec![
        Line::of("far edit: one insert near the end, all inserts", "ms", same),
        Line::of(
            "far edit: one insert near the end, p99 of each run",
            "ms",
            same_p99,
        ),
        Line::of(
            "far edit: one insert in the far half, all inserts",
            "ms",
            spread,
        ),
        Line::of(
            "far edit: one insert in the far half, p99 of each run",
            "ms",
            spread_p99,
        ),
    ])
}

/// Maps the file and indexes it up to line 200, then reads those lines.
fn first_paint(file: &CorpusFile<'_>) -> villa::Result<Rope> {
    let rope = Rope::first_paint(file.open()?, 200)?;
    for row in 0..200 {
        let range = rope
            .line_range(row)
            .ok_or_else(|| villa::Error::invalid("the first paint lacks a line"))?;
        std::hint::black_box(rope.bytes_in(range)?);
    }
    Ok(rope)
}

/// Open to the first paint, the full index on 4 threads, and how long an edit near the screen waits when it comes right
/// after the first paint, while the index is not complete.
pub fn open_and_index(b: &saman::Blocking, dir: &Path, sizes: &Sizes) -> villa::Result<Vec<Line>> {
    let file = CorpusFile::new(b, dir, "open.txt", sizes.far_file)?;
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .map_err(|e| villa::Error::internal(e.to_string()))?;
    let mut paint = Vec::new();
    for _ in 0..sizes.open_runs {
        let t = stund::real::Instant::now();
        let rope = first_paint(&file)?;
        paint.push(ms(t));
        drop(rope);
    }
    let mut index = Vec::new();
    for _ in 0..sizes.index_runs {
        let mut rope = first_paint(&file)?;
        let t = stund::real::Instant::now();
        pool.install(|| rope.index_rest())?;
        index.push(ms(t));
    }
    let mut near = Vec::new();
    for _ in 0..sizes.index_runs {
        let mut rope = first_paint(&file)?;
        let at = rope.offset_of_char(100);
        let t = stund::real::Instant::now();
        // a tree that cannot edit before its index is complete refuses; then the edit waits for the index
        if rope.replace(at..at, b"x").is_err() {
            pool.install(|| rope.index_rest())?;
            rope.replace(at..at, b"x")?;
        }
        near.push(ms(t));
    }
    Ok(vec![
        Line::of("open: map to the first paint (200 lines read)", "ms", paint),
        Line::of(
            "index: the full index after the paint, 4 threads",
            "ms",
            index,
        ),
        Line::of(
            "index: first edit near the screen after the paint",
            "ms",
            near,
        ),
    ])
}

/// The matches of `re` in `pieces`, taken as one text: the same count as in the joined bytes, for matches shorter than
/// `WINDOW`.
pub fn count_matches<'a>(
    pieces: impl IntoIterator<Item = &'a [u8]>,
    re: &regex::bytes::Regex,
) -> u64 {
    // counts the matches of `hay` that start before `limit` and at or after `from`; returns where the last one ended
    let scan = |hay: &[u8], mut from: usize, limit: usize, n: &mut u64| {
        while from < limit {
            match re.find_at(hay, from) {
                Some(m) if m.start() < limit => {
                    *n += 1;
                    from = m.end();
                }
                _ => break,
            }
        }
        from
    };
    let mut n = 0;
    // the bytes not yet settled: a match may start in them and end in a later piece
    let mut carry: Vec<u8> = Vec::with_capacity(GATHER + BIG_PIECE);
    let mut from = 0;
    for piece in pieces {
        if piece.len() < BIG_PIECE {
            carry.extend_from_slice(piece);
            if carry.len() >= GATHER {
                let limit = carry.len() - WINDOW;
                let end = scan(&carry, from, limit, &mut n);
                carry.drain(..limit);
                from = end.saturating_sub(limit);
            }
            continue;
        }
        // the matches that start in the carried bytes, seen with the head of this piece
        let held = carry.len();
        carry.extend_from_slice(&piece[..WINDOW]);
        let end = scan(&carry, from, held, &mut n);
        carry.clear();
        // then the piece where it is, up to its last window
        let limit = piece.len() - WINDOW;
        let end = scan(piece, end.saturating_sub(held), limit, &mut n);
        carry.extend_from_slice(&piece[limit..]);
        from = end.saturating_sub(limit);
    }
    let len = carry.len();
    scan(&carry, from, len, &mut n);
    n
}

/// A regex over a mapped file with random edits, against the same regex over the same text in one flat slice.
pub fn regex(b: &saman::Blocking, dir: &Path, sizes: &Sizes) -> villa::Result<Vec<Line>> {
    let file = CorpusFile::new(b, dir, "regex.txt", sizes.regex_file)?;
    let mut buf = Buffer::open_mapped(b, &file.path)?;
    let mut rng = Rng::new(2);
    for i in 0..sizes.regex_edits {
        random_edit(&mut buf, &mut rng, i as u64)?;
    }
    let flat = buf.rope().to_vec()?;
    let re =
        regex::bytes::Regex::new(PATTERN).map_err(|e| villa::Error::internal(e.to_string()))?;
    let want = re.find_iter(&flat).count() as u64;
    let mut contiguous = Vec::new();
    let mut tree = Vec::new();
    for _ in 0..sizes.regex_runs {
        let t = stund::real::Instant::now();
        let n = re.find_iter(&flat).count() as u64;
        contiguous.push(ms(t));
        let t = stund::real::Instant::now();
        let m = count_matches(buf.rope().runs(), &re);
        tree.push(ms(t));
        if n != want || m != want {
            return Err(villa::Error::internal(format!(
                "the search found {m} matches in the tree and {n} in the flat text, not {want}"
            )));
        }
    }
    let ratio = Line::of("", "ms", tree.clone()).p50 / Line::of("", "ms", contiguous.clone()).p50;
    Ok(vec![
        Line::of("regex: flat text", "ms", contiguous),
        Line::of("regex: the buffer's runs", "ms", tree),
        Line::of("regex: buffer / flat (medians)", "x", vec![ratio]),
        Line::of("regex: matches", "count", vec![want as f64]),
        Line::of(
            "regex: runs of the buffer",
            "count",
            vec![buf.rope().runs().len() as f64],
        ),
    ])
}

/// The graph of a recorded trace of writers who type at the same time, and its last version.
fn trace_graph(gz: &[u8]) -> villa::Result<(Graph, Frontier)> {
    let bad = || villa::Error::invalid("the trace does not have the expected shape");
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(gz).read_to_end(&mut raw)?;
    let trace: Value =
        serde_json::from_slice(&raw).map_err(|e| villa::Error::invalid(e.to_string()))?;
    let mut g = Graph::new();
    let mut versions: Vec<Frontier> = Vec::new();
    let mut seqs = std::collections::BTreeMap::new();
    for t in trace["txns"].as_array().ok_or_else(bad)? {
        let mut at = Frontier::root();
        for p in t["parents"].as_array().ok_or_else(bad)? {
            let p = p.as_u64().ok_or_else(bad)? as usize;
            at = at.union(versions.get(p).ok_or_else(bad)?);
        }
        let agent = t["agent"].as_u64().ok_or_else(bad)?;
        let mut writer = [0u8; 16];
        writer[..8].copy_from_slice(&agent.to_le_bytes());
        for patch in t["patches"].as_array().ok_or_else(bad)? {
            let pos = patch[0].as_u64().ok_or_else(bad)? as usize;
            let del = patch[1].as_u64().ok_or_else(bad)? as usize;
            let ins = patch[2].as_str().ok_or_else(bad)?.chars().count();
            let seq = seqs.entry(agent).or_insert(0u64);
            if del > 0 {
                *seq += 1;
                at = g.add(WriterKey(writer), *seq, &at, ListOp::Del { pos, len: del })?;
            }
            if ins > 0 {
                *seq += 1;
                at = g.add(WriterKey(writer), *seq, &at, ListOp::Ins { pos, len: ins })?;
            }
        }
        versions.push(at);
    }
    let last = versions.pop().ok_or_else(bad)?;
    Ok((g, last))
}

/// A text of 1,000 chars, then two writers who each type `each` chars, one event for each char, at their own place.
fn two_writers(each: usize) -> villa::Result<(Graph, Frontier, Frontier)> {
    let mut g = Graph::new();
    let base = g.add(
        WriterKey([9; 16]),
        1,
        &Frontier::root(),
        ListOp::Ins { pos: 0, len: 1_000 },
    )?;
    let mut a = base.clone();
    let mut b = base.clone();
    for i in 0..each {
        let seq = i as u64 + 1;
        a = g.add(
            WriterKey([1; 16]),
            seq,
            &a,
            ListOp::Ins {
                pos: 100 + i,
                len: 1,
            },
        )?;
        b = g.add(
            WriterKey([2; 16]),
            seq,
            &b,
            ListOp::Ins {
                pos: 900 + i,
                len: 1,
            },
        )?;
    }
    let both = a.union(&b);
    Ok((g, base, both))
}

/// The merge of each recorded trace from the start of time, and of two long branches from their base.
pub fn merge(sizes: &Sizes) -> villa::Result<Vec<Line>> {
    let time = |g: &Graph, from: &Frontier, to: &Frontier, len: usize| -> villa::Result<Vec<f64>> {
        (0..sizes.merge_runs)
            .map(|_| {
                let t = stund::real::Instant::now();
                std::hint::black_box(g.transform(from, to, len)?);
                Ok(ms(t))
            })
            .collect()
    };
    let mut out = Vec::new();
    for (name, gz) in [("friendsforever", FRIENDS), ("clownschool", CLOWN)] {
        let (g, last) = trace_graph(gz)?;
        let samples = time(&g, &Frontier::root(), &last, 0)?;
        out.push(Line::of(format!("merge: trace {name}"), "ms", samples));
    }
    let (g, base, both) = two_writers(sizes.writer_events)?;
    let samples = time(&g, &base, &both, 1_000)?;
    out.push(Line::of(
        "merge: two writers' branches from the base",
        "ms",
        samples,
    ));
    Ok(out)
}

/// Two writers who each type `writer_events` chars at the same place, one event for each char, and the merge of each
/// writer's version with the other's. Each merge runs once: it can cost the square of the chars.
pub fn merge_same(sizes: &Sizes) -> villa::Result<Vec<Line>> {
    let each = sizes.writer_events;
    let mut g = Graph::new();
    let base = g.add(
        WriterKey([9; 16]),
        1,
        &Frontier::root(),
        ListOp::Ins { pos: 0, len: 1_000 },
    )?;
    let mut a = base.clone();
    let mut b = base;
    for i in 0..each {
        let seq = i as u64 + 1;
        let op = ListOp::Ins {
            pos: 500 + i,
            len: 1,
        };
        a = g.add(WriterKey([1; 16]), seq, &a, op)?;
        b = g.add(WriterKey([2; 16]), seq, &b, op)?;
    }
    let both = a.union(&b);
    let mut out = Vec::new();
    for (name, from) in [
        ("first writer's version", &a),
        ("second writer's version", &b),
    ] {
        let t = stund::real::Instant::now();
        std::hint::black_box(g.transform(from, &both, 1_000 + each)?);
        out.push(Line::of(
            format!("merge: same place, from the {name}"),
            "ms",
            vec![ms(t)],
        ));
    }
    Ok(out)
}
/// The display's rows of a long text with wrap on: made whole, and synced after edits.
pub fn display(sizes: &Sizes) -> villa::Result<Vec<Line>> {
    let mut text = String::new();
    for i in 0..sizes.display_lines {
        // one line in ten is longer than the width, and takes two or three rows
        let words = if i % 10 == 0 { 20 + i % 17 } else { 3 + i % 9 };
        text.push_str(&"word ".repeat(words));
        text.push('\n');
    }
    let mut buf = Buffer::from_bytes(text.as_bytes());
    drop(text);
    let mut view = View::new(DocId(1));
    view.wrap = Wrap::Soft;
    let cfg = DisplayCfg {
        tab_width: 4,
        width: Lp(640.0),
        cell: Lp(8.0),
        last_empty: false,
        words: None,
        hang: false,
    };
    let before = heap()?;
    let mut map = DisplayMap::new(&buf, &view, cfg)?;
    let rows_heap = (heap()? - before).max(0.0) / 1e6;
    let mut whole = Vec::new();
    for _ in 0..sizes.display_fulls {
        let t = stund::real::Instant::now();
        std::hint::black_box(DisplayMap::new(&buf, &view, cfg)?.display_lines());
        whole.push(ms(t));
    }
    let mut rng = Rng::new(3);
    let mut seq = 0;
    let mut insert = |buf: &mut Buffer, at: usize, ins: &str| -> villa::Result<()> {
        seq += 1;
        let e = Edit {
            at,
            del: 0,
            ins: ins.into(),
        };
        buf.apply(e, stamp(seq))?;
        Ok(())
    };
    let synced = |map: &mut DisplayMap, buf: &Buffer| -> villa::Result<f64> {
        let t = stund::real::Instant::now();
        map.sync(buf, &view)?;
        Ok(ms(t))
    };
    let (mut typed, mut broke, mut several) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..sizes.display_keys {
        let at = rng.below(buf.len_chars());
        insert(&mut buf, at, "x")?;
        typed.push(synced(&mut map, &buf)?);
        let at = rng.below(buf.len_chars());
        insert(&mut buf, at, "\n")?;
        broke.push(synced(&mut map, &buf)?);
    }
    for _ in 0..sizes.display_fulls {
        for _ in 0..2 {
            let at = rng.below(buf.len_chars());
            insert(&mut buf, at, "y")?;
        }
        several.push(synced(&mut map, &buf)?);
    }
    Ok(vec![
        Line::of(
            "display: rows made for the whole text, wrap on",
            "ms",
            whole,
        ),
        Line::of("display: sync after one typed char", "ms", typed),
        Line::of("display: sync after one new line", "ms", broke),
        Line::of("display: sync after two edits at once", "ms", several),
        Line::of("display: heap of the rows", "MB", vec![rows_heap]),
    ])
}
