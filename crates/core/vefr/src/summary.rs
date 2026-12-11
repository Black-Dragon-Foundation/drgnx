//! The text summary the rope's tree carries: bytes, chars, UTF-16 units, lines, the longest row, and a 64-bit content
//! digest. Every field composes associatively, so a sum over a tree's leaves equals the summary of the whole text.

use std::ops::AddAssign;

/// A polynomial digest mod the Mersenne prime 2^61 - 1: `h(s) = sum (s[i] + 1) * B^(n-1-i)`. It composes as
/// `h(a ++ b) = h(a) * B^len(b) + h(b)`, so `pow = B^len` travels with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Digest {
    pub hash: u64,
    pub pow: u64,
}

const P: u64 = (1 << 61) - 1;
const B: u64 = 0x1f3d_5b79_a3c5_e7d1 % P;
const B2: u64 = mulmod(B, B);
const B3: u64 = mulmod(B2, B);
const B4: u64 = mulmod(B3, B);

#[inline(always)]
const fn mulmod(a: u64, b: u64) -> u64 {
    let x = (a as u128) * (b as u128);
    let lo = (x as u64) & P;
    let hi = (x >> 61) as u64;
    let s = lo + hi;
    if s >= P { s - P } else { s }
}

#[inline(always)]
fn addmod(a: u64, b: u64) -> u64 {
    let s = a + b;
    if s >= P { s - P } else { s }
}

impl Default for Digest {
    fn default() -> Self {
        Digest { hash: 0, pow: 1 }
    }
}

impl Digest {
    pub fn of(bytes: &[u8]) -> Digest {
        let mut h = 0u64;
        let (quads, rest) = bytes.as_chunks::<4>();
        for q in quads {
            // four steps of Horner at once: same value as the byte-wise form
            let v = addmod(
                addmod(mulmod(q[0] as u64 + 1, B3), mulmod(q[1] as u64 + 1, B2)),
                addmod(mulmod(q[2] as u64 + 1, B), q[3] as u64 + 1),
            );
            h = addmod(mulmod(h, B4), v);
        }
        for &b in rest {
            h = addmod(mulmod(h, B), b as u64 + 1);
        }
        Digest {
            hash: h,
            pow: pow(bytes.len() as u64),
        }
    }

    pub fn append(&mut self, other: &Digest) {
        self.hash = addmod(mulmod(self.hash, other.pow), other.hash);
        self.pow = mulmod(self.pow, other.pow);
    }
}

fn pow(mut e: u64) -> u64 {
    let (mut r, mut b) = (1u64, B);
    while e > 0 {
        if e & 1 == 1 {
            r = mulmod(r, b);
        }
        b = mulmod(b, b);
        e >>= 1;
    }
    r
}

/// (row, column in bytes), ordered by row then column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub row: u32,
    pub column: u32,
}

impl AddAssign for Point {
    fn add_assign(&mut self, o: Point) {
        if o.row == 0 {
            self.column += o.column;
        } else {
            self.row += o.row;
            self.column = o.column;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextSummary {
    pub len: u64,
    pub chars: u64,
    pub len_utf16: u64,
    pub lines: Point,
    pub first_line_chars: u32,
    pub last_line_chars: u32,
    pub longest_row: u32,
    pub longest_row_chars: u32,
    pub digest: Digest,
}

#[inline]
fn count_chars(s: &[u8]) -> (u64, u64) {
    // chars = bytes that are not UTF-8 continuation bytes; UTF-16 adds one unit per 4-byte sequence
    let chars = s.iter().filter(|&&b| (b as i8) >= -0x40).count() as u64;
    let quads = s.iter().filter(|&&b| b >= 0xf0).count() as u64;
    (chars, chars + quads)
}

impl TextSummary {
    pub fn of(s: &[u8]) -> TextSummary {
        let mut t = TextSummary {
            len: s.len() as u64,
            digest: Digest::of(s),
            ..Default::default()
        };
        let mut start = 0usize;
        let mut row = 0u32;
        let mut it = memchr::memchr_iter(b'\n', s);
        loop {
            let end = it.next();
            let line = &s[start..end.unwrap_or(s.len())];
            let (c, u) = count_chars(line);
            t.chars += c;
            t.len_utf16 += u;
            let c32 = c as u32;
            if row == 0 {
                t.first_line_chars = c32;
            }
            if row == 0 || c32 > t.longest_row_chars {
                t.longest_row = row;
                t.longest_row_chars = c32;
            }
            match end {
                Some(e) => {
                    // the newline itself: one char, one unit
                    t.chars += 1;
                    t.len_utf16 += 1;
                    start = e + 1;
                    row += 1;
                }
                None => {
                    t.last_line_chars = c32;
                    t.lines = Point {
                        row,
                        column: line.len() as u32,
                    };
                    break;
                }
            }
        }
        t
    }
}

impl AddAssign<&TextSummary> for TextSummary {
    fn add_assign(&mut self, o: &TextSummary) {
        let joined = self.last_line_chars + o.first_line_chars;
        if joined > self.longest_row_chars {
            self.longest_row = self.lines.row;
            self.longest_row_chars = joined;
        }
        if o.longest_row_chars > self.longest_row_chars {
            self.longest_row = self.lines.row + o.longest_row;
            self.longest_row_chars = o.longest_row_chars;
        }
        if self.lines.row == 0 {
            self.first_line_chars += o.first_line_chars;
        }
        if o.lines.row == 0 {
            self.last_line_chars += o.first_line_chars;
        } else {
            self.last_line_chars = o.last_line_chars;
        }
        self.len += o.len;
        self.chars += o.chars;
        self.len_utf16 += o.len_utf16;
        self.lines += o.lines;
        self.digest.append(&o.digest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_compose() {
        let s = "héllo\nwörld 😀 x\n\nlong line here\nend".as_bytes();
        let whole = TextSummary::of(s);
        for cut in 0..=s.len() {
            if cut < s.len() && (s[cut] as i8) < -0x40 {
                continue;
            }
            let mut a = TextSummary::of(&s[..cut]);
            a += &TextSummary::of(&s[cut..]);
            assert_eq!(a, whole, "cut {cut}");
        }
        assert_eq!(whole.lines.row, 4);
        assert_eq!(whole.longest_row, 3);
        assert_eq!(
            whole.chars as usize,
            std::str::from_utf8(s).unwrap().chars().count()
        );
        assert_eq!(
            whole.len_utf16 as usize,
            std::str::from_utf8(s).unwrap().encode_utf16().count()
        );
    }
}
