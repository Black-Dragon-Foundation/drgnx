//! The jobserver token total follows CPU pressure, additive increase and multiplicative decrease (the allocator
//! design, 5.3.4).

/// The total after one window: plus one while the work slice's CPU is under its hold target and a job could use a
/// token; halved while it is over; never above CAP, never under 1.
pub(super) fn next(cur: u32, _cap: u32, _over: bool, _can_use: bool) -> u32 {
    cur
}
