//! The forecast's simulation runs in the CPU class. test-pattern: C (handshake): the class is held, so the one wait is the
//! simulation's own, seen in the class's count.

use super::*;
use saman::blocking::CPU;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

static LEFT: AtomicUsize = AtomicUsize::new(0);

fn left() {
    LEFT.fetch_add(1, Ordering::SeqCst);
}

// the simulation of a forecast is CPU work: it waits for a CPU thread as a task, so the pool's only worker runs another
// task meanwhile, and no worker blocks in place
#[test]
fn the_simulation_waits_for_the_cpu_class_without_blocking_a_worker() {
    saman::wait::set_leave(left);
    let rt = saman::Executor::new(1).unwrap();
    let held = raun::hold(&rt.handle(), &CPU);
    let work = rt.spawn("test:simulate", async { off_worker(|| 6 * 7).await });
    assert!(
        raun::wait_for(Duration::from_secs(10), || CPU.now().waiting >= 1).is_ok(),
        "the simulation waits for a CPU thread: {:?}",
        CPU.now()
    );
    let probe = rt.spawn("test:probe", async { 1 });
    assert!(
        raun::wait_for(Duration::from_secs(10), || probe.is_finished()).is_ok(),
        "another task ran on the pool's only worker"
    );
    assert!(
        !work.is_finished(),
        "the simulation went on without a thread"
    );
    held.release();
    assert_eq!(rt.block_on(work).unwrap().unwrap(), 42);
    assert_eq!(LEFT.load(Ordering::SeqCst), 0);
}
