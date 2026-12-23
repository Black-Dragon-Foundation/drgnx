# The UI's documents (`mynd`)

`mynd` builds the editor's UI as documents over models. A document is a plain Rust function that runs **once** per
instance and builds blocks through a `Ui`; after that, only its formulas re-run (the reactive engine, `tafl`:
[the engine](engine.md)). There is no tree diff and no re-render of the function.

## The builder

```rust
pub fn files(ui: &mut Ui, args: &Args) -> villa::Result<()> {
    let all = args.list::<File>(0)?;
    let query = ui.state("query", String::new());
    let shown = ui.filter(all, move |f, r| f.name(r).contains(query.get(r).as_str()));
    ui.heading(move |r| format!("{} of {} files", shown.len(r), all.len(r)));
    ui.input(query).hint("Filter files");
    ui.list(shown, |ui, f| {
        ui.show(f);
    });
    Ok(())
}
```

- `Documents::register(name, f)` names a document; `Documents::open(e, name, args, at)` runs it once on its arguments
  (`Args::with_obj`, `with_list`; `args.obj::<T>(i)?` and `args.list::<T>(i)?` fail the open on a wrong type) and
  returns an `InstanceId`. `close` drops its blocks and its cells; its named states stay, by name.
- Content takes a formula: `ui.text(move |r| …)`, `heading`, `icon`. Static text is `ui.label("…")`. (Rust infers a
  closure's argument only from an `Fn` bound, so a formula and a plain value cannot share one parameter type.)
- Controls: `icon_button(icon, label, cmd)`, `button(cmd, obj)`, `input(state)`. Tracks and cards: `row`, `column`,
  `card(level, …)`, `spacer`.
- Modifiers on the returned `BlockRef`: `width`, `height` (`Size::Fixed`, `Fit`, `Fill`, `Percent`), `style`, `role`,
  `drop_order`, `hint`, `label`, `gap`, `focused`, `max_rows`, `group`.
- `ui.state(name, init)` is a state found by its name and the instance's key path: a list item scrolled out and back,
  or a document closed and opened again, finds it.
- Structure: `when(cond, f)` builds F's blocks when COND becomes true and drops them, with their own slab of cells,
  when it becomes false. `switch(v, arms)` builds the arm for V's value. `each(l, f)` builds every item; `list(l, f)`
  builds the rows in view and one screen of overscan above and below (`Documents::set_window`, which the layout
  writes). Each item has its own slab, and its key path names the object, so an item keeps its blocks while its object
  stays in the rows.
- `Documents::sync(e)` brings these structure blocks to their formulas, in document order; the frame runs it.

## Presentations and typed commands

A model type has one presentation everywhere it is shown, and a menu:

```rust
impl Present for File {
    fn present(ui: &mut Ui, it: Obj<Self>) { ui.text(move |r| it.name(r).to_string()); }
    fn commands(c: &mut Commands<Self>) { c.default("file.open").add("file.rename"); }
}
```

- `Documents::present::<T>()` takes T's `Present` impl; `present_with` registers a form and a menu directly. A later
  registration of a type replaces the earlier one (a Luau overlay wins while it is loaded).
- `ui.show(it)` and `ui.show_as(it, Form::Row)` build the object's presentation in a slab of its own. `Form` is
  `Default`, `Row`, `Tab`, `Chip`, `Field`, `Gutter` or `Inline`; `Level` (`InBuffer`, `Raised`, `Overlay`) is the
  look's elevation of a card.
- `Documents::command::<T>(id, f)` is a typed command taking an `Obj<T>`; `command2::<T, U>` takes a T and a U (what
  a T dropped on a U runs). `Documents::run(e, id, args, origin)` runs one in a write transaction of its own.
- For any block, `object(b)` is the object it shows (it or a block above it is a presentation or a list item),
  `default_command(b)` is the default of that object's type and `menu(b)` its menu, default first.
- `Documents::text(e, b)` is a block's text projection: its texts, labels and field values in document order, joined
  by spaces. Assistive technologies and agents read it.

## The frame: layout, items and damage

`Documents::frame(WindowFrame { engine, window, scale, fonts, cache, atlases, theme }, roots)` draws a window's
instances. The host runs the engine's own frame (`tafl::Engine::frame`) first. The frame:

1. syncs the structure blocks (`Documents::sync`);
2. lays the blocks out (`layout::pass`). Lengths are logical px (`Lp`). A device pixel comes from `LpRect::to_px`,
   which rounds each edge on its own through `kvardi` (half away from zero), so the parts of a track sum to the track;
3. places them, emits their display items (`items.rs`) and diffs them with the window's last items (`damage.rs`);
4. gives the window's layer commits (`layers.rs`, the one store of what each layer drew last): the `Content` layer
   (id 1) and one `Floating` layer per overlay card (`Level::Overlay`), which holds the card and everything inside it.
   A card keeps its layer id while it shows, so a change under it never damages it. A layer's scene is `Some` only
   when an item of it changed, and its damage is exact; a new floating layer's damage is only its own items' reach,
   and a card that goes commits an empty scene over its old reach once.

**Sizes.** A block's `width` and `height` are `Size::Fixed(lp)`, `Fit` (the content's), `Fill(share)` (a share of
what its track has left) or `Percent(p)` (of its parent). Widths flow down and heights flow up:
- A **row** lays its fixed, percent and content widths first. While they do not fit, it hides the blocks of the lowest
  `drop_order` (all of one rank together). The fills then share what is left. A hidden block is not placed, so
  `placed(b)` is `None`. The row's height is its tallest block's. A block without a width takes its content's width.
