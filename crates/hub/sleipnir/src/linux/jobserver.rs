//! The machine's jobserver (Task 10a): one GNU make fifo that every job taking part builds with.
//!
//! The pool holds [`forseti::jobserver::tokens`] tokens, recomputed on every admission tick. A rise writes tokens into
//! the fifo; a fall takes tokens back only as the jobs return them, never by killing work. A job gets the fifo
//! bind-mounted and `MAKEFLAGS`/`CARGO_MAKEFLAGS` naming it ([`FLAGS`]); cargo, rustc's codegen and `make` take a token
//! for every process they start beyond their first. The fifo is the `fifo:` form of `--jobserver-auth`.

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};

/// The fifo's name in the pool's folder.
pub const FIFO: &str = "pool";

/// The file beside the fifo that holds how many tokens exist, for a `serve` started again while jobs hold some.
pub const TOTAL: &str = "pool.total";

/// Where a job sees the fifo.
pub const INSIDE: &str = "/jobserver";

/// What `MAKEFLAGS` and `CARGO_MAKEFLAGS` hold in a job that takes part.
pub const FLAGS: &str = "--jobserver-auth=fifo:/jobserver";

/// The pool: the fifo and how many tokens exist (in it, or held by the jobs that took them).
pub struct Pool {
    path: PathBuf,
    fd: OwnedFd,
    total: u32,
    target: u32,
}

fn io(what: &str, e: rustix::io::Errno) -> villa::Error {
    villa::Error::io(format!("the jobserver: {what}: {e}"))
}

/// A fifo at PATH, mode 0600. rustix has no `mknodat` on Apple systems, so there it is `mkfifo(2)`.
#[cfg(not(target_vendor = "apple"))]
fn make_fifo(_b: &saman::Blocking, path: &Path) -> Result<(), rustix::io::Errno> {
    use rustix::fs::{CWD, FileType};
    rustix::fs::mknodat(CWD, path, FileType::Fifo, Mode::from_raw_mode(0o600), 0)
}

#[cfg(target_vendor = "apple")]
fn make_fifo(_b: &saman::Blocking, path: &Path) -> Result<(), rustix::io::Errno> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| rustix::io::Errno::INVAL)?;
    // SAFETY: C is a NUL-terminated path that lives through the call; mkfifo(2) reads it and nothing else.
    if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } == 0 {
        Ok(())
    } else {
        Err(rustix::io::Errno::from_raw_os_error(
            std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
        ))
    }
}

