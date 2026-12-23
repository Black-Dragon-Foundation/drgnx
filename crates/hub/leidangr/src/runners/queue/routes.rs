//! The log route table: where a runner's log frames go, answered without the queue's owner (owner-thread design, "State
//! ownership"). A runner's read loop writes the hub's copy of a log for every `log` frame; it must never wait behind a
//! tick, so it reads this table, never the queue's state.
//!
//! The owner is the one writer. It writes a job's rows when it places an attempt (before the `offer` frame that leads to
//! the `start`, so no log comes before its route), in the same message that changes which attempt is current (the older
//! attempts are `late` from then on), and when the attempt protocol forgets the job. A row is the answer
//! [`attempts::Core::frame_ok`] gives, kept with whether the job keeps keys, so a keyed job's log goes through its
//! redactor.

use super::super::link::{Appended, append_timed, note_time};
use super::*;

/// What one attempt's route says.
#[derive(Clone)]
pub(super) struct Entry {
    nonce: Nonce,
    /// The attempt is not its job's current one: its log is `log.N`.
    pub(super) late: bool,
    /// The job keeps keys: its log goes through the attempt's redactor.
    pub(super) keyed: bool,
}

/// The routes of every attempt the hub placed, by runner, job and attempt.
#[derive(Default)]
pub(super) struct Routes {
    by: Mutex<HashMap<(String, String, u32), Entry>>,
}

impl Routes {
    /// JOB's rows as the attempt protocol ATTEMPTS has them now: every attempt of the job, `late` unless it is the
    /// current one; none when the protocol holds no attempt of it. KEYED: the job keeps keys.
    pub(super) fn set_job(&self, attempts: &attempts::Core, job: &str, keyed: bool) {
        let current = attempts.current(job).map(|(n, _)| n);
        let mut by = saman::lock(&self.by);
        by.retain(|(_, j, _), _| j != job);
        for (n, a) in attempts.of(job) {
            by.insert(
                (a.runner.clone(), job.to_string(), n),
                Entry {
                    nonce: a.nonce,
                    late: current != Some(n),
                    keyed,
                },
            );
        }
    }

    /// Only the rows of JOBS stay: the restart story's attempts are the table's whole truth.
    pub(super) fn keep_jobs(&self, jobs: &BTreeSet<String>) {
        saman::lock(&self.by).retain(|(_, j, _), _| jobs.contains(j));
    }

    /// How many rows the table holds.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        saman::lock(&self.by).len()
    }

    /// A row for JOB's attempt N on RUNNER, as a stale one a test leaves.
    #[cfg(test)]
    pub(super) fn add_row(&self, runner: &str, job: &str, n: u32, nonce: Nonce) {
        saman::lock(&self.by).insert(
            (runner.to_string(), job.to_string(), n),
            Entry {
                nonce,
                late: false,
                keyed: false,
            },
        );
    }

    /// A row for the keyed JOB's current attempt N on RUNNER: its log goes through a redactor.
    #[cfg(test)]
    pub(super) fn add_keyed_row(&self, runner: &str, job: &str, n: u32, nonce: Nonce) {
        saman::lock(&self.by).insert(
            (runner.to_string(), job.to_string(), n),
            Entry {
                nonce,
                late: false,
                keyed: true,
            },
        );
    }

    /// The route of R's frames from RUNNER: none when the hub never gave RUNNER that attempt with that nonce.
    pub(super) fn find(&self, runner: &str, r: &JobRef) -> Option<Entry> {
        let by = saman::lock(&self.by);
        by.get(&(runner.to_string(), r.job.clone(), r.attempt))
            .filter(|e| e.nonce == r.nonce)
            .cloned()
    }
}

impl Core {
    /// JOB's attempts changed (placed, restored, forgotten): its routes follow, in the same message. The job may have
    /// ended while a late attempt of it runs on: its record still says whether that attempt's log holds keys. With no
    /// record (pruned) nobody knows, so its log may hold them.
    pub(super) fn refresh_routes(&self, job: &str) {
        let record = self.store.get(job);
        let keyed = record.is_none_or(|j| !j.place.keys.is_empty());
        self.routes.set_job(&self.attempts, job, keyed);
    }
}

impl Queue {
    /// Attempt R's redactor, over every key of its job the hub holds; its log is taken in from where the hub's copy
    /// ends (FROM_COPY), or from the start (a new attempt). Where it starts; none, and no redactor, for a job with no
    /// record: nobody knows its keys, so nothing can be masked.
    pub(super) fn new_redactor(
        &self,
        b: &saman::Blocking,
        st: &Core,
        r: &JobRef,
        from_copy: bool,
    ) -> Option<u64> {
        // from the record, which outlives the job's end: a late attempt's log has the keys too
        let names = st.store.get(&r.job)?.place.keys;
        let values: Vec<secrecy::SecretString> =
            names.iter().filter_map(|n| self.keys.value(n)).collect();
        let late = st
            .attempts
            .current(&r.job)
            .is_some_and(|(n, _)| n != r.attempt);
        let consumed = if from_copy {
            eitri::fs::metadata(b, log_file(&self.exec_root, r, late)).map_or(0, |m| m.len())
        } else {
            0
        };
        self.redactors().insert(
            (r.job.clone(), r.attempt),
            Redacting {
                r: Redactor::new(&values),
                consumed,
            },
        );
        Some(consumed)
    }
}

