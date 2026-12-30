//! A number for each line of a display map: the rows of a wrapped line, or the chars of a line that is not wrapped.
//! The lines stand in blocks, and each block keeps the sum and the largest of its own, so a row is found and the widest
//! line is known with no look at each line, and a change of some lines costs those lines and one block. A line that is
//! not measured yet holds 0 and counts as one row.

/// The lines of a block, about.
const BLOCK: usize = 512;

#[derive(Clone, Default)]
struct Block {
    values: Vec<u32>,
    sum: u64,
    most: u32,
}

impl Block {
    fn of(values: Vec<u32>) -> Block {
        let mut b = Block {
            values,
            sum: 0,
            most: 0,
        };
        b.fix();
        b
    }

    fn fix(&mut self) {
        self.sum = self.values.iter().map(|v| u64::from((*v).max(1))).sum();
        self.most = self.values.iter().copied().max().unwrap_or(0);
    }
}

#[derive(Clone, Default)]
pub(crate) struct Counts {
    blocks: Vec<Block>,
    len: usize,
}

impl Counts {
    /// LEN lines, none measured.
    pub(crate) fn new(len: usize) -> Counts {
        let mut c = Counts::default();
        c.splice(0, 0, vec![0; len]);
        c
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// The block of line AT, and where that block starts. The place after the last line is in the last block.
    fn block(&self, at: usize) -> (usize, usize) {
        let mut from = 0;
        for (i, b) in self.blocks.iter().enumerate() {
            if at < from + b.values.len() || i + 1 == self.blocks.len() {
                return (i, from);
            }
            from += b.values.len();
        }
        (0, 0)
    }

    /// The number of line AT; 0 for one that is not measured.
    pub(crate) fn get(&self, at: usize) -> u32 {
        let (i, from) = self.block(at);
        let values = self.blocks.get(i).map(|b| &b.values);
        values.and_then(|v| v.get(at - from)).copied().unwrap_or(0)
    }

    pub(crate) fn set(&mut self, at: usize, value: u32) {
        let (i, from) = self.block(at);
        let Some(b) = self.blocks.get_mut(i) else {
            return;
        };
        let Some(slot) = b.values.get_mut(at - from) else {
            return;
        };
        let was = std::mem::replace(slot, value);
        b.sum = b.sum - u64::from(was.max(1)) + u64::from(value.max(1));
        if value >= b.most {
            b.most = value;
        } else if was == b.most {
            b.fix();
        }
    }

    /// The OLD lines from FROM go, and NEW stand there.
    pub(crate) fn splice(&mut self, from: usize, old: usize, new: Vec<u32>) {
        let (first, start) = self.block(from);
        let mut values = Vec::new();
        let mut end = first;
        let mut held = 0;
        while end < self.blocks.len() && (end == first || start + held < from + old) {
            held += self.blocks[end].values.len();
            values.append(&mut self.blocks[end].values);
            end += 1;
        }
        let at = (from - start).min(values.len());
        let until = (at + old).min(values.len());
        self.len = self.len - (until - at) + new.len();
        values.splice(at..until, new);
        let fresh: Vec<Block> = if values.len() <= 2 * BLOCK {
            (!values.is_empty())
                .then(|| Block::of(values))
                .into_iter()
                .collect()
        } else {
            values
                .chunks(BLOCK)
                .map(|c| Block::of(c.to_vec()))
                .collect()
        };
        self.blocks.splice(first..end, fresh);
    }

    /// The rows before line AT.
    pub(crate) fn before(&self, at: usize) -> u64 {
        let (i, from) = self.block(at);
        let whole: u64 = self.blocks.iter().take(i).map(|b| b.sum).sum();
        let part = self.blocks.get(i).map_or(0, |b| {
            let n = (at - from).min(b.values.len());
            b.values[..n].iter().map(|v| u64::from((*v).max(1))).sum()
        });
        whole + part
    }

    /// The line of row ROW, and which of its rows it is; past the end, the last row of the last line.
    pub(crate) fn at(&self, row: u64) -> (usize, usize) {
        let (mut line, mut left) = (0, row);
        for b in &self.blocks {
            if left >= b.sum {
                left -= b.sum;
                line += b.values.len();
                continue;
            }
            for v in &b.values {
                let rows = u64::from((*v).max(1));
                if left < rows {
                    return (line, left as usize);
                }
                left -= rows;
                line += 1;
            }
        }
        let last = self.len.saturating_sub(1);
        (last, self.get(last).max(1) as usize - 1)
    }

    pub(crate) fn total(&self) -> u64 {
        self.blocks.iter().map(|b| b.sum).sum()
    }

    /// The largest number of a measured line.
    pub(crate) fn most(&self) -> u32 {
        self.blocks.iter().map(|b| b.most).max().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn blocks_say_what_a_plain_list_says(
            start in prop::collection::vec(0u32..4, 0..1500),
            changes in prop::collection::vec((0usize..3000, 0usize..1200, prop::collection::vec(0u32..9, 0..1200)), 0..6),
        ) {
            let mut list = start.clone();
            let mut counts = Counts::default();
            counts.splice(0, 0, start);
            for (from, old, new) in changes {
                let from = from.min(list.len());
                let old = old.min(list.len() - from);
                list.splice(from..from + old, new.clone());
                counts.splice(from, old, new);
                if from < list.len() {
                    list[from] = 7;
                    counts.set(from, 7);
                }
                prop_assert_eq!(counts.len(), list.len());
                let rows = |n: usize| list[..n].iter().map(|v| u64::from((*v).max(1))).sum::<u64>();
                prop_assert_eq!(counts.total(), rows(list.len()));
                prop_assert_eq!(counts.most(), list.iter().copied().max().unwrap_or(0));
                for at in [0, from, list.len() / 2, list.len()] {
                    prop_assert_eq!(counts.before(at), rows(at));
                }
                if !list.is_empty() {
                    let line = list.len() / 3;
                    prop_assert_eq!(counts.at(rows(line)), (line, 0));
                    prop_assert_eq!(counts.get(line), list[line]);
                }
            }
        }
    }
}
