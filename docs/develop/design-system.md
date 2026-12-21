# The design system

What draws the look, and where each part lives. Two crates own it: `mot` holds the tokens and the themes, `rodd` holds
the faces and the kit's components.

| Part | Source |
|---|---|
| tokens and themes | `crates/std/mot/themes/tokens.toml` (every token) and the theme files beside it (the colours, one file per theme) |
| icons | `etc/icons` (the pictures and names) and `etc/icons/files.toml` (file kinds) |
| faces and kit components | `crates/core/rodd/src/faces.rs` and `kit_gen.rs` (below) |

The token table has two tiers. The **semantic** tier is the roles: surfaces, text, borders, hover, selection, focus,
status and agent colours. The **component** tier holds only what one component of the kit needs of its own, named
`COMPONENT-SLOT[-STATE]` with the component's id first (`button-primary-bg`, `key-hint-edge`), and its value is a
reference to the semantic tier, never a literal.

## The kit's tables are Rust

The faces and the components are Rust tables, and they are the source: no generator writes them and no data file
feeds them. Change the tables by hand.

| File | What it holds |
|---|---|
| `crates/core/rodd/src/faces.rs` | `FaceId`: every face drgnx draws with. A variant is the name without `drgnx-` in UpperCamelCase (`drgnx-text-muted` is `TextMuted`); `name()` and `from_name()` go between the two; a numbered family (`NAME-1`… or `NAME-0`…, two or more) is also an associated array (`FaceId::AGENT`, `FaceId::WORK_WHO`, `FaceId::TERM_COLOR`), indexed by the number less the first |
| `crates/core/rodd/src/kit_gen.rs` | `CompId`, `State` (serde: its name, `"selected-inactive"`), `STATES` (each state but rest with its semantic face), `GLYPHS` (the glyphs the components name, `(name, Unicode, ASCII)`), `ALL_GLYPHS` (the whole standard table: a tab's icon) and per component `geom(id, variant)`, `label(id, variant)` and `face(id, variant)`; a variant slice names variant values and, optionally, a density (`"compact"`, `"comfortable"`, the default, `"roomy"`) |

Both files are `#[rustfmt::skip]` in `lib.rs`: their layout is a table's. The Rust test `crates/core/rodd/tests/faces.rs`
checks every face's name reads back and the kit tables answer.

## The state table

The state table (`rodd::kit_gen`'s `STATES`) is the one source of selection, hover, pressed, focus and disabled.

A row's twisty and its icon (`:icon`, a file kind or a folder) are images where the frame draws icons (the hub's
`KitEnv::icons`), each followed by the row's `:gap` (6 px), at `kit::ICON_PX` (16); elsewhere their glyphs and a space,
and an icon with no glyph is left out. The twisty is in the subtle role (`drgnx-text-subtle`, a run above the row's own
and state faces); the icon takes the row's colours.

## The book

The whole of `docs/` is published as one book with mdBook: [ci.md](ci.md), "The documentation book". The book uses
mdBook's own light and dark themes.
