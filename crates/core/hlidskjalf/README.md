# hlidskjalf

Hlidskjalf ("the high seat", Odin's seat that sees every world) is the line model behind the minimap, the scroll
bar's marks and folding. It keeps, for each buffer text a window shows with the ruler or the minimap on:

- **Lines:** each line's length and indent, in chunks of 1–4k lines with a Fenwick tree over the chunks' character
  and line totals. Position to line and line to position are O(log n); an edit rewrites only the chunk it touched.
- **Marks:** the positions an owner (drgnx's marks) sends per kind (changes, problems, hits, breakpoints…), kept
  sorted and shifted on every edit, so next/previous mark and counts in a range never touch Lisp.
- **Folds:** fold ranges per source (tree-sitter, the hub, headings, indentation), with their nesting depth, shifted on
  edits and capped (the smallest dropped first).
- **Hidden lines:** the ranges drgnx's folds hide, so the scroll bar and minimap measure visible lines.
- **The widest line** (hscroll design §3.2, `nidhogg-lines-widest`): each line's display width (`cols`) counted in the
  parse that counts its length: ASCII with no lookup, a tab to the next `tab-width` stop, other characters from a
  snapshot of `char-width-table` (`hlid_set_widths`, sorted ranges). Each chunk keeps its widest line and its widest
  visible one (found again when the hidden lines change); `Model::widest` answers per buffer (BEGV, ZV) from a cache
  kept until the lines or the hidden ones change. Lines built with another tab width or table are built again.
  `Model::cols_at` (`hlid_cols_at`) gives one line's width: the horizontal strip walks only the rows cut while their
  line fits.
- **The trail:** the last 64 visited lines (`nidhogg-lines-trail-clear` forgets them).
- **The search** (`search.rs`, design X1): a query's hits over the whole text, scanned a line at a time in 4 ms slices
  on the main thread (`nidhogg-lines-search`, `-search-step`), each a position, its end and its column; an edit starts
  the scan over. A literal, or a host regexp in the subset `search::translate` carries (no syntax classes, back
  references, buffer anchors or anything that matches a newline), runs here; anything else is Lisp's
  (`re-search-forward`), so the counts are `how-many`'s.
- **MARK sections:** with an expression (`nidhogg-lines-set-section-regexp`, Rust regex syntax), the lines that match
  it and their names (the group `name`, else the first group, else the match), found at each build and in each edit's
  lines, kept sorted and shifted like the marks; the minimap draws them as labels (`sections.rs`).

Positions are `vefr` chars: 0-based, over the whole text (no narrowing, no BEGV or ZV). Lines count from 0. The model is
built from a `vefr::Buffer` (`Model::build(&Buffer, tab_width)`) and is told each change with the buffer after it
(`Model::edit(start, old_end, new_end, &Buffer)`). It is derived state: the folds a pane shows are the pane's own
(`skjal::View.folds`), and the model is told the hidden ranges after each change (`docs/develop/display.md`).

## Crate rules

- Standard library, `vefr` for the text, and `regex-lite` (exact pin, no default features) for the MARK sections'
  expression, which drgnx documents in Rust regex syntax, and the search's translated queries; and `similar` for the
  line diff of `compare` and `merge3`; nothing else.
- The first build of a text of 1 MB or more runs on a thread of its own, from a copy of the text; the edits made
  meanwhile are kept and replayed when it is installed.
- It has no C ABI: the crate is Rust, called from the UI's own code.

## Checks

The crate's tests (`tests/model.rs` replays random edits against a plain text) run with the workspace's: `tooling/drgnx-check.sh WT tag=T fmt clippy build nextest`.
