//! The machine's jobserver (Task 10a): one GNU make fifo that every job taking part builds with.
//!
//! The pool holds the job's share of the controller's token total ([`forseti::alloc::share`]), recomputed on every
//! look. A rise writes tokens into
//! the fifo; a fall takes tokens back only as the jobs return them, never by killing work. A job gets the fifo
//! bind-mounted and `MAKEFLAGS`/`CARGO_MAKEFLAGS` naming it ([`FLAGS`]); cargo, rustc's codegen and `make` take a token
//! for every process they start beyond their first. The fifo is the `fifo:` form of `--jobserver-auth`.
//!
//! **One owner, no second ledger.** The pool's count lives in the `serve` that owns it, and the fifo's content is what
//! is free: a token a job holds is in neither. A `serve` started again knows nothing of the tokens its jobs hold (the
//! kernel drops a fifo's content when no process has it open, so no file could say which are held and which are lost):
//! it drains the fifo, counts none, and writes its own. A token a running job returns later is in the fifo beyond the
//! count; [`Pool::settle`] takes it as the pool's and trims the pool to its target, so the pool is over its target only
//! while those jobs run, never after they return.

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};

/// The fifo's name in the pool's folder.
pub const FIFO: &str = "pool";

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

/// The pool's fifo at PATH; one that is there stays.
#[cfg(target_os = "linux")]
fn make_fifo(_b: &saman::Blocking, path: &Path) -> villa::Result<()> {
    use rustix::fs::{CWD, FileType};
    match rustix::fs::mknodat(CWD, path, FileType::Fifo, Mode::from_raw_mode(0o600), 0) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => Ok(()),
        Err(e) => Err(io("make its fifo", e)),
    }
}

/// A job gets the fifo by a bind mount: no other system has the jobserver.
#[cfg(not(target_os = "linux"))]
fn make_fifo(_b: &saman::Blocking, _path: &Path) -> villa::Result<()> {
    Err(villa::Error::unavailable(
        "the jobserver runs only on Linux: a job gets its fifo by a bind mount",
    ))
}

