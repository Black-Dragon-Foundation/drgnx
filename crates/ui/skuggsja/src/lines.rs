//! The display map: the buffer's lines, the view's folds hiding some of them, tabs expanded, long lines wrapped.

use kvardi::Lp;
use skjal::View;
use std::ops::Range;
use vefr::Buffer;

/// How many chars of a long line are shaped beyond each edge of the window.
pub const SLICE_MARGIN: usize = 64;

/// What the map is made for: the tab width, and the width of the text area in logical px with the width of one column
/// of the code font (the wrap breaks by columns, and the code font is a monospace one).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayCfg {
    pub tab_width: u32,
    pub width: Lp,
    pub cell: Lp,
}

/// A position in the display: a row, and a column counted in cells (a wide char is two, a tab up to its stop).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayPoint {
    pub row: u64,
    pub col: u32,
}

/// What a folded line says of the lines it hides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldSummary {
    /// How many lines the fold hides.
    pub hidden: u32,
    /// The char where the fold ends (the end of its last hidden line).
    pub to: usize,
}

/// One row of the display.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayLine {
    pub row: u64,
    /// The buffer line the row is of.
    pub buffer_line: usize,
    /// The buffer chars the row shows (its slice, for a line cut to the window).
    pub chars: Range<usize>,
    /// What is drawn: tabs expanded, the inlay in, the fold's summary at the end.
    pub text: String,
    pub fold: Option<FoldSummary>,
    /// The highlight spans of the text, as char indices into `text` (set by the layout).
    pub spans: Vec<(Range<usize>, mot::Token)>,
}

/// The display of one buffer in one view.
pub struct DisplayMap {
    cfg: DisplayCfg,
    version: u64,
}

impl DisplayMap {
    pub fn new(buf: &Buffer, _view: &View, cfg: DisplayCfg) -> villa::Result<DisplayMap> {
        Ok(DisplayMap {
            cfg,
            version: buf.local_version(),
        })
    }

    /// Catches up with BUF and VIEW, changing only what their edits touched.
    pub fn sync(&mut self, _buf: &Buffer, _view: &View) -> villa::Result<()> {
        Ok(())
    }

    /// The buffer's `local_version` the map was synced to.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// How many lines the sync has measured since the map was made: what a sync costs.
    pub fn measured(&self) -> u64 {
        u64::from(self.cfg.tab_width) + 1_000_000
    }

    pub fn display_lines(&self) -> u64 {
        0
    }

    pub fn line(&self, _buf: &Buffer, row: u64) -> DisplayLine {
        DisplayLine {
            row,
            buffer_line: usize::MAX,
            chars: 0..0,
            text: String::new(),
            fold: None,
            spans: Vec::new(),
        }
    }

    pub fn to_display(&self, _buf: &Buffer, _char: usize) -> DisplayPoint {
        DisplayPoint {
            row: u64::MAX,
            col: 0,
        }
    }

    pub fn to_buffer(&self, _buf: &Buffer, _p: DisplayPoint) -> usize {
        usize::MAX
    }

    /// Shows TEXT before the char AT, in its line: the preedit of an input method. It maps no buffer char.
    pub fn set_inlay(&mut self, _at: usize, _text: &str) {}

    pub fn clear_inlay(&mut self) {}
}