- A **column** stretches its blocks to its width unless they say otherwise. It lays the content heights first, and its
  fills share what is left of a height it was given. A card, a branch, a list item, a presentation and an instance's
  root are columns. The root's size is its `Placement`'s rectangle.
- A spacer fills the main axis of its track.
- A text is one line, shaped through `stafr` (the one shaped-line cache). A field, a button and an icon have the
  look's fixed paddings.

**What is laid out again.** Each block keeps its last layout, keyed by its input (the width and height its parent gave
it). An entry for another input is a miss, never a stale answer. Before each pass, each built block is compared with its
entry: its text, its children, and for a list its anchor and length. A block that differs is laid out again. So are the
blocks above it, up to the first one whose width and height are both fixed (a relayout boundary). The blocks above the
boundary only pass the pass down to it. A new scale lays out everything again. `layouts_of(b)` and
`counters().layouts` count the layouts; `counters().measures` counts the texts shaped because the cache did not have
them.

**Lists.** A `ui.list` is placed from its `Anchor { key, offset }`: the anchor item's top is `offset` below the list's
top. Rows below the anchor go down from it, and rows above it go up from it, so inserts above the anchor and rows that
change height do not move it. Without an anchor, row 0 is at offset 0. Built rows are measured; the others take
`Heights`' estimate (the first row measured). When the rows in view are not the ones built, the list writes its new
window (`set_window`), and the frame syncs and lays out again (at most 4 passes). Only the rows in view and one screen of
overscan each side are built. `scroll_to(b, anchor)` moves a list; `item_block(b, key)` is a row's block.

**Display items.** Each block's prims have stable ids, `BlockName::item(sub)`: the instance, the block's part number
and a sub-part. A raised card is its shadow, its surface and its `sh-card-ring` ring; a text is one run; a button is its
surface and its label or icon; a field is its ring and its value or hint. A card and a list clip what is inside them.

