//! An arm of a dispatcher's `match` with its future on the heap ([`arm!`](crate::arm!)).  Each `serve` of the hub's
//! method groups uses it.

use runstav::wire::Error;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;

/// The largest future an arm may have.  A debug build makes about three copies of it on the stack while [`boxed`] moves it
/// to the heap, on top of the dispatchers above it (about 170 KiB in all): three copies of 48 KiB keep the deepest
/// request under the 512 KiB stack that `front::tests::every_method_is_served_within_a_small_stack` serves it on, with
/// room to spare.
pub const ARM_MAX: usize = 48 * 1024;

/// An arm's future, on the heap.
pub type Served<'a> = Pin<Box<dyn Future<Output = Result<Value, Error>> + Send + 'a>>;

/// The future MK makes, on the heap.  Never inlined: the arm's future (10 KB and more) is built in this frame, which is
/// gone before the arm is awaited.  Built in the `match`'s own frame, a debug build gives every arm's future a stack
/// slot of its own (the slots do not overlap), 700 KB for the match: a hub with a request on a 2 MB worker stack
/// (every request under `--test-sequencer`, which serves it inside the connection's own task) overflowed it.
///
/// An arm's future is at most [`ARM_MAX`]; a larger one does not build, and the error names the arm (the closure's
/// file and line in "while instantiating `boxed::<{closure@…}>`").
#[inline(never)]
pub fn boxed<'a, F, Fut>(mk: F) -> Served<'a>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Value, Error>> + Send + 'a,
{
    const {
        assert!(
            std::mem::size_of::<Fut>() <= ARM_MAX,
            "an arm's future is over ARM_MAX: box the large step inside it"
        )
    };
    Box::pin(mk())
}

/// An arm that awaits: its future is made in [`boxed`](crate::arm::boxed), not in the frame of the `match`.
#[macro_export]
macro_rules! arm {
    ($e:expr) => {
        $crate::arm::boxed(move || async move { $e }).await
    };
}
