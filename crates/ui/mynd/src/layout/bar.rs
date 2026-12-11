//! A bar's fit (a status bar, a title row): which of its segments fit a width, and where its one cuttable segment is
//! cut. Moved from `sja::bar`; the track layout uses it for a row with a cuttable text.

/// One segment as measured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seg {
    /// Its rank in the drop order (lower goes first), or `None`: dropped only when nothing else fits.
    pub drop: Option<i64>,
    pub width: i64,
    pub cut: Option<Cut>,
}

/// The cuttable segment's parts: the room either side of its text that stays, and its characters' widths in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cut {
    pub extra: i64,
    pub chars: Vec<i64>,
}

/// A bar to lay out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    pub width: i64,
    pub pad: i64,
    pub space: i64,
    pub left_sep: i64,
    pub right_sep: i64,
    pub ellipsis: i64,
    pub cut_min: i64,
    pub columns: bool,
    pub left: Vec<Seg>,
    pub right: Vec<Seg>,
    pub center: Option<Center>,
}

/// A centred segment: its width, the least gap either side, and the right run's width the centring assumes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Center {
    pub width: i64,
    pub gap: i64,
    pub room: i64,
}

/// Where the centred segment went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    pub kept: bool,
    pub before: i64,
    pub after: i64,
}

/// Where the cuttable segment is cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cutting {
    pub index: usize,
    pub keep: usize,
    pub ellipsis: bool,
    pub width: i64,
}

/// The layout: the kept segments' indices, the cut, the right run's width, the centred segment's place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fit {
    pub left: Vec<usize>,
    pub right: Vec<usize>,
    pub cut: Option<Cutting>,
    pub right_width: i64,
    pub center: Option<Placed>,
}

/// The run being laid out: each segment's current width and whether it went.
struct Run {
    widths: Vec<i64>,
    gone: Vec<bool>,
}

impl Run {
    fn new(segs: &[Seg]) -> Run {
        Run {
            widths: segs.iter().map(|s| s.width).collect(),
            gone: vec![false; segs.len()],
        }
    }
    /// The kept segments' total width and count.
    fn sum(&self) -> (i64, i64) {
        self.widths
            .iter()
            .zip(&self.gone)
            .filter(|(_, g)| !**g)
            .fold((0, 0), |(w, n), (x, _)| (w + x, n + 1))
    }
    fn width(&self, sep: i64) -> i64 {
        let (w, n) = self.sum();
        w + if n > 1 { sep * (n - 1) } else { 0 }
    }
    fn last_kept(&self, skip: Option<usize>) -> Option<usize> {
        (0..self.gone.len())
            .rev()
            .find(|&i| !self.gone[i] && Some(i) != skip)
    }
    fn kept(&self) -> Vec<usize> {
        (0..self.gone.len()).filter(|&i| !self.gone[i]).collect()
    }
}

