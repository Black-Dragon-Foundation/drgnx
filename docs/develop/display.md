# The display: folds, tabs, wrap, the visible lines and colour

`skuggsja` (`crates/ui/skuggsja`) turns a text and a view into the rows a pane draws. It draws nothing: the `view` block
of the UI reads its `Visible` and emits the primitives.

## One owner for each thing

| What | Owner | Derived from it |
|---|---|---|
| The text | `vefr::Buffer` | the display map, the line model, the parse |
| The folds, the wrap, the scroll | `skjal::View` (`View.folds` is the one store of folds) | the display map, the line model's hidden ranges |
| The fold commands | `app::folds` (the one writer of `View.folds`) | |

The display map (`DisplayMap`) and the line model (`hlidskjalf::Model`) hold no truth of their own. Each is derived state,
and each can be built again from the text and the view. The crate defines no fold, wrap or scroll.

## Positions

A position is a `vefr` char: counted from 0 over the whole text, with no narrowing. A line is counted from 0. The
`hlidskjalf` model is built from the buffer (`Model::build(&Buffer, tab_width)`), is told each change with
`Model::edit(start, old_end, new_end, &Buffer)`, and answers in chars. It has no C ABI.

## Folds

`skjal::View.folds` holds each fold as two anchors: from the end of its head line to the end of its last line. An edit
moves the anchors with the text (`vefr` carries them over its last 4096 edits).

A reload keeps a fold on its anchors. `Folds::drop_edited` first drops the folds whose head line an edit touched: an
insertion touches a line when it starts at or before the line's end and ends after the line's start, so a whole line
typed above the head touches nothing; a deletion touches it when its cut lies inside the line, not at its start. A fold
whose anchors are older than the edits the text remembers goes too. This rule is an approximation of "the first line
changed": it reads the edits, not the old text. `Folds::rebase` then puts the anchors at the text's version now.

Commands (`app::folds`, in the registry; the handler returns the action and the app applies it):

| Command | What it does |
|---|---|
| `fold.toggle` | Folds the block at the cursor with the blocks inside it, or unfolds it with them when it is folded |
| `fold.all` | Folds every block |
| `fold.none` | Unfolds every block |

The blocks come from the line model: the pack's `folds.scm`, else indentation. The three commands work on a read-only
document: folding changes no text and calls no hub method. After each change `apply` and `reload` tell the model the
hidden ranges (`Model::set_hidden`), so the minimap and the scroll bar count visible lines.

## The display map

`DisplayMap::new(&Buffer, &View, DisplayCfg)` and `sync` give the map for the buffer's lines:

- A fold hides the lines after its head. The head shows its text and a summary: `line 2 ⋯ 3 lines`. A fold inside
  another, or one that overlaps it, adds nothing of its own.
- The empty line after a last newline is no line. The place after that newline is the end of the last row, one column
  past it.
- A tab is blanks up to the next multiple of the tab width. A column is one cell of the code font; a wide char (CJK, an
  emoji) is two. All counts are by grapheme cluster, so a family emoji is one cluster.
- With soft wrap, a row holds `width / cell` cells and breaks after a blank, or between clusters (never inside one) when
  it has none past its indent. The rows after the first are moved in by the line's indent (`DisplayLine::pad`), unless
  that leaves less than half of a row. In Markdown (`DisplayCfg::hang`) the rows of a list item or a quote start under
  its text, past the mark (`wrap::hang`). A row holds at least one cluster. A tab is measured from the start of its row.
- With `words` (the field of a talk), a row holds letters by their width in the interface's font, and breaks after a
  blank. A word that has no room in a row breaks inside.
- `to_display` and `to_buffer` map a char to a row and a column, and back. A char inside a fold is shown at the end of
  the fold's head; a cluster of more than one char is mapped by its start.
- `set_inlay(at, text)` shows TEXT before the char AT, in its line (the preedit of an input method). It maps no buffer
  char and does not change the wrap of its line, so a row may run over by it. `clear_inlay` removes it.

