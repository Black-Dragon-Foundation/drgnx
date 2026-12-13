//! The attempts' logs and ends (serve frame loop design, item 2): one pump pass reads every attempt's new log bytes,
//! its `key-use` lines and its test progress on the `serve-pump` class, and the owner sends what it read; an attempt
//! whose log is all sent and that has its result finishes on the `serve-attempt` class (its result made whole, its
//! pool folders, its artifact, what it gives back), and the owner sends its rows and `finished`.

use super::attempts::{CANCELLED, LOG, Meta};
use super::calls::{self, AttemptKey};
use super::outbox;
use super::work::{self, Ctx, Returned};
use super::{
    CHUNKS_PER_TICK, KEY_USE_SENT, Next, PoolLent, Serve, note, now_ms, platform, read_some,
    testfeed,
};
use crate::linux::jobexec::KEY_USE;
use crate::linux::result::RESULT;
use crate::proto::{Frame, JobRef, MAX_CHUNK};
use forseti::Verdict;
use forseti::classify::infra;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// One attempt as a pump pass takes it.
struct PumpIn {
    key: AttemptKey,
    dir: PathBuf,
    meta: Meta,
    /// The log offset sent up to (none: the hub has not attached).
    offset: Option<u64>,
    /// The offset the hub's copy holds: the credit window starts there ([`outbox::room`]).
    acked: u64,
    /// When its log was first read ([`outbox::Stamps`]).
    stamps: outbox::Stamps,
    tests: testfeed::Attempt,
}

/// What a pump pass read of one attempt.
struct PumpOut {
    key: AttemptKey,
    r: JobRef,
    /// The offset the pass read from, and the one it read up to.
    from: Option<u64>,
    offset: Option<u64>,
    frames: Vec<Frame>,
    stamps: outbox::Stamps,
    tests: testfeed::Attempt,
    /// It has its result.
    ended: bool,
    /// Its log is all sent and it has its result.
    finished: bool,
}

/// What an attempt's end made ([`Ctx::finish`]): its result, its `committed` frame and what it gives back.
struct Finished {
    result: serde_json::Value,
    committed: Option<Frame>,
    returned: Vec<Returned>,
}

/// Appends LINE to the attempt's log in DIR.
fn log_line(b: &saman::Blocking, dir: &Path, line: &str) {
    note(
        "attempt log",
        eitri::open_append(b, std::path::Path::new(&dir.join(LOG)), None)
            .map_err(io::Error::from)
            .and_then(|mut f| writeln!(f, "{line}")),
    );
}

/// The attempt's new `key-use` lines in DIR (names and times only) as `key-use` frames for R, each once: how many
/// went is kept beside them, so a reconnect sends each read once.
fn key_uses(b: &saman::Blocking, dir: &Path, r: &JobRef) -> Vec<Frame> {
    let Ok(text) = eitri::read_string(
        b,
        std::path::Path::new(&dir.join(KEY_USE)),
        eitri::SMALL_FILE,
    ) else {
        return vec![];
    };
    let sent: usize = eitri::read_string(
        b,
        std::path::Path::new(&dir.join(KEY_USE_SENT)),
        eitri::SMALL_FILE,
    )
    .ok()
    .and_then(|s| s.trim().parse().ok())
    .unwrap_or(0);
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    if lines.len() <= sent {
        return vec![];
    }
    let frames = lines
        .iter()
        .skip(sent)
        .map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
            Frame::KeyUse {
                r: r.clone(),
                name: v["name"].as_str().unwrap_or_default().to_string(),
                at: v["at"].as_u64().unwrap_or(0),
            }
        })
        .collect();
    note(
        "key-use mark",
        eitri::replace_file(
            b,
            std::path::Path::new(&dir.join(KEY_USE_SENT)),
            AsRef::<[u8]>::as_ref(&lines.len().to_string()),
        ),
    );
    frames
}