/// The queue's [`Route`]: a frame counts only for an attempt placed on that runner with that nonce.
pub(super) struct QRoute(pub(super) Weak<Queue>);

/// Where attempt R's log goes (its folder made), when the route says LATE.
fn path_of(b: &saman::Blocking, q: &Queue, r: &JobRef, late: bool) -> Option<PathBuf> {
    let path = log_file(&q.exec_root, r, late);
    if let Some(dir) = path.parent()
        && let Err(e) = eitri::fs::create_dir_all(b, dir)
    {
        tracing::warn!("runners: {}: {e}", dir.display());
        return None;
    }
    Some(path)
}

impl Route for QRoute {
    fn log_path(&self, b: &saman::Blocking, runner: &str, r: &JobRef) -> Option<PathBuf> {
        let q = self.0.upgrade()?;
        let route = q.routes.find(runner, r)?;
        path_of(b, &q, r, route.late)
    }

    /// A keyed job's log goes through its attempt's redactor: every key sent to it masked before the hub's copy holds
    /// it. One with no redactor (a hub restarted before its keys came back) keeps none of it.
    fn write_log(
        &self,
        b: &saman::Blocking,
        runner: &str,
        r: &JobRef,
        offset: u64,
        at_ms: u64,
        bytes: &[u8],
    ) -> Option<std::io::Result<Appended>> {
        let q = self.0.upgrade()?;
        let route = q.routes.find(runner, r)?;
        let path = path_of(b, &q, r, route.late)?;
        let appended = if route.keyed {
            self.write_keyed(
                b,
                runner,
                r,
                Chunk {
                    path: &path,
                    offset,
                    at_ms,
                    bytes,
                },
            )?
        } else {
            append_timed(b, &path, offset, at_ms, bytes)
        };
        // the connections that follow the job's current attempt hear what the copy gained (a late attempt's log is
        // another file nobody follows)
        if let Ok(a) = &appended
            && !route.late
            && a.to > a.from
        {
            q.feed.wrote(b, &r.job, r.attempt, &path, a.to, at_ms);
        }
        Some(appended)
    }
}

/// One log chunk for the copy at PATH: its BYTES at the runner's OFFSET, sent at AT_MS.
struct Chunk<'a> {
    path: &'a std::path::Path,
    offset: u64,
    at_ms: u64,
    bytes: &'a [u8],
}

impl QRoute {
    /// A keyed attempt's chunk C through its redactor into the copy; its time is noted as any chunk's.
    fn write_keyed(
        &self,
        b: &saman::Blocking,
        runner: &str,
        r: &JobRef,
        c: Chunk<'_>,
    ) -> Option<std::io::Result<Appended>> {
        let Chunk {
            path,
            offset,
            at_ms,
            bytes,
        } = c;
        let q = self.0.upgrade()?;
        let key = (r.job.clone(), r.attempt);
        // The redactor's offset and the copy's end go together: the redactor takes a chunk, the copy gets its output, and
        // no other chunk of the attempt falls between. The map is locked to take the redactor's step and to read its
        // offset, never across the file's.
        let _turn = q.redact_step.enter(b);
        let (out, upto) = {
            let mut red = saman::lock(&q.redact);
            let Some(rd) = red.get_mut(&key) else {
                tracing::info!(
                    "runners: {runner}: the log of keyed job {} attempt {} is not kept: its keys aren't back yet",
                    r.job,
                    r.attempt
                );
                return None;
            };
            if offset > rd.consumed {
                return Some(Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "a log chunk at {offset}, past the copy's end at {}",
                        rd.consumed
                    ),
                )));
            }
            let skip = (rd.consumed - offset) as usize;
            let out = (skip < bytes.len()).then(|| {
                rd.consumed += (bytes.len() - skip) as u64;
                rd.r.redact(&bytes[skip..])
            });
            (out, rd.consumed)
        };
        let before = eitri::fs::metadata(b, path).map_or(0, |m| m.len());
        if let Some(out) = out
            && let Err(e) = append_end(b, path, &out)
                .and_then(|()| note_time(b, path, before + out.len() as u64, at_ms))
        {
            return Some(Err(e));
        }
        // the copy's own offsets: a redacted log may be shorter or longer than the runner's
        let after = eitri::fs::metadata(b, path).map_or(before, |m| m.len());
        Some(Ok(Appended {
            from: before,
            to: after,
            upto,
        }))
    }
}