The map holds the `local_version` of the buffer it was synced to (`version`). `sync` asks the buffer for the edits since
that version (`Buffer::edits_since`). With wrap off a sync measures only the lines the edits touched (`measured` counts
them); with wrap on, one edit measures its own lines. A text of up to `EXACT` (5,000) lines is measured whole; above that,
`ensure` measures the lines round the top of the view and the cursor when they are looked at, so that a new width, an
opening and several edits cost no look at each line. A line not measured counts as one row. A version older than the
text remembers is a full build.

Which views wrap is `mynd::WrapRule` (the settings `editor.wrap` and `editor.wrap-languages`), unless the user chose
for a view (`view.toggle-wrap`). The top of a view can be a row within a line (`Scroll::top_sub`). A view that does
not wrap and has a line wider than it has a bar at the lower edge; the width of the widest line is `DisplayMap::widest`
(the measured lines, held by block, and the rows that show).

### The version rule

`layout_visible` on a map older than its buffer returns a `Conflict` error and shapes nothing. Sync the map first.

### Long lines

A line of more than `LONG_LINE` (4096) chars, drawn without wrap, is cut to the window: `DisplayMap::window_line` gives
the chars from the scroll column over the width of the pane, with `SLICE_MARGIN` (64) chars on each side. For such a line
the scroll column counts chars, not cells. A 10 MB line costs the shaping of its visible slice.

## The visible lines

`layout_visible(&DisplayMap, &Buffer, &Window, &Fonts, &mut LineCache, &dyn Highlights)` makes the rows of the window
and `overscan` (8) rows above and below it, shapes each through `stafr::LineCache` (the only way text is shaped here),
and gives each row its highlight spans as char ranges of the drawn text. A row that is not in that range is not shaped.

## Colour

`highlight::Highlighter` parses on the pool with tree-sitter, from the grammars the pack job built.

- **The first paint is plain.** `Highlighter::start` only starts the parse. The spans are empty until a tree of the
  text's version is installed.
- **Versions.** A parse is tagged with the buffer's `local_version`. `sync` installs a finished parse only when the
  document has not moved; a parse of an older version is dropped (`stats().dropped`) and the parse of the new version
  starts. While the tree lags behind the text, the spans are empty again: the colour comes back with the next parse,
  which reuses the tree before it (one `InputEdit` from the old and the new bytes; `stats().incremental`).
- **The tree is the only kept result.** There is no span cache. A layout asks for the spans of its visible chars
  (`Highlights::spans`), mapped to the theme's tokens by `token_for`: the longest known dot-prefix of the capture name
  (`keyword.control` is `keyword`; known: `keyword`, `function`, `string`, `type`, `constant`, `number`, `boolean`,
  `comment`, `punctuation`, `operator`). Spans are tokens, so a theme switch recolours with no new parse.
- **Plain text, with a reason** (`HighlightOff`, told once per session by `Told`): the file is above the setting
  `view.highlight-above` (bytes, default 50 MiB); the language has no grammar loaded; or its pack was fetched by the user
  and has no `highlights.scm` the editor knows.
- **The queries.** Each built-in pack has `queries/highlights.scm` (`builtin_queries()`). A query uses only the portable
  predicate subset (`#eq?`, `#match?` with a portable regexp, `#any-of?`, `#not-eq?`, `#not-match?`;
  `skald::highlights::check`). The files taken from upstream keep their licence in `queries/LICENSE-queries`, and
  `THIRD_PARTY.md` names each source and commit.

## Settings

| Setting | Default | What it does |
|---|---|---|
| `view.highlight-above` | 52428800 (50 MiB) | The size in bytes above which a file shows no syntax colour |

## Tests

`crates/ui/skuggsja/tests/display.rs` (the map and the layout, with the fonts of the check image),
`crates/ui/skuggsja/tests/highlight.rs` (the grammars the pack job built: `DRGNX_PACK_LOCK`, `DRGNX_PACK_GRAMMARS`),
`app/tests/folds.rs` (the commands), and `crates/core/hlidskjalf/tests/model.rs` (positions in chars).