impl Ctx {
    /// One attempt's part of a pump pass: a unit that ended without job-exec's result (killed from outside) gets one
    /// (CHECK_UNIT: the units are looked at this pass), and once the hub attached, what its log has past the offset.
    fn pump_one(&self, b: &saman::Blocking, mut p: PumpIn, check_unit: bool) -> PumpOut {
        let (dir, meta) = (&p.dir, &p.meta);
        if check_unit && meta.started.is_some() && !eitri::fs::present(b, dir.join(RESULT)) {
            let up = meta
                .unit
                .as_deref()
                .is_some_and(|u| self.platform.active(b, u));
            if !up && !eitri::fs::present(b, dir.join(RESULT)) {
                log_line(
                    b,
                    dir,
                    "sleipnir serve: the attempt's unit ended without a result",
                );
                self.write_result(b, dir, meta, Verdict::Infra(infra::KILLED.into()));
            }
        }
        let ended = eitri::fs::present(b, dir.join(RESULT));
        let mut out = PumpOut {
            key: p.key.clone(),
            r: meta.r.clone(),
            from: p.offset,
            offset: p.offset,
            frames: vec![],
            stamps: outbox::Stamps::default(),
            tests: testfeed::Attempt::default(),
            ended,
            finished: false,
        };
        let Some(mut offset) = p.offset else {
            out.tests = p.tests;
            out.stamps = p.stamps;
            return out;
        };
        // what the hub holds is forgotten: only the parts it may still ask again are kept
        p.stamps.acked(p.acked);
        out.frames = key_uses(b, dir, &meta.r);
        let mut sent = 0;
        let mut at_end = false;
        let mut feed = p.tests.take(b, dir, meta, offset);
        if let Ok(mut f) = eitri::fs::open(b, dir.join(LOG)) {
            let len = f.metadata().map(|m| m.len()).unwrap_or(0);
            while sent < CHUNKS_PER_TICK {
                // the hub's copy is a window behind: the log waits for its `logged` frames, so what is in flight stays
                // bounded (a flood of resent logs after a redial was the proof 9 link loss)
                let room = outbox::room(outbox::CREDIT_WINDOW, offset, p.acked);
                if room == 0 {
                    break;
                }
                let want = len.saturating_sub(offset).min(MAX_CHUNK as u64).min(room) as usize;
                if want == 0 {
                    at_end = true;
                    break;
                }
                let mut buf = vec![0u8; want];
                let n = f
                    .seek(SeekFrom::Start(offset))
                    .and_then(|_| read_some(&mut f, &mut buf))
                    .unwrap_or(0);
                if n == 0 {
                    at_end = true;
                    break;
                }
                buf.truncate(n);
                feed.iter_mut().for_each(|f| f.feed(&buf, now_ms()));
                // a chunk sent again keeps the time of its first read
                let at_ms = p.stamps.at(offset, n as u64, now_ms());
                out.frames.push(Frame::Log {
                    r: meta.r.clone(),
                    offset,
                    at_ms,
                    bytes: buf,
                });
                offset += n as u64;
                sent += 1;
            }
        } else {
            at_end = true;
        }
        out.offset = Some(offset);
        out.finished = ended && at_end;
        let more = p.tests.frames(b, feed, dir, &meta.r, out.finished);
        out.frames.extend(more);
        out.tests = p.tests;
        out.stamps = p.stamps;
        out
    }

