//! What a page asks of a placed graph: the chain of a node, a move of the selection, the zoom that fits.

use std::collections::BTreeSet;

use super::{Graph, NavDir, Placed, Size};

/// Every ancestor and every descendant of OF through the edges (from a source to its target), and nothing else. OF
/// itself is not in the set, also when a cycle leads back to it.
pub fn chain<K: Ord + Clone>(g: &Graph<K>, of: &K) -> BTreeSet<K> {
    let mut out: BTreeSet<K> = BTreeSet::new();
    for down in [true, false] {
        let mut seen: BTreeSet<&K> = BTreeSet::from([of]);
        let mut todo = vec![of];
        while let Some(c) = todo.pop() {
            for e in &g.edges {
                let next = match (down, &e.from == c, &e.to == c) {
                    (true, true, _) => &e.to,
                    (false, _, true) => &e.from,
                    _ => continue,
                };
                if seen.insert(next) {
                    out.insert(next.clone());
                    todo.push(next);
                }
            }
        }
    }
    out.remove(of);
    out
}

/// The node a move of the selection reaches from FROM, among the placed nodes. `Up` goes to a parent (a source of an
/// edge into FROM) and `Down` to a child, the nearest by centre; `Next` and `Prev` go along the reading order and wrap.
pub fn nav<K: Ord + Clone>(p: &Placed<K>, g: &Graph<K>, from: &K, dir: NavDir) -> Option<K> {
    let here = p.at.get(from)?;
    match dir {
        NavDir::Up | NavDir::Down => {
            let centre = |x: u32, w: u32| i64::from(x) + i64::from(w) / 2;
            let c0 = centre(here.x, here.w);
            g.edges
                .iter()
                .filter_map(|e| match dir {
                    NavDir::Up if &e.to == from => Some(&e.from),
                    NavDir::Down if &e.from == from => Some(&e.to),
                    _ => None,
                })
                .filter(|k| *k != from)
                .filter_map(|k| p.at.get(k).map(|r| ((centre(r.x, r.w) - c0).abs(), k)))
                .min()
                .map(|(_, k)| k.clone())
        }
        NavDir::Next | NavDir::Prev => {
            let mut order: Vec<(u32, u32, &K)> = p.at.iter().map(|(k, r)| (r.y, r.x, k)).collect();
            order.sort();
            let i = order.iter().position(|(_, _, k)| *k == from)?;
            let n = order.len();
            if n < 2 {
                return None;
            }
            let j = if dir == NavDir::Next {
                (i + 1) % n
            } else {
                (i + n - 1) % n
            };
            Some(order[j].2.clone())
        }
    }
}

/// The zoom in percent that shows the whole of P in VIEW, never past MAX_PCT.
pub fn fit<K: Ord + Clone>(p: &Placed<K>, view: Size, max_pct: u16) -> u16 {
    let pct = |v: u32, s: u32| {
        if s == 0 {
            u64::MAX
        } else {
            u64::from(v) * 100 / u64::from(s)
        }
    };
    let z = pct(view.w, p.size.w)
        .min(pct(view.h, p.size.h))
        .min(u64::from(max_pct));
    u16::try_from(z).unwrap_or(max_pct)
}
