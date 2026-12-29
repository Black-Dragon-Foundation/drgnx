# The text stack (`stafr`)

`stafr` turns a string and a role into glyphs on a pen line, and a glyph key into a mask for Glitnir's atlases. It knows
no settings store, no hub wire and no view crate: the layer rows in `standards.toml` keep it off `skipan`, `runstav`,
`smidja` and `toml_edit` (`stafr_takes_no_editor_dependency`).

## The path of a line

1. **Discovery** (`discover`). fontconfig gives the fallback list for a family, a weight, a slant and a language
   (`FcFontSort`, trimmed to fonts that add coverage). The list is asked once per key and kept until the next generation.
   A language tag comes from the caller; `zh-Hans` and `zh-Hant` are mapped to fontconfig's `zh-cn` and `zh-tw`.
2. **Fallback** (`fallback`). The text is cut into grapheme clusters. A cluster takes the first font of the list that
   covers all of its characters (joiners and variation selectors do not count), else the first that covers its first
   character, else the list's head. A cluster that is an emoji (a variation selector 16, a joiner, a pictograph) tries the
   `emoji` list first. Runs of one font are merged.
3. **Shaping** (`shape`). harfrust shapes each run with the text before and after it as context. Advances stay
   fractional: the pen is a float. A variable font gets its `wght` instance.
4. **The run** (`shape()` in `lib.rs`). A glyph's `x` is the whole pixel under its pen. Its key carries the pen's quarter
   pixel (the subpixel bin, 0 to 3) in the bits above the glyph id (`glyph = id | bin << 16`), and `size_px` is the size in
   1/64 device px, so a fractional size such as 13.5 px keeps its fraction. `adv` is the advance rounded; the exact width is
   `advance()`.
5. **Rasterising** (`raster`, `colr`). `rasterise(f, key, atlases)` puts the mask in once and says where it is;
   `place_masks` does it for a run, which keeps the places for its paint. Outlines go through FreeType
   with the light auto-hinter (Fedora's `hintslight`: vertical only) at the key's subpixel offset. A colour bitmap strike
   (Noto Color Emoji's CBDT) is scaled once to the run's size by `glitnir::atlas::scale_strike`. A COLRv1 glyph is painted
   by `colr`: skrifa walks the paint graph and a small scanline rasteriser paints transforms, clips, solid, linear, radial
   and sweep fills, and layers (the Porter-Duff modes, multiply and screen; other blend modes composite as source-over).
   In an italic role, a font that has no italic letters (most Chinese and Hebrew ones) is drawn slanted by 12 degrees.

## Fonts are a value, and a change is a generation

`FontSettings` holds a `RoleFont` (family, size in logical px, weight, italic, line height) for each `Role`: `Ui`,
`UiStrong`, `UiItalic`, `Code`, `SmallCode`, `ListCode`, `Compare`, `Heading`, `Caption`, `Title` and the rest of
`Role::ALL`. The editor maps its settings into it (`font.<role>.family` and the rest, read by `app/src/fonts.rs`, the one
place that does) and calls `Fonts::apply` when a setting changes. `CodeItalic` and `ListCodeItalic` have no settings: they
are `Code` and `ListCode` in italic. `CodeStrong` has none too: it is `Code` with weight 600.

`apply` with other settings gives generation + 1 and drops every list and open face. Every face gets a new id when it
opens, from a process-wide counter, so a glyph key of an old generation finds no face and no atlas entry of the new one:
a change of size or family shows at once and never mixes old masks into new text (`a_new_generation_gives_new_font_ids`).
`apply` with equal settings changes nothing.

## The line cache

`LineCache::get` is keyed by the text's hash, the role, the effective scale, the language and the generation. An entry of
an old generation is a miss, never a stale hit. The bound is a count of lines (least recently used first), never a time.

## Minimap bars

`skuggsja::minimap::bars(map, marks, visible, height_px)` turns marks into the bars of a minimap. A `Mark` is a
`MarkLayer` (search, selection, diff, problems; the last is drawn on top) over buffer lines. A mark covers the display
rows of its lines, so a fold moves the marks under it up and a wrapped line is as tall as its rows. Rows map to pixels in
proportion to the whole display (`row * height / rows`). Each bar is at least one pixel high. The bars of one layer that
touch in pixels are one bar, so the count of bars of a layer never goes past the height, however many marks there are.
`Bars::version` is the display map's version: the caller derives the bars again when it changes and never on a frame
that left it alone. `Bars::viewport` is the visible rows as `(y, h)` pixels.

## Tests and measurements

`crates/ui/stafr/tests/text.rs` runs against the fonts of the check image (DejaVu, Noto Sans CJK, Noto Color Emoji,
JetBrains Mono, Adwaita Sans and Mono; `test/container/rust-packages.sh`). A missing font fails a row.

The timing rows (`stafr_discovery`: cold discovery under 20 ms; `stafr_shape`: 10,000 glyphs cold under 4 ms and cached
under 1 ms) are `#[ignore]` benches for a quiet desktop (`docs/develop/testing.md`).
