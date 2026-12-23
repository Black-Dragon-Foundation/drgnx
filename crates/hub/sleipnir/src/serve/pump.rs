//! The attempts' logs and ends (serve frame loop design, item 2): one pump pass reads every attempt's new log bytes,
//! its `key-use` lines and its test progress on the `serve-pump` class, and the owner sends what it read; an attempt
//! whose log is all sent and that has its result finishes on the `serve-attempt` class (its result made whole, its
//! pool folders, its artifact, what it gives back), and the owner sends its rows and `finished`.

use super::attempts::{LOG, Meta};
use super::calls::{self, AttemptKey};
use super::outbox;
use super::work::{self, Ctx, Returned};
use super::{
    CHUNKS_PER_TICK, KEY_USE_SENT, Next, PoolLent, Serve, note, now_ms, platform, read_some,
    testfeed,
};
use crate::jobs::result::RESULT;
use crate::linux::jobexec::KEY_USE;
use crate::proto::{Frame, JobRef, MAX_CHUNK};
use crate::sync::outputs::Left;
use forseti::Verdict;
use forseti::classify::infra;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Whether a pump pass may start, SINCE_LAST after the last one started (none: it has not run): once a `TICK` at most.
fn pump_due(since_last: Option<std::time::Duration>) -> bool {
    since_last.is_none_or(|d| d >= super::TICK)
}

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
    /// Whether to ask the platform if its unit is up: its unit's `cgroup.events` changed, or no word of the unit is
    /// watched (so any change of its folder is the only word there is).
    check_unit: bool,
    /// Its unit's `cgroup.events` is watched already.
    unit_watched: bool,
    /// A look at its unit failed before, and its log says so ([`Live::look_failed`]).
    look_failed: bool,
    /// The controller killed it (its control record says so, written before the kill): a unit that ends with no result
    /// then ends `shed`, the controller's own reason, never `killed`.
    shed: bool,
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
    /// The pass stopped at its chunk cap with log left: the next pass is owed, whatever the folder says.
    more: bool,
    /// A test frame waits for its one-a-second spacing.
    pending: bool,
    /// The unit's cgroup folder, found by a pass for an attempt whose unit was not watched yet: the owner watches its
    /// `cgroup.events`.
    cgroup: Option<PathBuf>,
    /// A look at its unit failed, and the pass said so in its log (once for the attempt).
    look_failed: bool,
}

/// What the first half of an attempt's end made ([`Ctx::commit`]): its result so far, its `committed` frame (sent at
/// once) and what the removal of unused pool units freed.
struct Committed {
    result: serde_json::Value,
    committed: Option<Frame>,
    pruned: crate::sync::outputs::Released,
}

/// An attempt's end whose rows wait for the link's writer: the rows not yet sent, then `finished` with the result.
pub(super) struct Ending {
    rows: std::collections::VecDeque<Frame>,
    r: JobRef,
    result: serde_json::Value,
}

/// What an attempt's end made ([`Ctx::finish`]): its result and what it gives back.
struct Finished {
    result: serde_json::Value,
    returned: Vec<Returned>,
}

