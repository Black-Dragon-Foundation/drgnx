//! The jobserver token total follows CPU pressure, additive increase and multiplicative decrease (the allocator
//! design, 5.3.4).

/// The total after one window: plus one while the work slice's CPU is under its hold target and a job could use a
/// token; halved while it is over; never above CAP (a total above it falls to it), never under 1.
pub(super) fn next(cur: u32, cap: u32, over: bool, can_use: bool) -> u32 {
    if over {
        (cur / 2).max(1)
    } else if can_use || cur > cap {
        (cur + 1).min(cap)
    } else {
        cur
    }
}
