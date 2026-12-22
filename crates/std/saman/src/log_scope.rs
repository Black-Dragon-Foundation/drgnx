//! The log scope (`log-scope`, a feature that only dev-dependencies turn on): a test's own log on a thread, set by
//! [`log_scope`] and carried by every starter as the clock is, so that a double that runs a process's work on threads of
//! the test's process (the in-process runner's `serve`) writes its lines where that process's stderr would go, and not
//! to the log of the process it runs in. With no scope set, every thread logs to the global dispatcher, as in a build
//! without the feature.

use std::cell::RefCell;
use std::future::Future;
use tracing::Dispatch;
use tracing::instrument::WithSubscriber;

thread_local! {
    /// This thread's log scope, if one is set.
    static SCOPE: RefCell<Option<Dispatch>> = const { RefCell::new(None) };
}

tokio::task_local! {
    /// The log scope of a task spawned under one.
    static TASK: Dispatch;
}

/// DISPATCH as this thread's log while the guard lives: every event of the thread goes to it, and every thread and task
/// that a saman starter starts from here carries it. The guard gives the thread its scope from before back.
pub fn log_scope(dispatch: Dispatch) -> Scope {
    let default = tracing::dispatcher::set_default(&dispatch);
    Scope {
        before: SCOPE.with(|s| s.replace(Some(dispatch))),
        _default: default,
    }
}

/// See [`log_scope`]: the scope the thread had before, given back at the drop.
pub struct Scope {
    before: Option<Dispatch>,
    _default: tracing::dispatcher::DefaultGuard,
}

impl Drop for Scope {
    fn drop(&mut self) {
        let before = self.before.take();
        SCOPE.with(|s| *s.borrow_mut() = before);
    }
}

/// Whether the caller runs in a log scope (its task's or its thread's): `annall::err_line` then writes its line to the
/// scope, as the stderr of the work the scope stands for.
pub fn in_log_scope() -> bool {
    current().is_some()
}

/// The caller's log scope: its task's, else its thread's.
pub(crate) fn current() -> Option<Dispatch> {
    TASK.try_with(Dispatch::clone)
        .ok()
        .or_else(|| SCOPE.with(|s| s.borrow().clone()))
}

/// FUT with the caller's log scope as its own, at each poll; FUT as it is when the caller has none.
pub(crate) fn carry<F: Future>(
    fut: F,
) -> tokio_util::either::Either<
    tokio::task::futures::TaskLocalFuture<Dispatch, tracing::instrument::WithDispatch<F>>,
    F,
> {
    match current() {
        Some(scope) => {
            tokio_util::either::Either::Left(TASK.scope(scope.clone(), fut.with_subscriber(scope)))
        }
        None => tokio_util::either::Either::Right(fut),
    }
}
