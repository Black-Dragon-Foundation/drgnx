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

/// Lay a bar out.
pub fn fit(_spec: &Spec) -> Fit {
    Fit {
        left: Vec::new(),
        right: Vec::new(),
        cut: None,
        right_width: 0,
        center: None,
    }
}
