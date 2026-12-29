//! The line diff of two texts: the stretches of lines that differ (docs/develop/text.md, "Compare and merge").
//!
//! Lines are the pieces that end in a newline (the last may not). Positions are line numbers, an end exclusive. The diff
//! is the shortest edit script (Myers, "An O(ND) Difference Algorithm and Its Variations", 1986, with its linear space);
//! two hunks never touch.
//!
//! The cost of that diff grows with the square of what differs. A line that only one text has is in no match, so those
//! lines are taken out first: a file that is written new, or cut short, costs one pass. What is left (the same lines in
//! another order) has [`WORK`], which counts steps and no time: the same two texts give the same hunks on each machine.

use std::collections::HashMap;
use std::ops::Range;

/// The most steps that the search for the shortest script takes. A stretch that the search does not end in them is one
/// coarse hunk: it still turns the first text into the second. About 8,000 lines in another order.
pub const WORK: u64 = 30_000_000;

/// One changed stretch: lines `a` of the first text became lines `b` of the second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub a: Range<usize>,
    pub b: Range<usize>,
}

/// The hunks that turn one text into another ([`compare_within`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compared {
    /// In order. Equal texts have none.
    pub hunks: Vec<Hunk>,
    /// The search came to its bound: a hunk may have lines that did not change.
    pub coarse: bool,
}

/// The lines of a text that the other one has too, each with its number there.
#[derive(Default)]
struct Shared {
    at: Vec<usize>,
    /// Equal lines have the same number.
    line: Vec<usize>,
}

fn shared(a: &[&str], b: &[&str]) -> (Shared, Shared) {
    let mut of_a: HashMap<&str, usize> = HashMap::new();
    for l in a {
        let n = of_a.len();
        of_a.entry(*l).or_insert(n);
    }
    let mut both = vec![false; of_a.len()];
    let mut out = (Shared::default(), Shared::default());
    for (at, l) in b.iter().enumerate() {
        if let Some(n) = of_a.get(l) {
            both[*n] = true;
            out.1.at.push(at);
            out.1.line.push(*n);
        }
    }
    for (at, l) in a.iter().enumerate() {
        if let Some(n) = of_a.get(l).filter(|n| both[**n]) {
            out.0.at.push(at);
            out.0.line.push(*n);
        }
    }
    out
}

/// How far a path came on each diagonal, by the number of the diagonal (`x - y`); none where no path is.
struct Front {
    x: Vec<Option<usize>>,
    zero: isize,
}

impl Front {
    fn new(most: usize) -> Front {
        Front {
            x: vec![None; 2 * most + 3],
            zero: most as isize + 1,
        }
    }

    fn get(&self, k: isize) -> Option<usize> {
        let i = usize::try_from(k + self.zero).ok()?;
        self.x.get(i).copied().flatten()
    }

    fn set(&mut self, k: isize, x: Option<usize>) {
        let at = usize::try_from(k + self.zero).ok();
        if let Some(slot) = at.and_then(|i| self.x.get_mut(i)) {
            *slot = x;
        }
    }

    /// The farthest place on diagonal K after D edits, before the equal lines there: one step from a neighbour. A place
    /// outside the N by M box is none.
    fn step(&self, d: isize, k: isize, (n, m): (usize, usize)) -> Option<usize> {
        if d == 0 {
            return Some(0);
        }
        let right = self.get(k - 1).map(|x| x + 1).filter(|x| *x <= n);
        let down = self.get(k + 1).filter(|x| *x as isize - k <= m as isize);
        right.max(down)
    }
}

