// This table is the source of the kit's components: no generator writes it. Change it by hand
// (docs/develop/design-system.md).
//! The kit's components as tables: what `kit` expands rows from (`docs/develop/hub.md`, "The kit").
//! A variant slice names variant values (`&["tree"]`) and, optionally, a density (`"compact"`,
//! `"comfortable"`, the default, or `"roomy"`); an axis it leaves out takes the component's default.

use crate::faces::FaceId;

/// A component of the kit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CompId {
    /// `row`
    Row,
    /// `button`
    Button,
    /// `key-hint`
    KeyHint,
    /// `agent-mark`
    AgentMark,
    /// `progress`
    Progress,
    /// `section-header`
    SectionHeader,
    /// `card`
    Card,
    /// `chip`
    Chip,
    /// `status-dot`
    StatusDot,
    /// `range-bar`
    RangeBar,
    /// `time-axis`
    TimeAxis,
    /// `tab`
    Tab,
    /// `question-card`
    QuestionCard,
    /// `segmented`
    Segmented,
    /// `diff-block`
    DiffBlock,
    /// `empty-state`
    EmptyState,
    /// `text-input`
    TextInput,
    /// `rail-item`
    RailItem,
    /// `toast`
    Toast,
    /// `tooltip`
    Tooltip,
}

/// A state of the state table (on the wire, its name: `"selected-inactive"`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    #[default]
    /// `rest`
    Rest,
    /// `hover`
    Hover,
    /// `pressed`
    Pressed,
    /// `selected`
    Selected,
    /// `selected-inactive`
    SelectedInactive,
    /// `focus-visible`
    FocusVisible,
    /// `disabled`
    Disabled,
}

/// Each state but rest, with the semantic face that draws it.
pub const STATES: [(State, FaceId); 6] = [
    (State::Hover, FaceId::Hover),
    (State::Pressed, FaceId::SelectedQuiet),
    (State::Selected, FaceId::Selected),
    (State::SelectedInactive, FaceId::SelectedInactive),
    (State::FocusVisible, FaceId::Focus),
    (State::Disabled, FaceId::TextDisabled),
];

/// A component's geometry, in logical px (the tty padding in characters).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geom {
    /// The height of the component's line.
    pub height: u16,
    /// Padding at the start and the end.
    pub pad: (u16, u16),
    /// The gap between its parts.
    pub gap: u16,
    /// Whether it has a box (an edge).
    pub boxed: bool,
    /// Its corner radius.
    pub radius: u16,
    /// Action-carrying padding at each side.
    pub hit: u16,
    /// The indent of one level (tree rows).
    pub indent: u16,
    /// Padding on a terminal, in characters.
    pub tty_pad: u8,
    /// The indent of one level on a terminal, in characters (tree rows).
    pub tty_indent: u8,
    /// The glyph a terminal draws, by its name in `drgnx-face-glyphs`.
    pub glyph: Option<&'static str>,
    /// The twisty's glyphs, closed and open, by their names in `drgnx-face-glyphs`.
    pub twisty: Option<(&'static str, &'static str)>,
}

/// The glyphs the components name: `(name, Unicode, ASCII)`, from the standard table (`drgnx-ui--default-glyphs`);
/// the env's glyphs (`KitEnv::glyphs`) take precedence.
pub const GLYPHS: [(&str, &str, &str); 29] = [
    ("chevron-right", "›", ">"),
    ("chevron-down", "⌄", "v"),
    ("bar-left", "", "["),
    ("bar-full", "█", "#"),
    ("bar-1", "▏", ""),
    ("bar-2", "▎", ""),
    ("bar-3", "▍", ""),
    ("bar-4", "▌", ""),
    ("bar-5", "▋", ""),
    ("bar-6", "▊", ""),
    ("bar-7", "▉", ""),
    ("bar-empty", "░", "-"),
    ("bar-right", "", "]"),
    ("progress-0", "○", "0"),
    ("progress-1", "◔", "1"),
    ("progress-2", "◑", "2"),
    ("progress-3", "◕", "3"),
    ("progress-4", "●", "4"),
    ("ok", "✓", "+"),
    ("busy", "◎", "@"),
    ("dot", "●", "*"),
    ("circle", "○", "o"),
    ("fail", "✕", "X"),
    ("range-light", "▓", "="),
    ("range-late", "▌", "!"),
    ("range-forecast", "┄", "."),
    ("seg-think", "·", "."),
    ("axis-now", "│", "|"),
    ("close", "×", "x"),
];

