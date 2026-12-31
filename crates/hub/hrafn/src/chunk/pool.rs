//! The parse workers of the built-in grammars: one pool for the hub.
//!
//! - At most [`Launch::at_once`] processes are there at once, of all packs together. A caller past that waits.
//! - A worker at rest is used again for its pack. When the pool is full, a caller of another pack ends the one that
//!   rested longest and starts its own.
//! - [`Pool::rest`] ends every worker at rest, on a thread of its own. An index pass and a structural search call it
//!   when they end: no timer.
//! - The pool's drop ends them too.

use super::worker::{Fetched, FetchedPack, Killed, Launch};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

pub(crate) struct Pool {
    /// By the kind's number; none: its grammar did not load.
    packs: Vec<Option<Fetched>>,
    launch: Arc<dyn Launch>,
    killed: Killed,
    state: Mutex<State>,
    freed: Condvar,
}

#[derive(Default)]
struct State {
    /// The workers at rest with their kind, the one that rested longest first.
    idle: Vec<(usize, FetchedPack)>,
    /// The workers at rest and at work.
    live: usize,
}

/// A worker at work: it goes back to the pool when this drops, also when the request panicked.
struct Out<'a> {
    pool: &'a Pool,
    kind: usize,
    worker: Option<FetchedPack>,
}

impl Drop for Out<'_> {
    fn drop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let over = {
            let mut state = saman::lock(&self.pool.state);
            // the limit was lowered while it worked
            if state.live > self.pool.at_once() {
                state.live -= 1;
                Some(worker)
            } else {
                state.idle.push((self.kind, worker));
                None
            }
        };
        drop(over);
        self.pool.freed.notify_all();
    }
}

impl Pool {
    pub(super) fn new(packs: Vec<Option<Fetched>>, launch: Arc<dyn Launch>) -> Pool {
        Pool {
            packs,
            launch,
            killed: Killed::default(),
            state: Mutex::default(),
            freed: Condvar::new(),
        }
    }

    pub(super) fn at_once(&self) -> usize {
        self.launch.at_once().max(1)
    }

    /// STEP on a worker of the pack of KIND; none when that pack has no grammar.
    pub(crate) fn with<T>(
        &self,
        _b: &saman::Blocking,
        kind: usize,
        step: impl FnOnce(&FetchedPack) -> T,
    ) -> Option<T> {
        let pack = self.packs.get(kind)?.as_ref()?;
        let mut state = saman::lock(&self.state);
        let (found, ended) = loop {
            if let Some(at) = state.idle.iter().rposition(|(k, _)| *k == kind) {
                break (Some(state.idle.remove(at).1), None);
            }
            if state.live < self.at_once() {
                state.live += 1;
                break (None, None);
            }
            if !state.idle.is_empty() {
                break (None, Some(state.idle.remove(0).1));
            }
            state = self
                .freed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        };
        drop(state);
        // ended before the new one starts: never one process more than the limit
        drop(ended);
        let worker = found.unwrap_or_else(|| {
            FetchedPack::new(pack.clone(), self.launch.clone()).per_file(self.killed.clone())
        });
        let out = Out {
            pool: self,
            kind,
            worker: Some(worker),
        };
        out.worker.as_ref().map(step)
    }

