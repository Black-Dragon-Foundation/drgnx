//! The epoch ticker: it ticks while a guest call runs and never otherwise (`drgnx/AGENTS.md`, "Events, not timers").
//!
//! test-pattern: real time (R): a guest's epoch deadline is a real one, so these cases look at a real clock. The windows
//! only show that nothing happens; the waits for a tick have a bound.

use super::Epoch;
use crate::limits::EPOCH_TICK;

#[test]
fn no_tick_comes_while_no_call_runs() {
    let engine = wasmtime::Engine::default();
    let epoch = Epoch::new(&engine).expect("ticker");
    skuld::window(EPOCH_TICK * 10, "no call runs: the ticker is parked");
    assert_eq!(epoch.ticks(), 0);
}

#[test]
fn ticks_come_during_a_call_and_stop_when_it_ends() {
    let engine = wasmtime::Engine::default();
    let epoch = Epoch::new(&engine).expect("ticker");
    let call = epoch.enter();
    skuld::wait_until("the ticker ticks during a call", 20, || {
        (epoch.ticks() >= 3).then_some(())
    });
    drop(call);
    skuld::window(EPOCH_TICK * 4, "the last tick of the call settles");
    let after = epoch.ticks();
    skuld::window(EPOCH_TICK * 10, "the call ended: the ticker is parked");
    assert_eq!(epoch.ticks(), after);
}