/// The whole standard glyph table (`drgnx-ui--default-glyphs`): `(name, Unicode, ASCII)`. A tab's icon is looked
/// up here when the env has no glyph of its name, as the Lisp kit's tab does; other components keep [`GLYPHS`].
pub const ALL_GLYPHS: [(&str, &str, &str); 151] = [
    ("handle", "⠿", "::"),
    ("close", "×", "x"),
    ("branch", "⑂", "Y"),
    ("warning", "⚠", "!"),
    ("ok", "✓", "+"),
    ("busy", "◎", "@"),
    ("waiting", "◐", "?"),
    ("paused", "⏸", "||"),
    ("ahead", "↑", "^"),
    ("behind", "↓", "v"),
    ("dot", "●", "*"),
    ("circle", "○", "o"),
    ("sep", " · ", " | "),
    ("flag", "⚑", "#"),
    ("newline", "⏎", "\\n"),
    ("dash", "—", "--"),
    ("arrow-left", "←", "<-"),
    ("empty-set", "∅", "{}"),
    ("diamond", "◆", "<>"),
    ("search", "⌕", "/"),
    ("bullet", "•", ">"),
    ("minimize", "–", "-"),
    ("maximize", "▢", "[]"),
    ("fail", "✕", "X"),
    ("stopped", "■", "#"),
    ("dismiss", "×", "x"),
    ("unqueue", "−", "-"),
    ("info", "ℹ", "i"),
    ("warn", "⚠", "!"),
    ("cloud", "☁", "c"),
    ("package", "⬡", "P"),
    ("plugin", "◆", "&"),
    ("module", "▣", "M"),
    ("refused", "⛔", "X"),
    ("note", "✎", "n"),
    ("changed", "↻", "~"),
    ("hook-busy", "⏳", "..."),
    ("match-previous", "↑", "^"),
    ("match-next", "↓", "v"),
    ("rename-symbol", "⟨⟩", "<>"),
    ("dropdown", "▾", "v"),
    ("changed-lines", "±", "+-"),
    ("save-search", "☆", "*"),
    ("bar-left", "", "["),
    ("bar-full", "█", "#"),
    ("bar-empty", "░", "-"),
    ("bar-right", "", "]"),
    ("bar-1", "▏", ""),
    ("bar-2", "▎", ""),
    ("bar-3", "▍", ""),
    ("bar-4", "▌", ""),
    ("bar-5", "▋", ""),
    ("bar-6", "▊", ""),
    ("bar-7", "▉", ""),
    ("progress-0", "○", "0"),
    ("progress-1", "◔", "1"),
    ("progress-2", "◑", "2"),
    ("progress-3", "◕", "3"),
    ("progress-4", "●", "4"),
    ("range-light", "▓", "="),
    ("range-late", "▌", "!"),
    ("range-forecast", "┄", "."),
    ("axis-now", "│", "|"),
    ("seg-think", "·", "."),
    ("file-code", "‹›", "<>"),
    ("file-text", "≡", "="),
    ("file-cog", "⚙", "*"),
    ("file-image", "▣", "#"),
    ("file-archive", "▥", "z"),
    ("file", "▯", "-"),
    ("folder", "▪", "/"),
    ("folder-open", "▫", "/"),
    ("folder-git-2", "▪", "/"),
    ("chevron-right", "›", ">"),
    ("chevron-left", "‹", "<"),
    ("chevron-down", "⌄", "v"),
    ("chevron-up", "⌃", "^"),
    ("plus", "+", "+"),
    ("minus", "−", "-"),
    ("ellipsis", "…", "..."),
    ("x", "×", "x"),
    ("check", "✓", "+"),
    ("replace-all", "⇗", "/"),
    ("git-branch", "⑂", "Y"),
    ("git-merge", "⑃", "Y"),
    ("git-pull-request", "⇄", "<>"),
    ("git-commit-horizontal", "○", "o"),
    ("circle-x", "✕", "X"),
    ("triangle-alert", "⚠", "!"),
    ("circle-check", "✓", "+"),
    ("circle-alert", "!", "!"),
    ("layers", "☰", "="),
    ("grip-vertical", "⠿", "::"),
    ("maximize-2", "▢", "[]"),
    ("move", "✥", "+"),
    ("minimize-2", "–", "-"),
    ("message-square", "▭", "m"),
    ("scroll-text", "≣", "="),
    ("list-checks", "☑", "x"),
    ("monitor", "▭", "M"),
    ("laptop", "▭", "L"),
    ("server", "☰", "S"),
    ("globe", "◍", "@"),
    ("brain", "◉", "B"),
    ("lightbulb", "◌", "i"),
    ("pencil", "✎", "e"),
    ("clock", "◷", "t"),
    ("bot", "◈", "b"),
    ("pin", "⌖", "p"),
    ("circle-dot", "◉", "o"),
    ("play", "▶", ">"),
    ("pause", "⏸", "||"),
    ("git-fork", "⑂", "Y"),
    ("arrow-up", "↑", "^"),
    ("sparkle", "✦", "*"),
    ("square", "■", "#"),
    ("refresh-cw", "↻", "r"),
    ("trash-2", "⌫", "d"),
    ("copy", "⎘", "c"),
    ("settings", "⚙", "*"),
    ("terminal", "›_", ">_"),
    ("bell", "◔", "!"),
    ("eye", "◉", "o"),
    ("lock", "▮", "#"),
    ("tag", "⌗", "#"),
    ("shield", "⛨", "!"),
    ("panel-right", "◫", "|"),
    ("panel-left", "◧", "|="),
    ("panel-bottom", "▬", "_"),
    ("menu", "☰", "="),
    ("triangle", "▲", "^"),
    ("hexagon", "⬢", "H"),
    ("star", "★", "*"),
    ("flask-conical", "⚗", "T"),
    ("redo-dot", "↷", ">"),
    ("arrow-down-to-dot", "↓", "v"),
    ("arrow-up-from-dot", "↑", "^"),
    ("rotate-ccw", "↺", "r"),
    ("bug", "✱", "*"),
    ("unplug", "⏏", "x"),
    ("send", "➤", ">"),
    ("key", "⚿", "k"),
    ("inbox", "⊔", "u"),
    ("braces", "{}", "{}"),
    ("workflow", "⧉", "#"),
    ("square-function", "ƒ", "f"),
    ("type", "◇", "T"),
    ("wand", "#", "#"),
    ("variable", "≡", "="),
    ("plug", "◆", "&"),
    ("blocks", "▣", "M"),
];