    /// The end of the attempt in DIR (META's), its pool folders POOL: its result made whole (the hub's own cancel, an
    /// artifact's commit, a proxy's refusal, the disk it took, its sizing facts), its private caches dropped, what it
    /// gives back written, its reservation gone.
    fn finish(
        &self,
        b2: &saman::Blocking,
        dir: &Path,
        meta: &Meta,
        pool: Option<PoolLent>,
    ) -> Finished {
        let mut result: serde_json::Value = eitri::fs::read(b2, dir.join(RESULT))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(serde_json::Value::Null);
        if eitri::fs::present(b2, dir.join(CANCELLED))
            && let Some(o) = result.as_object_mut()
        {
            // the hub's own cancel: whatever the kill made of it
            o.insert("verdict".into(), serde_json::json!("Cancelled"));
            o.insert("infra".into(), serde_json::Value::Null);
            note(
                "cancelled result",
                eitri::replace_file(
                    b2,
                    std::path::Path::new(&dir.join(RESULT)),
                    AsRef::<[u8]>::as_ref(&serde_json::to_vec_pretty(&result).unwrap_or_default()),
                ),
            );
        }
        if let Some(p) = pool {
            self.release_pool(b2, p, &result);
        }
        let mut committed = None;
        if meta.spec.derived.build.is_some() {
            // an artifact build's output is committed only when the job passed (a failure leaves nothing); a key the
            // store held already is the same artifact, so the pass stands, with its reason
            let passed = result["verdict"].as_str() == Some("Pass");
            match (
                self.platform.artifact_done(b2, dir, &meta.spec, passed),
                result.as_object_mut(),
            ) {
                (Err(e), Some(o)) => {
                    note("artifact commit", Err::<(), _>(&e));
                    if passed {
                        o.insert("verdict".into(), serde_json::json!({ "Infra": "artifact" }));
                        o.insert("infra".into(), serde_json::json!("infra: artifact"));
                    }
                }
                (Ok(platform::ArtifactEnd::AlreadyPresent), Some(o)) if passed => {
                    o.insert("reason".into(), serde_json::json!("already-present"));
                }
                _ => {}
            }
            // the runner's own word that it holds the artifact now (the passed build's, or the one it held already)
            if result["verdict"].as_str() == Some("Pass") {
                committed = self.committed_of(b2, &meta.spec, &result);
            }
        }
        // a job that failed after its proxy refused a target names it, and the command that allows it
        if result["verdict"].as_str() != Some("Pass")
            && let Ok(text) = eitri::fs::read_to_string(b2, dir.join(crate::net::REFUSED_FILE))
        {
            let why = crate::net::refusal_why(meta.spec.project.as_str(), &text);
            if !why.is_empty()
                && let Some(o) = result.as_object_mut()
            {
                o.insert("net_refused".into(), serde_json::json!(why));
            }
        }
        note(
            "private caches",
            self.platform.attempt_ended(
                b2,
                dir,
                &meta.spec,
                &format!("{}.{}", meta.r.job, meta.r.attempt),
            ),
        );
        let returned = self.give_back(b2, dir, &meta.spec);
        // what it took on the disk, for the hub's history (§4.8: the job's disk need learned)
        let disk_gib = self.measured_gib(b2, dir, meta.slot.as_deref());
        // what the runner did for its outputs (the folders it lent, warm or cold, or why it built in its own): the
        // attempt's fact, so a cold build has its reason
        let lend: Option<serde_json::Value> =
            eitri::fs::read(b2, dir.join(crate::sync::outputs::LEND_FILE))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
        if let Some(o) = result.as_object_mut() {
            if let Some(l) = lend {
                o.insert("lend".into(), l);
            }
            o.insert("disk_gib".into(), serde_json::json!(disk_gib));
            // the sizing facts of the run, for the hub's history (job-sizing design §5.1)
            o.insert("jobs".into(), serde_json::json!(meta.jobs));
            o.insert("probe".into(), serde_json::json!(meta.probe));
        }
        self.unreserve(b2, &meta.r);
        Finished {
            result,
            committed,
            returned,
        }
    }
}