/// Puts the views that the wrapper could not make in the attempt in DIR into RESULT, as `view_failures` (a list of
/// `{unit, step, error}`, by unit), with the units that the wrapper never started: the hub writes no pass for those units.
/// The wrapper's records are small files in one folder, at most one for each unit; what is not a record is left out. An
/// attempt with a view table also says `views`: true; one without has no folder of it and says nothing.
pub(super) fn add_view_failures(b: &saman::Blocking, dir: &Path, result: &mut serde_json::Value) {
    use crate::viewtable::{
        FAILURE_BYTES, FAILURES_FOLDER, MOST_FAILURES, TABLE_FOLDER, ViewFailure,
    };
    // the hub keeps a record at an output key only for a run that had its views
    if eitri::fs::present(b, dir.join(TABLE_FOLDER))
        && let Some(o) = result.as_object_mut()
    {
        o.insert("views".into(), true.into());
    }
    let mut found: Vec<ViewFailure> = match eitri::fs::read_dir(b, dir.join(FAILURES_FOLDER)) {
        Ok(entries) => entries
            .flatten()
            .take(MOST_FAILURES)
            .filter_map(|e| {
                let text = eitri::read_string(b, &e.path(), FAILURE_BYTES).ok()?;
                serde_json::from_str::<ViewFailure>(&text).ok()
            })
            .collect(),
        Err(_) => vec![],
    };
    for f in crate::viewtable::never_seen(b, dir) {
        if !found.iter().any(|x| x.unit == f.unit) {
            found.push(f);
        }
    }
    if found.is_empty() {
        return;
    }
    found.sort_by(|a, b| a.unit.cmp(&b.unit));
    if let (Some(o), Ok(v)) = (result.as_object_mut(), serde_json::to_value(&found)) {
        o.insert("view_failures".into(), v);
    }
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
    /// (when `p.check_unit`), and once the hub attached, what its log has past the offset.
    fn pump_one(&self, b: &saman::Blocking, mut p: PumpIn) -> PumpOut {
        let (dir, meta) = (&p.dir, &p.meta);
        let cgroup = (meta.started().is_some() && !p.unit_watched)
            .then(|| self.platform.job_cgroup(b, &meta.r.run_id()))
            .flatten();
        let mut look_failed = p.look_failed;
        if p.check_unit && meta.started().is_some() && !eitri::fs::present(b, dir.join(RESULT)) {
            let state = meta.unit.as_deref().map_or(platform::UnitState::Down, |u| {
                self.platform.unit_state(b, u)
            });
            match state {
                // the controller's kill (shed, the one-job kill) can stop the unit before job-exec writes its result:
                // the end is then the controller's reason, which the hub requeues, not a kill from outside
                platform::UnitState::Down if !eitri::fs::present(b, dir.join(RESULT)) && p.shed => {
                    log_line(
                        b,
                        dir,
                        "sleipnir serve: the attempt's unit ended without a result after the controller's kill",
                    );
                    self.write_result(b, dir, meta, Verdict::Shed);
                }
                platform::UnitState::Down if !eitri::fs::present(b, dir.join(RESULT)) => {
                    log_line(
                        b,
                        dir,
                        "sleipnir serve: the attempt's unit ended without a result",
                    );
                    self.write_result(b, dir, meta, Verdict::Infra(infra::KILLED.into()));
                }
                // a look that failed is no word that the unit ended: the attempt stays as it is, and the next event
                // (the unit's exit, a frame) looks again; said once in its log (the bit is the owner's, not a file in the
                // watched folder: a file written there would be a change that asks for one more pass)
                platform::UnitState::Unknown if !look_failed => {
                    log_line(
                        b,
                        dir,
                        "sleipnir serve: the look at the attempt's unit failed; it is left as it is",
                    );
                    look_failed = true;
                }
                _ => {}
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
            more: false,
            pending: false,
            cgroup,
            look_failed,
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
        out.more = sent >= CHUNKS_PER_TICK;
        let more = p.tests.frames(b, feed, dir, &meta.r, out.finished);
        out.frames.extend(more);
        out.pending = p.tests.pending();
        out.tests = p.tests;
        out.stamps = p.stamps;
        out
    }

    /// The end of the attempt in DIR (META's), its pool folders POOL: its result made whole (the hub's own cancel, an
    /// artifact's commit, a proxy's refusal, the disk it took, its sizing facts), its private caches dropped, what it
    /// gives back written, its reservation gone.
    ///
    /// Two calls, so the hub hears the artifact as soon as it is in the store: [`Ctx::commit`] makes the result whole and
    /// commits (its `committed` frame goes at once), then this settles the books (sizes, the register, what it gives
    /// back), which no consumer waits for. PARALLEL: the parallelism a job in the jobserver had (the loop's count), kept
    /// in `result.json` here too, the file a proof reads on the runner: its write syncs, so it never runs on the loop.
    fn finish(
        &self,
        b2: &saman::Blocking,
        dir: &Path,
        meta: &Meta,
        (mut result, parallel): (serde_json::Value, Option<serde_json::Value>),
        pruned: crate::sync::outputs::Released,
    ) -> Finished {
        let who = format!("{}.{}", meta.r.job, meta.r.attempt);
        add_view_failures(b2, dir, &mut result);
        if let (Some(p), Some(o)) = (parallel, result.as_object_mut()) {
            o.insert("parallel".into(), p);
            let path = dir.join(RESULT);
            let text = result.to_string();
            if let Err(e) = eitri::replace_file(b2, std::path::Path::new(&path), text.as_bytes()) {
                annall::eline!(
                    "sleipnir serve: {}: parallel not written: {e}",
                    path.display()
                );
            }
        }
        // a private cache's removal and what the attempt gives back
        timed(&who, "private caches", || {
            note(
                "private caches",
                self.platform.attempt_ended(b2, dir, &meta.spec, &who),
            );
        });
        let returned = timed(&who, "give back", || self.give_back(b2, dir, &meta.spec));
        // what it took on the disk, for the hub's history (§4.8: the job's disk need learned)
        let disk_gib = timed(&who, "measure", || {
            self.measured_gib(b2, dir, meta.slot.as_deref())
        });
        // what the runner did for its outputs (the folders it lent, warm or cold, or why it built in its own): the
        // attempt's fact, so a cold build has its reason
        let lend: Option<serde_json::Value> =
            eitri::fs::read(b2, dir.join(crate::sync::outputs::LEND_FILE))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .map(|mut l| {
                    // what the removal of unused units freed at this end, so the job's record has its number
                    crate::sync::outputs::note_pruned(&mut l, &pruned.pruned);
                    crate::sync::outputs::note_layer(&mut l, &pruned.ends);
                    crate::sync::outputs::note_unbuilt(&mut l, &pruned.unbuilt);
                    l
                });
        if let Some(o) = result.as_object_mut() {
            if let Some(l) = lend {
                o.insert("lend".into(), l);
            }
            o.insert("disk_gib".into(), serde_json::json!(disk_gib));
            // the sizing facts of the run, for the hub's history (job-sizing design §5.1)
            o.insert("jobs".into(), serde_json::json!(meta.jobs));
        }
        Finished { result, returned }
    }

    /// The first half of an attempt's end: its result made whole (the hub's own cancel, an artifact's commit, a proxy's
    /// refusal), its pool folders released, and the `committed` frame of what it built. Nothing here sizes anything the
    /// hub waits for beyond the artifact itself.
    fn commit(
        &self,
        b2: &saman::Blocking,
        dir: &Path,
        meta: &Meta,
        pool: Option<PoolLent>,
    ) -> Committed {
        let who = format!("{}.{}", meta.r.job, meta.r.attempt);
        let mut result: serde_json::Value = eitri::fs::read(b2, dir.join(RESULT))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(serde_json::Value::Null);
        // the record says the hub cancelled it (its own cancel, or the reap of an attempt no list named)
        if matches!(
            meta.record.cause(),
            Some(forseti::attempt::Cause::Cancelled | forseti::attempt::Cause::Reaped)
        ) && let Some(o) = result.as_object_mut()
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
        let (had_pool, lap) = (pool.is_some(), stund::Lap::start());
        let mut layers = vec![];
        let pruned = timed(&who, "release pool", || {
            pool.map_or_else(Default::default, |p| {
                self.release_pool(b2, p, &result, &mut layers)
            })
        });
        annall::eline!(
            "{}",
            super::disk_line::line(&who, &meta.spec.name, &result, &layers)
        );
        // the release has its own phase rows, so a slow end of an attempt says what it was made of
        if had_pool && let Some(o) = result.as_object_mut() {
            let rows = o.entry("phases").or_insert_with(|| serde_json::json!([]));
            if let Some(list) = rows.as_array_mut() {
                for row in crate::sync::outputs::release_rows(&lap) {
                    list.push(serde_json::json!(row));
                }
            }
        }
        let mut committed = None;
        if meta.spec.derived.build.is_some() {
            // an artifact build's output is committed only when the job passed (a failure leaves nothing); a key the
            // store held already is the same artifact, so the pass stands, with its reason
            let passed = result["verdict"].as_str() == Some("Pass");
            let end = timed(&who, "artifact commit", || {
                self.platform.artifact_done(b2, dir, &meta.spec, passed)
            });
            match (end, result.as_object_mut()) {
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
                committed = timed(&who, "committed frame", || {
                    self.committed_of(b2, &meta.spec, &result)
                });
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
        Committed {
            result,
            committed,
            pruned,
        }
    }
}

/// The class of the first half of an attempt's end: the commit of an artifact build ([`calls::COMMIT`]), or the end of any
/// other job ([`calls::END`]), which never waits behind a start.
pub(super) fn end_class(builds: bool) -> &'static saman::blocking::Class {
    if builds { &calls::COMMIT } else { &calls::END }
}

/// How long a step of an attempt's end may take before it names itself in `serve`'s log.
const SLOW_STEP: std::time::Duration = std::time::Duration::from_secs(2);

/// Runs STEP of attempt WHO's end and says its name and time when it took longer than [`SLOW_STEP`].
fn timed<T>(who: &str, step: &str, f: impl FnOnce() -> T) -> T {
    let begun = stund::Pace::sent_at(stund::Instant::now());
    let out = f();
    let took = begun.since(stund::Instant::now());
    if took > SLOW_STEP {
        annall::eline!(
            "sleipnir serve: the end of {who}: `{step}` took {} ms",
            took.as_millis()
        );
    }
    out
}

impl<W: Write + 'static> Serve<W> {
    /// Keeps the folder watches ([`super::watch`]) as the live attempts are, and takes each attempt a pass should read:
    /// one whose watch is new, whose memory the pass reads changed (the hub attached or acknowledged, it started, keys
    /// wait), or whose test frame was waiting for its second. Runs at every tick (an event); it reads no file.
    pub(super) fn watch_sync(&mut self) {
        if self.events.is_none() || self.watch_off.is_some() {
            return;
        }
        if self.watch.is_none() {
            let Some(events) = self.events.clone() else {
                return;
            };
            let (folder, unit) = (super::Event::Changed, super::Event::UnitChanged);
            match super::watch::Watch::new(&self.cfg.root, events, folder, unit) {
                Ok(w) => self.watch = Some(w),
                Err(e) => {
                    // no OS word of a change here: the pump falls back to a pass a `TICK`, taking every attempt. Not
                    // silent: one error line here, and the reason goes to the hub in each `pong` (`runner list`)
                    annall::eline!(
                        "sleipnir serve: no file watches ({e}): the pump looks at every attempt every {} ms",
                        super::TICK.as_millis()
                    );
                    self.watch_off = Some(e.to_string());
                    return;
                }
            }
        }
        let Some(w) = self.watch.as_mut() else {
            return;
        };
        // an attempt that left ends its watch, in the tick that sees it gone
        for key in w.watched() {
            if !self.live.contains_key(&key) {
                w.remove(&key);
                self.dirty.remove(&key);
                self.unit_dirty.remove(&key);
                self.retest.remove(&key);
            }
        }
        let mut failed = None;
        for (key, l) in self.live.iter_mut() {
            if !w.has(key) {
                if let Err(e) = w.add(key.clone(), &l.dir) {
                    annall::eline!(
                        "sleipnir serve: no file watch of {}'s folder ({e}): the pump looks at every attempt every {} ms",
                        key.0,
                        super::TICK.as_millis()
                    );
                    failed = Some(format!("{}'s folder: {e}", key.0));
                    break;
                }
                self.dirty.insert(key.clone());
            }
            let seen = (l.pump, l.acked, l.meta.started().is_some(), l.keys.len());
            if seen != l.seen {
                l.seen = seen;
                self.dirty.insert(key.clone());
            }
        }
        if failed.is_some() {
            // a folder that cannot be watched (the user's watch budget) leaves the pump without its word: every attempt
            // is looked at every tick, as where the OS has no watch
            self.watch = None;
            self.watch_off = failed;
            return;
        }
        // a test frame waits for its one-a-second spacing, which no file says: taken again once the second is out
        let due: Vec<AttemptKey> = self
            .retest
            .iter()
            .filter(|(_, due)| due.passed(super::Instant::now()))
            .map(|(k, _)| k.clone())
            .collect();
        for key in due {
            self.retest.remove(&key);
            self.dirty.insert(key);
        }
    }

    /// One pump pass over the attempts no call holds that need one, on its class (one pass at a time); CHECK_UNIT: the
    /// units are looked at this pass. The owner sends what it read ([`Serve::pumped`]).
    ///
    /// Where the OS reports a folder's changes ([`super::watch`]) a pass takes only the attempts that changed (`dirty`);
    /// a pass's own end is an event, and a pass that its end set off is a loop that never rests (proof run 10i: 40k wakes
    /// a second with one job). Where it reports nothing (no inotify) every attempt is taken, at most once a `TICK`: no
    /// event can say that a log grew there.
    pub(super) fn pump(&mut self, _b: &saman::Blocking, check_unit: bool) -> Next {
        if self.running("pump") {
            return Next::Go;
        }
        // the link's queue is over its mark: the writer is behind, and a pass would only add to it (proof run 10j2: five
        // builds' logs filled the 1024 frames and ended the link). The attempts stay in `dirty` (their offsets stand), so
        // the pass that follows the writer's `Drained` event reads all that came meanwhile, in one chunk for each
        if self.backlog.as_ref().is_some_and(|q| q.above_mark()) {
            return Next::Go;
        }
        let live_loop = self.events.is_some();
        let watched = self.watch.is_some();
        if live_loop && !watched && !pump_due(self.last_pump.map(|t| t.elapsed())) {
            return Next::Go;
        }
        let keys: Vec<AttemptKey> = self
            .live
            .keys()
            .filter(|k| !self.busy(k))
            .filter(|k| !live_loop || super::watch::takes_pass(watched, self.dirty.contains(*k)))
            .cloned()
            .collect();
        if keys.is_empty() {
            return Next::Go;
        }
        for k in &keys {
            self.dirty.remove(k);
        }
        #[cfg(test)]
        super::count_pass(&self.cfg.root);
        if live_loop && !watched {
            self.last_pump = Some(super::Instant::now());
        }
        let ins: Vec<PumpIn> = keys
            .into_iter()
            .filter_map(|key| {
                let unit_watched = self.watch.as_ref().is_some_and(|w| w.has_unit(&key));
                // the 2 s look stays only where nothing watches: the loop has no folder watch (or no live loop at all);
                // with the watches, a unit is asked after when its own word came, or when none is watched for it (the
                // folder's change is then the only word, as for an attempt on a platform with no cgroup)
                let unit_dirty = self.unit_dirty.remove(&key);
                let check_unit =
                    super::wait::unit_look(watched, unit_watched, unit_dirty, check_unit);
                let l = self.live.get_mut(&key)?;
                Some(PumpIn {
                    dir: l.dir.clone(),
                    meta: l.meta.clone(),
                    offset: l.pump,
                    acked: l.acked,
                    stamps: std::mem::take(&mut l.stamps),
                    tests: std::mem::take(&mut l.tests),
                    check_unit,
                    unit_watched,
                    look_failed: l.look_failed,
                    shed: l.control.killed,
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
                    .map(|p| ctx.pump_one(b, p))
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
        let (mut finished, mut ended) = (vec![], vec![]);
        for o in outs {
            let Some(l) = self.live.get_mut(&o.key).filter(|l| l.meta.r == o.r) else {
                continue;
            };
            l.tests = o.tests;
            l.stamps = o.stamps;
            l.look_failed = o.look_failed;
            // the unit's folder is known now: its `cgroup.events` is the word that it ended. The unit may have ended
            // before the watch, so one look follows the watch.
            if let (Some(cg), Some(w)) = (&o.cgroup, self.watch.as_mut())
                && !w.has_unit(&o.key)
            {
                match w.add_unit(o.key.clone(), &cg.join("cgroup.events")) {
                    Ok(()) => {
                        self.unit_dirty.insert(o.key.clone());
                        self.dirty.insert(o.key.clone());
                    }
                    Err(e) => annall::eline!(
                        "sleipnir serve: no watch of {}'s unit ({e}): its end is read at its folder's changes",
                        o.key.0
                    ),
                }
            }
            // what this pass left to do is its own word that a pass is owed (no file need change): log past the chunk
            // cap now; a test frame or a key waiting for the job's helper at the next second
            if o.more {
                self.dirty.insert(o.key.clone());
            }
            if o.pending || !l.keys.is_empty() {
                self.retest.entry(o.key.clone()).or_insert_with(|| {
                    stund::Deadline::after(super::Instant::now(), testfeed::EVERY)
                });
            }
            if o.ended {
                // the job read its slot for the last time: the slot may move
                l.slot_held = None;
                if !l.ended() {
                    ended.push(o.key.clone());
                }
            }
            if l.pump != o.from {
                continue;
            }
            l.pump = o.offset;
            // the pass moved the offset itself: that is not a change for the next pass to read (the hub's attach is)
            l.seen.0 = l.pump;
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
        // an end the pass read is the record's step (a cancelling attempt ends with the cause it was cancelled with)
        for key in ended {
            let end = forseti::attempt::Event::Ended {
                at: super::now_s(),
                cause: forseti::attempt::Cause::Finished,
            };
            if self.attempt_step(&key, end) == Next::Stop {
                return Next::Stop;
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
        if self.busy(&key) || self.ending.contains_key(&key) {
            return Next::Go;
        }
        let Some(l) = self.live.get_mut(&key) else {
            return Next::Go;
        };
        let (dir, meta) = (l.dir.clone(), l.meta.clone());
        // the lent pool folders go with the call, and come back to the attempt when the call never ran (its class was
        // full): they are taken inside the call, so a refused call has not dropped them
        let lent = std::sync::Arc::new(std::sync::Mutex::new(l.pool.take()));
        let (take, back) = (lent.clone(), lent);
        let ctx = self.ctx();
        let k = key.clone();
        // an artifact's commit may take minutes: it waits on its own class, never in front of another job's end
        let class = end_class(meta.spec.derived.build.is_some());
        self.call(
            class,
            "commit",
            Some(key),
            move |b| {
                let pool = saman::lock(&take).take();
                ctx.commit(b, &dir, &meta, pool)
            },
            move |s, b, done| match done {
                Ok(c) => s.committed(b, k, c),
                Err(e) => s.end_refused(&back, &k, &e),
            },
        )
    }

    /// The end's call of attempt K gave no answer (E: its class was full, or it failed). The pool folders the call did
    /// not take (LENT still holds them: its work never ran) go back to the attempt, so its next end releases them; ones
    /// the call took are its own.
    pub(super) fn end_refused(
        &mut self,
        lent: &std::sync::Mutex<Option<PoolLent>>,
        k: &AttemptKey,
        e: &villa::Error,
    ) -> Next {
        if let Some(p) = saman::lock(lent).take()
            && let Some(l) = self.live.get_mut(k)
        {
            l.pool = Some(p);
        }
        self.end_failed(k, e)
    }

    /// The attempt's artifact is in the store: the hub hears it now (its consumers leave `Held` on it), then the books
    /// are settled on the class ([`Ctx::finish`]), which the hub does not wait for.
    fn committed(&mut self, _b: &saman::Blocking, key: AttemptKey, c: Committed) -> Next {
        let Some(l) = self.live.get(&key) else {
            return Next::Go;
        };
        let (dir, meta) = (l.dir.clone(), l.meta.clone());
        // a job in the jobserver returns the parallelism it had (the pool's tokens, its most compilers, its `{jobs}`)
        let parallel = l
            .meta
            .spec
            .derived
            .jobserver
            .then(|| l.parallel.report(l.meta.jobs));
        if let Some(f) = &c.committed
            && self.send(f) == Next::Stop
        {
            return Next::Stop;
        }
        let ctx = self.ctx();
        let k = key.clone();
        let Committed { result, pruned, .. } = c;
        self.call(
            &calls::END,
            "finish",
            Some(key),
            move |b| ctx.finish(b, &dir, &meta, (result, parallel), pruned),
            move |s, b, done| match done {
                Ok(f) => s.finished(b, &k, f),
                Err(e) => s.end_failed(&k, &e),
            },
        )
    }

    /// An end that failed: the next pump finds it at its end again and tries once more, in a second (a pass of its own
    /// at once would try again for as long as it fails).
    ///
    /// Bounded: the [`platform::Platform::end_tries`]th failure gives the attempt up (`Closed{Swept}`, no longer live): an end that cannot
    /// be made is not tried for ever.
    pub(super) fn end_failed(&mut self, k: &AttemptKey, e: &villa::Error) -> Next {
        annall::eline!("sleipnir serve: {}'s end: {e}", k.0);
        // a call that its class refused for want of a thread never ran: that is no failure of the end, and an end is not
        // given up for it (the class has a place again as the calls before it end)
        if e.kind() == villa::Kind::Unavailable {
            self.retest
                .entry(k.clone())
                .or_insert_with(|| stund::Deadline::after(super::Instant::now(), testfeed::EVERY));
            return Next::Go;
        }
        let tries = self.end_tries.entry(k.clone()).or_insert(0);
        *tries += 1;
        let max = self.platform.end_tries();
        if *tries >= max {
            annall::eline!(
                "sleipnir serve: {}'s end failed {max} times: the attempt is given up",
                k.0
            );
            self.end_tries.remove(k);
            self.retest.remove(k);
            let next = self.attempt_step(
                k,
                forseti::attempt::Event::Close(forseti::attempt::Release::Swept),
            );
            self.forget(k);
            return next;
        }
        self.retest
            .entry(k.clone())
            .or_insert_with(|| stund::Deadline::after(super::Instant::now(), testfeed::EVERY));
        Next::Go
    }

    /// An end that went well with nothing to give back, for a test of the failure count.
    #[cfg(test)]
    pub(super) fn end_done_for_test(&mut self, b: &saman::Blocking, key: &AttemptKey) -> Next {
        let f = Finished {
            result: serde_json::json!({}),
            returned: vec![],
        };
        self.finished(b, key, f)
    }

    /// An end that went well with ROWS result rows, for a test of the link's queue.
    #[cfg(test)]
    pub(super) fn end_with_rows_for_test(
        &mut self,
        b: &saman::Blocking,
        key: &AttemptKey,
        rows: usize,
    ) -> Next {
        let rows: Vec<serde_json::Value> = (0..rows)
            .map(|i| serde_json::json!({"name": format!("t{i}"), "verdict": "pass"}))
            .collect();
        let f = Finished {
            result: serde_json::json!({ "rows": rows }),
            returned: vec![],
        };
        self.finished(b, key, f)
    }

    /// An end that gives back CHUNKS chunks of returned outputs, for a test of the link's queue.
    #[cfg(test)]
    pub(super) fn end_returning_for_test(
        &mut self,
        b: &saman::Blocking,
        key: &AttemptKey,
        chunks: usize,
    ) -> Next {
        let f = Finished {
            result: serde_json::json!({}),
            returned: vec![Returned {
                what: "outputs",
                bytes: vec![7u8; chunks * MAX_CHUNK],
                left: vec![],
                kept: false,
            }],
        };
        self.finished(b, key, f)
    }

    /// The ends that wait for the link's writer (a test reads how many).
    #[cfg(test)]
    pub(super) fn endings_left_for_test(&self) -> usize {
        self.ending.len()
    }

    /// The rows of the ends that wait for the link's writer go on while the queue is under its mark, and an end whose rows
    /// all went gives its `finished`. A producer of many frames waits for the writer's event ([`super::Event::Drained`]),
    /// as the log pump does: the queue's frames are not for one end to fill (proof run ipf7: 10,137 rows in one loop turn
    /// ended the link with "the link's write queue is full").
    pub(super) fn ending_step(&mut self, b: &saman::Blocking) -> Next {
        let keys: Vec<AttemptKey> = self.ending.keys().cloned().collect();
        for key in keys {
            loop {
                if self.backlog.as_ref().is_some_and(|q| q.above_mark()) {
                    return Next::Go;
                }
                let Some(frame) = self.ending.get_mut(&key).and_then(|e| e.rows.pop_front()) else {
                    break;
                };
                if self.send(&frame) == Next::Stop {
                    return Next::Stop;
                }
            }
            let Some(e) = self.ending.remove(&key) else {
                continue;
            };
            if self.end_tail(b, &key, e) == Next::Stop {
                return Next::Stop;
            }
        }
        Next::Go
    }

    /// A look of the settle (docs/develop/sleipnir.md, "The settle scheduler"): the walks the released pool folders owe
    /// (the write bits of their files) and the scheduler's facts of the folders, one call on the settle class, never in a
    /// job's release time (P6 step A: the result goes first). Its end runs the scheduler, whose merges are calls of their
    /// own ([`Serve::merges_looked`]). A look asked while one runs is owed (`settle_due`): the one in flight took its facts
    /// before, and its end starts the owed one. After its walks it reads the folders that refusals named: each that a job can
    /// use now is said to the hub by `outputs-free` ([`Serve::folders_free`]).
    pub(super) fn settle_folders(&mut self, _b: &saman::Blocking) -> Next {
        if self.running("settle") {
            self.settle_due = true;
            return Next::Go;
        }
        self.settle_due = false;
        let ctx = self.ctx();
        let running = self.merges.running();
        let named = self.folder_waits.named();
        self.call(
            &calls::SETTLE,
            "settle",
            None,
            move |b| ctx.settle_look(b, &running, named),
            |s, b, done| s.settled(b, done),
        )
    }

    /// A look's end DONE (its walks and facts, or its class's refusal). A refused look is owed again and waits for a
    /// call's end (`settle_refused`), so it is never lost. After `outputs-free`, the files of the finished layers go
    /// ([`Serve::remove_gone`]): the folders are free before any of them is deleted.
    pub(super) fn settled(
        &mut self,
        b: &saman::Blocking,
        done: villa::Result<super::merges::Look>,
    ) -> Next {
        let mut look = match done {
            Ok(look) => look,
            Err(e) => {
                annall::eline!("sleipnir serve: the settle is owed again: {e}");
                self.settle_due = true;
                self.settle_refused = true;
                return Next::Go;
            }
        };
        let free = std::mem::take(&mut look.free);
        // the layer of a job that runs is held by its lease, whose end owes a look by itself; a lock whose start still runs is
        // in no attempt yet, so it gets a waiter, and that costs one look more at the job's end
        let leased: Vec<PathBuf> = self
            .live
            .values()
            .filter_map(|l| l.pool.as_ref())
            .flat_map(|p| p.leases.iter().map(crate::sync::outputs::Lease::hold_path))
            .collect();
        self.merges.errors_in(&mut look);
        // the first look that met no file error ends the deadline of the ones before it; a waiter below that cannot start sets
        // it again, so the clear comes first
        let failed = |(_, why): &(String, Left)| matches!(why, Left::Failed(_));
        if !look.left.iter().any(failed) {
            self.look_again = None;
        }
        for (_, why) in &look.left {
            match why {
                Left::Held(lock) if leased.contains(lock) => {}
                Left::Held(lock) => self.wait_output(lock.clone()),
                // the call that this runner makes for it owes the next look at its end
                Left::Change => {}
                Left::Failed(_) => self.look_later(),
            }
        }
        for (phase, id, secs) in &look.walks {
            annall::eline!("sleipnir serve: {phase}: {id} took {secs:.1} s");
        }
        // the scheduler's step on this look's facts: its merges start as calls of their own
        if self.merges_looked(look) == Next::Stop {
            return Next::Stop;
        }
        // the hub gives back the jobs refused for one of these folders: they are offered again now
        if self.folders_free(b, free) == Next::Stop {
            return Next::Stop;
        }
        // the private folders whose removal the guard's class refused are given to it again
        if self.private_owed_go() == Next::Stop {
            return Next::Stop;
        }
        self.remove_gone()
    }

    /// The files of what ended removed ([`Ctx::remove_gone`]), on the guard's class (the disk's one remover, at the idle I/O
    /// class). One at a time: one asked while it runs starts at its end. One that the class refused owes a look again, after
    /// a call's end, and that look asks for it. A scratch folder whose job ended and that its `job-exec` still holds gets a
    /// waiter: the end of that process owes the next look.
    fn remove_gone(&mut self) -> Next {
        if self.running("gone") {
            self.gone_again = true;
            return Next::Go;
        }
        self.gone_again = false;
        let ctx = self.ctx();
        self.call(
            &calls::GUARD,
            "gone",
            None,
            move |b| ctx.remove_gone(b),
            |s, _, done| {
                match done {
                    Ok((gone, held)) => {
                        if gone > 0 {
                            annall::eline!(
                                "sleipnir serve: outputs-gone: {gone} finished folders removed"
                            );
                        }
                        // the scratch of a job that runs is held by its lease, whose end owes a look by itself
                        let leased = |id: &str| {
                            s.live
                                .values()
                                .filter_map(|l| l.pool.as_ref())
                                .any(|p| p.leases.iter().any(|l| l.id == id))
                        };
                        let ended: Vec<String> =
                            held.into_iter().filter(|id| !leased(id)).collect();
                        for id in ended {
                            s.wait_output(crate::sync::outputs::hold_of(&s.cfg.root, &id));
                        }
                    }
                    Err(e) => {
                        annall::eline!("sleipnir serve: the finished folders wait: {e}");
                        s.settle_due = true;
                        s.settle_refused = true;
                    }
                }
                if s.gone_again {
                    return s.remove_gone();
                }
                Next::Go
            },
        )
    }

    /// Attempt KEY's end F: the hub hears what it gives back, its rows and `finished`. The rows go as the writer takes
    /// them ([`Serve::ending_step`]); `finished` follows the last.
    fn finished(&mut self, b: &saman::Blocking, key: &AttemptKey, f: Finished) -> Next {
        let Some(l) = self.live.get(key) else {
            return Next::Go;
        };
        let r = l.meta.r.clone();
        // what it gives back goes before its rows, through the same queue: a chunk waits for the writer as a row does
        let mut queue = returned_frames(&r, f.returned);
        let result = f.result;
        let rows = result["rows"].as_array().cloned().unwrap_or_default();
        queue.extend(rows.into_iter().map(|row| Frame::Row {
            r: r.clone(),
            name: row["name"].as_str().unwrap_or_default().to_string(),
            verdict: row["verdict"].as_str().unwrap_or_default().to_string(),
        }));
        self.ending.insert(
            key.clone(),
            Ending {
                rows: queue,
                r,
                result,
            },
        );
        self.ending_step(b)
    }

    /// Attempt KEY's end E, its rows all sent: its outputs are given back and `finished` goes.
    fn end_tail(&mut self, b: &saman::Blocking, key: &AttemptKey, e: Ending) -> Next {
        let Ending { r, result, .. } = e;
        // its outputs are given back: its result is kept for the hub (an attempt the hub dropped has none to keep and is
        // closed), and once that record is on the disk it is no longer live here and `finished` goes
        let k = key.clone();
        self.attempt_step_then(b, key, forseti::attempt::Event::Given, move |s, b| {
            s.end_told(b, &k, r, result)
        })
    }

    /// Attempt KEY's record says its end ([`Serve::end_tail`]): it is no longer live here, `finished` goes with R and
    /// RESULT, and what an end sets off runs (a cleanup, the owed walks, a disk event, a `ready`).
    fn end_told(
        &mut self,
        b: &saman::Blocking,
        key: &AttemptKey,
        r: JobRef,
        mut result: serde_json::Value,
    ) -> Next {
        self.forget(key);
        self.end_tries.remove(key);
        self.ends += 1;
        if self.send(&Frame::Finished {
            r,
            result: std::mem::take(&mut result),
        }) == Next::Stop
        {
            return Next::Stop;
        }
        self.cleanup(b);
        // the folders it released are owed their walk: it runs now, after the result went and the slot is free
        if self.settle_folders(b) == Next::Stop {
            return Next::Stop;
        }
        // a job's end is a disk event: a pass when a budget is over or the disk is low
        if self.disk_event() == Next::Stop {
            return Next::Stop;
        }
        self.ready(b)
    }
}

/// What attempt R gives back, in `returned` frames of at most a chunk each; a part over its limit is only named. The
/// frames wait in the end's queue ([`Ending`]), so they go as the link's writer takes them.
fn returned_frames(r: &JobRef, parts: Vec<Returned>) -> std::collections::VecDeque<Frame> {
    let mut frames = std::collections::VecDeque::new();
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
            frames.push_back(Frame::Returned {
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
            });
            if p.kept || end >= p.bytes.len() {
                break;
            }
            offset = end;
        }
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// [D] (proof run 10i: `serve` with one job woke 40k times a second) The loop runs `tick` after every event and a pump
    /// pass's end is an event, so a pass that may start at once after the last one makes a loop that never rests. A pass
    /// starts when none has run, or a `TICK` after the last one started, never sooner.
    #[test]
    fn a_pump_pass_starts_once_a_tick_at_most() {
        assert!(pump_due(None));
        assert!(!pump_due(Some(Duration::ZERO)));
        assert!(!pump_due(Some(
            super::super::TICK - Duration::from_millis(1)
        )));
        assert!(pump_due(Some(super::super::TICK)));
        assert!(pump_due(Some(Duration::from_secs(5))));
    }
}