const DENSITIES: [&str; 3] = ["compact", "comfortable", "roomy"];

/// The index of VARIANT's combination of AXES (each axis's DEFAULTS where VARIANT names none of its values),
/// the last axis varying fastest, and the density's index.
fn index(axes: &[&[&str]], defaults: &[usize], variant: &[&str]) -> (usize, usize) {
    let mut i = 0;
    for (axis, default) in axes.iter().zip(defaults) {
        let k = axis.iter().position(|v| variant.contains(v)).unwrap_or(*default);
        i = i * axis.len() + k;
    }
    let d = DENSITIES.iter().position(|d| variant.contains(d)).unwrap_or(1);
    (i, d)
}

const ROW_AXES: &[&[&str]] = &[&["list", "tree", "map"]];
const ROW_DEFAULTS: &[usize] = &[0];
const ROW_GEOM: [[Geom; 3]; 3] = [
    [
        Geom { height: 22, pad: (6, 6), gap: 6, boxed: false, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
        Geom { height: 26, pad: (6, 6), gap: 6, boxed: false, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
        Geom { height: 30, pad: (6, 6), gap: 6, boxed: false, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
    ],
    [
        Geom { height: 22, pad: (6, 6), gap: 6, boxed: false, radius: 6, hit: 0, indent: 12, tty_pad: 1, tty_indent: 2, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
        Geom { height: 26, pad: (6, 6), gap: 6, boxed: false, radius: 6, hit: 0, indent: 12, tty_pad: 1, tty_indent: 2, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
        Geom { height: 30, pad: (6, 6), gap: 6, boxed: false, radius: 6, hit: 0, indent: 14, tty_pad: 1, tty_indent: 2, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
    ],
    [
        Geom { height: 22, pad: (6, 6), gap: 6, boxed: false, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
        Geom { height: 26, pad: (6, 6), gap: 6, boxed: false, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
        Geom { height: 30, pad: (6, 6), gap: 6, boxed: false, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
    ],
];
const ROW_LABEL: [Option<&str>; 3] = [None, None, None];
const ROW_FACE: [FaceId; 3] = [FaceId::KitRow, FaceId::KitRow, FaceId::KitRow];

const BUTTON_AXES: &[&[&str]] = &[&["primary", "secondary", "quiet", "danger"], &["md", "sm"]];
const BUTTON_DEFAULTS: &[usize] = &[1, 0];
const BUTTON_GEOM: [[Geom; 3]; 8] = [
    [
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 26, pad: (12, 12), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 22, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 4, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const BUTTON_LABEL: [Option<&str>; 8] = [None, None, None, None, None, None, None, None];
const BUTTON_FACE: [FaceId; 8] = [FaceId::KitButtonPrimary, FaceId::KitButtonPrimary, FaceId::KitButtonSecondary, FaceId::KitButtonSecondary, FaceId::KitButtonQuiet, FaceId::KitButtonQuiet, FaceId::KitButtonDanger, FaceId::KitButtonDanger];

const KEY_HINT_AXES: &[&[&str]] = &[&["cap", "menu"]];
const KEY_HINT_DEFAULTS: &[usize] = &[0];
const KEY_HINT_GEOM: [[Geom; 3]; 2] = [
    [
        Geom { height: 0, pad: (5, 5), gap: 0, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (5, 5), gap: 0, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (5, 5), gap: 0, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 4, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 4, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 4, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const KEY_HINT_LABEL: [Option<&str>; 2] = [Some("key"), Some("key")];
const KEY_HINT_FACE: [FaceId; 2] = [FaceId::KitKeyHintCap, FaceId::KitKeyHintMenu];

const AGENT_MARK_AXES: &[&[&str]] = &[];
const AGENT_MARK_DEFAULTS: &[usize] = &[];
const AGENT_MARK_GEOM: [[Geom; 3]; 1] = [
    [
        Geom { height: 0, pad: (5, 5), gap: 0, boxed: false, radius: 4, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (5, 5), gap: 0, boxed: false, radius: 4, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (5, 5), gap: 0, boxed: false, radius: 4, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const AGENT_MARK_LABEL: [Option<&str>; 1] = [Some("agent")];
const AGENT_MARK_FACE: [FaceId; 1] = [FaceId::KitAgentMark];

const PROGRESS_AXES: &[&[&str]] = &[&["bar", "ring", "meter"]];
const PROGRESS_DEFAULTS: &[usize] = &[0];
const PROGRESS_GEOM: [[Geom; 3]; 3] = [
    [
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const PROGRESS_LABEL: [Option<&str>; 3] = [Some("percent"), Some("percent"), Some("percent")];
const PROGRESS_FACE: [FaceId; 3] = [FaceId::KitProgress, FaceId::KitProgress, FaceId::KitProgress];

const SECTION_HEADER_AXES: &[&[&str]] = &[&["no", "yes"]];
const SECTION_HEADER_DEFAULTS: &[usize] = &[0];
const SECTION_HEADER_GEOM: [[Geom; 3]; 2] = [
    [
        Geom { height: 26, pad: (6, 6), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
        Geom { height: 26, pad: (6, 6), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
        Geom { height: 26, pad: (6, 6), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
    ],
    [
        Geom { height: 26, pad: (6, 6), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
        Geom { height: 26, pad: (6, 6), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
        Geom { height: 26, pad: (6, 6), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: Some(("chevron-right", "chevron-down")) },
    ],
];
const SECTION_HEADER_LABEL: [Option<&str>; 2] = [Some("section"), Some("section, collapsible")];
const SECTION_HEADER_FACE: [FaceId; 2] = [FaceId::KitSectionHeader, FaceId::KitSectionHeader];

const CARD_AXES: &[&[&str]] = &[&["plain", "needs-you", "selected"], &["single", "top", "mid", "bottom"]];
const CARD_DEFAULTS: &[usize] = &[0, 0];
const CARD_GEOM: [[Geom; 3]; 12] = [
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 0, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const CARD_LABEL: [Option<&str>; 12] = [None, None, None, None, None, None, None, None, None, None, None, None];
const CARD_FACE: [FaceId; 12] = [FaceId::KitCardPlainSingle, FaceId::KitCardPlainTop, FaceId::KitCardPlainMid, FaceId::KitCardPlainBottom, FaceId::KitCardNeedsYouSingle, FaceId::KitCardNeedsYouTop, FaceId::KitCardNeedsYouMid, FaceId::KitCardNeedsYouBottom, FaceId::KitCardSelectedSingle, FaceId::KitCardSelectedTop, FaceId::KitCardSelectedMid, FaceId::KitCardSelectedBottom];

const CHIP_AXES: &[&[&str]] = &[&["neutral", "accent", "warn", "ok", "error", "agent"], &["soft", "solid"]];
const CHIP_DEFAULTS: &[usize] = &[0, 0];
const CHIP_GEOM: [[Geom; 3]; 12] = [
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 20, pad: (7, 7), gap: 5, boxed: true, radius: 4, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const CHIP_LABEL: [Option<&str>; 12] = [None, None, None, None, None, None, None, None, None, None, None, None];
const CHIP_FACE: [FaceId; 12] = [FaceId::KitChipNeutralSoft, FaceId::KitChipNeutralSolid, FaceId::KitChipAccentSoft, FaceId::KitChipAccentSolid, FaceId::KitChipWarnSoft, FaceId::KitChipWarnSolid, FaceId::KitChipOkSoft, FaceId::KitChipOkSolid, FaceId::KitChipErrorSoft, FaceId::KitChipErrorSolid, FaceId::Default, FaceId::Default];

const STATUS_DOT_AXES: &[&[&str]] = &[&["done", "running", "needs-you", "idle", "error"]];
const STATUS_DOT_DEFAULTS: &[usize] = &[3];
const STATUS_DOT_GEOM: [[Geom; 3]; 5] = [
    [
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("ok"), twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("ok"), twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("ok"), twisty: None },
    ],
    [
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("busy"), twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("busy"), twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("busy"), twisty: None },
    ],
    [
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("dot"), twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("dot"), twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("dot"), twisty: None },
    ],
    [
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("circle"), twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("circle"), twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("circle"), twisty: None },
    ],
    [
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("fail"), twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("fail"), twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 4, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: Some("fail"), twisty: None },
    ],
];
const STATUS_DOT_LABEL: [Option<&str>; 5] = [Some("done"), Some("running"), Some("needs you"), Some("not started"), Some("error")];
const STATUS_DOT_FACE: [FaceId; 5] = [FaceId::KitStatusDotDone, FaceId::KitStatusDotRunning, FaceId::KitStatusDotNeedsYou, FaceId::KitStatusDotIdle, FaceId::KitStatusDotError];

const RANGE_BAR_AXES: &[&[&str]] = &[&["schedule", "cost", "segment"]];
const RANGE_BAR_DEFAULTS: &[usize] = &[0];
const RANGE_BAR_GEOM: [[Geom; 3]; 3] = [
    [
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 2, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const RANGE_BAR_LABEL: [Option<&str>; 3] = [Some("range"), Some("range"), Some("range")];
const RANGE_BAR_FACE: [FaceId; 3] = [FaceId::KitRangeBar, FaceId::KitRangeBar, FaceId::KitRangeBar];

const TIME_AXIS_AXES: &[&[&str]] = &[];
const TIME_AXIS_DEFAULTS: &[usize] = &[];
const TIME_AXIS_GEOM: [[Geom; 3]; 1] = [
    [
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 0, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const TIME_AXIS_LABEL: [Option<&str>; 1] = [Some("time axis")];
const TIME_AXIS_FACE: [FaceId; 1] = [FaceId::KitTimeAxis];

const TAB_AXES: &[&[&str]] = &[&["editor", "panel"]];
const TAB_DEFAULTS: &[usize] = &[0];
const TAB_GEOM: [[Geom; 3]; 2] = [
    [
        Geom { height: 34, pad: (10, 8), gap: 7, boxed: false, radius: 7, hit: 0, indent: 0, tty_pad: 2, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 34, pad: (10, 8), gap: 7, boxed: false, radius: 7, hit: 0, indent: 0, tty_pad: 2, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 34, pad: (10, 8), gap: 7, boxed: false, radius: 7, hit: 0, indent: 0, tty_pad: 2, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 30, pad: (9, 9), gap: 6, boxed: false, radius: 6, hit: 0, indent: 0, tty_pad: 2, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 30, pad: (9, 9), gap: 6, boxed: false, radius: 6, hit: 0, indent: 0, tty_pad: 2, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 30, pad: (9, 9), gap: 6, boxed: false, radius: 6, hit: 0, indent: 0, tty_pad: 2, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const TAB_LABEL: [Option<&str>; 2] = [Some("modified"), Some("modified")];
const TAB_FACE: [FaceId; 2] = [FaceId::KitTab, FaceId::KitTab];

const QUESTION_CARD_AXES: &[&[&str]] = &[&["permission", "question", "sign-off"]];
const QUESTION_CARD_DEFAULTS: &[usize] = &[0];
const QUESTION_CARD_GEOM: [[Geom; 3]; 3] = [
    [
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const QUESTION_CARD_LABEL: [Option<&str>; 3] = [Some("needs you"), Some("needs you"), Some("needs you")];
const QUESTION_CARD_FACE: [FaceId; 3] = [FaceId::KitQuestionCard, FaceId::KitQuestionCard, FaceId::KitQuestionCard];

const SEGMENTED_AXES: &[&[&str]] = &[];
const SEGMENTED_DEFAULTS: &[usize] = &[];
const SEGMENTED_GEOM: [[Geom; 3]; 1] = [
    [
        Geom { height: 24, pad: (10, 10), gap: 0, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 24, pad: (10, 10), gap: 0, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 24, pad: (10, 10), gap: 0, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const SEGMENTED_LABEL: [Option<&str>; 1] = [Some("selected")];
const SEGMENTED_FACE: [FaceId; 1] = [FaceId::KitSegmented];

const DIFF_BLOCK_AXES: &[&[&str]] = &[&["head", "hunk", "ctx", "add", "del"]];
const DIFF_BLOCK_DEFAULTS: &[usize] = &[2];
const DIFF_BLOCK_GEOM: [[Geom; 3]; 5] = [
    [
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (10, 10), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const DIFF_BLOCK_LABEL: [Option<&str>; 5] = [Some("diff"), Some("diff"), Some("diff"), Some("diff"), Some("diff")];
const DIFF_BLOCK_FACE: [FaceId; 5] = [FaceId::KitDiffBlockHead, FaceId::KitDiffBlockHunk, FaceId::KitDiffBlockCtx, FaceId::KitDiffBlockAdd, FaceId::KitDiffBlockDel];

const EMPTY_STATE_AXES: &[&[&str]] = &[];
const EMPTY_STATE_DEFAULTS: &[usize] = &[];
const EMPTY_STATE_GEOM: [[Geom; 3]; 1] = [
    [
        Geom { height: 0, pad: (0, 0), gap: 8, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 8, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (0, 0), gap: 8, boxed: false, radius: 0, hit: 0, indent: 0, tty_pad: 0, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const EMPTY_STATE_LABEL: [Option<&str>; 1] = [None];
const EMPTY_STATE_FACE: [FaceId; 1] = [FaceId::KitEmptyState];

const TEXT_INPUT_AXES: &[&[&str]] = &[&["single", "multi"], &["single", "top", "mid", "bottom"]];
const TEXT_INPUT_DEFAULTS: &[usize] = &[0, 0];
const TEXT_INPUT_GEOM: [[Geom; 3]; 8] = [
    [
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 28, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 6, boxed: true, radius: 6, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const TEXT_INPUT_LABEL: [Option<&str>; 8] = [Some("text field"), Some("text field"), Some("text field"), Some("text field"), Some("text field"), Some("text field"), Some("text field"), Some("text field")];
const TEXT_INPUT_FACE: [FaceId; 8] = [FaceId::KitTextInput, FaceId::KitTextInput, FaceId::KitTextInput, FaceId::KitTextInput, FaceId::KitTextInput, FaceId::KitTextInputMultiTop, FaceId::KitTextInputMultiMid, FaceId::KitTextInputMultiBottom];

const RAIL_ITEM_AXES: &[&[&str]] = &[];
const RAIL_ITEM_DEFAULTS: &[usize] = &[];
const RAIL_ITEM_GEOM: [[Geom; 3]; 1] = [
    [
        Geom { height: 32, pad: (6, 6), gap: 8, boxed: false, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 32, pad: (6, 6), gap: 8, boxed: false, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 32, pad: (6, 6), gap: 8, boxed: false, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const RAIL_ITEM_LABEL: [Option<&str>; 1] = [Some("changed")];
const RAIL_ITEM_FACE: [FaceId; 1] = [FaceId::KitRailItem];

const TOAST_AXES: &[&[&str]] = &[&["info", "warn", "error"]];
const TOAST_DEFAULTS: &[usize] = &[0];
const TOAST_GEOM: [[Geom; 3]; 3] = [
    [
        Geom { height: 0, pad: (12, 12), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (12, 12), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (12, 12), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (12, 12), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (12, 12), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (12, 12), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
    [
        Geom { height: 0, pad: (12, 12), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (12, 12), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (12, 12), gap: 8, boxed: true, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const TOAST_LABEL: [Option<&str>; 3] = [Some("information"), Some("warning"), Some("error")];
const TOAST_FACE: [FaceId; 3] = [FaceId::KitToast, FaceId::KitToast, FaceId::KitToast];

const TOOLTIP_AXES: &[&[&str]] = &[];
const TOOLTIP_DEFAULTS: &[usize] = &[];
const TOOLTIP_GEOM: [[Geom; 3]; 1] = [
    [
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: false, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: false, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
        Geom { height: 0, pad: (8, 8), gap: 8, boxed: false, radius: 8, hit: 0, indent: 0, tty_pad: 1, tty_indent: 0, glyph: None, twisty: None },
    ],
];
const TOOLTIP_LABEL: [Option<&str>; 1] = [None];
const TOOLTIP_FACE: [FaceId; 1] = [FaceId::KitTooltip];

/// Component ID's geometry for VARIANT.
pub fn geom(id: CompId, variant: &[&str]) -> Geom {
    match id {
        CompId::Row => {
            let (i, d) = index(ROW_AXES, ROW_DEFAULTS, variant);
            ROW_GEOM[i][d]
        }
        CompId::Button => {
            let (i, d) = index(BUTTON_AXES, BUTTON_DEFAULTS, variant);
            BUTTON_GEOM[i][d]
        }
        CompId::KeyHint => {
            let (i, d) = index(KEY_HINT_AXES, KEY_HINT_DEFAULTS, variant);
            KEY_HINT_GEOM[i][d]
        }
        CompId::AgentMark => {
            let (i, d) = index(AGENT_MARK_AXES, AGENT_MARK_DEFAULTS, variant);
            AGENT_MARK_GEOM[i][d]
        }
        CompId::Progress => {
            let (i, d) = index(PROGRESS_AXES, PROGRESS_DEFAULTS, variant);
            PROGRESS_GEOM[i][d]
        }
        CompId::SectionHeader => {
            let (i, d) = index(SECTION_HEADER_AXES, SECTION_HEADER_DEFAULTS, variant);
            SECTION_HEADER_GEOM[i][d]
        }
        CompId::Card => {
            let (i, d) = index(CARD_AXES, CARD_DEFAULTS, variant);
            CARD_GEOM[i][d]
        }
        CompId::Chip => {
            let (i, d) = index(CHIP_AXES, CHIP_DEFAULTS, variant);
            CHIP_GEOM[i][d]
        }
        CompId::StatusDot => {
            let (i, d) = index(STATUS_DOT_AXES, STATUS_DOT_DEFAULTS, variant);
            STATUS_DOT_GEOM[i][d]
        }
        CompId::RangeBar => {
            let (i, d) = index(RANGE_BAR_AXES, RANGE_BAR_DEFAULTS, variant);
            RANGE_BAR_GEOM[i][d]
        }
        CompId::TimeAxis => {
            let (i, d) = index(TIME_AXIS_AXES, TIME_AXIS_DEFAULTS, variant);
            TIME_AXIS_GEOM[i][d]
        }
        CompId::Tab => {
            let (i, d) = index(TAB_AXES, TAB_DEFAULTS, variant);
            TAB_GEOM[i][d]
        }
        CompId::QuestionCard => {
            let (i, d) = index(QUESTION_CARD_AXES, QUESTION_CARD_DEFAULTS, variant);
            QUESTION_CARD_GEOM[i][d]
        }
        CompId::Segmented => {
            let (i, d) = index(SEGMENTED_AXES, SEGMENTED_DEFAULTS, variant);
            SEGMENTED_GEOM[i][d]
        }
        CompId::DiffBlock => {
            let (i, d) = index(DIFF_BLOCK_AXES, DIFF_BLOCK_DEFAULTS, variant);
            DIFF_BLOCK_GEOM[i][d]
        }
        CompId::EmptyState => {
            let (i, d) = index(EMPTY_STATE_AXES, EMPTY_STATE_DEFAULTS, variant);
            EMPTY_STATE_GEOM[i][d]
        }
        CompId::TextInput => {
            let (i, d) = index(TEXT_INPUT_AXES, TEXT_INPUT_DEFAULTS, variant);
            TEXT_INPUT_GEOM[i][d]
        }
        CompId::RailItem => {
            let (i, d) = index(RAIL_ITEM_AXES, RAIL_ITEM_DEFAULTS, variant);
            RAIL_ITEM_GEOM[i][d]
        }
        CompId::Toast => {
            let (i, d) = index(TOAST_AXES, TOAST_DEFAULTS, variant);
            TOAST_GEOM[i][d]
        }
        CompId::Tooltip => {
            let (i, d) = index(TOOLTIP_AXES, TOOLTIP_DEFAULTS, variant);
            TOOLTIP_GEOM[i][d]
        }
    }
}

/// The word a screen reader speaks for component ID in VARIANT, if it has one.
pub fn label(id: CompId, variant: &[&str]) -> Option<&'static str> {
    match id {
        CompId::Row => ROW_LABEL[index(ROW_AXES, ROW_DEFAULTS, variant).0],
        CompId::Button => BUTTON_LABEL[index(BUTTON_AXES, BUTTON_DEFAULTS, variant).0],
        CompId::KeyHint => KEY_HINT_LABEL[index(KEY_HINT_AXES, KEY_HINT_DEFAULTS, variant).0],
        CompId::AgentMark => AGENT_MARK_LABEL[index(AGENT_MARK_AXES, AGENT_MARK_DEFAULTS, variant).0],
        CompId::Progress => PROGRESS_LABEL[index(PROGRESS_AXES, PROGRESS_DEFAULTS, variant).0],
        CompId::SectionHeader => SECTION_HEADER_LABEL[index(SECTION_HEADER_AXES, SECTION_HEADER_DEFAULTS, variant).0],
        CompId::Card => CARD_LABEL[index(CARD_AXES, CARD_DEFAULTS, variant).0],
        CompId::Chip => CHIP_LABEL[index(CHIP_AXES, CHIP_DEFAULTS, variant).0],
        CompId::StatusDot => STATUS_DOT_LABEL[index(STATUS_DOT_AXES, STATUS_DOT_DEFAULTS, variant).0],
        CompId::RangeBar => RANGE_BAR_LABEL[index(RANGE_BAR_AXES, RANGE_BAR_DEFAULTS, variant).0],
        CompId::TimeAxis => TIME_AXIS_LABEL[index(TIME_AXIS_AXES, TIME_AXIS_DEFAULTS, variant).0],
        CompId::Tab => TAB_LABEL[index(TAB_AXES, TAB_DEFAULTS, variant).0],
        CompId::QuestionCard => QUESTION_CARD_LABEL[index(QUESTION_CARD_AXES, QUESTION_CARD_DEFAULTS, variant).0],
        CompId::Segmented => SEGMENTED_LABEL[index(SEGMENTED_AXES, SEGMENTED_DEFAULTS, variant).0],
        CompId::DiffBlock => DIFF_BLOCK_LABEL[index(DIFF_BLOCK_AXES, DIFF_BLOCK_DEFAULTS, variant).0],
        CompId::EmptyState => EMPTY_STATE_LABEL[index(EMPTY_STATE_AXES, EMPTY_STATE_DEFAULTS, variant).0],
        CompId::TextInput => TEXT_INPUT_LABEL[index(TEXT_INPUT_AXES, TEXT_INPUT_DEFAULTS, variant).0],
        CompId::RailItem => RAIL_ITEM_LABEL[index(RAIL_ITEM_AXES, RAIL_ITEM_DEFAULTS, variant).0],
        CompId::Toast => TOAST_LABEL[index(TOAST_AXES, TOAST_DEFAULTS, variant).0],
        CompId::Tooltip => TOOLTIP_LABEL[index(TOOLTIP_AXES, TOOLTIP_DEFAULTS, variant).0],
    }
}

/// The face of component ID in VARIANT: its kit face, or `default` when it has none.
pub fn face(id: CompId, variant: &[&str]) -> FaceId {
    match id {
        CompId::Row => ROW_FACE[index(ROW_AXES, ROW_DEFAULTS, variant).0],
        CompId::Button => BUTTON_FACE[index(BUTTON_AXES, BUTTON_DEFAULTS, variant).0],
        CompId::KeyHint => KEY_HINT_FACE[index(KEY_HINT_AXES, KEY_HINT_DEFAULTS, variant).0],
        CompId::AgentMark => AGENT_MARK_FACE[index(AGENT_MARK_AXES, AGENT_MARK_DEFAULTS, variant).0],
        CompId::Progress => PROGRESS_FACE[index(PROGRESS_AXES, PROGRESS_DEFAULTS, variant).0],
        CompId::SectionHeader => SECTION_HEADER_FACE[index(SECTION_HEADER_AXES, SECTION_HEADER_DEFAULTS, variant).0],
        CompId::Card => CARD_FACE[index(CARD_AXES, CARD_DEFAULTS, variant).0],
        CompId::Chip => CHIP_FACE[index(CHIP_AXES, CHIP_DEFAULTS, variant).0],
        CompId::StatusDot => STATUS_DOT_FACE[index(STATUS_DOT_AXES, STATUS_DOT_DEFAULTS, variant).0],
        CompId::RangeBar => RANGE_BAR_FACE[index(RANGE_BAR_AXES, RANGE_BAR_DEFAULTS, variant).0],
        CompId::TimeAxis => TIME_AXIS_FACE[index(TIME_AXIS_AXES, TIME_AXIS_DEFAULTS, variant).0],
        CompId::Tab => TAB_FACE[index(TAB_AXES, TAB_DEFAULTS, variant).0],
        CompId::QuestionCard => QUESTION_CARD_FACE[index(QUESTION_CARD_AXES, QUESTION_CARD_DEFAULTS, variant).0],
        CompId::Segmented => SEGMENTED_FACE[index(SEGMENTED_AXES, SEGMENTED_DEFAULTS, variant).0],
        CompId::DiffBlock => DIFF_BLOCK_FACE[index(DIFF_BLOCK_AXES, DIFF_BLOCK_DEFAULTS, variant).0],
        CompId::EmptyState => EMPTY_STATE_FACE[index(EMPTY_STATE_AXES, EMPTY_STATE_DEFAULTS, variant).0],
        CompId::TextInput => TEXT_INPUT_FACE[index(TEXT_INPUT_AXES, TEXT_INPUT_DEFAULTS, variant).0],
        CompId::RailItem => RAIL_ITEM_FACE[index(RAIL_ITEM_AXES, RAIL_ITEM_DEFAULTS, variant).0],
        CompId::Toast => TOAST_FACE[index(TOAST_AXES, TOAST_DEFAULTS, variant).0],
        CompId::Tooltip => TOOLTIP_FACE[index(TOOLTIP_AXES, TOOLTIP_DEFAULTS, variant).0],
    }
}