impl Pool {
    /// The pool in DIR (made if need be): its fifo, emptied of tokens a `serve` before left. With ALIVE (jobs of a
    /// `serve` before still run and may hold its tokens) it counts the tokens that `serve` recorded as existing less
    /// those it found in the fifo: the ones those jobs still hold, which come back as they return them. Without, none.
    pub fn open(b: &saman::Blocking, dir: &Path, alive: bool) -> villa::Result<Pool> {
        eitri::fs::create_dir_all(b, dir).map_err(|e| {
            villa::Error::io(format!("the jobserver: {}: {e}", dir.display())).with_source(e)
        })?;
        let path = dir.join(FIFO);
        match make_fifo(b, &path) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => {}
            Err(e) => return Err(io("make its fifo", e)),
        }
        // read and write at once, so the fifo is never closed under the jobs, and a read never blocks
        let fd = rustix::fs::open(
            &path,
            OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| io("open its fifo", e))?;
        let recorded = alive
            .then(|| {
                eitri::read_string(b, std::path::Path::new(&dir.join(TOTAL)), eitri::SMALL_FILE)
                    .ok()
            })
            .flatten()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let mut pool = Pool {
            path,
            fd,
            total: 0,
            target: 0,
        };
        let mut drained = 0u32;
        while pool.take_one()? {
            drained += 1;
        }
        pool.total = recorded.saturating_sub(drained);
        pool.record(b);
        Ok(pool)
    }

    /// The tokens that exist, written beside the fifo for the next `serve`'s [`Pool::open`].
    fn record(&self, b: &saman::Blocking) {
        let at = self.path.with_file_name(TOTAL);
        if let Err(e) = eitri::replace_file(
            b,
            std::path::Path::new(&at),
            AsRef::<[u8]>::as_ref(&self.total.to_string()),
        ) {
            annall::eline!("sleipnir serve: the jobserver: {}: {e}", at.display());
        }
    }

    /// The fifo's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The tokens that exist: in the fifo, or taken by a job that has not returned them.
    pub fn total(&self) -> u32 {
        self.total
    }

    /// The pool should hold N tokens: settles at once as far as it can ([`Pool::settle`]).
    pub fn set_target(&mut self, b: &saman::Blocking, n: u32) -> villa::Result<u32> {
        self.target = n;
        self.settle(b)
    }

    /// Moves the pool towards its target: writes tokens for a rise; for a fall reads out the tokens that are in the
    /// fifo now, and leaves the rest owed until their jobs return them (the next call). The tokens that exist after.
    pub fn settle(&mut self, b: &saman::Blocking) -> villa::Result<u32> {
        let before = self.total;
        let out = self.settle_fifo();
        if self.total != before {
            self.record(b);
        }
        out
    }

    fn settle_fifo(&mut self) -> villa::Result<u32> {
        while self.total < self.target {
            match rustix::io::write(&self.fd, b"+") {
                Ok(1) => self.total += 1,
                Ok(_) | Err(rustix::io::Errno::AGAIN) => break,
                Err(e) => return Err(io("write a token", e)),
            }
        }
        // a fall: only the tokens in the fifo now can be taken back; the rest are owed until their jobs return them
        while self.total > self.target && self.take_one()? {
            self.total -= 1;
        }
        Ok(self.total)
    }

    /// The shared POOL should hold N tokens ([`Pool::set_target`]), one size at a time: every user of POOL takes TURN
    /// first. The pool is taken out of its lock, sized with no lock held (the size writes the count file), and put
    /// back, on the error path too. The tokens that exist after.
    pub fn set_target_shared(
        b: &saman::Blocking,
        turn: &saman::Serial,
        pool: &std::sync::Mutex<Option<Pool>>,
        n: u32,
    ) -> villa::Result<u32> {
        let _turn = turn.enter(b);
        let taken = saman::lock(pool).take();
        let Some(mut p) = taken else {
            return Err(villa::Error::internal(
                "the jobserver: its pool was not in its place: a user sized it without the pool's turn",
            ));
        };
        let out = p.set_target(b, n);
        *saman::lock(pool) = Some(p);
        out
    }

    fn take_one(&mut self) -> villa::Result<bool> {
        let mut b = [0u8; 1];
        match rustix::io::read(&self.fd, &mut b) {
            Ok(1) => Ok(true),
            Ok(_) => Ok(false),
            Err(rustix::io::Errno::AGAIN) => Ok(false),
            Err(e) => Err(io("read a token", e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A job's end of the fifo: takes tokens and returns them.
    struct Client(OwnedFd);

    impl Client {
        fn of(p: &Pool) -> Client {
            Client(
                rustix::fs::open(p.path(), OFlags::RDWR | OFlags::NONBLOCK, Mode::empty()).unwrap(),
            )
        }
        fn take(&self, n: usize) -> usize {
            (0..n)
                .filter(|_| rustix::io::read(&self.0, &mut [0u8; 1]) == Ok(1))
                .count()
        }
        fn give(&self, n: usize) {
            for _ in 0..n {
                assert_eq!(rustix::io::write(&self.0, b"+"), Ok(1));
            }
        }
    }

    /// [D] pure (a fifo in a folder) (Task 10a): a rise of the target is tokens in the fifo at once, which jobs take.
    #[test]
    fn a_rise_writes_tokens_a_job_can_take() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let mut pool = Pool::open(b, d.path(), false).unwrap();
            let job = Client::of(&pool);
            assert_eq!(job.take(1), 0, "an empty pool has none");
            assert_eq!(pool.set_target(b, 1).unwrap(), 1);
            assert_eq!(job.take(5), 1);
            assert_eq!(pool.set_target(b, 4).unwrap(), 4);
            assert_eq!(
                job.take(5),
                3,
                "the three the rise added; the first is still out"
            );
        })
        .unwrap();
    }

    /// [D] pure (a fifo in a folder) (Task 10a): a fall takes back the tokens that are in the fifo, never one a job
    /// holds; the rest is owed, and comes back as the jobs return it.
    #[test]
    fn a_fall_takes_tokens_back_only_as_they_return() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let mut pool = Pool::open(b, d.path(), false).unwrap();
            pool.set_target(b, 4).unwrap();
            let job = Client::of(&pool);
            assert_eq!(job.take(2), 2, "two jobs hold a token each");
            // the pool should hold 1: the two in the fifo go at once, the two held stay out
            assert_eq!(pool.set_target(b, 1).unwrap(), 2);
            assert_eq!(job.take(1), 0, "nothing is left in the fifo to take");
            // one returns: the pool reads it out (one more is still owed no longer: 2 − 1 = 1 = the target)
            job.give(1);
            assert_eq!(pool.settle(b).unwrap(), 1);
            // the other returns: it stays in the fifo for the next job, the pool is at its target
            job.give(1);
            assert_eq!(pool.settle(b).unwrap(), 1);
            assert_eq!(job.take(2), 1, "the returned token is the pool's one");
            // a pool opened again, with no job of the `serve` before alive, never counts what it left in the fifo
            job.give(3);
            let again = Pool::open(b, d.path(), false).unwrap();
            assert_eq!(again.total(), 0);
            assert_eq!(job.take(1), 0, "emptied");
        })
        .unwrap();
    }

    /// [D] pure (a fifo in a folder): two sizes of the shared pool at the same time both land, one after the other. The
    /// last one leaves the pool at its target, with that many tokens in the fifo and in the count file; neither finds
    /// the pool gone. The test holds the pool's lock while it starts both threads, so both meet at the pool when it
    /// lets go; it does that for several rounds. Mutations it catches: the turn left out of `set_target_shared` (the
    /// second size finds the pool taken out and fails), and the put-back left out (the pool is gone after the first).
    #[test]
    fn two_sizes_at_once_both_land_and_the_last_target_holds() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let pool = std::sync::Arc::new(std::sync::Mutex::new(Some(
                Pool::open(b, d.path(), false).unwrap(),
            )));
            let turn = std::sync::Arc::new(saman::Serial::new());
            let job = Client::of(saman::lock(&pool).as_ref().unwrap());
            for round in 0..16u32 {
                let gate = saman::lock(&pool);
                let sizes: Vec<_> = [2 + round % 3, 5 + round % 4]
                    .into_iter()
                    .map(|n| {
                        let (pool, turn) = (pool.clone(), turn.clone());
                        saman::spawn_thread("jobserver-size", move |b| {
                            Pool::set_target_shared(b, &turn, &pool, n)
                        })
                        .unwrap()
                    })
                    .collect();
                drop(gate);
                for h in sizes {
                    assert!(
                        saman::join(b, h).unwrap().is_ok(),
                        "round {round}: a size was lost"
                    );
                }
                let (target, total) = {
                    let g = saman::lock(&pool);
                    let p = g.as_ref().expect("the pool is back in its place");
                    (p.target, p.total())
                };
                assert!(
                    [2 + round % 3, 5 + round % 4].contains(&target),
                    "round {round}: the target is one of the two sizes"
                );
                assert_eq!(total, target, "round {round}: no job holds a token");
                let recorded =
                    eitri::read_string(b, &d.path().join(TOTAL), eitri::SMALL_FILE).unwrap();
                assert_eq!(
                    recorded.trim(),
                    total.to_string(),
                    "round {round}: the count file"
                );
                let n = job.take(64);
                assert_eq!(n, total as usize, "round {round}: the fifo holds the total");
                // the tokens go back, so the next round starts from this total
                job.give(n);
            }
        })
        .unwrap();
    }

    /// [D] pure (a fifo in a folder) (runners batch 2): a `serve` restarted while its jobs run keeps counting the tokens
    /// they hold, so the pool never grows past its target when they return them.
    #[test]
    fn the_pool_survives_a_serve_restart_while_jobs_hold_tokens() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let mut pool = Pool::open(b, d.path(), false).unwrap();
            pool.set_target(b, 4).unwrap();
            let job = Client::of(&pool);
            assert_eq!(job.take(3), 3, "the jobs hold three, one is in the fifo");
            drop(pool);
            // `serve` again, its jobs still running: the one in the fifo is drained, the three held are still counted
            let mut again = Pool::open(b, d.path(), true).unwrap();
            assert_eq!(again.total(), 3, "the tokens the jobs hold");
            assert_eq!(again.set_target(b, 4).unwrap(), 4);
            assert_eq!(job.take(5), 1, "one new token, not four");
            // the jobs return all four: the pool is over its target by none, the fifo holds four
            job.give(4);
            assert_eq!(again.settle(b).unwrap(), 4);
            assert_eq!(job.take(9), 4, "never more than the target");
        })
        .unwrap();
    }
}
