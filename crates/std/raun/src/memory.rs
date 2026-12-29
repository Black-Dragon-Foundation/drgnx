//! Whether a large work gives its memory back (docs/develop/standards/memory-given-back.md). The test's own process is
//! measured (nextest gives each test one), by bytes: no clock and no wait.
//!
//! One warm round fills the caches and makes what lives as long as the process. The base is what the allocator has given
//! out then. Each of the next [`ROUNDS`] rounds does the same work with new data (at least [`SLACK`] of it) and ends all
//! that it started. Then two limits hold:
//!
//! - **still held**: what the allocator has given out is at most the base, [`SLACK`] and what the row says must stay;
//! - **only kept**: a trim takes at most [`ONLY_KEPT`] off the process's own memory.
//!
//! An allocator that cannot say what it gave out (not glibc) gives nothing to measure, and the work runs only.

/// What a row names its owners in ([`given_back`] takes it), and the process's memory as a test that asks no allocator
/// reads it: its own, in RAM and in swap.
pub use draugr::heap::{Owners, usage};
/// The rounds after the warm one.
pub const ROUNDS: usize = 8;
/// The accuracy of "still held": a leak of more than [`SLACK`] / [`ROUNDS`] in each round is found.
pub const SLACK: u64 = 4 << 20;
/// The most that may be only kept: free in the allocator, and not given to the system.
pub const ONLY_KEPT: u64 = 32 << 20;

/// What the work leaves in memory on purpose, by all its rounds after the warm one: a written cost for each item (3 KiB
/// for each ended job), never a measured growth.
#[derive(Clone, Copy, Debug)]
pub enum Leaves {
    Nothing,
    Bytes(u64),
}

/// Runs WORK ([`ROUNDS`] + 1 times, with the number of the round) and panics when a limit does not hold. OWNERS names what
/// holds memory, for the failure.
///
/// # Panics
/// When a limit does not hold, or the process's memory can't be read.
pub fn given_back(b: &saman::Blocking, owners: &Owners, leaves: Leaves, work: impl FnMut(usize)) {
    if let Err(why) = check(b, owners, leaves, work) {
        panic!("{why}");
    }
}

/// [`given_back`], with the failure as its words.
///
/// # Errors
/// The limits that do not hold, the growth and the three largest owners with their growth.
pub fn check(
    b: &saman::Blocking,
    owners: &Owners,
    leaves: Leaves,
    mut work: impl FnMut(usize),
) -> villa::Result<()> {
    work(0);
    let base_owners = owners.counted();
    let Some(base) = usage(b)?.in_use else {
        for round in 1..=ROUNDS {
            work(round);
        }
        return Ok(());
    };
    for round in 1..=ROUNDS {
        work(round);
    }
    let after = usage(b)?;
    let held = after.in_use.unwrap_or(base).saturating_sub(base);
    let grown = grown(&base_owners, &owners.counted());
    let before = after.private;
    draugr::heap::trim()?;
    let kept = before.saturating_sub(usage(b)?.private);
    let allowed = SLACK
        + match leaves {
            Leaves::Nothing => 0,
            Leaves::Bytes(n) => n,
        };
    let mut broken = Vec::new();
    if held > allowed {
        broken.push(format!(
            "still held: {held} bytes more than the base, {allowed} allowed"
        ));
    }
    if kept > ONLY_KEPT {
        broken.push(format!(
            "only kept: a trim took {kept} bytes, {ONLY_KEPT} allowed"
        ));
    }
    if broken.is_empty() {
        return Ok(());
    }
    Err(villa::Error::invalid(format!(
        "memory is not given back. {}. Grown by {held} bytes, only kept {kept} bytes. Largest owners: {grown}",
        broken.join(". ")
    )))
}

/// The three largest owners of NOW, each with its bytes and its growth over BASE.
fn grown(base: &[(&str, Option<u64>)], now: &[(&str, Option<u64>)]) -> String {
    let mut rows: Vec<(&str, u64, i128)> = now
        .iter()
        .filter_map(|(name, bytes)| {
            let bytes = (*bytes)?;
            let was = base.iter().find(|(n, _)| n == name).and_then(|(_, b)| *b);
            Some((
                *name,
                bytes,
                i128::from(bytes) - i128::from(was.unwrap_or(0)),
            ))
        })
        .collect();
    rows.sort_by_key(|(_, bytes, _)| std::cmp::Reverse(*bytes));
    if rows.is_empty() {
        return "none is named".into();
    }
    rows.iter()
        .take(3)
        .map(|(name, bytes, growth)| format!("{name} {bytes} ({growth:+})"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    //! test-pattern: faults on purpose (D): the test's own heap; no clock, no wait.
    use super::*;
    use std::hint::black_box;

    const MIB: usize = 1 << 20;

    /// The words of the failure of WORK; none when it passes.
    fn said(leaves: Leaves, work: impl FnMut(usize)) -> Option<String> {
        saman::entry(|b| {
            let owners = Owners::default();
            let _owner = owners.owner("the work", || Some(7));
            check(b, &owners, leaves, work)
                .err()
                .map(|e| e.message().to_owned())
        })
        .unwrap()
    }

    #[test]
    fn a_clean_work_passes_and_so_does_what_the_row_says_must_stay() {
        assert_eq!(
            said(Leaves::Nothing, |_| drop(black_box(vec![1u8; 6 * MIB]))),
            None
        );
        let mut stays = Vec::new();
        assert_eq!(
            said(Leaves::Bytes(8 << 20), |_| stays
                .push(black_box(vec![1u8; MIB]))),
            None
        );
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn a_work_that_keeps_some_of_each_round_fails() {
        let mut stays = Vec::new();
        let why = said(Leaves::Nothing, |_| stays.push(black_box(vec![1u8; MIB]))).unwrap();
        assert!(why.contains("still held"), "{why}");
        assert!(!why.contains("only kept: a trim"), "{why}");
        assert!(why.contains("the work 7 (+0)"), "{why}");
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn a_work_that_keeps_the_data_of_one_round_fails() {
        let mut stays = Vec::new();
        let why = said(Leaves::Nothing, |round| {
            let data = black_box(vec![1u8; 6 * MIB]);
            if round == 5 {
                stays = data;
            }
        })
        .unwrap();
        assert!(why.contains("still held"), "{why}");
        black_box(stays);
    }

    // 64 MiB in blocks that stay in the arenas, between small blocks that live on: the allocator keeps the pages
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn a_work_whose_memory_is_only_kept_fails() {
        let mut pins = Vec::new();
        let why = said(Leaves::Nothing, |_| {
            let blocks: Vec<Vec<u8>> = (0..2048)
                .map(|i| {
                    if i % 32 == 0 {
                        pins.push(black_box(Box::new([1u8; 64])));
                    }
                    black_box(vec![1u8; 32 << 10])
                })
                .collect();
            drop(blocks);
        })
        .unwrap();
        assert!(why.contains("only kept: a trim"), "{why}");
        assert!(!why.contains("still held"), "{why}");
    }
}
