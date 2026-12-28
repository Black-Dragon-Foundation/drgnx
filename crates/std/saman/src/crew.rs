//! A crew ([`Crew`]): a few threads that help the caller with one short piece of work that is cut into parts, such as the
//! bands of a picture. The work may borrow from the caller.
//!
//! - **The caller works too.** It takes parts as each helper does, from one list, so a thread that is slow, or that comes
//!   late, costs one part only. With no helper free the caller does all of it: a call never waits for a thread to come.
//! - **A call ends when every thread is out of it**, also when a part panics. Then the parts that are left are given to
//!   nobody, and the call's answer is [`Panicked`].
//! - **The threads are made once**, when a call first asks for that many, and sleep between the calls. Nothing spins, and
//!   there is no timer.
//! - **Several callers share the threads.** The oldest call that wants a helper gets it first.
//!
//! A call blocks its thread for as long as its parts take: never on the UI thread or a runtime's thread.

use std::any::Any;
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use crate::lock;
use crate::owner::ThreadEnd;
use crate::tree::End;

/// The threads that help, and the calls that they help with. [`Crew::shared`] is the process's.
#[derive(Default)]
pub struct Crew {
    board: Arc<Board>,
    threads: Mutex<Vec<ThreadEnd>>,
}

/// What the callers and the helpers share.
#[derive(Default)]
struct Board {
    state: Mutex<State>,
    /// A call wants helpers, or the crew ends.
    wanted: Condvar,
    /// A helper is out of a call.
    out: Condvar,
}

#[derive(Default)]
struct State {
    /// Oldest first.
    calls: Vec<Call>,
    last: u64,
    stop: bool,
}

struct Call {
    id: u64,
    work: Work,
    /// How many more helpers it takes.
    places: usize,
    /// How many helpers are in it now.
    inside: usize,
}

/// A caller's closure without its type and its lifetime: where it is, and how it is run.
#[derive(Clone, Copy)]
struct Work {
    at: *const (),
    run: unsafe fn(*const ()),
}

// SAFETY: `at` is a `W: Sync` ([`Work::of`]), so other threads may use it by reference. That it is there while they do is
// the rule of `Crew::run`.
unsafe impl Send for Work {}

impl Work {
    fn of<W: Fn() + Sync>(work: &W) -> Work {
        /// # Safety
        /// AT is a `W` that lives until this returns.
        unsafe fn run<W: Fn()>(at: *const ()) {
            // SAFETY: the caller's promise.
            unsafe { (*at.cast::<W>())() }
        }
        Work {
            at: std::ptr::from_ref(work).cast(),
            run: run::<W>,
        }
    }
}

/// A helper is in the call ID: counted out when this drops, so also when the work unwinds.
struct Inside<'a> {
    board: &'a Board,
    id: u64,
}

impl Drop for Inside<'_> {
    fn drop(&mut self) {
        let mut s = lock(&self.board.state);
        if let Some(call) = s.calls.iter_mut().find(|c| c.id == self.id) {
            call.inside -= 1;
        }
        drop(s);
        self.board.out.notify_all();
    }
}