impl Pool {
    /// The pool in DIR (made if need be): its fifo, emptied of the tokens a `serve` before left, with no token counted.
    pub fn open(b: &saman::Blocking, dir: &Path) -> villa::Result<Pool> {
        eitri::fs::create_dir_all(b, dir).map_err(|e| {
            villa::Error::io(format!("the jobserver: {}: {e}", dir.display())).with_source(e)
        })?;
        let path = dir.join(FIFO);
        make_fifo(b, &path)?;
        // read and write at once, so the fifo is never closed under the jobs, and a read never blocks
        let fd = rustix::fs::open(
            &path,
            OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| io("open its fifo", e))?;
        let mut pool = Pool {
            path,
            fd,
            total: 0,
            target: 0,
        };
        while pool.take_one()? {}
        Ok(pool)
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
    /// fifo now, and leaves the rest owed until their jobs return them (the next call). A token in the fifo beyond the
    /// count is one that a job of a `serve` before returned: it is the pool's, then trimmed with the rest. The tokens
    /// that exist after.
    pub fn settle(&mut self, _b: &saman::Blocking) -> villa::Result<u32> {
        self.settle_fifo()
    }

    fn settle_fifo(&mut self) -> villa::Result<u32> {
        // what is in the fifo exists, whatever the count says
        let free = rustix::io::ioctl_fionread(&self.fd).map_err(|e| io("count its tokens", e))?;
        self.total = self.total.max(u32::try_from(free).unwrap_or(u32::MAX));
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
        jobs_hold: bool,
    ) -> villa::Result<u32> {
        let _turn = turn.enter(b);
        let taken = saman::lock(pool).take();
        let Some(mut p) = taken else {
            return Err(villa::Error::internal(
                "the jobserver: its pool was not in its place: a user sized it without the pool's turn",
            ));
        };
        // no job that takes part is alive: a token that is not in the fifo is lost (a killed, timed-out or OOM-killed job
        // never returns its tokens), so the count is what the fifo holds, and the size writes the rest
        let out = if jobs_hold {
            p.set_target(b, n)
        } else {
            p.recount().and_then(|()| p.set_target(b, n))
        };
        *saman::lock(pool) = Some(p);
        out
    }

    /// The count is what the fifo holds now: for the moment when no job that takes part runs, so none holds a token.
    fn recount(&mut self) -> villa::Result<()> {
        let free = rustix::io::ioctl_fionread(&self.fd).map_err(|e| io("count its tokens", e))?;
        self.total = u32::try_from(free).unwrap_or(u32::MAX);
        Ok(())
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
            let mut pool = Pool::open(b, d.path()).unwrap();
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
            let mut pool = Pool::open(b, d.path()).unwrap();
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
            let again = Pool::open(b, d.path()).unwrap();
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
                Pool::open(b, d.path()).unwrap(),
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
                            Pool::set_target_shared(b, &turn, &pool, n, true)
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
                let n = job.take(64);
                assert_eq!(n, total as usize, "round {round}: the fifo holds the total");
                // the tokens go back, so the next round starts from this total
                job.give(n);
            }
        })
        .unwrap();
    }

    /// [D] pure (a fifo in a folder) (runners batch 2, the open row of Task 10a): a `serve` restarted while its jobs run
    /// counts none of the tokens they hold. It makes its own, and the tokens the jobs return later are taken as the pool's
    /// and trimmed, so the pool is over its target only while they hold them, never after.
    #[test]
    fn the_pool_survives_a_serve_restart_while_jobs_hold_tokens() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let mut pool = Pool::open(b, d.path()).unwrap();
            pool.set_target(b, 4).unwrap();
            let job = Client::of(&pool);
            assert_eq!(job.take(3), 3, "the jobs hold three, one is in the fifo");
            drop(pool);
            // `serve` again, its jobs still running: the one in the fifo is drained, none is counted
            let mut again = Pool::open(b, d.path()).unwrap();
            assert_eq!(again.total(), 0);
            assert_eq!(again.set_target(b, 4).unwrap(), 4);
            // the jobs return their three: the pool is over its target while they sit in the fifo, and at it after
            job.give(3);
            assert_eq!(again.settle(b).unwrap(), 4);
            assert_eq!(job.take(9), 4, "never more than the target");
        })
        .unwrap();
    }

    /// [D] pure (a fifo in a folder) (C2 of the concurrency audit) A job that is killed, or that ends by a time limit or
    /// an OOM kill, never returns the tokens it holds. While a job runs they are owed (it may return them); when no job
    /// that takes part runs, they are lost, and the pool counts only what the fifo holds, then writes the rest: the pool
    /// is at its target again, not smaller by each kill.
    #[test]
    fn tokens_a_killed_job_held_come_back_when_no_job_runs() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let turn = saman::Serial::new();
            let pool = std::sync::Mutex::new(Some(Pool::open(b, d.path()).unwrap()));
            let job = Client::of(saman::lock(&pool).as_ref().unwrap());
            assert_eq!(
                Pool::set_target_shared(b, &turn, &pool, 4, true).unwrap(),
                4
            );
            assert_eq!(job.take(4), 4, "the job holds all four, then is killed");
            // a job still runs: its tokens are owed, the pool does not write them again
            assert_eq!(
                Pool::set_target_shared(b, &turn, &pool, 4, true).unwrap(),
                4
            );
            assert_eq!(
                job.take(1),
                0,
                "nothing is in the fifo while the job may return its tokens"
            );
            // no job runs: what is not in the fifo is lost, and the pool writes it again
            assert_eq!(
                Pool::set_target_shared(b, &turn, &pool, 4, false).unwrap(),
                4
            );
            assert_eq!(job.take(9), 4, "the fifo holds the target again");
        })
        .unwrap();
    }

    /// [D] pure (a fifo in a folder): the tokens of a fifo that no process has open are gone with it, so a `serve`
    /// started again after that finds none and counts none, whatever an earlier one wrote.
    #[test]
    fn a_fifo_nobody_holds_open_loses_its_tokens_and_the_pool_counts_none() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let mut pool = Pool::open(b, d.path()).unwrap();
            pool.set_target(b, 4).unwrap();
            drop(pool);
            let mut again = Pool::open(b, d.path()).unwrap();
            assert_eq!(again.total(), 0);
            assert_eq!(again.set_target(b, 4).unwrap(), 4);
            let job = Client::of(&again);
            assert_eq!(job.take(9), 4, "four tokens, not eight");
        })
        .unwrap();
    }
}