    /// Ends every worker at rest, and does not wait for it: what had work for them goes on at once, also when a
    /// worker hangs at its end. The launcher's kill forces that one.
    pub(crate) fn rest(&self) {
        let ended = {
            let mut state = saman::lock(&self.state);
            state.live -= state.idle.len();
            std::mem::take(&mut state.idle)
        };
        self.freed.notify_all();
        if ended.is_empty() {
            return;
        }
        // with no thread the closure drops here, and the workers end with it on this one
        if let Err(e) = saman::spawn_thread("hrafn-pool-end", move |_b| drop(ended)) {
            tracing::warn!("the parse workers ended on the caller's thread: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::worker::{
        Init, Reply, Request, Started, WorkerError, WorkerSpec, read_frame, write_frame,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A "worker" on two pipes that answers each file with no chunks and ends on a file that begins with `die`.
    #[derive(Default)]
    struct Stub {
        starts: AtomicUsize,
        ends: Arc<AtomicUsize>,
        most: AtomicUsize,
        at_once: usize,
        /// A worker's end waits for this: a test that holds it has a worker that hangs at its end.
        hang: Arc<Mutex<()>>,
    }

    impl Stub {
        fn running(&self) -> usize {
            self.starts.load(Ordering::SeqCst) - self.ends.load(Ordering::SeqCst)
        }
    }

    impl Launch for Stub {
        fn start(&self, _b: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            self.most.fetch_max(self.running(), Ordering::SeqCst);
            let (mut req_r, req_w) = std::io::pipe().map_err(|e| e.to_string())?;
            let (rep_r, mut rep_w) = std::io::pipe().map_err(|e| e.to_string())?;
            saman::spawn_thread("hrafn-pool-stub", move |_b| {
                let mut say = |r: &Reply| {
                    serde_json::to_vec(r).is_ok_and(|v| write_frame(&mut rep_w, &v).is_ok())
                };
                if read_frame(&mut req_r, usize::MAX).ok().flatten().is_none()
                    || !say(&Reply::Ready { abi: 15 })
                {
                    return;
                }
                while let Some(body) = read_frame(&mut req_r, usize::MAX).ok().flatten() {
                    let Ok(Request::Chunk { id, text, .. }) = serde_json::from_slice(&body) else {
                        return;
                    };
                    let done = Reply::Chunked {
                        id,
                        chunks: Vec::new(),
                        symbols: Vec::new(),
                        refs: Vec::new(),
                    };
                    if text.starts_with("die") || !say(&done) {
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
            // once for each process, whatever the hub calls
            let (ends, mut ended) = (self.ends.clone(), false);
            let hang = self.hang.clone();
            Ok(Started {
                stdin: Box::new(req_w),
                stdout: Box::new(rep_r),
                kill: Box::new(move || {
                    let _held = saman::lock(&hang);
                    if !std::mem::replace(&mut ended, true) {
                        ends.fetch_add(1, Ordering::SeqCst);
                    }
                }),
                stderr: Box::new(String::new),
                still: Box::new(|_, _| Ok(())),
            })
        }

        fn at_once(&self) -> usize {
            self.at_once
        }
    }

    fn pool(at_once: usize) -> (Arc<Stub>, Pool) {
        let stub = Arc::new(Stub {
            at_once,
            ..Stub::default()
        });
        let pack = |name: &str| {
            Some(Fetched {
                spec: WorkerSpec {
                    pack: name.into(),
                    lib: "/nowhere.so".into(),
                    grammar: name.into(),
                    sha256: "0".repeat(64),
                },
                init: Init::default(),
                extensions: Vec::new(),
            })
        };
        let pool = Pool::new(vec![pack("a"), pack("b"), pack("c")], stub.clone());
        (stub, pool)
    }

    fn all_end_but(stub: &Stub, running: usize) {
        skuld::wait_until("the workers have ended", 30, || {
            (stub.running() == running).then_some(())
        });
    }

    fn chunk(b: &saman::Blocking, pool: &Pool, kind: usize, text: &str) -> Result<(), WorkerError> {
        pool.with(b, kind, |w| w.chunk(b, "f", false, text, 100))
            .expect("the kind has a pack")
            .map(|_| ())
    }

    #[test]
    fn all_packs_together_have_no_more_processes_than_the_limit() {
        saman::entry(|b| {
            let (stub, pool) = pool(2);
            let pool = Arc::new(pool);
            let callers: Vec<_> = (0..6)
                .map(|n| {
                    let pool = pool.clone();
                    saman::spawn_thread("hrafn-pool-caller", move |b| {
                        for i in 0..20 {
                            assert!(chunk(b, &pool, (n + i) % 3, "text").is_ok());
                        }
                    })
                    .unwrap()
                })
                .collect();
            for c in callers {
                saman::join(b, c).unwrap();
            }
            assert!(stub.most.load(Ordering::SeqCst) <= 2);
            assert!(stub.running() <= 2);
        })
        .unwrap();
    }

    #[test]
    fn a_worker_that_dies_loses_its_file_alone_and_no_worker_tries_it_again() {
        saman::entry(|b| {
            let (stub, pool) = pool(2);
            assert!(matches!(
                chunk(b, &pool, 0, "die"),
                Err(WorkerError::File(_))
            ));
            assert!(chunk(b, &pool, 0, "fine").is_ok());
            pool.rest();
            let starts = stub.starts.load(Ordering::SeqCst);
            // a new worker, and another pack's: neither is started for the text
            for kind in [0, 1] {
                assert!(matches!(
                    chunk(b, &pool, kind, "die"),
                    Err(WorkerError::File(_))
                ));
            }
            assert_eq!(stub.starts.load(Ordering::SeqCst), starts);
        })
        .unwrap();
    }

    /// Task bl-rymk9: who calls `rest` (the pass that is about to be published) never waits for a worker's end.
    #[test]
    fn rest_does_not_wait_for_a_worker_that_hangs_at_its_end() {
        saman::entry(|b| {
            let (stub, pool) = pool(2);
            assert!(chunk(b, &pool, 0, "text").is_ok());
            let held = saman::lock(&stub.hang);
            pool.rest();
            // it returned with the process still there; a new worker serves the next file
            assert_eq!(stub.running(), 1);
            assert!(chunk(b, &pool, 0, "text").is_ok());
            drop(held);
            all_end_but(&stub, 1);
        })
        .unwrap();
    }

    #[test]
    fn rest_and_the_drop_of_the_pool_end_every_process() {
        saman::entry(|b| {
            let (stub, pool) = pool(3);
            for kind in 0..3 {
                assert!(chunk(b, &pool, kind, "text").is_ok());
            }
            assert_eq!(stub.running(), 3);
            pool.rest();
            all_end_but(&stub, 0);
            assert!(chunk(b, &pool, 0, "text").is_ok());
            assert_eq!(stub.running(), 1);
            drop(pool);
            assert_eq!(stub.running(), 0);
        })
        .unwrap();
    }
}