**Spatial blocks** (`spatial/`):
- `ui.split(align, f)`: two sides (F's first two blocks), half the width each, that scroll together. `align` is a
  collection of a `spatial::Pair` type: each item says where it starts on the left and on the right. `scroll_split(e, b, side,
  to)` scrolls one side; the other follows in proportion between two pairs, and one for one before the first and past
  the last. `split_scroll(b)` gives both offsets. Each side is clipped to its half.
- `ui.stack(f)`: its blocks over each other at its top left. `ui.place(at, f)` in it puts F's blocks at the position
  AT computes, on a `Floating` layer of their own whose items are in the layer's own coordinates. A move is the layer's
  `props.pos` only: no scene, no damage, nothing laid out.
- `ui.canvas(label, draw)`: DRAW draws with a `Pen` (`line`, `rect`, `circle`; each shape takes `.style(token)` and
  `.present(obj)`). The label is required (an assistive technology's name; a canvas is a `Canvas` node). DRAW is a
  formula, so it runs again only when what it read changed. A rectangle and a circle are quads, a line is a
  `Prim::Path` one hairline wide, all inside a `Prim::Clip` of the canvas. A click on a shape that presents an object is
  that object's: its default command, its menu.
- `glitnir::path` fills a path by the exact share of each pixel inside it. `Prim::Clip { rect }` and `Prim::Unclip`
  bound the prims between them (a stack of rectangles).

**Damage** is the old and the new bounds of every item that changed, came or went, inside the frame. Items that share
an id (a canvas's 254th shape and later) are compared together. A shadow's bounds
hold its reach. A rectangle that another one holds is dropped. An equal re-run, and a hide and a show between two frames,
give no damage. The first frame of a window damages all of its instances' rectangles.

## The view block

`ui.view(v)` shows a document's text; `ui.excerpts(x)` shows a set of excerpts (ranges of several documents) the same
way. Code: `crates/ui/mynd/src/view/`.

- **One owner, one writer.** The documents, the views' cursors and the excerpt sets are `mynd::DocStore`'s
  ([develop/documents.md](documents.md), "The document store"); `Documents` holds its handle (`Documents::store`).
  `open_text(doc)` adds a document, `open_view(e, doc)` gives a `ViewModel` object, `open_excerpts(e, x)` an
  `ExcerptsModel`. `Documents::edit(e, v, by, edit)` edits through the store's one writer as the writer `by` and gives
  the edit's version; the IME, the keys, the excerpts' edits and the extensions' edits all go through the same writer.
  Each edit is one version on the store's bus; `Documents::follow` (each frame's start, and after the UI's own edit)
  gives it to every view and excerpt set over the changed document. Nothing else edits a document.
- **Extensions.** The store itself is the `skjal::surface::Surface` the extension API reads and edits through, from the
  extension host's own thread (`Box::new(docs.store())`); a view's number is `Documents::view_number(v)`.
- **Rows.** A view keeps a `skuggsja` display map per pane, keyed by its buffer's `local_version`: a map older than its
  buffer is synced (only the changed lines) before it is read. `skuggsja::layout_visible` shapes only the visible rows,
  so a keystroke shapes and damages one row, also in a file of 100,000 lines.
- **Decorations.** `.decorate(set, Deco::…)` takes a model collection whose type implements `Ranged` (a `TextPos`
  pair, kept as `vefr` anchors, so an edit above moves them). Background kinds (`Selection`, `Match`, `CurrentLine`,
  `Added`, `Removed`) are inset, rounded quads behind the row's text; `Selection` is quieter while the view has no
  focus. `Presented` draws the item's type's presentation: its menu and its default command work on a click.
- **The overlay.** The caret, the other writers' cursors (in the accent colours, with a name tag from `name_writer`)
  and the tags are on the view's float layer, so the caret's blink (530 ms, read only while the view has the focus)
  rasterises no text. A tag goes below its cursor on the first row and moves past a neighbour's tag.
- **IME.** A preedit is display-only (an inlay at the caret); a commit is one edit at the caret, and the caret moves
  after it. A read-only view (`.read_only()`) takes no edit.
- **Meaning.** A view is a `MultilineTextInput` node. Its children are `TextRun` nodes for 500 lines around the caret,
  each line split at 255 chars, with their character lengths and the text selection.
- **Saving.** `file.save` (a `bod` command) saves the focused view's document with no file IO on the UI thread: the UI
  thread takes the job under the store's lock (`DocStore::save_job`), the pool writes the file (`SaveJob::run`) and
  lands the receipt in the store (`DocStore::saved`, the journal's save point). A read-only document, one with no file
  and a failed write are notices (`tidindi`), never errors: a refusal at once, a failed write when the app's loop
  lands the finished saves (`Documents::land_saves`; a tool waits with `settle_saves`).
- **Minimap.** `ui.minimap(v)` is a strip of one bar per line (its indent and length) and a band for the view's visible
  rows, on its own float layer.

## Luau

`mynd::lua::Lua` is one Luau state (one per trust: `Builtin`, `User`, `Extension(id)`). `load(e, docs, path)` runs a
module; `require "drgnx.ui"` gives `ui.doc(name, f)` and `ui.present(type, f, { default = "cmd", "cmd2" })`. Example:
`crates/ui/mynd/examples/files.luau`.

- **The builder.** A document's function gets a `ui` and its arguments (an object or a collection each). The `ui` has
  `text`, `label`, `heading`, `input(state, field, opts)`, `row`, `column`, `card(opts, f)`, `spacer`, `list`, `each`,
  `show(obj, form, opts)`, `state { field = first value }`, `match(list, field, query)`, `filter(list, f)`,
  `canvas(label, f)`, `when(cond, f)`, `button(cmd, obj)`, `icon_button(icon, label, cmd, obj)`,
  `shared { field = first value }` (one state for every instance of the document), `split(f)`, `stack(f)`, `view(v)`
  (with `read_only` and `decorate = { kind, set }` options), `excerpts(x)` and `minimap(v)`. A function where a value is expected is a formula; a string or a number is a
  static value; a table is the options (`hint`, `label`, `role`, `style`, `width`, `height`, `gap`, `focused`,
  `max_rows`, `drop`, `group`, a card's `level`). Each build has its own `ui`: the outer one used inside a nested build
  raises.
- **Proxies.** An object, a collection and a state table are empty tables with a locked metatable. A read (`f.name`,
  `#list`, `s.q`) goes through the reader of the formula being run, so the engine records it per field; a read outside
  a formula raises. `rawget`, `rawset`, `rawlen` and `rawequal` on a proxy raise. A state field is a named state of
  its first value's type (string, number or boolean), so it survives a rebuild by name.
- **In place.** A Luau error in a formula (a write to state, a raw read, a loop past the 8 ms budget) ends the run as
  the formula's panic: the old value stays, and `Documents::error(e, b)` gives the message to show in place. The
  budget is the UI thread's CPU time in Luau (`stund::real::thread_cpu`): a wait for a core on a loaded machine uses
  none of it, and the CPU time of a proxy read (the engine's work) is given back.
- **Types by name.** `Documents::expose::<T>()` puts T in the one types table (`lua/types.rs`) that every Luau state
  reads: a field read by name, `ui.match` (a native fuzzy matcher through `filter_by`, on the pool past 10,000 items)
  and `ui.filter` (a Luau function per item, refused past 10,000 items).
- **Reload.** A module loaded again replaces its registrations, and every instance is built again
  (`Documents::rebuild_all`) with its named states. A load error keeps the old definitions and is kept beside its path
  (`errors()`). A Luau presentation overrides the type's Rust one while its module is loaded; `unload` restores it.
  `watch()` gives a descriptor that turns readable when a loaded module's file changes (`eitri::watch`).

## Input, focus and the meaning

- **Pointer** (`Documents::pointer`). A press notes the block it hits and closes an open menu. A primary click focuses
  the first focusable block from the innermost out, then gives a picked argument, presses a button (its command with
  its argument), or runs the object's default command. A secondary click opens the object's menu (`menu_open()`),
  default first. A press moved more than 4 logical px with the primary button starts a drag.
- **Drag and drop** (`drag()`, `lit()`). A drag carries the object's type and reference and its text projection. Every
  visible presentation of a type U with a command taking (T, U) is lit. A drop on a lit block runs its one command, or
  opens a menu of its commands.
- **Picking** (`pick(ty)`, `picked()`). A command that asks for an argument of a type lights every visible
  presentation of it; a primary click on one gives it.
- **Focus** (`set_focus`, `focused`, `focus`). One focused block per window. Fields, buttons, lists and presentations
  with a default command take the focus. Tab and Shift+Tab walk them in document order, wrapping.
- **Keys** (`Documents::key`). Tab first, then the focused list (Down, Up, Home, End, Page Down, Page Up move the
  selection in the event, with no frame) or field (Backspace), then the keymap. `context_terms` gives the keymap's
  `when` the terms `focus` (the focus's object type) and `doc` (the document's name). A typed command runs with the
  focus's object.
- **Selection** (`select`, `selection`). A list's selection is an item key, so a resync keeps it. Lists of one
  `.group()` share one. An item that left the list is selected no more.
- **Fields** (`text_input`). A preedit is kept aside (`preedit(b)`) and never written to the state; a commit appends to
  the state; a surrounding delete removes chars before the cursor (at the field's end).
- **Meaning** (`meaning(e, tree)`). See [the accessibility standard](standards/accessibility.md).

**Hits.** `hit(window, at)` walks the last frame's places from the last instance opened down. At each level it takes
the last child that holds the point (a child drawn later lies over an earlier one). It gives the chain of blocks from
the innermost out and the innermost object and type.

## Graph layout

`mynd::spatial::graph` lays out a layered graph for a canvas page. It is a kit part: it knows nothing of what a node
is. The caller gives a `Graph<K>` (layers `1..=layers`; nodes with a layer, an optional group, a wide and a narrow size;
edges with a `kind` tag; the collapsed layers) and a width in units, and gets a `Placed<K>` back: rows, a rectangle and a
form for each node, lanes, ports and bands. Sizes are in the caller's grid (units), never font metrics.

- **Layers never move.** Rows run in layer order. A collapsed layer is one thin row and its nodes are not placed; an edge
  that went through it joins the shown nodes on either side.
- **Groups are runs.** In a layer the nodes of one group sit side by side, groups in the order of their keys, the nodes
  with no group last. A layer wraps into lines of at most the width; a layer that needs a second line takes the narrow
  size for all its nodes.
- **Stable.** `layout(g, width, Some(&previous))` keeps the order of the nodes inside a group. A new node comes after
  the old ones, by the mean centre of what it links to in the layers above. So adding a node moves nothing in the other
  layers, and taking it away again gives the previous layout back.
- **Lanes and ports.** An edge longer than one row takes a lane in each row it crosses, in a free slot of a gap (a gap
  of `g` units holds `g - 1` lanes). Edges of one kind from one source share a lane. A row with no free slot left makes
  a port: the edge is bundled on its target, which lists the parents. Arcs inside one row are in the band above it.
- **Outline.** Under `MIN_WIDTH` (120 units), or with a port or a node wider than the width, `Placed::outline` is
  true: the page shows the outline form (one accessible node for each card) and not the map.
- **The page helpers.** `chain(g, of)` is every ancestor and descendant of a node (not the node); `nav(p, g, from,
  dir)` moves the selection up to a parent, down to a child, or along the reading order; `fit(p, view, max_pct)` is the
  zoom in percent that shows the whole map, never past `max_pct`.

The layout is a pure function. A page keys it by the version of the store the graph comes from and lays out once for
each version, on the work pool when the graph is large; it never runs on each frame.

## The editor's stalls

`app/src/trace.rs` has `Stalls`, a ring of the newest stalls of the editor itself: a command handler, a frame or an
extension call that took `STALL_MS` (100 ms, the control-plane bound) or longer. `record(owner, took_us, at_ns)` adds one
and gives the new version, or `None` for a call under the bound. The ring keeps the newest `cap` stalls and counts the
`dropped`. `ranked()` gives each owner (a command, the frame, an extension) with its count, worst and total time, most
total time first. The UI thread is the one writer; the Freezes page reads it with the hub's stalls and shows both in one
list.
