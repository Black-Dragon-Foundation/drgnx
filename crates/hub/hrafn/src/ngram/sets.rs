//! Posting sets as sorted `u32` arrays (speed design §2.2): intersection by merge for similar sizes and by galloping
//! (exponential search of the small list's ids in the large one) when one list is over [`super::plan::GALLOP`] times
//! the other.

use super::plan::GALLOP;

/// A AND B (both sorted ascending, without repeats).
pub fn intersect(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if small.is_empty() {
        return Vec::new();
    }
    if (large.len() as u64) > GALLOP.saturating_mul(small.len() as u64) {
        gallop(small, large)
    } else {
        merge(small, large)
    }
}

/// Both lists walked once.
fn merge(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len().min(b.len()));
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

/// Each id of SMALL looked for in LARGE from where the last one was found: doubling steps, then a binary search of the
/// last step's window.
fn gallop(small: &[u32], large: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(small.len());
    let mut base = 0usize;
    for &x in small {
        let rest = &large[base..];
        if rest.is_empty() {
            break;
        }
        let mut bound = 1usize;
        while bound < rest.len() && rest[bound] < x {
            bound *= 2;
        }
        let from = bound / 2;
        let window = &rest[from..rest.len().min(bound + 1)];
        let at = from + window.partition_point(|v| *v < x);
        if at < rest.len() && rest[at] == x {
            out.push(x);
            base += at + 1;
        } else {
            base += at;
        }
    }
    out
}

/// A OR B (both sorted ascending, without repeats).
pub fn union(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => {
                out.push(a[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                out.push(b[j]);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}