/// Lay a bar out. In order: the segments of the drop order go, first ranked first, while the bar is too wide; then
/// the cuttable segment is cut, but not below the spec's minimum; then the others go, the right run's last first, then
/// the left run's last (the cuttable one never); last the cuttable segment is cut as far as it takes. A centred
/// segment is placed after the fit, between the runs, or left out when its gaps would touch them.
pub fn fit(spec: &Spec) -> Fit {
    let mut left = Run::new(&spec.left);
    let mut right = Run::new(&spec.right);
    let total = |l: &Run, r: &Run| {
        let (ln, rn) = (l.sum().1, r.sum().1);
        2 * spec.pad
            + l.width(spec.left_sep)
            + r.width(spec.right_sep)
            + if rn > 0 {
                spec.space * if ln > 0 { 2 } else { 1 }
            } else {
                0
            }
    };
    let cuttable = spec.left.iter().position(|s| s.cut.is_some());
    let mut cutting: Option<Cutting> = None;
    // 1. the drop order, first ranked first
    let mut ranks: Vec<i64> = spec
        .left
        .iter()
        .chain(&spec.right)
        .filter_map(|s| s.drop)
        .collect();
    ranks.sort_unstable();
    ranks.dedup();
    for rank in ranks {
        if total(&left, &right) <= spec.width {
            break;
        }
        for (run, segs) in [(&mut left, &spec.left), (&mut right, &spec.right)] {
            for (i, s) in segs.iter().enumerate() {
                if s.drop == Some(rank) {
                    run.gone[i] = true;
                }
            }
        }
    }
    // 2. the cuttable segment cut, not below the minimum
    if total(&left, &right) > spec.width {
        cut_to(
            spec,
            &mut left,
            &right,
            cuttable,
            spec.cut_min,
            &mut cutting,
            total,
        );
    }
    // 3. the others go: the right run's last, then the left run's last but the cuttable one
    while total(&left, &right) > spec.width {
        if let Some(i) = right.last_kept(None) {
            right.gone[i] = true;
        } else if let Some(i) = left.last_kept(cuttable) {
            left.gone[i] = true;
        } else {
            break;
        }
    }
    // 4. the cuttable segment cut as far as it takes
    if total(&left, &right) > spec.width {
        cut_to(
            spec,
            &mut left,
            &right,
            cuttable,
            spec.space,
            &mut cutting,
            total,
        );
    }
    let (left_width, right_width) = (left.width(spec.left_sep), right.width(spec.right_sep));
    Fit {
        left: left.kept(),
        right: right.kept(),
        right_width,
        cut: cutting.filter(|c| !left.gone[c.index]),
        center: spec
            .center
            .as_ref()
            .map(|c| place(spec.width, left_width, right_width, c)),
    }
}

/// Centre C between a left run LEFT wide and the room its spec assumes on the right, in WIDTH; it stays only with its
/// gap clear of both runs (RIGHT, the right run as it is).
fn place(width: i64, left: i64, right: i64, c: &Center) -> Placed {
    let start = left + c.gap + (width - left - c.gap - c.width - c.gap - c.room) / 2;
    if start >= left + c.gap && start + c.width + c.gap + right <= width {
        Placed {
            kept: true,
            before: start - left,
            after: width - start - c.width - right,
        }
    } else {
        Placed {
            kept: false,
            before: width - left - right,
            after: 0,
        }
    }
}

/// Cut the cuttable segment at INDEX so the bar fits, but not below MIN (and one space).
fn cut_to(
    spec: &Spec,
    left: &mut Run,
    right: &Run,
    index: Option<usize>,
    min: i64,
    cutting: &mut Option<Cutting>,
    total: impl Fn(&Run, &Run) -> i64,
) {
    let Some(i) = index.filter(|&i| !left.gone[i]) else {
        return;
    };
    let Some(cut) = spec.left[i].cut.as_ref() else {
        return;
    };
    let excess = total(left, right) - spec.width;
    let now = left.widths[i];
    if excess <= 0 {
        return;
    }
    let target = min.max(spec.space).max(now - excess);
    if target >= now {
        return;
    }
    let (keep, ellipsis, width) = cut_text(spec, cut, target);
    left.widths[i] = width;
    *cutting = Some(Cutting {
        index: i,
        keep,
        ellipsis,
        width,
    });
}

/// The cuttable segment's text cut to fit TARGET with its room: (characters kept, the ellipsis, the new width).
fn cut_text(spec: &Spec, cut: &Cut, target: i64) -> (usize, bool, i64) {
    let room = target - cut.extra;
    let longest = |limit: i64| {
        let mut w = 0;
        let mut n = 0;
        for &c in &cut.chars {
            if w + c > limit {
                break;
            }
            w += c;
            n += 1;
        }
        (n, w)
    };
    if spec.columns {
        // the ellipsis only when it fits the room
        if spec.ellipsis > room {
            let (n, w) = longest(room.max(0));
            return (n, false, cut.extra + w);
        }
        let (n, w) = longest(room - spec.ellipsis);
        return (n, true, cut.extra + w + spec.ellipsis);
    }
    if room <= 0 {
        return (0, false, 0);
    }
    match longest(room - spec.ellipsis) {
        (0, _) => (0, false, 0),
        (n, w) => (n, true, cut.extra + w + spec.ellipsis),
    }
}