impl<W: Write + 'static> Serve<W> {
    /// One pump pass over every attempt no call holds, on its class (one pass at a time); CHECK_UNIT: the units are
    /// looked at this pass. The owner sends what it read ([`Serve::pumped`]).
    pub(super) fn pump(&mut self, _b: &saman::Blocking, check_unit: bool) -> Next {
        if self.running("pump") {
            return Next::Go;
        }
        let keys: Vec<AttemptKey> = self
            .live
            .keys()
            .filter(|k| !self.busy(k))
            .cloned()
            .collect();
        if keys.is_empty() {
            return Next::Go;
        }
        let ins: Vec<PumpIn> = keys
            .into_iter()
            .filter_map(|key| {
                let l = self.live.get_mut(&key)?;
                Some(PumpIn {
                    dir: l.dir.clone(),
                    meta: l.meta.clone(),
                    offset: l.pump,
                    acked: l.acked,
                    stamps: std::mem::take(&mut l.stamps),
                    tests: std::mem::take(&mut l.tests),
                    key,
                })
            })
            .collect();
        let ctx = self.ctx();
        self.call(
            &calls::PUMP,
            "pump",
            None,
            move |b| {
                ins.into_iter()
                    .map(|p| ctx.pump_one(b, p, check_unit))
                    .collect::<Vec<PumpOut>>()
            },
            |s, b, done| match done {
                Ok(outs) => s.pumped(b, outs),
                Err(e) => {
                    // the pass never ran: its feeds are made again at the next one, from the log's start
                    annall::eline!("sleipnir serve: the pump: {e}");
                    Next::Go
                }
            },
        )
    }

    /// A pump pass read OUTS: each attempt's frames sent (unless the hub moved its offset meanwhile: an `attach`), its
    /// keys handed on, and those that finished end.
    fn pumped(&mut self, b: &saman::Blocking, outs: Vec<PumpOut>) -> Next {
        let mut finished = vec![];
        for o in outs {
            let Some(l) = self.live.get_mut(&o.key).filter(|l| l.meta.r == o.r) else {
                continue;
            };
            l.tests = o.tests;
            l.stamps = o.stamps;
            if o.ended {
                // the job read its slot for the last time: the slot may move
                l.slot_held = None;
                l.ended = true;
            }
            if l.pump != o.from {
                continue;
            }
            l.pump = o.offset;
            let keys = !l.keys.is_empty();
            if o.frames.iter().any(|f| self.send(f) == Next::Stop) {
                return Next::Stop;
            }
            if keys {
                self.hand_keys(&o.key);
            }
            if o.finished {
                finished.push(o.key);
            }
        }
        for key in finished {
            if self.finish(b, key) == Next::Stop {
                return Next::Stop;
            }
        }
        Next::Go
    }

    /// Attempt KEY ended and its log is all sent: its end on its class, then its rows and `finished`, and what an end
    /// sets off here (a cleanup, a disk event, a `ready`).
    fn finish(&mut self, _b: &saman::Blocking, key: AttemptKey) -> Next {
        if self.busy(&key) {
            return Next::Go;
        }
        let Some(l) = self.live.get_mut(&key) else {
            return Next::Go;
        };
        let (dir, meta, pool) = (l.dir.clone(), l.meta.clone(), l.pool.take());
        let ctx = self.ctx();
        let k = key.clone();
        self.call(
            &calls::ATTEMPT,
            "finish",
            Some(key),
            move |b| ctx.finish(b, &dir, &meta, pool),
            move |s, b, done| match done {
                Ok(f) => s.finished(b, &k, f),
                Err(e) => {
                    // the next pump finds it at its end again and tries once more
                    annall::eline!("sleipnir serve: {}'s end: {e}", k.0);
                    Next::Go
                }
            },
        )
    }

    /// Attempt KEY's end F: the hub hears its artifact, what it gives back, its rows and `finished`.
    fn finished(&mut self, b: &saman::Blocking, key: &AttemptKey, f: Finished) -> Next {
        let Some(l) = self.live.get(key) else {
            return Next::Go;
        };
        let r = l.meta.r.clone();
        if let Some(c) = &f.committed
            && self.send(c) == Next::Stop
        {
            return Next::Stop;
        }
        if self.send_returned(&r, f.returned) == Next::Stop {
            return Next::Stop;
        }
        let mut result = f.result;
        let rows = result["rows"].as_array().cloned().unwrap_or_default();
        for row in rows {
            let frame = Frame::Row {
                r: r.clone(),
                name: row["name"].as_str().unwrap_or_default().to_string(),
                verdict: row["verdict"].as_str().unwrap_or_default().to_string(),
            };
            if self.send(&frame) == Next::Stop {
                return Next::Stop;
            }
        }
        self.live.remove(key);
        if self.send(&Frame::Finished {
            r,
            result: std::mem::take(&mut result),
        }) == Next::Stop
        {
            return Next::Stop;
        }
        self.cleanup(b);
        // a job's end is a disk event: a pass when a budget is over or the disk is low
        if self.disk_event() == Next::Stop {
            return Next::Stop;
        }
        self.ready(b)
    }

    /// What attempt R gives back, in `returned` pieces of at most a chunk each; a part over its limit is only named.
    fn send_returned(&mut self, r: &JobRef, parts: Vec<Returned>) -> Next {
        for p in parts {
            let total = p.bytes.len() as u64;
            let sha256 = work::sha_of(&p.bytes);
            let mut offset = 0usize;
            let mut left = Some(p.left);
            loop {
                let end = if p.kept {
                    0
                } else {
                    (offset + MAX_CHUNK).min(p.bytes.len())
                };
                let frame = Frame::Returned {
                    r: r.clone(),
                    what: p.what.into(),
                    offset: offset as u64,
                    total,
                    sha256,
                    left: left.take().unwrap_or_default(),
                    kept: p.kept,
                    bytes: if p.kept {
                        Vec::new()
                    } else {
                        p.bytes[offset..end].to_vec()
                    },
                };
                if self.send(&frame) == Next::Stop {
                    return Next::Stop;
                }
                if p.kept || end >= p.bytes.len() {
                    break;
                }
                offset = end;
            }
        }
        Next::Go
    }
}