/// The call ID is open. When this drops, so also when the caller unwinds, no helper comes in any more, and it waits until
/// the last one is out.
struct Open<'a> {
    board: &'a Board,
    id: u64,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        let mut s = lock(&self.board.state);
        while let Some(at) = s.calls.iter().position(|c| c.id == self.id) {
            s.calls[at].places = 0;
            if s.calls[at].inside == 0 {
                s.calls.remove(at);
                break;
            }
            s = self
                .board
                .out
                .wait(s)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Board {
    /// A helper's life: it helps the oldest call that wants one, else it sleeps.
    fn help(&self) {
        let mut s = lock(&self.state);
        while !s.stop {
            let Some(call) = s.calls.iter_mut().find(|c| c.places > 0) else {
                s = self.wanted.wait(s).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            call.places -= 1;
            call.inside += 1;
            let (id, work) = (call.id, call.work);
            drop(s);
            let inside = Inside { board: self, id };
            // SAFETY: the call counts this thread as inside, and its caller keeps the closure until that count is 0
            // (`Crew::run`). `inside` drops after the run, and nothing uses `work` after it.
            unsafe { (work.run)(work.at) };
            drop(inside);
            s = lock(&self.state);
        }
    }
}

impl Crew {
    /// The one crew of the process. Its threads sleep until the process ends.
    pub fn shared() -> &'static Crew {
        static SHARED: LazyLock<Crew> = LazyLock::new(Crew::default);
        &SHARED
    }

    /// F over each of ITEMS on at most THREADS threads, the caller's among them; the answers, in any order. Each item goes
    /// to one thread, in the order of ITEMS. When F panics, the items that no thread has taken yet are dropped, and the
    /// answer is the first panic.
    pub fn each<T: Send, R: Send>(
        &self,
        threads: usize,
        items: Vec<T>,
        f: impl Fn(T) -> R + Sync,
    ) -> Result<Vec<R>, Panicked> {
        let helpers = threads.min(items.len()).saturating_sub(1);
        let left = Mutex::new(items.into_iter());
        // the lock is held to take an item, never while F has one
        let next = || lock(&left).next();
        let done = Mutex::new((Vec::new(), None));
        self.run(helpers, &|| {
            while let Some(item) = next() {
                match caught(|| f(item)) {
                    Ok(answer) => lock(&done).0.push(answer),
                    Err(panicked) => {
                        let rest = std::mem::replace(&mut *lock(&left), Vec::new().into_iter());
                        drop(rest);
                        let mut done = lock(&done);
                        if done.1.is_none() {
                            done.1 = Some(panicked);
                        }
                    }
                }
            }
        });
        let (answers, panicked) = done.into_inner().unwrap_or_else(PoisonError::into_inner);
        match panicked {
            Some(p) => Err(p),
            None => Ok(answers),
        }
    }

    /// WORK on this thread and on as many as HELPERS others at the same time. No thread is in WORK when this returns or
    /// unwinds.
    fn run<W: Fn() + Sync>(&self, helpers: usize, work: &W) {
        if helpers == 0 {
            return work();
        }
        self.make(helpers);
        let id = {
            let mut s = lock(&self.board.state);
            s.last += 1;
            s.last
        };
        // the closure is lent to the helpers from the push on, and `_open` takes it back: it is dropped before this
        // function's borrow of WORK ends, and it waits until no helper is inside
        let _open = Open {
            board: &self.board,
            id,
        };
        lock(&self.board.state).calls.push(Call {
            id,
            work: Work::of(work),
            places: helpers,
            inside: 0,
        });
        for _ in 0..helpers {
            self.board.wanted.notify_one();
        }
        work();
    }

    /// At least N helpers, when the system gives them. With fewer the work is the same, and takes longer.
    fn make(&self, n: usize) {
        let mut threads = lock(&self.threads);
        threads.retain(|t| !t.ended());
        while threads.len() < n {
            let name = format!("crew-{}", threads.len() + 1);
            let (asked, board) = (Arc::clone(&self.board), Arc::clone(&self.board));
            let ask = move || {
                lock(&asked.state).stop = true;
                asked.wanted.notify_all();
            };
            match ThreadEnd::start(&name, ask, move |_b| board.help()) {
                Ok(t) => threads.push(t),
                Err(e) => {
                    tracing::warn!(error = %e, "a crew has fewer threads than it was asked for");
                    return;
                }
            }
        }
    }

    /// How many threads the crew has, asleep or not.
    pub fn threads(&self) -> usize {
        lock(&self.threads).iter().filter(|t| !t.ended()).count()
    }

    /// The crew's threads end, each within BOUND, and how each one ended: for a crew that is not the process's.
    pub fn end(self, bound: Duration) -> Vec<End> {
        let mut threads = std::mem::take(&mut *lock(&self.threads));
        threads.iter_mut().map(|t| t.end(bound)).collect()
    }
}

/// A panic that was caught: what it carried.
pub struct Panicked(Box<dyn Any + Send>);

impl Panicked {
    /// The panic goes on, on this thread.
    pub fn resume(self) -> ! {
        std::panic::resume_unwind(self.0)
    }

    fn text(&self) -> &str {
        let said = self.0.downcast_ref::<&str>().copied();
        said.or_else(|| self.0.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("a panic with no text")
    }
}

impl std::fmt::Display for Panicked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.text())
    }
}

impl std::fmt::Debug for Panicked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Panicked({:?})", self.text())
    }
}

/// F's answer, or its panic. What F was changing is as the panic left it: the caller does not use it any more.
pub fn caught<R>(f: impl FnOnce() -> R) -> Result<R, Panicked> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(Panicked)
}