/// The places before and after the equal lines in the middle of the shortest script from A to B; none when WORK ends
/// first. A and B are not empty.
fn middle(a: &[usize], b: &[usize], work: &mut u64) -> Option<[(usize, usize); 2]> {
    let (n, m) = (a.len(), b.len());
    let delta = n as isize - m as isize;
    let odd = delta % 2 != 0;
    let most = (n + m).div_ceil(2);
    *work = work.checked_sub(most as u64)?;
    let (mut fore, mut back) = (Front::new(most), Front::new(most));
    for d in 0..=most as isize {
        for k in (-d..=d).step_by(2) {
            let Some(from) = fore.step(d, k, (n, m)) else {
                fore.set(k, None);
                continue;
            };
            let y = from.checked_add_signed(-k)?;
            let run = a[from..].iter().zip(&b[y..]);
            let run = run.take_while(|(p, q)| p == q).count();
            *work = work.checked_sub(1 + run as u64)?;
            fore.set(k, Some(from + run));
            let met = odd && (delta - k).abs() < d;
            if met && back.get(delta - k).is_some_and(|x| from + run + x >= n) {
                return Some([(from, y), (from + run, y + run)]);
            }
        }
        for k in (-d..=d).step_by(2) {
            let Some(from) = back.step(d, k, (n, m)) else {
                back.set(k, None);
                continue;
            };
            let y = from.checked_add_signed(-k)?;
            let run = a[..n - from].iter().rev().zip(b[..m - y].iter().rev());
            let run = run.take_while(|(p, q)| p == q).count();
            *work = work.checked_sub(1 + run as u64)?;
            back.set(k, Some(from + run));
            let met = !odd && (delta - k).abs() <= d;
            if met && fore.get(delta - k).is_some_and(|x| from + run + x >= n) {
                return Some([(n - from - run, m - y - run), (n - from, m - y)]);
            }
        }
    }
    None
}

/// The search for the lines that A and B have in the same order.
struct Search {
    work: u64,
    coarse: bool,
    /// The equal lines, in order.
    same: Vec<(usize, usize)>,
}

impl Search {
    /// The equal lines of A and B, which start at the lines AT of the whole.
    fn run(&mut self, mut a: &[usize], mut b: &[usize], mut at: (usize, usize)) {
        let start = a.iter().zip(b).take_while(|(p, q)| p == q).count();
        self.equal(at, start);
        (a, b) = (&a[start..], &b[start..]);
        at = (at.0 + start, at.1 + start);
        let end = a.iter().rev().zip(b.iter().rev());
        let end = end.take_while(|(p, q)| p == q).count();
        (a, b) = (&a[..a.len() - end], &b[..b.len() - end]);
        if !a.is_empty() && !b.is_empty() {
            match middle(a, b, &mut self.work) {
                Some([(x, y), (u, v)]) => {
                    self.run(&a[..x], &b[..y], at);
                    self.equal((at.0 + x, at.1 + y), u - x);
                    self.run(&a[u..], &b[v..], (at.0 + u, at.1 + v));
                }
                None => {
                    self.work = 0;
                    self.coarse = true;
                }
            }
        }
        self.equal((at.0 + a.len(), at.1 + b.len()), end);
    }

    fn equal(&mut self, at: (usize, usize), n: usize) {
        self.same.extend((0..n).map(|i| (at.0 + i, at.1 + i)));
    }
}

/// The hunks that turn A into B, in order. Equal texts have none.
pub fn compare(a: &str, b: &str) -> Vec<Hunk> {
    compare_within(a, b, WORK).hunks
}

/// [`compare`] with a search of at most WORK steps, and whether that was enough.
pub fn compare_within(a: &str, b: &str, work: u64) -> Compared {
    if a == b {
        return Compared::default();
    }
    let al: Vec<&str> = a.split_inclusive('\n').collect();
    let bl: Vec<&str> = b.split_inclusive('\n').collect();
    let (a_both, b_both) = shared(&al, &bl);
    let mut search = Search {
        work,
        coarse: false,
        same: Vec::new(),
    };
    search.run(&a_both.line, &b_both.line, (0, 0));
    let same = search.same.iter();
    let same = same.map(|(i, j)| (a_both.at[*i], b_both.at[*j]));
    let mut hunks = Vec::new();
    // the first lines after the last match
    let (mut x, mut y) = (0, 0);
    for (i, j) in same.chain([(al.len(), bl.len())]) {
        if i > x || j > y {
            hunks.push(Hunk { a: x..i, b: y..j });
        }
        (x, y) = (i + 1, j + 1);
    }
    Compared {
        hunks,
        coarse: search.coarse,
    }
}
